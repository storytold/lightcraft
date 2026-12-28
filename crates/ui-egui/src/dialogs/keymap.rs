//! Help ▸ Keyboard Shortcuts (⌘/): every command's shortcut, editable.
//!
//! Click a shortcut, then press the new keys (Esc cancels); × removes it, ↺ restores the declared
//! one. A key another command had moves to the new command. Changes go through
//! [`crate::shortcuts::assign`] into [`crate::state::AppSettings::keymap`] (saved in `ui.json`),
//! the same path as the `app.setShortcut` command.

use craft::theme::TypeRole;
use egui::RichText;

use crate::LightcraftApp;
use crate::shortcuts::{self, Bindable};
use crate::theme::Tokens;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::text::TextField;

fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

fn register(ui: &egui::Ui, id: impl Into<String>, response: &egui::Response) {
    if !measuring(ui) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

/// The restore button's ↺: LightCraft's own arrow drawing (the UI font has no ↺, so a painted "↺" was cut to an
/// ellipsis).
#[derive(craft::ui::contract::MemoProps)]
struct RestoreGlyph(crate::icons::Icon);

impl craft::ui::primitives::Glyph for RestoreGlyph {
    fn paint(&self, painter: &egui::Painter, _: &craft::ui::style::UiTokens, rect: egui::Rect, color: egui::Color32, _: bool) {
        crate::icons::paint(painter, rect, self.0, color);
    }
}

const SEARCH: &str = "shortcuts-search";
const SHOW_ALL: &str = "shortcuts-show-all";

/// Draw the Keyboard Shortcuts editor: search and "show all", Reset All, one row per bindable
/// command that has a shortcut (all bindable commands when "Show commands without a shortcut" is
/// on), and the fixed non-command keys. Pending shortcut capture is processed once per frame.
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    if !measuring(ui) {
        capture(app, ui.ctx());
    }
    ui.set_min_width(560.0);
    let (search_id, all_id) = (egui::Id::unique(SEARCH), egui::Id::unique(SHOW_ALL));
    let mut search: String = ui.data(|d| d.get_temp(search_id)).unwrap_or_default();
    let mut show_all: bool = ui.data(|d| d.get_temp(all_id)).unwrap_or(false);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(220.0, 24.0), egui::Sense::hover());
        let shown = TextField::new(crate::i18n::tr("Search commands or keys").to_owned(), Bind::bound(&mut search))
            .id_salt(SEARCH)
            .placeholder(crate::i18n::tr("Search commands or keys").to_owned())
            .limit(None)
            .show_at(ui, rect);
        register(ui, "field:shortcutsSearch", &shown.response);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let shown = Button::new(crate::i18n::tr("Reset All").to_owned())
                .id_salt("shortcutsResetAll")
                .enabled(!app.ui.settings.keymap.is_empty())
                .show(ui);
            register(ui, "button:shortcutsResetAll", &shown.response);
            if !measuring(ui) && shown.clicked() {
                let _ = app.run("app.resetShortcuts", serde_json::json!({}));
                app.recording_shortcut = None;
            }
        });
    });
    let shown =
        Checkbox::new(Bind::bound(&mut show_all)).id_salt(SHOW_ALL).label(crate::i18n::tr("Show commands without a shortcut").to_owned()).show(ui);
    register(ui, "check:shortcuts.showAll", &shown.response);
    if !measuring(ui) {
        ui.data_mut(|d| {
            d.insert_temp(search_id, search.clone());
            d.insert_temp(all_id, show_all);
        });
    }
    ui.label(
        RichText::new(crate::i18n::tr("Click a shortcut, then press the new keys (Esc cancels)."))
            .font(Tokens::role(ui, TypeRole::Caption))
            .color(t.text_dim),
    );
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.row);

    let needle = search.trim().to_lowercase();
    let mut rows: Vec<(&'static Bindable, Option<String>)> = shortcuts::bindable()
        .iter()
        .map(|b| (b, shortcuts::binding(&app.ui.settings.keymap, b.id, b.default).map(str::to_string)))
        // A search is for finding a command, bound or not; the checkbox only limits the
        // unfiltered list. Without this an exact search misses every unbound command.
        .filter(|(b, sc)| !needle.is_empty() || show_all || sc.is_some() || app.recording_shortcut.as_deref() == Some(b.id))
        .filter(|(b, sc)| {
            needle.is_empty()
                || crate::i18n::command_label(b.id, b.label).to_lowercase().contains(&needle)
                || b.id.to_lowercase().contains(&needle)
                || shortcuts::search_aliases(b.id).iter().any(|alias| alias.to_lowercase().contains(&needle))
                || sc.as_deref().is_some_and(|sc| sc.to_lowercase().contains(&needle) || menu_text(sc, mac).to_lowercase().contains(&needle))
        })
        .collect();
    rows.sort_by_cached_key(|(b, _)| crate::i18n::command_label(b.id, b.label).to_lowercase());

    // a fixed height, so the dialog doesn't jump around while the search narrows the list
    // (shorter on a short window, so the dialog fits it)
    let h = crate::panels::dialogs::list_height(ui, 400.0);
    egui::ScrollArea::vertical().max_height(h).min_scrolled_height(h).auto_shrink([false, false]).id_salt("shortcuts-list").show(ui, |ui| {
        // a faint stripe over the dialog's own surface, as main's was (the theme's inset colour is near black on
        // the dialog's grey, which banded the list and hid the grey command ids)
        ui.visuals_mut().faint_bg_color = t.text.gamma_multiply(0.05);
        egui::Grid::new("shortcuts").striped(true).num_columns(4).spacing([12.0, 4.0]).show(ui, |ui| {
            for (b, sc) in &rows {
                row(app, ui, t, b, sc.as_deref(), mac);
            }
            if rows.is_empty() {
                ui.label(RichText::new(crate::i18n::tr("No matching commands")).color(t.text_dim));
                ui.end_row();
            }
        });
        fixed_keys(app, ui, t, mac, &needle);
    });
}

