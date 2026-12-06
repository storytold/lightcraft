//! A text field that behaves the same everywhere in the app, drawn by the framework's `TextField`: the
//! framework owns typing, selection, its Cut / Copy / Paste / Select All menu, focus and Tab. Esc gives back
//! the text from before the edit; Return (one-line fields) or leaving the field ends the edit; optionally
//! everything is selected when it takes focus, for fields that are retyped whole.
//!
//! It knows nothing of the app's documents or commands, only the UI's plumbing (the automation
//! registry, translations). The caller owns the text and learns how an edit ended from
//! [`TextFieldResponse::ending`]; what an ending means (save, apply, close) is the caller's. Each
//! field's widget id is unique on screen: its state is keyed by it.
//!
//! Fields that save when editing ends can declare a command with [`TextField::saves_with`].
//! This also records the save for the app to run if the field disappears before it can report
//! the end of the edit.
//!
//! New text boxes use it rather than `egui::TextEdit`.

use craft::ui::contract::{Bind, Props as _, Show as _, Sizing};
use craft::ui::runtime::focus::FocusTarget;
use egui::{Rect, Response, Ui};

/// How an edit ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// Return in a one-line field: the text is meant.
    Return,
    /// The focus went elsewhere (a click outside, Tab): the text is kept.
    Away,
    /// Esc: the text is back to what it was before the edit.
    Escape,
}

/// The command a field declares for the end of its edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Save {
    pub command: &'static str,
    pub params: serde_json::Value,
    /// Positional overlay edits are valid only for the list the editor was bound to.
    pub(crate) overlay_texts: Option<Vec<lightcraft_engine::slide_overlay::TextOverlay>>,
}

impl Save {
    pub fn new(command: &'static str, params: serde_json::Value) -> Self {
        Self { command, params, overlay_texts: None }
    }
}

pub struct TextFieldResponse {
    pub response: Response,
    /// Set on the frame an edit ends.
    pub ending: Option<Ending>,
    /// An edit is under way: the field has the focus.
    pub editing: bool,
    /// Set on the frame the focus left the field by Tab or Shift+Tab (its [`Ending::Away`]), as the
    /// field itself saw it, so the caller needn't read the key from the frame's input.
    pub left_by_tab: bool,
    /// The declared save, handed over once on Return or focus loss.
    pub save: Option<Save>,
}

impl TextFieldResponse {
    /// The edit ended with the text kept (Return or leaving the field).
    pub fn committed(&self) -> bool {
        matches!(self.ending, Some(Ending::Return | Ending::Away))
    }

    /// Esc ended the edit and the text is back as it was.
    pub fn cancelled(&self) -> bool {
        self.ending == Some(Ending::Escape)
    }
}

/// A one-line or multi-line text field, registered under a widget id for the control channel.
pub struct TextField<'a> {
    widget: &'a str,
    text: &'a mut String,
    multiline: bool,
    hint: Option<String>,
    label: Option<String>,
    width: Option<f32>,
    select_on_focus: bool,
    masked: bool,
    begin_edit: bool,
    rows: Option<usize>,
    saves: Option<SaveWith<'a>>,
    password: bool,
}

type SaveWith<'a> = Box<dyn FnOnce(&str) -> Option<Save> + 'a>;

/// Widget, last drawn pass, and save, in drawing order.
#[derive(Clone, Default)]
struct Unfinished(Vec<(egui::Id, u64, Save)>);

fn unfinished_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("lc-text-field-unfinished", viewport))
}

fn record_save(ctx: &egui::Context, id: egui::Id, editing: bool, kept: bool, declared: Option<Save>) -> Option<Save> {
    let pass = ctx.cumulative_pass_nr();
    let key = unfinished_id(ctx.viewport_id());
    ctx.data_mut(|d| {
        let list = &mut d.get_temp_mut_or_default::<Unfinished>(key).0;
        let at = list.iter().position(|(other, ..)| *other == id);
        if editing && let Some(save) = declared {
            if let Some(at) = at {
                list[at] = (id, pass, save);
            } else {
                list.push((id, pass, save));
            }
            return None;
        }
        if let Some(at) = at
            && list[at].1.saturating_add(1) >= pass
        {
            list.remove(at);
        }
        if kept { declared } else { None }
    })
}

