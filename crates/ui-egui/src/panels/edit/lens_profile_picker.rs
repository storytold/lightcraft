//! Optics ▸ Lens Profile: the row that picks a raw's profile from the lens database by hand (issue #1049). It is the
//! framework's searchable dropdown (`Select`): the closed field shows the chosen profile, and the open list has a search
//! box that narrows the lenses the camera can take. Registered for tests and agents as `combo:lensProfile`; agents
//! choose with `photo.chooseLensProfile`.

use std::sync::Arc;

use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
use craft::ui::pickers::Select;
use egui::{RichText, Ui};

use crate::lens_db::Picked;
use crate::theme::Tokens;

/// The lenses listed, as the dropdown's entries.
type Entries = Arc<Vec<Entry<String>>>;

/// Whether this run draws nothing the user can reach: a sizing or measuring run registers no automation name and takes
/// no pick.
fn measuring(ui: &Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// The entries for the lenses `names` lists, with `current` the field's value. `names` is asked again only when `key`
/// (the photo, its camera and the lens database in use) changes: the list is the same on every frame in between.
fn entries(ui: &Ui, key: u64, current: &str, names: impl FnOnce() -> Vec<String>) -> Entries {
    let id = egui::Id::unique("lensProfileEntries");
    if let Some((held, value, entries)) = ui.data(|d| d.get_temp::<(u64, String, Entries)>(id))
        && held == key
        && value == current
    {
        return entries;
    }
    let names_id = egui::Id::unique("lensProfileNames");
    let names = match ui.data(|d| d.get_temp::<(u64, Arc<Vec<String>>)>(names_id)) {
        Some((held, names)) if held == key => names,
        _ => {
            let names = Arc::new(names());
            ui.data_mut(|d| d.insert_temp(names_id, (key, Arc::clone(&names))));
            names
        }
    };
    // A step over the closed field (an arrow key, the wheel while the panel scrolls) stops only on the lens it shows,
    // so it moves nowhere: each other stop would read the photo's file and change its profile in passing. The list
    // takes the picks. (The one stop keeps the field's accessible value: the chosen lens.)
    let entries: Entries = Arc::new(names.iter().map(|name| Entry::new(name.clone(), name.clone()).stepped(name == current)).collect());
    ui.data_mut(|d| d.insert_temp(id, (key, current.to_owned(), Arc::clone(&entries))));
    entries
}

/// The Lens Profile row: its label and the dropdown. Its value is the profile chosen for the photo; one only remembered
/// for the photo's camera and lens is named by the placeholder, as the photo may not have it, so picking it applies it.
/// `names` lists the lenses to choose from; it is asked once per `key` (the photo, its camera and the lens database in
/// use). Returns the lens picked this frame.
pub(super) fn show(ui: &mut Ui, key: u64, shown: &Picked, names: impl FnOnce() -> Vec<String>) -> Option<String> {
    let t = Tokens::get(ui.ctx());
    let label = crate::i18n::tr("Lens Profile");
    ui.add(egui::Label::new(RichText::new(label).font(Tokens::role(ui, craft::theme::TypeRole::Body)).color(t.text_label)).wrap());
    // no choice yet: a value none of the lenses has, shown as the placeholder
    let (current, placeholder) = match shown {
        Picked::Chosen(name) => (name.clone(), None),
        Picked::Suggested(name) => (String::new(), Some(crate::i18n::tr_format!("Earlier choice: {}", name))),
        Picked::Nothing => (String::new(), None),
    };
    let entries = entries(ui, key, &current, names);
    let owner = ui.make_persistent_id("lensProfile");
    let mut select = Select::new(label.to_owned(), Bind::given(current.clone()), entries.as_slice())
        .id(owner)
        .searchable()
        .search_label(crate::i18n::tr("Search lenses"))
        .no_matches(crate::i18n::tr("No lens matches"))
        .placeholder(placeholder.unwrap_or_else(|| crate::i18n::tr("Choose…").to_owned()));
    // a chosen profile the list no longer has (another database) still shows by its name
    if let Picked::Chosen(name) = shown {
        select = select.unlisted_label(name.to_owned());
    }
    // the field is the panel's width: a long lens name is cut short instead of widening the panel past its edge
    let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width().max(1.0), ui.spacing().interact_size.y));
    let shown = select.show_at(ui, rect);
    if measuring(ui) {
        return None;
    }
    crate::widgets::register_response("combo:lensProfile", rect, &shown.response);
    // The search box has the keyboard while the list is open. When a key closes it (Esc, Enter), the keyboard goes
    // back to the field instead of to nowhere, so the next Tab or Enter starts from the Lens Profile row.
    let open = craft::ui::runtime::overlay::entry(ui.ctx(), craft::ui::runtime::memory::sub(owner, ("popup", "list"))).is_some_and(|e| !e.exiting);
    let held = owner.with("listFocus");
    let focused = ui.memory(|m| m.focused());
    if open {
        if let Some(inside) = focused.filter(|f| *f != shown.response.id) {
            ui.data_mut(|d| d.insert_temp(held, inside));
        }
    } else if let Some(inside) = ui.data(|d| d.get_temp::<egui::Id>(held)) {
        let pointer = ui.input(|i| i.pointer.any_down() || i.pointer.any_released());
        if !pointer && focused.is_none_or(|f| f == inside) {
            shown.response.request_focus();
        }
        if pointer || focused.is_some_and(|f| f != inside) || focused.is_none() {
            ui.data_mut(|d| d.remove::<egui::Id>(held));
        }
    }
    shown.events.committed().filter(|name| ui.is_enabled() && !name.is_empty() && **name != current).cloned()
}

#[cfg(test)]
#[path = "lens_profile_picker_tests.rs"]
mod tests;