/// `Cmd+Shift+Z` as menus show it (`⇧⌘Z` on macOS).
fn menu_text(sc: &str, mac: bool) -> String {
    crate::menubar::shortcut_text(sc, mac)
}

/// One editable command row: its label and id, a click-to-record shortcut button, and buttons
/// that clear or restore it. The restore button is enabled when a saved binding exists or the
/// declared default is currently yielded to another command.
fn row(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, b: &Bindable, sc: Option<&str>, mac: bool) {
    // a declared key that yields to another command's saved key counts as changed: ↺ takes it back
    let changed = app.ui.settings.keymap.contains_key(b.id) || (sc.is_none() && b.default.is_some());
    let mut name = RichText::new(crate::i18n::command_label(b.id, b.label)).color(t.text);
    if changed {
        name = name.strong();
    }
    // keys whose command changes in the Library grids (see `shortcuts::handle`)
    let hover = match b.id {
        "panel.presets" => format!("{} — {}", b.id, crate::i18n::tr("In Photo Grid and Square Grid: Flag as Pick and advance")),
        "view.softProof" => format!("{} — {}", b.id, crate::i18n::tr("In Photo Grid and Square Grid: expand or collapse the stack")),
        _ => b.id.to_string(),
    };
    ui.label(name).on_hover_text(hover);
    let recording = app.recording_shortcut.as_deref() == Some(b.id);
    let text = if recording { crate::i18n::tr("Press keys…").to_owned() } else { sc.map_or_else(|| "—".to_owned(), |sc| menu_text(sc, mac)) };
    // The SDK's stand-alone chord recorder is crate-private. A normal SDK Button
    // routes Tab, activation and Escape as intents instead of leaving raw chords
    // for capture(). Keep this one focus owner native until the recorder is public.
    let response = ui.add(egui::Button::new(text).min_size(egui::vec2(110.0, 0.0)).selected(recording));
    register(ui, format!("button:shortcut-{}", b.id), &response);
    if !measuring(ui) && response.clicked() {
        app.recording_shortcut = if recording { None } else { Some(b.id.to_string()) };
        if !recording {
            response.request_focus();
        }
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.tight;
        let shown =
            Button::new(crate::i18n::tr("Remove shortcut").to_owned()).painted("×").id_salt(("shortcutClear", b.id)).enabled(sc.is_some()).show(ui);
        let clicked = !measuring(ui) && shown.clicked();
        let response = shown.response.on_hover_text(crate::i18n::tr("Remove shortcut"));
        register(ui, format!("button:shortcutClear-{}", b.id), &response);
        if clicked {
            apply(app, ui.ctx(), serde_json::json!({"id": b.id, "shortcut": null}));
        }
        let restore = match b.default {
            Some(d) => crate::i18n::tr_format!("Restore {}", menu_text(d, mac)),
            None => crate::i18n::tr("Restore (no shortcut)").to_string(),
        };
        let glyph = RestoreGlyph(crate::icons::Icon::Rotate);
        let shown = Button::new(restore.clone())
            .painted(String::new())
            .icon(craft::ui::primitives::IconSpec::glyph(&glyph))
            .id_salt(("shortcutReset", b.id))
            .enabled(changed)
            .show(ui);
        let clicked = !measuring(ui) && shown.clicked();
        let response = shown.response.on_hover_text(restore);
        register(ui, format!("button:shortcutReset-{}", b.id), &response);
        if clicked {
            apply(app, ui.ctx(), serde_json::json!({"id": b.id, "reset": true}));
        }
    });
    ui.label(RichText::new(b.id).font(Tokens::role(ui, TypeRole::Caption)).color(t.text_dim));
    ui.end_row();
}