/// Record an edit drawn directly with the SDK, while keeping its layout and focus behavior.
pub(crate) fn sdk_save(ui: &Ui, id: egui::Id, text: &str, ended: bool, committed: bool, declare: impl FnOnce(&str) -> Option<Save>) -> Option<Save> {
    if !ui.is_enabled() || ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return None;
    }
    // The direct SDK callers retain a draft until an ending, including while its edit menu has focus.
    let editing = !ended;
    let declared = (editing || committed).then(|| declare(text)).flatten();
    record_save(ui.ctx(), id, editing, committed, declared)
}

pub(crate) fn take_left_behind(ctx: &egui::Context, viewport: egui::ViewportId, pass: u64) -> Vec<Save> {
    let key = unfinished_id(viewport);
    ctx.data_mut(|d| {
        let list = &mut d.get_temp_mut_or_default::<Unfinished>(key).0;
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(list).into_iter().partition(|(_, at, _)| *at < pass);
        *list = kept;
        gone.into_iter().map(|(.., save)| save).collect()
    })
}

pub(crate) fn has_left_behind(ctx: &egui::Context) -> bool {
    let key = unfinished_id(ctx.viewport_id());
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<Unfinished>(key).is_some_and(|u| u.0.iter().any(|(_, at, _)| *at < pass)))
}

pub(crate) fn any_unfinished(ctx: &egui::Context, viewport: egui::ViewportId) -> bool {
    let key = unfinished_id(viewport);
    ctx.data(|d| d.get_temp::<Unfinished>(key).is_some_and(|u| !u.0.is_empty()))
}

pub(crate) fn take_all(ctx: &egui::Context) -> Vec<Save> {
    let key = unfinished_id(ctx.viewport_id());
    ctx.data_mut(|d| std::mem::take(&mut d.get_temp_mut_or_default::<Unfinished>(key).0).into_iter().map(|(.., save)| save).collect())
}

/// The egui id of the field registered as `widget`, to give it the focus (⌘F to search).
pub fn id(widget: &str) -> egui::Id {
    egui::Id::unique("lc-text-field").with(widget)
}

/// Whether the keyboard focus is on something that types: a framework text part or shortcut recorder, or an app's own
/// egui text widget outside the framework. A focused framework button, slider or list does not count: the runtime
/// already keeps the keys it uses, so the app's shortcuts still get the rest.
pub(crate) fn typing(ctx: &egui::Context) -> bool {
    match craft::ui::runtime::focus::focused_rec(ctx) {
        // (a part of the stop, such as a number field's text part, holding egui's focus is typing too)
        Some(rec) => {
            rec.stop.text
                || craft::ui::runtime::focus::takes_letters(&rec.stop.keys)
                || ctx.memory(|m| m.focused()).is_some_and(|focused| focused != rec.stop.root && focused != rec.stop.id)
        }
        None => ctx.egui_wants_keyboard_input(),
    }
}

/// Whether the field registered as `widget` has the keyboard focus now.
pub(crate) fn focused(ctx: &egui::Context, widget: &str) -> bool {
    has_focus(ctx, id(widget))
}

/// Gives the field registered as `widget` the keyboard focus.
pub(crate) fn focus(ctx: &egui::Context, widget: &str) {
    focus_id(ctx, id(widget));
}

/// Gives the field whose id is `id` ([`id`]) the keyboard focus.
pub(crate) fn focus_id(ctx: &egui::Context, id: egui::Id) {
    craft::ui::runtime::focus::request(ctx, FocusTarget::Id(id));
}

