use std::collections::HashMap;

use lightcraft_catalog::Catalog;
use lightcraft_catalog::person_folders::person_key;

use super::albums::{pointer_over_row, refuse_photos, top_level_mark};
use super::dates::browse_all_photos;
use super::rows::{
    MAX_DEPTH, MenuAt, PersonDrag, Said, SideEvent, SideRow, SideSpec, entry, host_menu, rule, set_tree_open, set_tree_open_with, side_list, submenu,
    tree_inside, tree_open,
};
use super::{LightcraftApp, Rect, Tokens, json, vec2};
use crate::panels::filterbar::{filter_people, toggle_person};
use crate::state::Dialog;

/// The people of the library as the sidebar lists them: folders by name, then people by name, at each level.
struct PeopleTree {
    /// The folders inside each folder (`None`: the top level).
    folders: HashMap<Option<u64>, Vec<(u64, String)>>,
    /// The people directly in each folder, with how many photos they are in.
    people: HashMap<Option<u64>, Vec<(String, usize)>>,
}

impl PeopleTree {
    fn of(cat: &Catalog, people: &[(String, usize)]) -> Self {
        let mut tree = PeopleTree { folders: HashMap::new(), people: HashMap::new() };
        let mut home = HashMap::new();
        for (id, f) in cat.person_folders() {
            tree.folders.entry(f.parent).or_default().push((*id, f.name.clone()));
            home.extend(f.people.iter().map(|n| (person_key(n), *id)));
        }
        tree.folders.values_mut().for_each(|f| f.sort_by_key(|(_, name)| name.to_lowercase()));
        for (name, count) in people {
            tree.people.entry(home.get(&person_key(name)).copied()).or_default().push((name.clone(), *count));
        }
        tree
    }

    /// Everyone in the folder `id` and the folders inside it.
    fn everyone(&self, id: u64) -> Vec<String> {
        let (mut out, mut todo) = (Vec::new(), vec![id]);
        while let Some(id) = todo.pop() {
            out.extend(self.people.get(&Some(id)).into_iter().flatten().map(|(name, _)| name.clone()));
            todo.extend(self.folders.get(&Some(id)).into_iter().flatten().map(|(id, _)| *id));
        }
        out
    }
}

/// How many rows the People section has at its top level.
pub(super) fn people_at_top(cat: &Catalog, people: &[(String, usize)]) -> usize {
    let tree = PeopleTree::of(cat, people);
    tree.folders.get(&None).map_or(0, Vec::len) + tree.people.get(&None).map_or(0, Vec::len)
}

/// What a row of the section stands for.
enum Stands {
    Person(String),
    Folder {
        id: u64,
        name: String,
        /// Everyone in it and in the folders inside it.
        people: Vec<String>,
        /// Where its open state is kept, when it has rows inside.
        open_id: Option<egui::Id>,
        open: bool,
    },
}

/// The rows of the section as they are gathered.
#[derive(Default)]
struct Rows {
    rows: Vec<SideRow>,
    stands: HashMap<String, Stands>,
    chosen: Vec<String>,
}