/// What an alias does, as the list names it: the color-label aliases (Shift+6–9) name their label.
fn alias_label(id: &'static str, params: &str) -> &'static str {
    let label = serde_json::from_str::<serde_json::Value>(params).ok().and_then(|p| p["label"].as_str().map(str::to_string));
    match (id, label.as_deref()) {
        ("photo.label", Some("red")) => "Red label and advance",
        ("photo.label", Some("yellow")) => "Yellow label and advance",
        ("photo.label", Some("green")) => "Green label and advance",
        ("photo.label", Some("blue")) => "Blue label and advance",
        _ => shortcuts::find_bindable(id).map_or(id, |b| b.label),
    }
}

/// The fixed keys, as (shortcut, label): the ones that aren't a command's own shortcut, which are secondary keys and the
/// rating keys with Shift. The plain rating and color-label keys are commands of their own, rows of the editor. Static, so
/// built once: the editor reads it every frame it is open.
pub(crate) fn fixed_rows() -> &'static [(String, &'static str)] {
    static ROWS: std::sync::LazyLock<Vec<(String, &'static str)>> = std::sync::LazyLock::new(build_fixed_rows);
    &ROWS
}

fn build_fixed_rows() -> Vec<(String, &'static str)> {
    let mut fixed: Vec<(String, &'static str)> = Vec::new();
    for (sc, id, params) in shortcuts::ALIASES {
        fixed.push((sc.to_string(), alias_label(id, params)));
    }
    for (n, label) in [
        "Clear rating and advance",
        "Rate ★ and advance",
        "Rate ★★ and advance",
        "Rate ★★★ and advance",
        "Rate ★★★★ and advance",
        "Rate ★★★★★ and advance",
    ]
    .into_iter()
    .enumerate()
    {
        fixed.push((format!("Shift+{n}"), label));
    }
    // grid navigation (Photo Grid and Square Grid): fixed keys that belong to no single command
    for (sc, label) in [
        ("Home", "Grid: first photo of the view"),
        ("End", "Grid: last photo of the view"),
        ("Page Up", "Grid: scroll up one page"),
        ("Page Down", "Grid: scroll down one page"),
        ("Shift+Left", "Grid: add the previous photo to the selection"),
        ("Shift+Right", "Grid: add the next photo to the selection"),
    ] {
        fixed.push((sc.to_string(), label));
    }
    fixed
}

/// The fixed keys the search matches: listed, not editable. One the user gave to a command shows struck through.
fn fixed_keys(app: &LightcraftApp, ui: &mut egui::Ui, t: &Tokens, mac: bool, needle: &str) {
    let fixed: Vec<_> = fixed_rows()
        .iter()
        .filter(|(sc, label)| {
            needle.is_empty() || crate::i18n::tr(label).to_lowercase().contains(needle) || menu_text(sc, mac).to_lowercase().contains(needle)
        })
        .collect();
    if fixed.is_empty() {
        return;
    }
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.item);
    ui.label(RichText::new(crate::i18n::tr("Fixed keys")).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text));
    // keys saved for commands this build knows: an entry for an unknown command takes no key
    let taken: Vec<_> = shortcuts::saved_keys(&app.ui.settings.keymap).map(|(_, k)| k).collect();
    egui::Grid::new("shortcuts-fixed").striped(true).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        for (sc, label) in fixed {
            ui.label(RichText::new(crate::i18n::tr(label)).color(t.text_label));
            let mut text = RichText::new(menu_text(sc, mac)).color(t.text_dim);
            if shortcuts::parse(sc).is_some_and(|k| taken.contains(&k)) {
                text = text.strikethrough();
            }
            ui.label(text);
            ui.end_row();
        }
    });
}

