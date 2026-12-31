//! Back and Forward (`view.historyBack`, `view.historyForward`): the albums, folders and views visited, each with the
//! photos that were selected there (issue #7302).

use lightcraft_catalog::PhotoId;
use lightcraft_engine::{Browse, LibrarySource, Selection};
use serde_json::{Value, json};

use crate::panels::compare::live;
use crate::state::ViewMode;
use crate::{ErrorKind, LightcraftApp};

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

    /// How far this view leads into another: Escape goes from Compare to the photo, and from it to where it was opened.
    fn depth(&self) -> u8 {
        match self.view {
            ViewMode::Compare | ViewMode::Survey | ViewMode::Reference => 3,
            ViewMode::Detail => 2,
            ViewMode::People if self.person.is_some() => 1,
            _ => 0,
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
    /// None of the photos on show was selected.
    unselected: bool,
    /// The photos of Compare.
    compared: Option<(u64, u64)>,
    /// A Local folder that its reader hasn't resolved yet.
    reading: bool,
    /// The path that folder was asked for by, when it isn't spelled so: until it is resolved, only this tells which
    /// folder it is (`link/..` on Unix).
    asked: Option<String>,
}

/// While the reader of the Local folder on show hasn't resolved it: its [`Visit::asked`].
fn asked_now(app: &LightcraftApp) -> Option<Option<&str>> {
    let browse = app.session.browse.as_ref().filter(|_| app.session.source == LibrarySource::Folder)?;
    let asked = app.scan.as_ref()?.unresolved()?;
    Some(Some(asked).filter(|asked| browse.path != *asked))
}

impl Visit {
    /// What is on show, after `left` was. A folder whose reader gave up is still only told by the path it was asked for,
    /// in whichever view.
    fn of(app: &mut LightcraftApp, left: Option<&Self>) -> Self {
        let place = Place::of(app);
        let (reading, asked) = match asked_now(app) {
            Some(asked) => (true, asked.map(str::to_owned)),
            None => (false, left.filter(|left| left.place.same_source(&place)).and_then(|left| left.asked.clone())),
        };
        let mut visit = Self { place, selection: Selection::default(), unselected: false, compared: None, reading, asked };
        visit.keep(app);
        visit
    }

    /// Whether the visit's source is on show (which [`note`] has looked at). Two folders spelled the same that weren't
    /// resolved are one only when they were asked for by the same path.
    fn shows_source(&self, app: &LightcraftApp) -> bool {
        self.place.same_source(&Place::of(app)) && self.asked == app.visited.now.as_ref().and_then(|now| now.asked.clone())
    }

    /// Note what is selected now.
    fn keep(&mut self, app: &mut LightcraftApp) {
        self.unselected = app.session.selection.ids.is_empty() && !app.session.visible().is_empty();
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
    /// Back (`false`) or Forward (`true`) opened the Local folder on show, and its reader hasn't found it yet.
    opening: Option<bool>,
    /// The egui pass in which [`let_go`] ended a press ([`shield_pass`]).
    let_go: Option<u64>,
}

impl Visited {
    pub fn can_go(&self, forward: bool) -> bool {
        !if forward { &self.forward } else { &self.back }.is_empty()
    }

    fn side(&mut self, forward: bool) -> &mut Vec<Visit> {
        if forward { &mut self.forward } else { &mut self.back }
    }

    /// A Local folder starts being read. A folder that an earlier reader didn't resolve is asked for again by Back.
    pub fn reading(&mut self) {
        self.opening = None;
        for visit in self.back.iter_mut().chain(&mut self.forward).chain(&mut self.now) {
            visit.reading = false;
        }
    }

    /// The reader found the Local folder, which is spelled `path`.
    pub fn found(&mut self, path: &str) {
        for visit in self.back.iter_mut().chain(&mut self.forward).chain(&mut self.now).filter(|visit| visit.reading) {
            visit.asked = None;
            if let Some(browse) = visit.place.browse.as_mut() {
                browse.path = path.to_owned();
            }
        }
        self.reading();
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
/// frame, and after each request of a script, so that places visited within one frame count as well.
pub(crate) fn note(app: &mut LightcraftApp) {
    let library = app.session.library_generation();
    if app.visited.library != library {
        app.visited = Visited { library, ..Default::default() };
    }
    let here = Place::of(app);
    let mut visited = std::mem::take(&mut app.visited);
    let asked = asked_now(app);
    match visited.now.as_mut() {
        Some(now) if now.place == here && asked.is_none_or(|asked| asked == now.asked.as_deref()) => {
            now.reading |= asked.is_some();
            now.keep(app);
        }
        _ => {
            visited.opening = None;
            let left = visited.now.take();
            visited.now = Some(Visit::of(app, left.as_ref()));
            // Escape from a photo to the grid it was opened from goes back, too: the way there isn't kept twice
            let returned = left.as_ref().is_some_and(|left| {
                left.place.same_source(&here) && left.place.depth() > here.depth() && visited.back.last().is_some_and(|last| last.place == here)
            });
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
    note(app);
    // (a refusal leaves what is held as it is, so that it can still be cancelled)
    if leads_somewhere(app, forward) {
        let_go(app)?;
        note(app);
    }
    let (reached, unsaved) = step(app, forward, true)?;
    // (as `library.source` fails when it showed the source, but couldn't save the version of the photo left)
    unsaved.map_or(Ok(reached), Err)
}

/// Whether a place `forward` or back is neither the one on show nor a deleted album.
fn leads_somewhere(app: &LightcraftApp, forward: bool) -> bool {
    let here = Place::of(app);
    let side = if forward { &app.visited.forward } else { &app.visited.back };
    side.iter().any(|visit| {
        let gone = matches!(visit.place.source, LibrarySource::Album(id) if app.session.catalog.album(id).is_none());
        !gone && !(visit.place == here && visit.shows_source(app))
    })
}

/// End what is held: no slider, stroke or handle may go on with the photo of another place. What a drag already wrote
/// stays with the photo it began on, and the button does nothing more until it is pressed again.
fn let_go(app: &mut LightcraftApp) -> Result<(), String> {
    // (a drag in the histogram marks the slider it moves, too)
    if matches!(app.gesture.take(), Some(crate::panels::detail::Gesture::HistogramDrag { .. })) {
        app.ui.dragging_control = None;
    }
    app.brush_live = None;
    if let Some(ctx) = app.tasks.repaint.clone() {
        let (down, released) = ctx.input(|i| (i.pointer.any_down(), i.pointer.any_released()));
        if down {
            crate::panels::notices::hide_background_pointer(&ctx);
        }
        if down || released {
            crate::panels::detail::forget_color_area_press(&ctx);
            ctx.data_mut(|d| d.remove::<egui::Pos2>(crate::panels::detail::gradient_press()));
            app.visited.let_go = Some(ctx.cumulative_pass_nr());
        }
    }
    app.try_end_drag()
}

/// Whether the panels must not be drawn in this pass: [`let_go`] ended a press in it, before them, and they would still
/// see that drag, or its release, and go on with it on the photo now on show. The pass after it has neither.
pub(crate) fn shield_pass(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    // (an offscreen frame has a context of its own)
    !app.drawing_offscreen && app.visited.let_go.take() == Some(ctx.cumulative_pass_nr())
}

/// The reader of the Local folder on show didn't find it. If Back or Forward opened it, go on to the next place that
/// isn't this folder, or return to the one left when there is none.
pub(crate) fn pass_over(app: &mut LightcraftApp) -> bool {
    note(app);
    let Some(forward) = app.visited.opening.take() else { return false };
    let folder = |visit: &Visit| visit.place.browse.as_ref().map(|browse| (browse.path.clone(), visit.asked.clone()));
    if let Some(gone) = app.visited.now.as_ref().and_then(folder) {
        for side in [&mut app.visited.back, &mut app.visited.forward] {
            side.retain(|visit| folder(visit).as_ref() != Some(&gone));
        }
    }
    if let_go(app).is_err() {
        return false;
    }
    let Ok((_, unsaved)) = step(app, forward, false).or_else(|_| step(app, !forward, false)) else { return false };
    if let Some(why) = unsaved {
        app.toast_error_now(why);
    }
    true
}

/// Go to the next place `forward` or back; `keep` the one on show on the other side. The second value is the error of
/// a save that failed on the way: the place is on show all the same.
fn step(app: &mut LightcraftApp, forward: bool, keep: bool) -> Result<(Value, Option<String>), String> {
    while let Some(visit) = app.visited.side(forward).pop() {
        // (what lay between is gone)
        if visit.shows_source(app) && visit.place == Place::of(app) {
            continue;
        }
        // (the photos of that view, not those the Map's location filter leaves of the one on show)
        crate::panels::map::narrow_for(app, visit.place.view);
        let unsaved = match open_source(app, &visit) {
            Ok(unsaved) => unsaved,
            Err(why) => {
                crate::panels::map::narrow_for(app, app.ui.view);
                // (a Local folder isn't gone: another job is reading files, and it can be opened later)
                if visit.place.source == LibrarySource::Folder {
                    app.visited.side(forward).push(visit);
                    return Err(why);
                }
                continue;
            }
        };
        if app.ui.fullscreen {
            crate::panels::slideshow::end(app);
        }
        open_view(app, &visit);
        let left = app.visited.now.take();
        let now = Visit::of(app, left.as_ref());
        app.visited.opening = now.reading.then_some(forward);
        app.visited.now = Some(now);
        app.visited.side(!forward).extend(left.filter(|_| keep));
        let (back, forward) = (app.visited.back.len(), app.visited.forward.len());
        return Ok((json!({"source": app.session.source, "view": app.ui.view, "back": back, "forward": forward}), unsaved));
    }
    Err(crate::i18n::tr(if forward { "There is nothing to go forward to" } else { "There is nothing to go back to" }).to_owned())
}

/// Run `id`. A failed save (of the automatic version of the photo left) goes into `unsaved`: the command took effect.
fn run(app: &mut LightcraftApp, id: &str, params: Value, unsaved: &mut Option<String>) -> Result<(), String> {
    match app.run_typed(id, params) {
        Ok(_) => Ok(()),
        Err(e) if e.kind == ErrorKind::NotSaved => {
            unsaved.get_or_insert(e.message);
            Ok(())
        }
        Err(e) => Err(e.message),
    }
}

/// Show the source of `visit`, with the photos that were selected in it. In the source on show already the
/// selection stays: the photo stepped to in Detail is the active one in the grid. Not in the Map when its location
/// filter leaves that selection out. The value is the error of a save that failed ([`run`]).
fn open_source(app: &mut LightcraftApp, visit: &Visit) -> Result<Option<String>, String> {
    let place = &visit.place;
    let mut unsaved = None;
    let same = visit.shows_source(app);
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
            LibrarySource::Folder => json!(place.browse.clone().map(|browse| Browse { path: visit.asked.clone().unwrap_or(browse.path), ..browse })),
        };
        run(app, if place.source == LibrarySource::Folder { "library.browse" } else { "library.source" }, params, &mut unsaved)?;
    }
    let compares = matches!(place.view, ViewMode::Compare | ViewMode::Survey);
    if !same || compares || app.session.narrow.is_some() {
        let shown: std::collections::HashSet<_> = app.session.visible().iter().copied().collect();
        // (the active photo can be another than the selected ones)
        let now = &app.session.selection;
        let hidden = !now.ids.iter().chain(&now.active).all(|id| shown.contains(id));
        if same && !compares && !hidden {
            return Ok(unsaved);
        }
        let on_show = |from: &Selection| {
            let ids: Vec<PhotoId> = from.ids.iter().copied().filter(|id| shown.contains(id)).collect();
            Selection { active: from.active.filter(|id| shown.contains(id)).or(ids.last().copied()), ids }
        };
        // (the active photo can be on show when none of the selected ones is)
        let nothing = |chosen: &Selection| chosen.ids.is_empty() && chosen.active.is_none();
        let mut chosen = on_show(&visit.selection);
        // (the rating keys must not act on a photo that isn't on show; Compare makes its pair of what is selected)
        let replace = hidden || place.view == ViewMode::Compare;
        if replace && nothing(&chosen) && !visit.unselected {
            // (what was selected there is hidden since, by a filter or a change of the photo)
            chosen = on_show(&app.session.selection);
            if nothing(&chosen) {
                chosen = app.session.visible().first().copied().map(Selection::single).unwrap_or_default();
            }
        }
        if !nothing(&chosen) || visit.unselected || replace {
            let ids: Vec<u64> = chosen.ids.iter().map(|id| id.0).collect();
            run(app, "library.select", json!({"ids": ids, "active": chosen.active.map(|id| id.0)}), &mut unsaved)?;
        }
    }
    Ok(unsaved)
}

/// Show the view of `visit`, or its photo in Detail when there is nothing to compare it with.
fn open_view(app: &mut LightcraftApp, visit: &Visit) {
    app.ui.view = match visit.place.view {
        ViewMode::PhotoGrid | ViewMode::SquareGrid => app.ui.grid(),
        ViewMode::Compare => {
            // (a filter set since can hide one of the pair: the rating keys would act on a photo that isn't compared)
            let (active, shown) = (app.session.active(), app.session.visible());
            app.ui.compare = visit.compared.filter(|&(a, b)| {
                [a, b].iter().all(|id| shown.contains(&PhotoId(*id))) && active.is_none_or(|active| active.0 == a || active.0 == b)
            });
            if crate::panels::compare::compare_pair(app).is_some() { ViewMode::Compare } else { ViewMode::Detail }
        }
        // (the command steps off the reference photo, which can have been the active one)
        ViewMode::Reference if app.session.active().is_some() && app.ui.reference.is_some_and(|id| live(app, PhotoId(id))) => ViewMode::Reference,
        ViewMode::Reference if app.run("view.reference", json!({})).is_err() => ViewMode::Detail,
        view => view,
    };
    if app.ui.view == ViewMode::People {
        app.ui.person_from = None;
        app.ui.person_page = visit.place.person.clone();
    }
}
