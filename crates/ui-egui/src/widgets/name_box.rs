//! The name box: one component for naming a face, used in the loupe.
//!
//! It draws the shared text field with the text selected on opening, completes what is typed from the people already
//! named (the completed part selected, so the next key replaces it and Backspace removes it), lists up to seven
//! matching names below, and reports how the edit ended ([`Outcome`]). What an ending means (naming a face, moving on
//! to the next one, closing) is the caller's; the rules for which names are offered, what the box completes to and
//! which spelling is stored are the pure functions in [`rules`].
//!
//! Keys: Enter saves (the listed name picked with Up / Down, else the text), Esc cancels and is the only cancel, Tab and
//! Shift-Tab save typed text and move on without confirming an untouched suggestion. A press outside saves changed text
//! and closes an untouched box without effect.
//!
//! Widget ids (`spec.id` = `faceName` in the loupe): `field:{id}` the text field, `{id}:pick:{name}` a listed name,
//! `faces:setup` the offer to set recognition up.

use craft::ui::buttons::{Button, Link};
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::HAlign;
use egui::{Key, Modifiers, Pos2, RichText};

use crate::panels::faces::Setup;
use crate::text_field::{Ending, TextField};
use crate::theme::Tokens;
use crate::widgets::register_response;

pub mod rules;
pub use rules::Offer;

/// What the box is for this frame: its widget id, the ranking of the people against the face, everyone named, the name the face has.
pub struct NameBox<'a> {
    pub id: &'a str,
    /// Every named person ranked against the face (`faces.rank`), best first, with their similarity; empty when the face
    /// has no embedding or recognition is off (the names are then offered alphabetically).
    pub candidates: &'a [(String, f32)],
    /// Every named person (the names completion and the list draw on).
    pub people: &'a [String],
    /// The name the face has now (the spelling rule keeps a capitalization change on a face that has the name already).
    pub current: Option<&'a str>,
    /// While recognition is not set up the box offers the next step.
    pub setup: Setup,
}

/// Where Tab (next) and Shift-Tab (previous) go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
}

/// How the box ended this frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Open,
    /// Enter, a click on a listed name, or a press outside after changing the text. The name is already in the stored
    /// spelling; empty means "remove the name".
    Save(String),
    /// Tab or Shift-Tab: `save` has the typed text (stored spelling), or nothing when the text was left untouched.
    Move {
        step: Step,
        save: Option<String>,
    },
    /// Esc: nothing changes.
    Cancel,
    /// A press outside an untouched box: close, name nothing.
    Untouched,
    /// The offer to set face recognition up was pressed.
    Setup,
}

/// What the box remembers between frames. Make one with [`NameBoxState::open`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameBoxState {
    /// What the field shows.
    pub text: String,
    /// The part the user typed: `text` less the completed remainder.
    typed: String,
    /// The text has been changed by the user.
    edited: bool,
    /// The listed name chosen with the arrow keys. Kept by name, not by its place: the list can change order under it
    /// while the scan learns more faces.
    picked: Option<String>,
    /// Frames drawn, to tell the opening one.
    age: u32,
    /// The egui pass the box was last drawn in: a box not drawn for a while has lost its face (see [`Self::is_stale`]).
    drawn: u64,
    /// The first frame the box was drawn in: keys of that frame were meant for what came before.
    first_frame: Option<u64>,
    /// The egui pass the box was opened in: the box is not yet drawn for real in it (the press that opened it may still
    /// take the focus away from the field).
    opened: u64,
    /// The last frame a menu over the box had the keys in (the field's own Cut / Copy / Paste menu).
    menu_frame: Option<u64>,
}

impl NameBoxState {
    /// A box opening with `text` (the name or the suggestion, possibly empty) selected, in egui pass `pass`
    /// (`ctx.cumulative_pass_nr()`).
    pub fn open(text: impl Into<String>, pass: u64) -> Self {
        let text = text.into();
        NameBoxState { typed: text.clone(), text, drawn: pass, opened: pass, ..Default::default() }
    }

