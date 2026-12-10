//! Optics ▸ Lens Profile: the row that picks a raw's profile from the lens database by hand (issue #1049). The closed
//! dropdown shows the chosen profile; it opens a popup with a search box and the lenses the camera can take, narrowed
//! by every word typed. Widget ids for tests and agents: `dropdown:lensProfileChoose` (the dropdown),
//! `lensProfileSearch` (the search box) and `lensProfileOption:<n>` (the n-th lens listed).

use craft::theme::Variant;
use craft::ui::buttons::Button;
use craft::ui::contract::overlay::{Dismiss, Outside};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::popover::Popover;
use craft::ui::primitives::HAlign;
use craft::ui::runtime::focus::Initial;
use egui::{RichText, Ui, vec2};

use crate::theme::Tokens;

/// How many lenses the list shows at most.
pub(super) const ROWS: usize = 200;

/// The popup's list height at most.
const LIST_HEIGHT: f32 = 300.0;

/// Whether this run draws nothing the user can reach: a sizing or measuring run opens nothing, registers no
/// automation name and takes no pick.
fn measuring(ui: &Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// What the open popup remembers between frames.
#[derive(Clone, Default)]
struct State {
    query: String,
    open: bool,
    /// Give the search box the keyboard on the next real run (the popup just opened).
    focus: bool,
}

/// The first `cap` of `names` that hold every word typed in `query` (any case), and how many more match.
pub(super) fn matching<'a>(names: &'a [String], query: &str, cap: usize) -> (Vec<&'a String>, usize) {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut hits = names.iter().filter(|n| words.iter().all(|w| n.to_lowercase().contains(w)));
    let shown: Vec<&String> = hits.by_ref().take(cap).collect();
    (shown, hits.count())
}

/// The Lens Profile row for photo `photo`: its label and the dropdown showing `current` (the chosen profile, or the
/// placeholder). `names` lists the lenses to choose from; it is asked only on a real run while the popup is open.
/// Returns the lens picked this frame.
pub(super) fn show(ui: &mut Ui, photo: u64, current: &str, names: impl FnOnce() -> Vec<String>) -> Option<String> {
    let t = Tokens::get(ui.ctx());
    let label = crate::i18n::tr("Lens Profile");
    ui.label(RichText::new(label).size(11.5).color(t.text_dim));
    // a long lens name is cut short: a wider row would widen the panel's content and push the sliders past its edge
    let max = ui.available_width();
    let face = crate::widgets::dropdown_within(ui, "lensProfileChoose", current, t.font(11.5), t.text, max).response;
    // A speculative run (egui sizing, a framework measure) opens no popup and leaves the real one's state alone.
    if measuring(ui) {
        return None;
    }
    let key = egui::Id::unique(("lensProfilePicker", photo));
    let mut state: State = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    if craft::ui::contract::clicked(&face) {
        // each opening starts with an empty search that has the keyboard
        state = if state.open { State::default() } else { State { query: String::new(), open: true, focus: true } };
    }
    let names = if state.open { names() } else { Vec::new() };
    let mut open = state.open;
    let body_interactive = open;
    let mut picked: Option<String> = None;
    Popover::new(label.to_owned(), Bind::bound(&mut open))
        .id(key.with("popover"))
        .opened_by(&face)
        .dismiss(Dismiss::new().outside(Outside::Absorb))
        // the search box takes the keyboard when the popup opens, as typing is how most picks start
        .initial_focus(Initial::FirstField)
        .show(ui, |ui, cx| {
            // a closing popup only fades: its search and rows are gone, for input and for automation alike
            if !body_interactive {
                return;
            }
            let real = !measuring(ui);
            ui.set_min_width(260.0);
            ui.set_max_width(380.0f32.min((ui.ctx().content_rect().width() - 24.0).max(1.0)));
            // Escape closes the popup and stops there: the panel around it is left as it was
            if real && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                crate::widgets::take_escape(ui.ctx());
                cx.request_close();
                return;
            }
            let search = crate::i18n::tr("Search lenses");
            let field = crate::text_field::TextField::singleline("lensProfileSearch", &mut state.query)
                .hint(search)
                .label(search)
                .width(f32::INFINITY)
                .show(ui);
            if real && field.cancelled() {
                crate::widgets::take_escape(ui.ctx());
                cx.request_close();
                return;
            }
            if real && state.focus {
                crate::text_field::focus(ui.ctx(), "lensProfileSearch");
                state.focus = false;
            }
            let (shown, more) = matching(&names, &state.query, ROWS);
            if shown.is_empty() {
                ui.label(RichText::new(crate::i18n::tr("No lens matches")).color(t.text_dim));
            }
            egui::ScrollArea::vertical().id_salt(key.with("list")).max_height(LIST_HEIGHT).auto_shrink([false, true]).show(ui, |ui| {
                for (i, name) in shown.into_iter().enumerate() {
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ui.spacing().interact_size.y.max(24.0)), egui::Sense::hover());
                    let row = Button::new(name.clone())
                        .id(egui::Id::unique(("lensProfileOption", photo, name.as_str())))
                        .variant(Variant::GHOST)
                        .align(HAlign::Start)
                        .selected(name == current)
                        .show_at(ui, rect);
                    if real {
                        crate::widgets::register_response(format!("lensProfileOption:{i}"), row.response.rect, &row.response);
                        if row.clicked() {
                            picked = Some(name.clone());
                        }
                    }
                }
                // a cut list says so: the lenses past it are found by typing
                if more > 0 {
                    ui.label(RichText::new(crate::i18n::tr_format!("{n} more: type to narrow the list", n = more)).color(t.text_dim));
                }
            });
            if picked.is_some() {
                cx.request_close();
            }
        });
    // a pick closes the popup now, whatever pass the framework takes the close in
    if picked.is_some() {
        open = false;
    }
    state.open = open;
    ui.data_mut(|d| d.insert_temp(key, state));
    // screen readers hear the row's label as the dropdown's name and the profile as its value
    ui.ctx().accesskit_node_builder(face.id, |node| {
        node.set_role(egui::accesskit::Role::ComboBox);
        node.set_label(label.to_owned());
        node.set_value(current.to_owned());
        node.set_expanded(open);
    });
    picked
}

#[cfg(test)]
#[path = "lens_profile_picker_tests.rs"]
mod tests;