/// "People": everyone named on a face in the library, by name, with how many photos they are in, in the folders they were
/// put in. A click shows the photos with that person, or with anyone in that folder (a second one all photos again),
/// Ctrl/Cmd-click adds them to the filter or takes them out. The context menu does that too, opens a person's page, renames,
/// and moves to a folder; so does dragging a row onto one.
pub(super) fn people_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, people: &[(String, usize)]) {
    let tree = PeopleTree::of(&app.session.catalog, people);
    let counts = app.caches.person_folder_counts(&app.session.catalog);
    let mut listed = Rows::default();
    Gather { app, ui, tree: &tree, counts: &counts }.rows(None, 0, None, &mut listed);
    let Rows { rows, stands, chosen } = listed;
    let spec = SideSpec::new("people", crate::i18n::tr("People"), app.ui.show_counts).several(&chosen).person_drag();
    let out = side_list(ui, spec, rows);
    let mut request = None;
    for event in &out.events {
        match event {
            SideEvent::Activate(key) => match stands.get(key) {
                // (nobody to filter by: the row folds, as a folder of albums does)
                Some(Stands::Folder { people, open_id: Some(open_id), open, .. }) if people.is_empty() => set_tree_open(ui, *open_id, !open),
                Some(Stands::Folder { people, .. }) if people.is_empty() => {}
                Some(row) => choose(app, ui.input(|i| i.modifiers.command), row),
                None => {}
            },
            SideEvent::Menu { key, at } => request = Some((key.clone(), MenuAt::Point(*at))),
            SideEvent::Open { key, open } => {
                if let Some(Stands::Folder { open_id: Some(open_id), .. }) = stands.get(key) {
                    let all = ui.input(|i| i.modifiers.alt);
                    set_tree_open_with(ui, *open_id, *open, all);
                }
            }
        }
    }
    for row in &out.shown {
        if let Some(Stands::Folder { id, .. }) = stands.get(&row.key) {
            folder_drop(app, ui, row.rect, *id);
        }
        refuse_photos(
            app,
            ui,
            row.rect,
            crate::i18n::tr("Name people on their faces"),
            crate::i18n::tr("People are named on their faces: in the People view, or on a face box in the photo"),
        );
    }
    host_menu(ui, "people", crate::i18n::tr("Person"), out.response.as_ref(), request, |ui, key| match stands.get(key) {
        Some(Stands::Person(name)) => person_menu(app, ui, name),
        Some(folder) => folder_menu(app, ui, folder),
        None => {}
    });
}

/// What the rows are gathered from.
struct Gather<'a> {
    app: &'a LightcraftApp,
    ui: &'a egui::Ui,
    tree: &'a PeopleTree,
    /// The photos with anyone in each folder.
    counts: &'a HashMap<u64, usize>,
}

impl Gather<'_> {
    /// The rows inside the folder `parent`, and inside the open folders among them.
    fn rows(&self, parent: Option<u64>, depth: usize, above: Option<Said>, out: &mut Rows) {
        let Gather { app, ui, tree, counts } = *self;
        if depth > MAX_DEPTH {
            return;
        }
        for (id, name) in tree.folders.get(&parent).into_iter().flatten() {
            let open_key = egui::Id::unique(("person-folder-open", *id));
            let open = tree_open(ui, open_key, true, above);
            let inside = tree_inside(ui, open_key, above);
            let has_rows = tree.folders.contains_key(&Some(*id)) || tree.people.contains_key(&Some(*id));
            let people = tree.everyone(*id);
            let key = folder_key(*id);
            let mut row = SideRow::new(key.clone(), "folder", name.clone()).count(Some(counts.get(id).copied().unwrap_or(0))).depth(depth);
            if has_rows {
                row = row.group(open, format!("personFolderToggle:{id}"));
            }
            out.rows.push(row);
            if is_shown(app, &people) {
                out.chosen.push(key.clone());
            }
            out.stands.insert(key, Stands::Folder { id: *id, name: name.clone(), people, open_id: has_rows.then_some(open_key), open });
            if open && has_rows {
                self.rows(Some(*id), depth + 1, inside, out);
            }
        }
        for (name, count) in tree.people.get(&parent).into_iter().flatten() {
            let key = format!("person:{name}");
            if app.session.filter.names_person(name) {
                out.chosen.push(key.clone());
            }
            out.rows.push(SideRow::new(key.clone(), "scan", name.clone()).count(Some(*count)).depth(depth));
            out.stands.insert(key, Stands::Person(name.clone()));
        }
    }
}

fn folder_key(id: u64) -> String {
    format!("personFolder:{id}")
}