    /// The box again, on a name that could not be saved: what was typed is still there and still counts as typed.
    pub fn refused(text: impl Into<String>, pass: u64) -> Self {
        NameBoxState { edited: true, ..Self::open(text, pass) }
    }

    /// The user changed the text or chose a listed name.
    pub fn touched(&self) -> bool {
        self.edited || self.picked.is_some()
    }

    /// The box has not been drawn for a few passes: whatever it was for is no longer shown (another photo, another
    /// view), so it should close without effect.
    pub fn is_stale(&self, pass: u64) -> bool {
        self.drawn.saturating_add(1) < pass
    }

    /// The text that drives the list: nothing before the first edit, so the list shows the closest people.
    fn query(&self) -> &str {
        if self.edited { &self.typed } else { "" }
    }
}

/// The keys the box acts on, as pressed in this frame.
#[derive(Clone, Copy, Default)]
struct Keys {
    down: bool,
    up: bool,
    escape: bool,
    enter: bool,
    /// Tab, with whether Shift was held.
    tab: Option<bool>,
}

impl Keys {
    fn read(ctx: &egui::Context) -> Self {
        ctx.input(|i| {
            let mut keys = Keys::default();
            for event in &i.raw.events {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { continue };
                match key {
                    Key::ArrowDown => keys.down = true,
                    Key::ArrowUp => keys.up = true,
                    Key::Escape => keys.escape = true,
                    Key::Enter => keys.enter = true,
                    Key::Tab => keys.tab = Some(modifiers.shift),
                    _ => {}
                }
            }
            keys
        })
    }
}