/// Takes the keyboard focus from the field registered as `widget`, if it has it.
pub(crate) fn blur(ctx: &egui::Context, widget: &str) {
    blur_id(ctx, id(widget));
}

/// Takes the keyboard focus from the field whose id is `id`, if it has it.
pub(crate) fn blur_id(ctx: &egui::Context, id: egui::Id) {
    if let Some(rec) = craft::ui::runtime::focus::focused_rec(ctx).filter(|rec| rec.stop.id == id || rec.stop.root == id) {
        ctx.memory_mut(|m| m.surrender_focus(rec.stop.root));
        if let Some(now) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(now));
        }
    }
}

/// Whether the field whose id is `id` has the keyboard focus.
pub(crate) fn has_focus_id(ctx: &egui::Context, id: egui::Id) -> bool {
    has_focus(ctx, id)
}

/// The egui id of the field's text part, which holds the keyboard focus while the field is edited.
pub(crate) fn text_id(id: egui::Id) -> egui::Id {
    craft::ui::runtime::memory::sub(id, ("text", craft::behavior::PartKey::new("text")))
}

fn has_focus(ctx: &egui::Context, id: egui::Id) -> bool {
    craft::ui::runtime::focus::focused_rec(ctx).is_some_and(|rec| rec.stop.id == id || rec.stop.root == id)
        || ctx.memory(|m| m.has_focus(id) || m.has_focus(text_id(id)))
}

/// What a field remembers between passes: the pass it was last drawn in and whether an edit was under way.
#[derive(Clone, Copy, Default)]
struct Memo {
    editing: bool,
    pass: u64,
}

/// Whether the field had an unfinished edit on the immediately preceding egui pass.
pub(crate) fn was_editing(ctx: &egui::Context, widget: &str) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<Memo>(id(widget).with("memo")).is_some_and(|memo| memo.editing && memo.pass.checked_add(1) == Some(pass)))
}

/// Registers the field's real placed rect for automation, and its edit menu's items (`{widget}:cut`, `:copy`,
/// `:paste`, `:selectAll`) while that menu is open. SDK hit responses are clipped and become a zero-height rect on
/// the clip edge when scrolled away: the placed geometry is kept for visibility, scrolling and automation.
pub(crate) fn register_field(ui: &egui::Ui, widget: &str, response: &egui::Response, record: Option<&craft::ui::runtime::inspect::Recorded>) -> Rect {
    if craft::ui::runtime::measure::active(ui.ctx()) || ui.is_sizing_pass() {
        return response.rect;
    }
    let rect = record
        .and_then(|record| record.elements.iter().find(|element| element.id == response.id && element.part.is_none()))
        .map_or(response.rect, |element| element.rect);
    if let Some(record) = record {
        for element in &record.elements {
            let Some(facts) = &element.facts else { continue };
            let action = [("Cut", "cut"), ("Copy", "copy"), ("Paste", "paste"), ("Select All", "selectAll")]
                .into_iter()
                .find(|(label, _)| facts.name.as_deref() == Some(crate::i18n::tr(label)));
            if element.component == "MenuItem"
                && let Some((_, action)) = action
                && let Some(response) = ui.ctx().read_response(element.id)
                // (a menu body still fading out after it closed publishes nothing)
                && egui::AreaState::load(ui.ctx(), response.layer_id.id).is_none_or(|state| state.interactable)
            {
                crate::widgets::register_response(format!("{widget}:{action}"), response.rect, &response);
            }
        }
    }
    // The keyboard focus sits on the field's text part: register that response, so a focused id names the widget.
    let text_part = ui.ctx().read_response(text_id(response.id));
    if response.interact_rect.is_positive() {
        crate::widgets::register_response(widget, rect, text_part.as_ref().unwrap_or(response));
    } else {
        crate::widgets::register_geometry(ui.ctx(), widget, rect);
    }
    rect
}