/// Whether the filter is for anyone of exactly these people.
fn is_shown(app: &LightcraftApp, people: &[String]) -> bool {
    let f = &app.session.filter;
    !people.is_empty() && !f.people_all && f.people_shown().len() == people.len() && people.iter().all(|n| f.names_person(n))
}

/// A click on a row: its people alone, or everyone again when they were that already; with `add` (Ctrl/Cmd) they join the
/// people filtered by, or leave them when all of them are there.
fn choose(app: &mut LightcraftApp, add: bool, row: &Stands) {
    let one;
    let people = match row {
        Stands::Person(name) => {
            one = [name.clone()];
            &one[..]
        }
        Stands::Folder { people, .. } => people,
    };
    if add {
        browse_all_photos(app, true);
        add_or_remove(app, people);
    } else {
        let only = is_shown(app, people);
        browse_all_photos(app, !only);
        filter_people(app, if only { Vec::new() } else { people.to_vec() }, false);
    }
}

/// Add `people` to those the filter names, or take them out when it names them all.
fn add_or_remove(app: &mut LightcraftApp, people: &[String]) {
    if let [name] = people {
        return toggle_person(app, name);
    }
    let f = &app.session.filter;
    let (all_there, all) = (people.iter().all(|n| f.names_person(n)), f.people_all);
    let mut names: Vec<String> = f.people_shown().into_iter().map(str::to_string).collect();
    if all_there {
        let leaving: Vec<String> = people.iter().map(|n| person_key(n)).collect();
        names.retain(|n| !leaving.contains(&person_key(n)));
    } else {
        names.extend(people.iter().cloned());
    }
    filter_people(app, names, all);
}

fn filter_item(app: &mut LightcraftApp, ui: &mut egui::Ui, widget: &str, people: &[String]) {
    let filtered = !people.is_empty() && people.iter().all(|n| app.session.filter.names_person(n));
    let label = if filtered { crate::i18n::tr("Remove from Filter") } else { crate::i18n::tr("Add to Filter") };
    if entry("person", label).widget(widget).enabled(!people.is_empty()).show(ui) {
        browse_all_photos(app, !filtered);
        add_or_remove(app, people);
    }
}

fn run(app: &mut LightcraftApp, ui: &egui::Ui, command: &str, params: serde_json::Value) {
    if let Err(e) = app.run(command, params) {
        app.toast(ui.ctx(), e);
    }
}

/// A person's context menu.
fn person_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, name: &str) {
    let one = [name.to_string()];
    filter_item(app, ui, "personRow:filter", &one);
    if entry("person", crate::i18n::tr("Show Person")).widget("personRow:page").show(ui) {
        let _ = app.run("view.person", json!({"name": name}));
    }
    rule(ui);
    move_menu(app, ui, crate::i18n::tr("Move to"), "personRow:move", &one);
    // someone chosen together with others: all of them at once
    let chosen: Vec<String> = app.session.filter.people_shown().into_iter().map(str::to_string).collect();
    if chosen.len() > 1 && app.session.filter.names_person(name) {
        let label = crate::i18n::tr_format!("Move {n} People to", n = chosen.len());
        move_menu(app, ui, &label, "personRow:moveAll", &chosen);
    }
    rule(ui);
    if entry("person", crate::i18n::tr("Rename Person…")).widget("personRow:rename").show(ui) {
        crate::panels::people::open_rename(app, name);
    }
}

/// The folder `name` is in.
fn home_of(app: &LightcraftApp, name: &str) -> Option<u64> {
    let key = person_key(name);
    app.session.catalog.person_folders().iter().find(|(_, f)| f.people.iter().any(|n| person_key(n) == key)).map(|(id, _)| *id)
}