/// A pass that only measures: nothing in it is shown or pressed.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// Draws the box at `at` (a floating area) and returns how it ended.
pub fn show(ctx: &egui::Context, at: Pos2, state: &mut NameBoxState, spec: &NameBox) -> Outcome {
    let t = Tokens::get(ctx);
    let opening = state.age == 0;
    let early = ctx.cumulative_pass_nr() == state.opened;
    state.drawn = ctx.cumulative_pass_nr();
    // A box opened in this pass (Tab moved here) is drawn from the next: the one it replaces may have been drawn in
    // this pass already, and the two fields share an id.
    if early {
        ctx.request_repaint();
        return Outcome::Open;
    }
    // The framework takes Escape, Tab and the arrows out of the input for a focused field, so the box reads the keys
    // as they came in. The frame that opens the box ignores them (they were meant for what came before: the Tab that
    // moved here, the Enter that named the last face), in every pass of that frame.
    let frame = ctx.cumulative_frame_nr();
    let fresh = *state.first_frame.get_or_insert(frame) == frame;
    // While the field's own context menu is open the keys are the menu's: they walk it, pick from it and close it, and
    // the edit goes on under it. The key that closes it is still in the input of a later pass of that frame, so the
    // menu keeps the whole frame.
    if egui::Popup::is_any_open(ctx) || craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys) {
        state.menu_frame = Some(frame);
    }
    let menu = state.menu_frame == Some(frame);
    let deaf = fresh || menu;
    let keys = if deaf { Keys::default() } else { Keys::read(ctx) };
    let (down, up) = (keys.down, keys.up);
    // (the arrows walk the list and do not move the caret)
    ctx.input_mut(|i| {
        i.consume_key(Modifiers::NONE, Key::ArrowDown);
        i.consume_key(Modifiers::NONE, Key::ArrowUp);
    });
    // The chosen name is always one of those listed, so what is highlighted is what gets saved. One that no longer
    // matches (the person was renamed meanwhile) is chosen no longer.
    let listed = rules::offered(state.query(), spec.candidates, spec.people, state.picked.as_deref());
    let mut place = state.picked.as_deref().map(rules::key).and_then(|name| listed.iter().position(|o| rules::key(&o.name) == name));
    if down && !listed.is_empty() {
        place = Some(place.map_or(0, |i| (i + 1).min(listed.len() - 1)));
    }
    if up {
        place = place.and_then(|i| i.checked_sub(1));
    }
    state.picked = place.and_then(|i| listed.get(i)).map(|o| o.name.clone());

    let mut clicked: Option<Outcome> = None;
    // a box that is only being measured (its first pass) is not yet the box the user sees: it keeps the opening frame
    let mut real = false;
    // how the field says its edit ended, for the keys the framework takes out of the input
    let mut ended = (None, None);
    let field = format!("field:{}", spec.id);
    let shown =
        egui::Area::new(egui::Id::unique(("name-box", spec.id))).order(egui::Order::Foreground).fixed_pos(at).constrain(true).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(230.0);
                real = !measuring(ui);
                let before = Before::of(ui.ctx(), &field, &state.text);
                let was = state.text.clone();
                let r = TextField::singleline(&field, &mut state.text)
                    .hint(crate::i18n::tr("Name"))
                    .width(220.0)
                    .begin_edit(opening && !measuring(ui))
                    .select_on_focus(true)
                    .show(ui);
                ended = (r.ending, r.tab_forward);
                let changed = state.text != was;
                track(ui.ctx(), state, spec, &field, before, changed);
                let listed = rules::offered(state.query(), spec.candidates, spec.people, state.picked.as_deref());
                for offer in &listed {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(220.0, 24.0), egui::Sense::hover());
                    let chosen = state.picked.as_deref() == Some(offer.name.as_str());
                    if chosen {
                        // the name the arrows are on (the button's own selected look is too faint to find it by)
                        ui.painter().rect_filled(rect, 4.0, t.hover);
                        if real {
                            say_chosen(ui.ctx(), spec.id, rules::label(offer), rect);
                        }
                    }
                    let b = Button::new(rules::label(offer))
                        .id_salt((spec.id, "pick", &offer.name))
                        .variant(craft::theme::Variant::GHOST)
                        .align(HAlign::Start)
                        .selected(chosen)
                        .show_at(ui, rect);
                    if real {
                        register_response(format!("{}:pick:{}", spec.id, offer.name), b.response.rect, &b.response);
                    }
                    if real && b.clicked() {
                        // a click chooses the name as the arrow keys do, so the box is touched
                        state.picked = Some(offer.name.clone());
                        clicked = Some(Outcome::Save(rules::stored_spelling(&offer.name, spec.people, spec.current)));
                    }
                }
                if let Some(label) = spec.setup.short() {
                    let b = Link::new(crate::i18n::tr(label).to_owned()).id_salt((spec.id, "setup")).show(ui);
                    if real {
                        register_response("faces:setup", b.response.rect, &b.response);
                    }
                    if real && b.clicked() {
                        clicked = Some(Outcome::Setup);
                    }
                }
                ui.label(RichText::new(crate::i18n::tr("Enter to confirm, Esc to cancel")).font(t.font(11.0)).color(t.text_dim));
            });
        });
    if real {
        state.age = state.age.saturating_add(1);
    }
    if let Some(outcome) = clicked {
        return outcome;
    }
    if opening {
        return Outcome::Open;
    }
    let (ending, left_by_tab) = if deaf { (None, None) } else { ended };
    // (Esc with nothing typed ends no edit: the framework only says that it took an Escape)
    let escape = keys.escape || ending == Some(Ending::Escape) || (!deaf && craft::ui::runtime::keys::escape_mods(ctx).is_some());
    let enter = keys.enter || ending == Some(Ending::Return);
    let tab = keys.tab.or(left_by_tab.map(|forward| !forward));
    if escape {
        return Outcome::Cancel;
    }
    if let Some(shift) = tab {
        let step = if shift { Step::Previous } else { Step::Next };
        return Outcome::Move { step, save: state.touched().then(|| chosen(state, spec)) };
    }
    if enter {
        return Outcome::Save(chosen(state, spec));
    }
    // a press anywhere else closes it (not the press that opened it, which is the frame before)
    // (a press on the field's own context menu, which is its own area, is not a press outside)
    let outside = !menu && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !shown.response.rect.contains(p)));
    match (outside, state.touched()) {
        (true, true) => Outcome::Save(chosen(state, spec)),
        (true, false) => Outcome::Untouched,
        _ => Outcome::Open,
    }
}