/// Whether the field's own edit menu (its Cut, Copy, Paste and Select All rows) is shown in this pass, open or still
/// fading out after Esc closed it (the focus comes back to the field once it has gone).
fn edit_menu_open(_ctx: &egui::Context, record: Option<&craft::ui::runtime::inspect::Recorded>) -> bool {
    record.is_some_and(|record| {
        record.elements.iter().any(|element| {
            element.component == "MenuItem" && element.facts.as_ref().is_some_and(|facts| facts.name.as_deref() == Some(crate::i18n::tr("Copy")))
        })
    })
}

impl<'a> TextField<'a> {
    /// A one-line field (Return ends the edit) registered as `widget`.
    pub fn singleline(widget: &'a str, text: &'a mut String) -> Self {
        TextField {
            widget,
            text,
            multiline: false,
            hint: None,
            label: None,
            width: None,
            select_on_focus: false,
            masked: false,
            begin_edit: false,
            rows: None,
            saves: None,
            password: false,
        }
    }

    /// A multi-line field: Return starts a new line; leaving the field ends the edit.
    pub fn multiline(widget: &'a str, text: &'a mut String) -> Self {
        TextField { multiline: true, ..Self::singleline(widget, text) }
    }

    /// Declare the save for the current text, including when the field disappears mid-edit.
    /// Leave this off where Return means OK and Cancel must leave the model alone.
    /// The command must still address its original target after the view changes.
    pub fn saves_with(mut self, save: impl FnOnce(&str) -> Option<Save> + 'a) -> Self {
        self.saves = Some(Box::new(save));
        self
    }

    /// Grey text shown while the field is empty.
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// The name a screen reader announces for the field (its visible caption); the hint
    /// stands in when there is none.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The field's width; `f32::INFINITY` fills the row.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// How many lines a multi-line field shows.
    pub fn rows(mut self, rows: usize) -> Self {
        self.rows = Some(rows);
        self
    }

    /// Show dots instead of the text (a secret): Copy and Cut put nothing on the clipboard.
    pub fn password(mut self, on: bool) -> Self {
        self.password = on;
        self
    }

    /// Select all the text when the field takes focus, so typing replaces it (names, numbers).
    pub fn select_on_focus(mut self, on: bool) -> Self {
        self.select_on_focus = on;
        self
    }

    /// With `on`, show characters as dots and expose no value to assistive technology.
    pub fn masked(mut self, on: bool) -> Self {
        self.masked = on;
        self
    }

    /// Give a newly revealed value editor the focus before its first input is processed.
    pub(crate) fn begin_edit(mut self, on: bool) -> Self {
        self.begin_edit = on;
        self
    }

    /// Draw the field and return its response, any ending this pass, and whether an edit is under way.
    pub fn show(self, ui: &mut Ui) -> TextFieldResponse {
        self.show_with_height(ui, None)
    }

    /// Fill a form row. Keep each line on the same height as the form's other controls,
    /// including when the user changes the framework density.
    pub(crate) fn show_control_rows(mut self, ui: &mut Ui) -> TextFieldResponse {
        let rows = if self.multiline { self.rows.unwrap_or(3).max(1) } else { 1 };
        let height = craft::ui::runtime::env::Env::of(ui).tokens.size.control.md;
        self.width = Some(ui.available_width());
        self.show_with_height(ui, Some(height * rows as f32))
    }