/// Every folder of people by its path (`Family / Cousins`), but those `leave_out` says.
fn folder_paths(app: &LightcraftApp, leave_out: impl Fn(u64) -> bool) -> Vec<(u64, String)> {
    let folders = app.session.catalog.person_folders();
    let mut out: Vec<(u64, String)> = folders
        .iter()
        .filter(|(id, _)| !leave_out(**id))
        .map(|(id, f)| {
            let mut path = f.name.clone();
            let mut up = f.parent.and_then(|p| folders.get(&p));
            for _ in 0..MAX_DEPTH {
                let Some(f) = up else { break };
                path = format!("{} / {path}", f.name);
                up = f.parent.and_then(|p| folders.get(&p));
            }
            (*id, path)
        })
        .collect();
    out.sort_by_key(|(_, path)| path.to_lowercase());
    out
}

/// A submenu that moves `people` to the top level, a folder, or a new one.
fn move_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, label: &str, widget: &str, people: &[String]) {
    let homes: Vec<Option<u64>> = people.iter().map(|n| home_of(app, n)).collect();
    let all_in = |folder: Option<u64>| homes.iter().all(|h| *h == folder);
    let folders = folder_paths(app, |_| false);
    submenu(ui, label, Some(widget), true, |ui, _| {
        if entry("move", crate::i18n::tr("Top Level")).widget(format!("{widget}:top")).enabled(!all_in(None)).show(ui) {
            run(app, ui, "people.moveToFolder", json!({"names": people, "folder": null}));
        }
        for (id, path) in &folders {
            if entry(&format!("move-{id}"), path).widget(format!("{widget}:{id}")).enabled(!all_in(Some(*id))).show(ui) {
                run(app, ui, "people.moveToFolder", json!({"names": people, "folder": id}));
            }
        }
        rule(ui);
        if entry("move", crate::i18n::tr("New Folder…")).widget(format!("{widget}:new")).show(ui) {
            app.ui.dialog = Some(Dialog::PersonFolder { id: None, name: String::new(), parent: None, people: people.to_vec() });
        }
    });
}

/// The context menu of a folder of people.
fn folder_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, folder: &Stands) {
    let Stands::Folder { id, name, people, .. } = folder else { return };
    filter_item(app, ui, "personFolder:filter", people);
    rule(ui);
    if entry("folder", crate::i18n::tr("Create Folder…")).widget("personFolder:new").show(ui) {
        app.ui.dialog = Some(Dialog::PersonFolder { id: None, name: String::new(), parent: Some(*id), people: Vec::new() });
    }
    let parent = app.session.catalog.person_folders().get(id).and_then(|f| f.parent);
    let others = folder_paths(app, |other| app.session.catalog.person_folder_within(other, *id));
    submenu(ui, crate::i18n::tr("Move to"), Some("personFolder:move"), parent.is_some() || !others.is_empty(), |ui, _| {
        if entry("move", crate::i18n::tr("Top Level")).widget("personFolder:move:top").enabled(parent.is_some()).show(ui) {
            run(app, ui, "people.moveFolder", json!({"id": id, "parent": null}));
        }
        for (other, path) in &others {
            if entry(&format!("move-{other}"), path).widget(format!("personFolder:move:{other}")).enabled(parent != Some(*other)).show(ui) {
                run(app, ui, "people.moveFolder", json!({"id": id, "parent": other}));
            }
        }
    });
    if entry("folder", crate::i18n::tr("Rename…")).widget("personFolder:rename").show(ui) {
        app.ui.dialog = Some(Dialog::PersonFolder { id: Some(*id), name: name.clone(), parent, people: Vec::new() });
    }
    let delete = entry("folder", crate::i18n::tr("Delete"))
        .widget("personFolder:delete")
        .tip(crate::i18n::tr("The people in it stay, one level up. You can undo this."))
        .show(ui);
    if delete {
        run(app, ui, "people.deleteFolder", json!({"id": id}));
    }
}

/// The People header's +.
pub(super) fn new_person_folder(app: &mut LightcraftApp, _ctx: &egui::Context) {
    app.ui.dialog = Some(Dialog::PersonFolder { id: None, name: String::new(), parent: None, people: Vec::new() });
}

