//! The filter bar's People picker: the people named on faces in the photos the other filters let through, with how many
//! photos each is in, to tick one or more of; with several ticked, whether a photo needs any or all of them.
//!
//! Widget ids for tests and agents: `dropdown:filter-people` (the button), `filter:people-search`, `filter:people-any`,
//! `filter:people-all` and `filter:person:<name>`.

use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::overlay::{Dismiss, Outside};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, clicked};
use craft::ui::popover::Popover;
use craft::ui::runtime::focus::Initial;
use egui::RichText;
use serde_json::json;

use super::{cut, dropdown_face, filter, measuring};
use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};

const SEARCH: &str = "filter:people-search";
/// Most people listed at once; the search finds the others.
const MOST: usize = 200;
const LIST_HEIGHT: f32 = 300.0;

/// What the open popup remembers between frames.
#[derive(Clone, Default)]
struct State {
    open: bool,
    query: String,
    /// The people ticked when the popup opened: listed first, and not moved by a tick while it is open.
    first: Vec<String>,
}

/// The people to list as (name, photos): those in `first`, then `people`, as far as their name holds every word of `query`.
fn listed(people: &[lightcraft_catalog::Person], first: &[String], query: &str) -> Vec<(String, usize)> {
    let query = query.to_lowercase();
    let key = |name: &str| name.trim().to_lowercase();
    let firsts: std::collections::HashSet<String> = first.iter().map(|n| key(n)).collect();
    let counts: std::collections::HashMap<String, &lightcraft_catalog::Person> = people.iter().map(|p| (key(&p.name), p)).collect();
    first
        .iter()
        .map(|name| counts.get(&key(name)).map_or_else(|| (name.clone(), 0), |p| (p.name.clone(), p.count)))
        .chain(people.iter().filter(|p| !firsts.contains(&key(&p.name))).map(|p| (p.name.clone(), p.count)))
        .filter(|(name, _)| query.split_whitespace().all(|word| name.to_lowercase().contains(word)))
        .collect()
}

/// Filter by these people, any or `all` of them.
fn choose(app: &mut LightcraftApp, names: &[String], all: bool) {
    let mut patch = json!({"people": names, "peopleAll": all});
    // one person is kept in `person`; a command can set it beside `people`, and then it stays
    if app.session.filter.people.is_empty() {
        patch["person"] = serde_json::Value::Null;
    }
    filter(app, patch);
}

/// Filter by exactly these people, any or `all` of them; by nobody when there are none (the sidebar's People section).
pub(crate) fn filter_people(app: &mut LightcraftApp, names: Vec<String>, all: bool) {
    filter(app, json!({"person": serde_json::Value::Null, "people": names, "peopleAll": all}));
}

/// Add `name` to the people the filter names, or take them out of it.
pub(crate) fn toggle_person(app: &mut LightcraftApp, name: &str) {
    let f = &app.session.filter;
    let all = f.people_all;
    let mut names: Vec<String> = f.people_shown().into_iter().map(str::to_string).collect();
    if f.names_person(name) {
        names.retain(|n| n.trim().to_lowercase() != name.trim().to_lowercase());
    } else {
        names.push(name.to_string());
    }
    choose(app, &names, all);
}

pub(super) fn picker(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let f = &app.session.filter;
    let chosen: Vec<String> = f.people_shown().into_iter().map(str::to_string).collect();
    let was_all = f.people_all;
    let joined = chosen.join(&format!(" {} ", tr(if was_all { "and" } else { "or" })));
    let shown = if chosen.is_empty() { tr("People").to_string() } else { cut(joined) };
    let face = dropdown_face(ui, "filter-people", &shown, !chosen.is_empty());
    // A measuring or sizing run opens nothing, as for the other pickers.
    if measuring(ui) {
        return;
    }
    let key = egui::Id::unique("filter-people-popup");
    let mut state: State = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    if clicked(&face) {
        state = State { open: !state.open, first: chosen.clone(), ..Default::default() };
    }
    let interactive = state.open;
    // (counted only while the list is open)
    let people = if interactive { app.caches.people(&app.session.catalog, &app.session.filter) } else { Default::default() };
    let mut next: Option<(Vec<String>, bool)> = None;
    let mut open = state.open;
    Popover::new(tr("People").to_owned(), Bind::bound(&mut open))
        .id(key.with("popover"))
        .opened_by(&face)
        .dismiss(Dismiss::new().outside(Outside::Absorb))
        .initial_focus(Initial::FirstField)
        .show(ui, |ui, cx| {
            // a closing popup only fades
            if !interactive {
                return;
            }
            let real = !measuring(ui);
            ui.set_width(260.0_f32.min((ui.ctx().content_rect().width() - 24.0).max(1.0)));
            let field = crate::text_field::TextField::singleline(SEARCH, &mut state.query).hint(tr("Search people")).width(f32::INFINITY).show(ui);
            if real && (field.cancelled() || ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                crate::widgets::take_escape(ui.ctx());
                cx.request_close();
                return;
            }
            let mut all = was_all;
            RadioGroup::new(tr("Photos with").to_owned(), Bind::bound(&mut all)).id_salt("filter-people-mode").enabled(chosen.len() > 1).show(
                ui,
                |ui, _| {
                    for (value, id, label) in [(false, "any", "Any of these people"), (true, "all", "All of these people")] {
                        let radio = Radio::new(value).id_salt(id).label(tr(label).to_owned()).show(ui);
                        if real {
                            crate::widgets::register_response(format!("filter:people-{id}"), radio.rect, &radio);
                        }
                    }
                },
            );
            if real && all != was_all && chosen.len() > 1 {
                next = Some((chosen.clone(), all));
            }
            let rows = listed(&people, &state.first, &state.query);
            if rows.is_empty() {
                ui.label(RichText::new(tr(if people.is_empty() { "No named people in these photos" } else { "No people match" })).weak());
            }
            egui::ScrollArea::vertical().id_salt("filter-people-list").max_height(LIST_HEIGHT).auto_shrink([false, true]).show(ui, |ui| {
                for (name, count) in rows.iter().take(MOST) {
                    let ticked = app.session.filter.names_person(name);
                    let mut on = ticked;
                    let shown = Checkbox::new(Bind::bound(&mut on)).id_salt(("filter-person", name)).label(format!("{name} ({count})")).show(ui);
                    if !real {
                        continue;
                    }
                    crate::widgets::register_response(format!("filter:person:{name}"), shown.response.rect, &shown.response);
                    if on != ticked {
                        let mut names = chosen.clone();
                        if on {
                            names.push(name.clone());
                        } else {
                            names.retain(|n| n.trim().to_lowercase() != name.trim().to_lowercase());
                        }
                        next = Some((names, was_all));
                    }
                }
                if rows.len() > MOST {
                    ui.label(RichText::new(tr_format!("{n} more: type a name to find them", n = rows.len() - MOST)).weak());
                }
            });
        });
    state.open = open;
    ui.data_mut(|d| d.insert_temp(key, state));
    if let Some((names, all)) = next {
        choose(app, &names, all);
    }
}

#[cfg(test)]
#[path = "people_tests.rs"]
mod tests;