    fn show_with_height(self, ui: &mut Ui, height: Option<f32>) -> TextFieldResponse {
        let id = id(self.widget);
        let pass = ui.ctx().cumulative_pass_nr();
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        if self.begin_edit && real {
            craft::ui::runtime::focus::request(ui.ctx(), FocusTarget::Id(id));
        }
        let name = self.label.clone().or_else(|| self.hint.clone()).unwrap_or_default();
        let widget = self.widget;
        let multiline = self.multiline;
        // a password's text before this pass: a Cut in it takes the text away before the clipboard sees it
        let secret = self.password.then(|| self.text.clone()).filter(|s| !s.is_empty());
        // clipboard writes queued before the field draws belong to other widgets
        let queued = ui.ctx().output(|o| o.commands.len());
        let (shown, record) = craft::ui::runtime::inspect::record(ui, id.with("inspect"), |ui| {
            let mut field = craft::ui::text::TextField::new(name, Bind::bound(&mut *self.text)).id(id).limit(None);
            if let Some(hint) = self.hint.clone() {
                field = field.placeholder(hint);
            }
            if self.password {
                field = field.masked();
            }
            if multiline {
                field = field.lines(self.rows.unwrap_or(3));
            } else {
                field = field.submits();
            }
            if self.select_on_focus {
                field = field.select_on_focus();
            }
            if self.masked {
                field = field.masked();
            }
            // while photos are carried a right-click opens no edit menu: that is not what the person is doing
            if crate::widgets::carrying(ui.ctx()) {
                field = field.own_context_menu();
            }
            match self.width {
                Some(w) if w.is_finite() => {
                    let lines = if multiline { self.rows.unwrap_or(3).max(1) as f32 } else { 1.0 };
                    let h = height
                        .unwrap_or_else(|| ui.spacing().interact_size.y.max(24.0) + (lines - 1.0) * ui.text_style_height(&egui::TextStyle::Body));
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(w.max(1.0), h), egui::Sense::hover());
                    field.show_at(ui, rect)
                }
                Some(_) => field.sizing(Sizing::FillWidth).show(ui),
                None => field.show(ui),
            }
        });
        register_field(ui, widget, &shown.response, record.as_deref());
        let left_by_tab = real && shown.left_by_tab.is_some();
        // The framework's masked field still lets its menu's and the keyboard's Copy and Cut put the text on the
        // clipboard: a password field drops the clipboard writes it made itself (never another widget's). A Cut copies
        // and then deletes, so with its copy dropped its deletion is undone too: the secret stays as it was.
        if self.password {
            let mut dropped: Option<String> = None;
            ui.ctx().output_mut(|o| {
                let mine = o.commands.split_off(queued.min(o.commands.len()));
                for c in mine {
                    match c {
                        egui::OutputCommand::CopyText(t) => dropped = Some(t),
                        c => o.commands.push(c),
                    }
                }
            });
            if let (Some(piece), Some(before)) = (dropped, &secret)
                && *self.text != *before
                && self.text.chars().count() + piece.chars().count() == before.chars().count()
            {
                self.text.clone_from(before);
            }
        }
        let committed = shown.events.iter().any(|event| matches!(event, craft::behavior::EditEvent::Commit { .. }));
        let ending = if !real {
            None
        } else if shown.escaped {
            Some(Ending::Escape)
        } else if shown.submitted && !multiline {
            Some(Ending::Return)
        } else if committed || shown.left_by_tab.is_some() {
            Some(Ending::Away)
        } else {
            None
        };
        // Return and Escape end the edit and give up the keyboard, as the app's fields always have: the next key is a
        // shortcut again.
        if matches!(ending, Some(Ending::Return | Ending::Escape)) {
            blur_id(ui.ctx(), id);
        }
        // The field's own Cut / Copy / Paste menu takes the focus while it is open, but the edit goes on under it: the
        // typing stays, and Esc closes only the menu.
        let editing =
            ending.is_none() && (has_focus(ui.ctx(), id) || (real && was_editing(ui.ctx(), widget) && edit_menu_open(ui.ctx(), record.as_deref())));
        if real {
            ui.data_mut(|d| d.insert_temp(id.with("memo"), Memo { editing, pass }));
        }
        let save = if real
            && ui.is_enabled()
            && let Some(declare) = self.saves
        {
            let kept = matches!(ending, Some(Ending::Return | Ending::Away));
            let declared = (editing || kept).then(|| declare(self.text)).flatten();
            record_save(ui.ctx(), id, editing, kept, declared)
        } else {
            None
        };
        TextFieldResponse { response: shown.response, ending, editing, left_by_tab, save }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod live_filter_tests;