// ------------------------------------------------------------------------------ dragging

/// What the dragged row stands for: a person by name, or a folder.
enum Dragged {
    Person(String),
    Folder(u64),
}

fn dragged(app: &LightcraftApp) -> Option<Dragged> {
    let key = app.ui.dragging_person.as_deref()?;
    match key.strip_prefix("personFolder:") {
        Some(id) => id.parse().ok().map(Dragged::Folder),
        None => key.strip_prefix("person:").map(|name| Dragged::Person(name.to_string())),
    }
}

/// Whether what is dragged can go to `target` (`None`: the top level): somewhere it is not yet, and no folder into itself.
fn can_drop(app: &LightcraftApp, dragged: &Dragged, target: Option<u64>) -> bool {
    let cat = &app.session.catalog;
    match dragged {
        Dragged::Person(name) => home_of(app, name) != target,
        Dragged::Folder(id) => {
            cat.person_folders().get(id).is_some_and(|f| f.parent != target) && !target.is_some_and(|t| cat.person_folder_within(t, *id))
        }
    }
}

fn drop_on(app: &mut LightcraftApp, ui: &egui::Ui, dragged: &Dragged, target: Option<u64>) {
    match dragged {
        Dragged::Person(name) => run(app, ui, "people.moveToFolder", json!({"names": [name], "folder": target})),
        Dragged::Folder(id) => run(app, ui, "people.moveFolder", json!({"id": id, "parent": target})),
    }
    app.ui.dragging_person = None;
}

/// The row of the folder `id` while a person or folder is dragged: outlined under the pointer, and a release moves it in.
fn folder_drop(app: &mut LightcraftApp, ui: &egui::Ui, rect: Rect, id: u64) {
    let Some(dragged) = dragged(app) else { return };
    if !pointer_over_row(ui, rect) || !can_drop(app, &dragged, Some(id)) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_stroke(rect.shrink2(vec2(8.0, 1.0)), 4.0, egui::Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    if ui.input(|i| i.pointer.primary_released()) {
        drop_on(app, ui, &dragged, Some(id));
    }
}

/// While someone in a folder, or a folder inside one, is dragged: the People header takes them to the top level.
pub(super) fn people_top_level_drop(app: &mut LightcraftApp, ui: &mut egui::Ui, header: Rect) {
    let Some(dragged) = dragged(app).filter(|d| can_drop(app, d, None)) else { return };
    if top_level_mark(ui, "personDrop:top", header) {
        drop_on(app, ui, &dragged, None);
    }
}

/// The app's `dragging_person` follows the framework's drag session, as the album's does (`sections::adopt_drags`).
pub(super) fn adopt_person_drag(app: &mut LightcraftApp, ui: &egui::Ui) {
    let session = craft::ui::runtime::drag::active::<PersonDrag>(ui.ctx());
    let flag = egui::Id::unique("left-person-from-session");
    let adopted = ui.data(|d| d.get_temp::<bool>(flag)).unwrap_or(false);
    match (session, app.ui.dragging_person.is_some()) {
        (Some(p), false) if ui.input(|i| i.pointer.primary_down()) => {
            app.ui.dragging_person = Some(p.0.clone());
            ui.data_mut(|d| d.insert_temp(flag, true));
        }
        (None, _) if adopted => {
            app.ui.dragging_person = None;
            ui.data_mut(|d| d.insert_temp(flag, false));
        }
        _ => {}
    }
}

/// Ends the drag of a person or folder once the button is up (the rows act on the release frame, before this runs).
pub fn person_drag_feedback(app: &mut LightcraftApp, ctx: &egui::Context) {
    if app.ui.dragging_person.is_none() {
        return;
    }
    if ctx.input(|i| i.pointer.primary_released() || !i.pointer.primary_down()) {
        app.ui.dragging_person = None;
    } else {
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    }
}