/// Run `app.setShortcut` and say what changed (a key taken from another command, or why not).
fn apply(app: &mut LightcraftApp, ctx: &egui::Context, params: serde_json::Value) {
    match app.run("app.setShortcut", params) {
        Ok(r) => {
            let lost: Vec<String> = r["removedFrom"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .map(|id| shortcuts::find_bindable(id).map_or(id, |b| crate::i18n::command_label(b.id, b.label)).to_string())
                .collect();
            if !lost.is_empty() {
                app.toast_for(ctx, crate::i18n::tr_format!("Removed from {}", lost.join(", ")), 3.0);
            }
        }
        Err(e) => app.toast_for(ctx, e, 3.0),
    }
}

/// While a row is recording: the first key press becomes its shortcut, Esc cancels.
fn capture(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(id) = app.recording_shortcut.clone() else { return };
    let pressed = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            // ⌘, ⇧, ⌥ and ⌃ on their own arrive as keys too: keep waiting for the key they modify
            egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } if !shortcuts::is_modifier(*key) => Some((*key, *modifiers)),
            // the windowing layer turns ⌘C / ⌘X / ⌘V (with or without other modifiers) into these
            egui::Event::Copy => Some((egui::Key::C, i.modifiers)),
            egui::Event::Cut => Some((egui::Key::X, i.modifiers)),
            egui::Event::Paste(_) => Some((egui::Key::V, i.modifiers)),
            _ => None,
        })
    });
    let Some((key, modifiers)) = pressed else { return };
    // the key press is ours: nothing else (a focused button's Space, Tab navigation) acts on it
    ctx.input_mut(|i| {
        i.events
            .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_)));
    });
    app.recording_shortcut = None;
    if key == egui::Key::Escape && modifiers.is_none() {
        return;
    }
    match shortcuts::format(modifiers, key) {
        Some(sc) => apply(app, ctx, serde_json::json!({"id": id, "shortcut": sc})),
        None => app.toast_for(ctx, crate::i18n::tr("That key can't be used as a shortcut"), 3.0),
    }
}

#[cfg(test)]
#[path = "keymap_external155_tests.rs"]
mod keymap_external155_tests;