/// The name the arrows are on, for a screen reader: the keyboard focus stays in the text field, so the name is a live
/// region, read out when the arrows move to another name. It takes no input and no focus.
fn say_chosen(ctx: &egui::Context, id: &str, name: String, rect: egui::Rect) {
    ctx.accesskit_node_builder(egui::Id::unique(("name-box-chosen", id)), |node| {
        node.set_role(egui::accesskit::Role::Label);
        node.set_value(name);
        node.set_live(egui::accesskit::Live::Polite);
        node.set_bounds(egui::accesskit::Rect {
            x0: f64::from(rect.min.x),
            y0: f64::from(rect.min.y),
            x1: f64::from(rect.max.x),
            y1: f64::from(rect.max.y),
        });
    });
}

/// What saving the box now stores: the listed name chosen with the arrow keys, else the text, in the stored spelling.
fn chosen(state: &NameBoxState, spec: &NameBox) -> String {
    rules::stored_spelling(state.picked.as_deref().unwrap_or(state.text.as_str()), spec.people, spec.current)
}

/// After the field was drawn: follow the typed part, and complete it when the text grew with the caret at its end.
fn track(ctx: &egui::Context, state: &mut NameBoxState, spec: &NameBox, field: &str, before: Before, changed: bool) {
    // (the caret and selection are on the field's text part)
    let id = crate::text_field::text_id(crate::text_field::id(field));
    let range = egui::text_edit::TextEditState::load(ctx, id).and_then(|s| s.cursor.char_range());
    let len = state.text.chars().count();
    if changed {
        state.edited = true;
        state.picked = None;
        let grew = len > before.kept;
        let at_end = range.is_some_and(|r| r.is_empty() && r.primary.index == egui::text::CharIndex(len));
        state.typed = state.text.clone();
        if grew && at_end {
            let offers = rules::offered(&state.typed, spec.candidates, spec.people, None);
            if let Some(full) = rules::completion(&state.typed, &offers) {
                // what was typed stays as typed, and only the rest of the name is added: saving gives the person's
                // spelling, and a face that has the name already can have its capitalization changed by typing
                let rest: String = full.chars().skip(len).collect();
                let (from, to) = (len, len + rest.chars().count());
                state.text.push_str(&rest);
                let mut s = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
                let at = egui::text::CCursor::new;
                s.cursor.set_char_range(Some(egui::text::CCursorRange::two(at(from), at(to))));
                s.store(ctx, id);
            }
        }
    } else if ctx.memory(|m| m.has_focus(id)) && range.is_some_and(|r| r.is_empty()) {
        // the caret moved or the completion was accepted: what is shown is what was typed
        state.typed = state.text.clone();
    }
}

/// What the field held before this frame's input: how many characters stay when the selection is replaced (the text
/// less what was selected), so replacing a selected name with a letter counts as typing, not as shrinking.
#[derive(Clone, Copy)]
struct Before {
    kept: usize,
}

impl Before {
    fn of(ctx: &egui::Context, field: &str, text: &str) -> Self {
        let selected = egui::text_edit::TextEditState::load(ctx, crate::text_field::text_id(crate::text_field::id(field)))
            .and_then(|s| s.cursor.char_range())
            .map_or(0, |r| r.primary.index.0.abs_diff(r.secondary.index.0));
        Before { kept: text.chars().count().saturating_sub(selected) }
    }
}
