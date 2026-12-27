use super::{LightcraftApp, PhotoId, Tokens, divider, header, json, padded, slider, text_button, text_button_quiet};
use crate::panels::edit::{cancel_captured_slider, captured_slider_is_live};
use crate::state::SliderInteraction;
use crate::widgets::text_button_named;
use craft::theme::TypeRole;

use crate::icons::Icon;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _};
use lightcraft_engine::cmd::crop_aspects::{BUILTIN_ASPECTS as ASPECT_PRESETS, CustomAspect};

/// Publish only the actual SDK response, never a speculative layout pass's target or edit.
fn crop_checkbox(ui: &mut egui::Ui, id: &str, label: &str, value: &mut bool) -> bool {
    let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
    let before = *value;
    let shown = Checkbox::new(Bind::bound(value)).id_salt(id).label(crate::i18n::tr(label).to_owned()).show(ui);
    if measuring {
        *value = before;
        return false;
    }
    // As in lens_blur_apply, the SDK adds the label to this same owner after
    // rendering the square. Publish its final real row, not the square-only rect.
    let response = ui.ctx().read_response(shown.response.id).unwrap_or_else(|| shown.response.clone());
    crate::widgets::register_response(id, response.rect, &response);
    shown.value().is_some() && *value != before
}

/// Whether the saved ratio `a` is the lock `(w, h)` (width × 100, height × 100, as `crop.aspect` stores it) once
/// rounded to hundredths, in either orientation.
fn rounds_to(a: &CustomAspect, (w, h): (u32, u32)) -> bool {
    let hundredths = |v: f64| (v * 100.0).round();
    let (x, y) = (hundredths(a.aspect[0]), hundredths(a.aspect[1]));
    (x, y) == (f64::from(w), f64::from(h)) || (x, y) == (f64::from(h), f64::from(w))
}

/// The aspect ratio picked last in the menu ([`crate::state::UiState::crop_aspect_picked`]) while the crop is locked to
/// its shape (in either orientation), and a saved one while it is still saved: the name the menu shows, before any
/// other of that shape. A saved ratio shows its name; a built-in shows its own label, not the name of a saved ratio of
/// the same shape nor Original for the photo's own shape. Only on a photo it was picked on (or cropped to it as the
/// remembered ratio), or on an untouched photo, which shows the remembered ratio picked with it.
fn picked_label(app: &LightcraftApp) -> Option<String> {
    use crate::state::PickedAspect;
    let active = app.session.active()?;
    let untouched = app.session.develop_of(active).is_some_and(|d| d.crop == lightcraft_develop::Crop::default());
    let picked = if untouched { app.ui.crop_aspect_picked_last.as_ref() } else { app.ui.crop_aspect_picked.get(&active) }?;
    let lock = app.crop_tool_aspect()?;
    match picked {
        PickedAspect::Saved(name) => {
            let a = app.session.crop_aspects.custom.iter().find(|a| a.name == *name)?;
            rounds_to(a, lock).then(|| a.name.clone())
        }
        PickedAspect::Builtin(key) => {
            // Free and Original are what aspect_label says for them already
            let (label, _) = ASPECT_PRESETS.iter().find(|(_, k)| k == key)?;
            let (x, y) = key.split_once('x')?;
            let builtin = CustomAspect { name: String::new(), aspect: [x.parse().ok()?, y.parse().ok()?] };
            rounds_to(&builtin, lock).then(|| (*label).to_owned())
        }
    }
}

/// `crop.straighten` to `angle`. With `from`, the crop a drag began with, every step of the drag is
/// measured against it rather than against the previous step's shrunken crop (issue #1794).
fn straighten(app: &mut LightcraftApp, angle: f64, from: Option<lightcraft_geom::CropGeometry>) -> Result<serde_json::Value, String> {
    let r = match from {
        Some(c) => {
            app.run("crop.straighten", json!({"angle": angle, "from": {"rect": [c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1], "angle": c.angle}}))
        }
        None => app.run("crop.straighten", json!({"angle": angle})),
    };
    // a turn the crop cannot make (it would shrink below the smallest crop) is refused: say so
    if let Err(e) = &r {
        app.ui.status.clone_from(e);
    }
    r
}

/// What the aspect button says for the stored lock (`aspect` = width × 100, height × 100):
/// "Original" for the photo's own shape, else the name of a ratio the user saved, else a built-in
/// ratio's name, when the ratio matches one in either orientation; otherwise the ratio as
/// `1.37 : 1`.
pub(crate) fn aspect_label(aspect: Option<(u32, u32)>, original: Option<f64>, custom: &[CustomAspect]) -> String {
    let Some((w, h)) = aspect else { return "Free".into() };
    if w == 0 || h == 0 {
        return "Free".into();
    }
    let r = w as f64 / h as f64;
    let is = |q: f64| q.is_finite() && q > 0.0 && ((r - q).abs() / q < 0.004 || (1.0 / r - q).abs() / q < 0.004);
    if original.is_some_and(is) {
        return "Original".into();
    }
    // the lock is the rounded pair (`crop.aspect` stores hundredths): a saved ratio that rounds to it, in either
    // orientation, before one that is only close
    let exact = custom.iter().find(|a| rounds_to(a, (w, h)));
    if let Some(a) = exact.or_else(|| custom.iter().find(|a| is(a.aspect[0] / a.aspect[1]))) {
        return a.name.clone();
    }
    for (label, key) in ASPECT_PRESETS {
        if let Some((x, y)) = key.split_once('x')
            && let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>())
            && is(x / y)
        {
            return label.to_string();
        }
    }
    format!("{:.2} : 1", r.max(1.0 / r))
}

fn aspect_real(ui: &egui::Ui) -> bool {
    !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx())
}

/// The custom fields keep their public locators; the SDK owners are stable for this photo.
/// Return/Enter submits the pair; Tab/blur only edits the local menu draft.
fn aspect_field(ui: &mut egui::Ui, owner: PhotoId, widget: &str, label: &str, value: &mut String, width: f32) -> bool {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::hover());
    let out = craft::ui::text::TextField::new(crate::i18n::tr(label).to_owned(), Bind::bound(value))
        .id_salt(("crop-custom-field", owner.0, widget))
        .limit(None)
        .submits()
        .show_at(ui, rect);
    if aspect_real(ui) {
        crate::widgets::register_response(widget, out.response.rect, &out.response);
        if out.escaped {
            crate::widgets::take_escape(ui.ctx());
        }
    }
    aspect_real(ui) && ui.is_enabled() && out.submitted
}

/// The width × height draft of the Custom row, kept per photo while the menu is drawn.
fn custom_key(owner: PhotoId) -> egui::Id {
    egui::Id::unique(("crop-custom-aspect", owner.0))
}

/// "Custom" row of the aspect menu: two number fields and an Apply button (`crop.aspect` `[w, h]`).
/// The app-specific parser and limits are deliberately unchanged; typing never edits a photo.
fn custom_aspect(ui: &mut egui::Ui, owner: PhotoId) -> Option<serde_json::Value> {
    let key = custom_key(owner);
    let (mut w, mut h): (String, String) = ui.data(|d| d.get_temp(key)).unwrap_or_else(|| ("3".into(), "2".into()));
    let mut apply = false;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Custom"));
        apply |= aspect_field(ui, owner, "field:cropCustomW", "Width", &mut w, 46.0);
        ui.label("×");
        apply |= aspect_field(ui, owner, "field:cropCustomH", "Height", &mut h, 46.0);
        let go = craft::ui::buttons::Button::new(crate::i18n::tr("Apply")).id_salt(("crop-custom-apply", owner.0)).show(ui);
        if aspect_real(ui) {
            crate::widgets::register_response("button:cropCustomApply", go.response.rect, &go.response);
            apply |= go.clicked();
        }
    });
    if !aspect_real(ui) || !ui.is_enabled() {
        return None;
    }
    ui.data_mut(|d| d.insert_temp(key, (w.clone(), h.clone())));
    if apply {
        // Accept `3`, `2.5` and `3,5`; anything else (zero, negative, text, huge) is ignored.
        let num = |t: &str| t.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0 && *v <= 1000.0);
        if let (Some(x), Some(y)) = (num(&w), num(&h))
            && (1.0 / lightcraft_geom::MAX_RATIO..=lightcraft_geom::MAX_RATIO).contains(&(x / y))
        {
            return Some(json!({"aspect": [x, y]}));
        }
    }
    None
}

/// The name row under Custom: a name and Save, which keeps the Custom row's ratio in the menu under that name
/// (`crop.customAspect.save`) and applies it. Says whether it did both, and only then is the saved ratio the one
/// picked (the button shows its name, not another saved ratio of the same shape). A Save that can't be done says
/// why and leaves the menu open. `can` is false when this menu may not edit the photo (a measuring pass, disabled,
/// or the photo is no longer the active one). Save takes any ratio the engine accepts
/// ([`lightcraft_engine::cmd::crop_aspects::valid_ratio`]), pixel sizes like 1080 × 1350 included, while Apply
/// ([`custom_aspect`]) still ignores a side over 1000.
fn custom_save(app: &mut LightcraftApp, ui: &mut egui::Ui, owner: PhotoId, can: bool) -> bool {
    let key = egui::Id::unique(("crop-custom-aspect-name", owner.0));
    let mut name: String = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    let mut save = false;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Name"));
        save |= aspect_field(ui, owner, "field:cropCustomName", "Name", &mut name, 118.0);
        save |= text_button(ui, "cropCustomSave", "Save", false).clicked() && aspect_real(ui);
    });
    if !can {
        return false;
    }
    let mut done = false;
    if save && !name.trim().is_empty() {
        let (w, h): (String, String) = ui.data(|d| d.get_temp(custom_key(owner))).unwrap_or_else(|| ("3".into(), "2".into()));
        let num = |t: &str| t.trim().replace(',', ".").parse::<f64>().ok();
        match (num(&w), num(&h)) {
            (Some(x), Some(y)) if lightcraft_engine::cmd::crop_aspects::valid_ratio(x, y) => {
                let trimmed = name.trim().to_owned();
                let saved = app
                    .run("crop.customAspect.save", json!({"name": trimmed, "aspect": [x, y]}))
                    .and_then(|_| app.run("crop.aspect", json!({"aspect": [x, y]})));
                match saved {
                    Ok(_) => {
                        // the ratio just saved is the one picked, not an earlier saved ratio of the same shape
                        app.set_picked_aspect(Some(crate::state::PickedAspect::Saved(trimmed)));
                        name.clear();
                        done = true;
                    }
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
            _ => app.toast_error(ui.ctx(), crate::i18n::tr("The aspect needs two positive numbers with a ratio between 1:20 and 20:1")),
        }
    }
    ui.data_mut(|d| d.insert_temp(key, name));
    done
}

/// The aspect menu's Edit List mode: which built-in ratios the menu shows (Free and Original always), and the saved
/// ones to reorder and delete. The menu stays open for it.
/// Returns whether Done takes the focus (the last saved ratio was deleted).
fn edit_list(app: &mut LightcraftApp, ui: &mut egui::Ui, owner: PhotoId, can: bool) -> bool {
    // room for a name beside its ↑ ↓ Delete buttons
    ui.set_min_width(260.0);
    for (label, key) in ASPECT_PRESETS {
        if matches!(key, "free" | "original") {
            // always in the menu: shown ticked, and not to be unticked
            ui.add_enabled_ui(false, |ui| {
                Checkbox::new(Bind::bound(&mut true)).id_salt(("crop-aspect-always", owner.0, key)).label(crate::i18n::tr(label).to_owned()).show(ui);
            });
            continue;
        }
        let mut shown = !app.session.crop_aspects.is_hidden(key);
        if crop_checkbox(ui, &format!("check:cropAspectShow:{key}"), label, &mut shown)
            && can
            && let Err(e) = app.run("crop.builtinAspect.hide", json!({"aspect": key, "hidden": !shown}))
        {
            app.toast_error(ui.ctx(), e);
        }
    }
    let custom = app.session.crop_aspects.custom.clone();
    if !custom.is_empty() {
        ui.separator();
    }
    let last = custom.len().saturating_sub(1);
    // the button a move or delete sends the focus to (set the frame it ran, used once the list is drawn again): a
    // ratio's buttons are found by its row, so without this the focus would stay on the row and act on another ratio
    let focus_key = egui::Id::unique(("crop-aspect-edit-focus", owner.0));
    // (a measuring pass only looks: it leaves the target for the pass that draws)
    let want = if aspect_real(ui) { ui.data_mut(|d| d.get_temp::<EditFocus>(focus_key).inspect(|_| d.remove::<EditFocus>(focus_key))) } else { None };
    let mut next = None;
    for (i, a) in custom.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(&a.name);
            let run = |app: &mut LightcraftApp, ui: &egui::Ui, command: &str, params: serde_json::Value| {
                if !can {
                    return false;
                }
                let r = app.run(command, params);
                if let Err(e) = &r {
                    app.toast_error(ui.ctx(), e.clone());
                }
                r.is_ok()
            };
            // at the row's right end, but added left to right so Tab reaches them in the order they are read
            let buttons: Vec<&str> = [(i > 0).then_some("↑"), (i < last).then_some("↓"), Some("Delete")].into_iter().flatten().collect();
            let gap = ui.spacing().item_spacing.x;
            let width: f32 = buttons.iter().map(|b| crate::widgets::text_button_size(ui, b) + gap).sum::<f32>() - gap;
            let room = ui.available_width() - width;
            if room.is_finite() && room > 0.0 {
                ui.add_space(room);
            }
            // the button of this row that takes the focus: the one asked for, or the row's other move button when it
            // has none (moved to the top or the bottom), else its Delete
            let focus = match &want {
                Some(EditFocus::Row(name, kind)) if *name == a.name => Some(match kind {
                    EditButton::Up if i == 0 && i < last => EditButton::Down,
                    EditButton::Down if i == last && i > 0 => EditButton::Up,
                    EditButton::Up if i == 0 => EditButton::Delete,
                    EditButton::Down if i == last => EditButton::Delete,
                    kind => *kind,
                }),
                _ => None,
            };
            // every row has the same buttons: each is named with the ratio it acts on ("Delete Client A", "Move Client A
            // up"), Delete's visible label first, as one phrase a translation can order its own way
            let name = &a.name;
            if i > 0 {
                let up = crate::i18n::tr_format!("Move {name} up", name = name);
                let b = text_button_named(ui, &format!("cropAspectUp-{i}"), "↑", &up, false);
                if focus == Some(EditButton::Up) {
                    b.response.request_focus();
                }
                if b.clicked() && run(app, ui, "crop.customAspect.move", json!({"name": a.name, "to": i - 1})) {
                    next = Some(EditFocus::Row(a.name.clone(), EditButton::Up));
                }
            }
            if i < last {
                let down = crate::i18n::tr_format!("Move {name} down", name = name);
                let b = text_button_named(ui, &format!("cropAspectDown-{i}"), "↓", &down, false);
                if focus == Some(EditButton::Down) {
                    b.response.request_focus();
                }
                if b.clicked() && run(app, ui, "crop.customAspect.move", json!({"name": a.name, "to": i + 1})) {
                    next = Some(EditFocus::Row(a.name.clone(), EditButton::Down));
                }
            }
            let delete = crate::i18n::tr_format!("Delete {name}", name = name);
            let b = text_button_named(ui, &format!("cropAspectDelete-{i}"), "Delete", &delete, false);
            if focus == Some(EditButton::Delete) {
                b.response.request_focus();
            }
            if b.clicked() && run(app, ui, "crop.customAspect.delete", json!({"name": a.name})) {
                // the next ratio's Delete takes its place, else the one before it, else Done
                next = Some(match custom.get(i + 1).or_else(|| i.checked_sub(1).and_then(|p| custom.get(p))) {
                    Some(other) => EditFocus::Row(other.name.clone(), EditButton::Delete),
                    None => EditFocus::Done,
                });
            }
        });
    }
    if let Some(next) = next {
        ui.data_mut(|d| d.insert_temp(focus_key, next));
    }
    matches!(want, Some(EditFocus::Done))
}

/// Which of a saved ratio's Edit List buttons takes the focus after a move or a delete.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditButton {
    Up,
    Down,
    Delete,
}

/// Where the focus goes after an Edit List move or delete: a button of the named ratio's row, or Done once the list is
/// empty.
#[derive(Clone, PartialEq, Eq)]
enum EditFocus {
    Row(String, EditButton),
    Done,
}

/// The actual preset/custom popup used by the Crop panel. All commands retain their active
/// photo semantics; a menu belonging to an old/absent active photo cannot retarget another one.
/// It lists the built-in ratios the user didn't hide, then the saved ones by name, the Custom rows, and Edit List.
fn aspect_picker(app: &mut LightcraftApp, ui: &mut egui::Ui, owner: PhotoId, original: Option<f64>, width: f32) {
    use craft::ui::contract::ShowContainer as _;
    use craft::ui::contract::overlay::{Dismiss, Outside};
    use craft::ui::menu::{Menu, MenuItem};
    use craft::ui::popover::Popover;

    let current = picked_label(app).unwrap_or_else(|| aspect_label(app.crop_tool_aspect(), original, &app.session.crop_aspects.custom));
    // a saved ratio's name is the user's own words: not looked up for a translation
    let own_words = app.session.crop_aspects.custom.iter().any(|a| a.name == current);
    let enabled = app.session.active() == Some(owner);
    let mut picked = None;
    // what picking it makes the picked ratio: `Some(None)` for Custom, `Some(Some(_))` for a built-in or a saved one
    let mut picked_name: Option<Option<crate::state::PickedAspect>> = None;
    // the whole of the room it is given: the value at the start and the chevron at the end, in the filled face of
    // the other menus
    let (_, rect) = ui.allocate_space(egui::vec2(width.clamp(1.0, ui.available_width().max(1.0)), 24.0));
    let face_id = ui.scope_id().with(("crop-aspect-face", owner.0));
    let shown = if own_words { current.clone() } else { crate::i18n::tr(&current).to_owned() };
    let face = crate::widgets::menu_field_enabled(ui, rect, face_id, crate::i18n::tr("Aspect Ratio"), &shown, enabled);
    if !aspect_real(ui) {
        return;
    }
    crate::widgets::register_response("dropdown:cropAspect", face.rect, &face);
    let pass = ui.ctx().cumulative_pass_nr();
    let slot = face.id.with("menu-open");
    let editing_key = egui::Id::unique(("crop-aspect-edit", owner.0));
    let mut open = ui
        .data(|d| d.get_temp::<(u64, bool)>(slot))
        .filter(|(last, _)| *last == pass || last.checked_add(1) == Some(pass))
        .is_some_and(|(_, open)| open)
        && enabled
        && ui.is_enabled();
    if enabled && ui.is_enabled() && craft::ui::contract::clicked(&face) {
        open = !open;
        if open {
            // the menu opens as a list to pick from, not in the middle of an edit
            ui.data_mut(|d| d.insert_temp(editing_key, false));
        }
    }
    let editing = ui.data(|d| d.get_temp::<bool>(editing_key)).unwrap_or(false);
    // This popup includes a validating form, not just menu actions. Menu's default
    // on-activate dismissal would close it even when Apply rejects invalid text.
    // Keep preset roving in an inline Menu; only a successful app-level pick closes
    // the form. The SDK's normal popup focus/escape/outside lifecycle stays in charge.
    // Exit presence is paint-only. In particular, a retained text root must not
    // receive typing or write the saved menu draft after the open binding closes.
    let body_interactive = open;
    Popover::new(crate::i18n::tr("Aspect Ratio"), Bind::bound(&mut open))
        .id_salt(("crop-aspect-menu", owner.0))
        .opened_by(&face)
        .dismiss(Dismiss::new().outside(Outside::Absorb))
        // Inline Menu supplies the roving group, but its host must supply the menu
        // scope used by keyboard_in_menu and menu-level key routing.
        .overlay(|overlay| overlay.focus(craft::ui::runtime::focus::FocusPolicy::MENU))
        .show(ui, |ui, cx| {
            if !body_interactive {
                ui.disable();
            }
            // Save, Edit List and its rows act in the menu itself: only where a pick could
            let can = aspect_real(ui) && ui.is_enabled() && enabled && app.session.active() == Some(owner);
            let custom = app.session.crop_aspects.custom.clone();
            let mut focus_done = false;
            // many saved ratios scroll rather than run off the window; Custom and Edit List stay below them
            let max = (ui.ctx().content_rect().bottom() - ui.max_rect().top() - 160.0).max(120.0);
            egui::ScrollArea::vertical().max_height(max).auto_shrink([true, true]).show(ui, |ui| {
                if editing {
                    focus_done = edit_list(app, ui, owner, can);
                    return;
                }
                Menu::inline(crate::i18n::tr("Aspect Ratio")).id_salt(("crop-aspect-presets", owner.0)).values().show(ui, |ui, _| {
                    for (label, value) in ASPECT_PRESETS {
                        if app.session.crop_aspects.is_hidden(value) {
                            continue;
                        }
                        let item = MenuItem::new(crate::i18n::tr(label).replace('&', "&&"))
                            .id_salt(("crop-aspect-preset", owner.0, value))
                            .entry_checked(!own_words && current == label)
                            .keep_open(true)
                            .show(ui);
                        if aspect_real(ui) {
                            crate::widgets::register_response(format!("button:cropAspect-{value}"), item.response.rect, &item.response);
                            if ui.is_enabled() && item.ran {
                                picked = Some(json!({"aspect": value}));
                                // the built-in goes with it: a saved ratio of the same shape is not the one picked
                                picked_name = Some(Some(crate::state::PickedAspect::Builtin(value.to_string())));
                            }
                        }
                    }
                    if !custom.is_empty() {
                        ui.separator();
                    }
                    for (i, a) in custom.iter().enumerate() {
                        let item = MenuItem::new(a.name.replace('&', "&&"))
                            .id_salt(("crop-aspect-saved", owner.0, i))
                            .entry_checked(own_words && current == a.name)
                            .keep_open(true)
                            .show(ui);
                        if aspect_real(ui) {
                            crate::widgets::register_response(format!("button:cropAspectSaved-{i}"), item.response.rect, &item.response);
                            if ui.is_enabled() && item.ran {
                                picked = Some(json!({"aspect": a.aspect}));
                                // the name goes with it: another saved ratio of the same shape is not this one
                                picked_name = Some(Some(crate::state::PickedAspect::Saved(a.name.clone())));
                            }
                        }
                    }
                });
            });
            ui.separator();
            let mut saved = false;
            if !editing {
                if let Some(custom) = custom_aspect(ui, owner) {
                    picked = Some(custom);
                    picked_name = Some(None);
                }
                saved = custom_save(app, ui, owner, can);
                ui.separator();
            }
            let edit = text_button(ui, "cropAspectEdit", if editing { "Done" } else { "Edit List" }, editing);
            if focus_done {
                edit.response.request_focus();
            }
            if edit.clicked() && can {
                ui.data_mut(|d| d.insert_temp(editing_key, !editing));
            }
            if picked.is_some() || saved {
                cx.request_close();
            }
        });
    ui.data_mut(|d| d.insert_temp(slot, (pass, open)));
    if ui.is_enabled()
        && enabled
        && app.session.active() == Some(owner)
        && let Some(payload) = picked
        && app.run("crop.aspect", payload).is_ok()
        && let Some(name) = picked_name
    {
        app.set_picked_aspect(name);
    }
}

/// The room between related controls in a row.
const GAP: f32 = 6.0;
/// The padlock, swap and flip buttons beside a menu.
const SMALL_ICON: egui::Vec2 = egui::vec2(28.0, 24.0);

/// The panel's side margins around a block of rows (as the sliders have them). The rows' vertical room is the caller's.
fn block<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, 0.0)).show(ui, add).inner
}

/// The width `text` takes on one line in `font`.
fn text_width(ui: &egui::Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER).size().x
}

/// A caption over (or beside) a control.
fn caption(ui: &mut egui::Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(crate::i18n::tr(text)).font(t.font(12.0)).color(t.text_label));
}

/// `label` as a tooltip with the key the command `command` is bound to (when it is), as the lock's has.
fn shortcut_tip(app: &LightcraftApp, ui: &egui::Ui, label: &str, command: &str) -> String {
    let label = crate::i18n::tr(label);
    match crate::shortcuts::shortcut_of(&app.ui.settings.keymap, command) {
        Some(key) => format!("{label} ({})", crate::menubar::shortcut_text(key, ui.ctx().os() == egui::os::OperatingSystem::Mac)),
        None => label.to_owned(),
    }
}

/// One of the text buttons of a row they share.
struct Btn<'a> {
    id: &'a str,
    label: &'a str,
    active: bool,
    hint: Option<&'a str>,
}

/// `items` as filled buttons: side by side, filling the row between them, when they all fit on one line at their own
/// widths; else each full width on a line of its own. Returns the one clicked.
fn button_row(ui: &mut egui::Ui, items: &[Btn<'_>]) -> Option<usize> {
    let n = items.len();
    if n == 0 {
        return None;
    }
    let avail = ui.available_width();
    let gaps = GAP * (n - 1) as f32;
    let wanted: f32 = items.iter().map(|b| crate::widgets::text_button_size(ui, b.label)).sum::<f32>() + gaps;
    let side_by_side = wanted <= avail;
    // what is left over is shared out: equal widths would cut a long label beside a short one
    let spare = (avail - wanted).max(0.0) / n as f32;
    let mut clicked = None;
    let mut one = |ui: &mut egui::Ui, i: usize, b: &Btn<'_>| {
        let width = if side_by_side { crate::widgets::text_button_size(ui, b.label) + spare } else { avail };
        let mut button = crate::widgets::text_button_wide(ui, b.id, b.label, b.active, width);
        if let Some(hint) = b.hint {
            button = button.on_hover_text(crate::i18n::tr(hint));
        }
        if aspect_real(ui) && button.clicked() {
            clicked = Some(i);
        }
    };
    if side_by_side {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (i, b) in items.iter().enumerate() {
                one(ui, i, b);
            }
        });
    } else {
        for (i, b) in items.iter().enumerate() {
            if i > 0 {
                ui.add_space(GAP);
            }
            one(ui, i, b);
        }
    }
    clicked
}

/// The title row: "Crop" as the panel's level 2 heading, with a quiet Reset at the end of the same line.
fn heading(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let row = super::header_rect(ui, "Crop");
    let width = crate::widgets::text_button_size(ui, "Reset");
    let slot =
        egui::Rect::from_min_size(egui::pos2(row.right() - crate::widgets::PANEL_RIGHT - width, row.center().y - 10.0), egui::vec2(width, 24.0));
    // a child ui of its own: a scope would move the parent's cursor back up from the bottom of the title row
    let reset = text_button_quiet(&mut ui.new_child(egui::UiBuilder::new().max_rect(slot)), "cropReset", "Reset", false);
    if aspect_real(ui) && reset.clicked() {
        let _ = app.run("crop.reset", json!({}));
    }
}

/// "Aspect Ratio" with the size the crop gives in pixels at the end of the same line, kept up to date while the crop is
/// dragged (issue #4106). Reserve room for the photo's largest possible size text so dragging never moves the row below.
fn ratio_caption(app: &LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let font = t.font(12.0);
    let label = crate::i18n::tr("Aspect Ratio");
    let size = crate::panels::detail::crop_size_text(app, id);
    let one_line = app.session.catalog.photo(id).is_none_or(|photo| {
        // Even a straightened crop fits within the photo's diagonal on either axis.
        let diagonal = f64::from(photo.width.max(1)).hypot(f64::from(photo.height.max(1))).round() as u64;
        let digits = diagonal.ilog10() + 1;
        let digit_width = ui.fonts_mut(|fonts| ('0'..='9').map(|digit| fonts.glyph_width(&font, digit)).fold(0.0, f32::max));
        // crop_size_text formats two rounded dimensions as "W × H px".
        let widest = 2.0 * digits as f32 * digit_width + text_width(ui, " ×  px", &font);
        text_width(ui, label, &font) + 8.0 + widest <= ui.available_width()
    });
    let show_size = |ui: &mut egui::Ui, text: &str| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.label(egui::RichText::new(text).font(font.clone()).color(t.text_dim));
            // the size's name starts with what it is
            let r = crate::widgets::named(r, &format!("{} {text}", crate::i18n::tr("Size")));
            if aspect_real(ui) {
                crate::widgets::register(ui, "cropSize", r.rect);
            }
        });
    };
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).font(font.clone()).color(t.text_label));
        if one_line && let Some(text) = &size {
            show_size(ui, text);
        }
    });
    if !one_line && let Some(text) = &size {
        ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.tight);
        ui.horizontal(|ui| show_size(ui, text));
    }
}

/// The aspect ratio: its caption and the pixel size, then the ratio menu with the padlock and the swap button.
fn ratio_block(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, d: &lightcraft_develop::DevelopSettings) {
    let original = app.session.catalog.photo(id).map(|p| {
        let (w, h) = (p.width.max(1) as f64, p.height.max(1) as f64);
        if d.orientation.swaps_axes() { h / w } else { w / h }
    });
    block(ui, |ui| {
        ratio_caption(app, ui, id);
        ui.add_space(GAP);
        ui.horizontal(|ui| {
            let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
            ui.spacing_mut().item_spacing.x = gap.inline;
            let enabled = app.session.active() == Some(id);
            let menu = ui.available_width() - 2.0 * SMALL_ICON.x - 2.0 * gap.inline;
            aspect_picker(app, ui, id, original, menu);
            let locked = app.crop_tool_aspect().is_some();
            let icon = if locked { Icon::LockClosed } else { Icon::LockOpen };
            let tip = shortcut_tip(app, ui, "Lock Aspect Ratio", "crop.lockAspect");
            let toggle = crate::widgets::icon_button_filled(ui, "cropLock", icon, SMALL_ICON, locked, enabled, &tip);
            if aspect_real(ui) {
                // Keep the old text-button locator on this same keyboard and pointer target.
                crate::widgets::register_response("button:cropLock", toggle.rect, &toggle);
                if toggle.clicked() {
                    let _ = app.run("crop.aspect", json!({"aspect": "toggle"}));
                }
            }
            let tip = shortcut_tip(app, ui, "Swap Aspect", "crop.rotateAspect");
            let swap = crate::widgets::icon_button_filled(ui, "cropSwapAspect", Icon::SwapAspect, SMALL_ICON, false, enabled, &tip);
            if aspect_real(ui) {
                crate::widgets::register_response("button:cropSwapAspect", swap.rect, &swap);
                if swap.clicked() {
                    let _ = app.run("crop.rotateAspect", json!({}));
                }
            }
        });
    });
}

/// The Straighten slider (its value is the angle, typed or dragged: `cropAngleField` too), then the Straighten Tool and
/// Auto buttons.
fn straighten_block(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, d: &lightcraft_develop::DevelopSettings) {
    let Some(spec) = lightcraft_develop::controls::find("crop.angle").copied() else { return };
    let out =
        crate::widgets::slider_salted(ui, &spec, d.crop.geometry.angle, app.session.active() == Some(id), Some("Straighten"), egui::Id::unique(id));
    // A slider drag re-enters `crop.straighten` on every step. Without the crop the drag began
    // with, each step measures against the previous step's shrunken crop and it never grows
    // back (issue #1794, the same gap the rotate handle closes with `Gesture::CropRotate`). A
    // step that is not part of a drag (a key, a typed value, a reset) begins and stops in one
    // go, so it measures against the crop as it stands, which is what it would do without one.
    if out.drag_started {
        app.ui.crop_angle_from = Some(d.crop.geometry);
    }
    let from = app.ui.crop_angle_from;
    let (stopped, cancelled) = (out.drag_stopped, out.cancelled);
    if cancelled {
        // Esc in the value gives up the typed angle and only leaves the field: the next Esc is the crop tool's
        crate::widgets::take_escape(ui.ctx());
    }
    // (an angle is kept to hundredths of a degree, as the value shows it)
    crate::panels::edit::apply_slider_out(app, &spec, out, |app, v| straighten(app, (v * 100.0).round() / 100.0, from));
    if stopped || cancelled {
        app.ui.crop_angle_from = None;
    }
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.item);
    block(ui, |ui| {
        let on = app.ui.tool == "straighten";
        let items = [
            Btn { id: "straightenTool", label: "Straighten Tool", active: on, hint: Some("Drag along the horizon; double-click for Auto") },
            Btn { id: "straightenAuto", label: "Auto", active: false, hint: None },
        ];
        match button_row(ui, &items) {
            Some(0) => app.ui.tool = if on { String::new() } else { "straighten".into() },
            Some(1) => app.auto_straighten(ui.ctx()),
            _ => {}
        }
    });
}

/// Rotate left, rotate right and the two flips: four icon buttons of one width over the row.
fn transform_row(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &lightcraft_develop::DevelopSettings) {
    const BUTTONS: [(&str, Icon, &str, &str); 4] = [
        ("cropRotateLeft", Icon::RotateLeft, "Rotate Left", "photo.rotateLeft"),
        ("cropRotateRight", Icon::RotateRight, "Rotate Right", "photo.rotateRight"),
        ("cropFlipH", Icon::FlipHorizontal, "Flip Horizontal", "photo.flipHorizontal"),
        ("cropFlipV", Icon::FlipVertical, "Flip Vertical", "photo.flipVertical"),
    ];
    block(ui, |ui| {
        let width = ((ui.available_width() - 3.0 * GAP) / 4.0).max(1.0);
        let mut run = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (id, icon, label, command) in BUTTONS {
                let on = (id == "cropFlipH" && d.crop.flip_h) || (id == "cropFlipV" && d.crop.flip_v);
                let tip = shortcut_tip(app, ui, label, command);
                let button = crate::widgets::icon_button_filled(ui, id, icon, egui::vec2(width, 24.0), on, true, &tip);
                if aspect_real(ui) {
                    crate::widgets::register_response(format!("button:{id}"), button.rect, &button);
                    if button.clicked() {
                        run = Some(command);
                    }
                }
            }
        });
        if let Some(command) = run {
            let _ = app.run(command, json!({}));
        }
    });
}

/// A caption in the column `col` wide before `control`, or above it (`stacked`) where it does not fit the column. The
/// control gets the width that is left, on a line of its own.
fn labeled_row<R>(ui: &mut egui::Ui, label: &str, col: f32, stacked: bool, control: impl FnOnce(&mut egui::Ui, f32) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    if stacked {
        caption(ui, label);
        ui.add_space(gap.row);
        return ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap.inline;
                let width = ui.available_width();
                control(ui, width)
            })
            .inner;
    }
    let name = crate::i18n::tr(label);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap.inline;
        let (rect, response) = ui.allocate_exact_size(egui::vec2(col, 24.0), egui::Sense::hover());
        ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, name, t.font(12.0), t.text_label);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, name));
        ui.add_space(gap.inline);
        let width = ui.available_width();
        control(ui, width)
    })
    .inner
}

/// How the photo is dragged ("Dragging moves": the photo or the frame) and the composition overlay.
///
/// Crop's composition overlay is a view preference, not a develop edit or a canvas action. Layout probes must
/// neither publish speculative choices nor activate the retained Flip action.
fn overlay_block(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let interactive = aspect_real(ui) && ui.is_enabled() && app.session.active() == Some(id);
    block(ui, |ui| {
        if !interactive {
            ui.disable();
        }
        use crate::state::CropOverlay as O;
        let overlays = [
            (O::Thirds, "Thirds", "thirds"),
            (O::Grid, "Grid", "grid"),
            (O::Golden, "Golden Ratio", "golden"),
            (O::Diagonal, "Diagonal", "diagonal"),
            (O::Triangle, "Triangle", "triangle"),
            (O::Spiral, "Spiral", "spiral"),
            (O::None, "None", "none"),
        ];
        // the two captions share a column as wide as the wider; one wider than half the row goes above its control
        let font = Tokens::get(ui.ctx()).font(12.0);
        let names = ["Overlay", "Dragging moves"];
        let widths = names.map(|name| text_width(ui, crate::i18n::tr(name), &font));
        let avail = ui.available_width();
        let col = widths.iter().copied().fold(0.0, f32::max);
        // beside the captions the menu must still show its longest choice whole (with room for Flip Overlay, so
        // choosing Spiral never moves the row), and both choices of the bar theirs; else the captions go above
        let longest = overlays.iter().map(|(_, label, _)| text_width(ui, crate::i18n::tr(label), &font)).fold(0.0, f32::max);
        let menu = longest + 2.0 * 8.0 + 12.0 + 4.0 + SMALL_ICON.x + 4.0;
        let bar = ["Photo", "Frame"].iter().map(|label| crate::widgets::text_button_size(ui, label)).fold(0.0, f32::max) * 2.0;
        let beside = col <= avail * 0.5 && col + 8.0 + menu.max(bar) <= avail;
        let stacked = [!beside; 2];

        let flip_shown = matches!(app.ui.crop_overlay, O::Triangle | O::Spiral);
        // scoped to the photo: a menu opened (or a row held) for one photo never picks for another
        let (picked, flip) = ui
            .push_id(("crop-overlay", id), |ui| {
                labeled_row(ui, names[0], col, stacked[0], |ui, width| {
                    let beside = if flip_shown { SMALL_ICON.x + 4.0 } else { 0.0 };
                    let picked = crate::widgets::boxed_value_menu(ui, "cropOverlay", "Overlay", &overlays, app.ui.crop_overlay, width - beside);
                    let mut flip = false;
                    if flip_shown {
                        let tip = shortcut_tip(app, ui, "Flip Overlay", "view.cropOverlay");
                        let button =
                            crate::widgets::icon_button_filled(ui, "cropOverlayOrient", Icon::FlipHorizontal, SMALL_ICON, false, interactive, &tip);
                        if aspect_real(ui) {
                            crate::widgets::register_response("button:cropOverlayOrient", button.rect, &button);
                            flip = button.clicked();
                        }
                    }
                    (picked, flip)
                })
            })
            .inner;
        if let Some(o) = picked
            && interactive
        {
            app.ui.crop_overlay = o;
        }
        if flip && interactive {
            let _ = app.run("view.cropOverlayOrientation", json!({}));
        }
        ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.item);
        // Photo: the frame stays put and the photo pans / rotates under it; Frame: the box moves over a still photo
        let items: [(&str, &str); 2] = [("Photo", "lightroom"), ("Frame", "photoshop")];
        let active = if app.ui.settings.crop_lightroom() { Some(0) } else { Some(1) };
        let style = labeled_row(ui, names[1], col, stacked[1], |ui, width| crate::widgets::segmented_joined(ui, "cropStyle", &items, active, width));
        if let Some(i) = style
            && interactive
        {
            app.ui.settings.crop_interaction_style = items[i].1.to_string();
        }
    });
}

/// The Geometry panel's top: the Perspective Correction menu with its Update or guide buttons, and Constrain Crop.
fn geometry_block(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &lightcraft_develop::DevelopSettings) {
    use lightcraft_develop::Upright;
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    header(ui, "Geometry");
    block(ui, |ui| {
        let modes = [
            (Upright::Off, "Off", "off"),
            (Upright::Auto, "Auto", "auto"),
            (Upright::Guided, "Guided", "guided"),
            (Upright::Level, "Level", "level"),
            (Upright::Vertical, "Vertical", "vertical"),
            (Upright::Full, "Full", "full"),
        ];
        let guided = d.geometry.upright == Upright::Guided;
        let updates = !guided && d.geometry.upright != Upright::Off;
        caption(ui, "Perspective Correction");
        ui.add_space(GAP);
        let (picked, update) = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                let button = if updates { crate::widgets::text_button_size(ui, "Update") + GAP } else { 0.0 };
                let width = ui.available_width() - button;
                let picked = crate::widgets::boxed_value_menu(ui, "upright", "Perspective Correction", &modes, d.geometry.upright, width);
                let mut update = false;
                if updates {
                    let button = text_button(ui, "uprightUpdate", crate::i18n::tr("Update"), false);
                    update = aspect_real(ui) && button.clicked();
                }
                (picked, update)
            })
            .inner;
        if let Some(mode) = picked {
            let r = app.run("geometry.upright", json!({"mode": mode}));
            upright_note(app, ui.ctx(), r.as_ref().ok());
            // Guided starts drawing guides on the photo; any other mode stops it
            app.ui.tool = if mode == Upright::Guided { "guidedUpright".into() } else { String::new() };
        }
        if update {
            let mode = serde_json::to_value(d.geometry.upright).unwrap_or_default();
            let r = app.run("geometry.upright", json!({"mode": mode}));
            upright_note(app, ui.ctx(), r.as_ref().ok());
        }
        if guided {
            ui.add_space(gap.item);
            let drawing = app.ui.tool == "guidedUpright";
            let mut items = vec![Btn { id: "uprightDraw", label: "Draw Guides", active: drawing, hint: None }];
            if !d.geometry.guides.is_empty() {
                items.push(Btn { id: "uprightClear", label: "Clear Guides", active: false, hint: None });
            }
            match button_row(ui, &items) {
                Some(0) => app.ui.tool = if drawing { String::new() } else { "guidedUpright".into() },
                Some(1) => {
                    let _ = app.run("geometry.guides", json!({"guides": []}));
                }
                _ => {}
            }
            ui.add_space(GAP);
            ui.label(
                egui::RichText::new(crate::i18n::tr_format!(
                    "{} of 4 guides — drag along lines that should be vertical or horizontal.",
                    d.geometry.guides.len()
                ))
                .font(Tokens::role(ui, TypeRole::Caption))
                .color(Tokens::get(ui.ctx()).text_dim),
            );
        }
        ui.add_space(gap.item);
        let mut c = d.geometry.constrain_crop;
        if crop_checkbox(ui, "check:crop.constrain", "Constrain Crop", &mut c) {
            let _ = app.run("geometry.constrainCrop", json!({"enabled": c}));
        }
    });
}

/// The seven Geometry sliders that are not the Straighten angle.
fn manual_specs() -> impl Iterator<Item = &'static lightcraft_develop::ControlSpec> {
    lightcraft_develop::controls::in_section(lightcraft_develop::Section::Geometry).filter(|c| c.id != "crop.angle")
}

impl LightcraftApp {
    /// Commit the slider drag hidden by closing Manual Adjustments, if it still owns the engine interaction.
    pub(crate) fn finish_crop_manual_drag(&mut self) -> Result<(), String> {
        let Some(drag) = self.ui.dragging_interaction.as_ref().filter(|drag| manual_specs().any(|spec| spec.id == drag.control)) else {
            return Ok(());
        };
        let control = drag.control;
        if captured_slider_is_live(self, drag) {
            self.try_end_drag()?;
        }
        if self.ui.dragging_control.as_deref() == Some(control) {
            self.ui.dragging_control = None;
        }
        self.ui.dragging_interaction = None;
        Ok(())
    }
}

/// "Manual Adjustments": a fold (`section:cropManual`, kept in `crop_manual_open`) over the seven sliders. A dot named
/// Changed marks it, open or shut, while one of them is off its default.
fn manual_block(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &lightcraft_develop::DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let open = app.ui.crop_manual_open;
    let changed = manual_specs().any(|spec| (lightcraft_develop::controls::get(d, spec.id).unwrap_or(spec.default) - spec.default).abs() > 1e-9);
    ui.add_space(GAP);
    block(ui, |ui| {
        let title = crate::i18n::tr("Manual Adjustments");
        let (_, row) = ui.allocate_space(egui::vec2(ui.available_width(), 28.0));
        let fold =
            crate::widgets::HitArea::new(title, ui.scope_id().with("crop-manual-fold")).widget("section:cropManual").expanded(open).show_at(ui, row);
        let painter = ui.painter();
        let chevron = egui::Rect::from_center_size(egui::pos2(row.left() + 7.0, row.center().y), egui::vec2(14.0, 14.0));
        crate::icons::paint(painter, chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.icon);
        let galley = painter.layout_no_wrap(title.to_owned(), t.semibold(12.5), t.text);
        let text_at = egui::pos2(row.left() + 22.0, row.center().y - galley.size().y / 2.0);
        let end = text_at.x + galley.size().x;
        painter.galley(text_at, galley, t.text);
        // the face fills the leaf's focus ring: it goes under it, not over it
        fold.face_under_ring();
        if changed {
            let dot = egui::Rect::from_center_size(egui::pos2(end + 10.0, row.center().y), egui::vec2(10.0, 10.0));
            ui.painter().circle_filled(dot.center(), 3.0, t.accent);
            if aspect_real(ui) {
                let marker = ui.interact(dot, ui.scope_id().with("crop-manual-changed"), egui::Sense::hover());
                marker.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, crate::i18n::tr("Changed")));
                crate::widgets::announce_live(&marker);
                crate::widgets::register(ui, "cropManualChanged", dot);
            }
        }
        if aspect_real(ui) && fold.clicked() {
            if open && let Err(error) = app.finish_crop_manual_drag() {
                app.toast_error(ui.ctx(), error);
            } else {
                app.ui.crop_manual_open = !open;
            }
        }
    });
    if !app.ui.crop_manual_open {
        ui.add_space(GAP);
        return;
    }
    for spec in manual_specs() {
        let v = lightcraft_develop::controls::get(d, spec.id).unwrap_or(spec.default);
        let out = slider(ui, spec, v, true, None);
        crate::panels::edit::apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": spec.id, "value": v})));
    }
    ui.add_space(GAP);
}

/// The Crop and Geometry panels for photo `id`: the aspect ratio and its lock, the angle, the turn and flip buttons,
/// the overlay and how a drag moves, and under Geometry the Upright menu, where Guided starts drawing guides on the
/// photo and any other mode stops it, and the manual adjustments.
pub(super) fn crop(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    heading(app, ui);
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.tight);
    ratio_block(app, ui, id, &d);
    ui.add_space(craft::theme::Space::S16.px());
    straighten_block(app, ui, id, &d);
    ui.add_space(craft::theme::Space::S16.px());
    transform_row(app, ui, &d);
    ui.add_space(craft::theme::Space::S16.px());
    overlay_block(app, ui, id);
    ui.add_space(craft::theme::Space::S16.px());
    divider(ui);
    padded(ui, |ui| crate::crop_suggestions::show(app, ui, id));
    divider(ui);
    geometry_block(app, ui, &d);
    manual_block(app, ui, &d);
}

/// The Remove panel for photo `id`: the Mode dropdown, where None (shown while no brush is chosen)
/// lets spots be selected and moved without painting new ones, Find Dust Spots, the brush settings
/// (which edit the selected spot too) and the Tool Overlay choice.
pub(super) fn remove(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    type SpotSlider = (PhotoId, usize, SliderInteraction);

    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let interactive = real && ui.is_enabled() && app.session.active() == Some(id);
    let gesture_key = egui::Id::unique("remove-brush-interaction-owner");
    // Commands use the selected spot. Do not let an old captured gesture become a
    // live edit of a new photo/spot, or leave its engine interaction open on disable.
    if real
        && let Some((photo, spot, drag)) = ui.data(|d| d.get_temp::<SpotSlider>(gesture_key))
        && (!interactive || photo != id || app.session.active_spot != Some(spot))
    {
        cancel_captured_slider(app, &drag);
        ui.data_mut(|d| d.remove::<SpotSlider>(gesture_key));
    }
    if !interactive {
        ui.disable();
    }
    let d = app.session.develop_of(id).unwrap_or_default();
    let selected = app.session.active_spot.filter(|index| d.spots.get(*index).is_some());
    // The common text_button and crop_checkbox already use SDK components. Keep
    // those adapters, including text_button's native route, rather than duplicate them.
    header(ui, "Remove");
    padded(ui, |ui| {
        ui.push_id(("remove-header", id), |ui| {
            // None, the first item, is what shows while no brush is chosen: the photo then takes no new
            // spots (`retouch.rs`), and existing ones can still be selected and moved
            let modes = [
                ("", "None", "none"),
                ("remove", "Remove", "remove"),
                ("fill", "Content-Aware", "fill"),
                ("heal", "Heal", "heal"),
                ("clone", "Clone", "clone"),
            ];
            let current = modes.iter().find(|(tool, _, _)| app.ui.tool == *tool).map_or("", |m| m.0);
            if let Some(tool) = crate::widgets::labeled_dropdown(ui, "removeMode", "Mode", "", &modes, current)
                && interactive
            {
                app.ui.tool = tool.into();
            }
            ui.add_space(gap.item);
            ui.label(crate::i18n::tr_format!("{} spot(s) on this photo", d.spots.len()));
            // (spots from a sidecar, paste, sync, preset or a crop change can pass the area that renders)
            // (summed again only when the settings or the catalog change, not every frame)
            let left_out = app.caches.spots_left_out(&app.session, id, &d);
            if left_out == 1 {
                ui.label(crate::i18n::tr("1 spot past the spot area limit doesn't render"));
            } else if left_out > 1 {
                ui.label(crate::i18n::tr_format!("{} past the spot area limit don't render", left_out));
            }
            ui.add_space(gap.row);
            if text_button(ui, "findDust", crate::i18n::tr("Find Dust Spots"), false)
                .on_hover_text(crate::i18n::tr("Heal the small, soft dark spots sensor dust leaves on smooth areas"))
                .clicked()
                && interactive
            {
                match app.run("spot.findDust", json!({})) {
                    Ok(r) => {
                        let n = r["added"].as_u64().unwrap_or(0);
                        // (spots past the photo's spot area limit are found but not added: say how many)
                        let over = r["overLimit"].as_u64().unwrap_or(0);
                        app.toast(
                            ui.ctx(),
                            if over > 0 {
                                let found = n.saturating_add(over);
                                let s = crate::i18n::plural_s(usize::try_from(found).unwrap_or(usize::MAX));
                                crate::i18n::tr_format!(
                                    "Healed {n} of {found} dust spot{s}: {over} past the spot area limit",
                                    n = n,
                                    found = found,
                                    s = s,
                                    over = over
                                )
                            } else if n == 0 {
                                crate::i18n::tr("No dust spots found").to_string()
                            } else {
                                crate::i18n::tr_format!("Healed {n} dust spot{}", if n == 1 { "" } else { "s" }, n = n)
                            },
                        );
                    }
                    Err(e) => app.toast(ui.ctx(), e),
                }
            }
            ui.add_space(gap.row);
            ui.label(
                egui::RichText::new(crate::i18n::tr("Paint over a distraction on the photo to remove it.")).color(Tokens::get(ui.ctx()).text_dim),
            );
        });
    });
    // Brush settings; with a spot selected they edit exactly that spot too.
    let sel = selected.and_then(|index| d.spots.get(index).map(|spot| (index, spot.clone())));
    if let Some((i, sp)) = &sel {
        if interactive {
            (app.ui.remove_size, app.ui.remove_feather, app.ui.remove_opacity) = (sp.size as f32, sp.feather as f32, sp.opacity as f32);
        }
        divider(ui);
        let mode = match sp.mode {
            lightcraft_develop::SpotMode::Heal => "Heal",
            lightcraft_develop::SpotMode::Clone => "Clone",
            lightcraft_develop::SpotMode::Remove => "Remove",
            lightcraft_develop::SpotMode::Fill => "Content-Aware",
        };
        crate::panels::edit::sub_title(ui, &crate::i18n::tr_format!("{mode} spot {} of {}", i + 1, d.spots.len(), mode = crate::i18n::tr(mode)));
    }
    let plain = |id: &'static str, label: &'static str, min: f64, max: f64, default: f64| lightcraft_develop::ControlSpec {
        id,
        label,
        section: lightcraft_develop::Section::Detail,
        min,
        max,
        default,
        step: 1.0,
        decimals: 0,
        track: lightcraft_develop::Track::Plain,
    };
    // Local model mapping only: the SDK owns editing/gestures and the existing
    // apply_slider_out adapter owns engine begin/update/end and Undo grouping.
    let field = |ui: &mut egui::Ui, spec: &lightcraft_develop::ControlSpec, value: f64, enabled: bool| {
        // a draft or gesture belongs to the photo and spot it began on
        let out = crate::widgets::slider_salted(ui, spec, value, interactive && enabled, None, egui::Id::unique(("remove-field", id, selected)));
        (out, out.cancelled)
    };
    let sliders = [
        (plain("ui.removeSize", "Size", 1.0, 250.0, 20.0), "size", sel.as_ref().map_or(app.ui.remove_size as f64, |(_, sp)| sp.size) * 1000.0),
        (plain("ui.removeFeather", "Feather", 0.0, 100.0, 50.0), "feather", sel.as_ref().map_or(app.ui.remove_feather as f64, |(_, sp)| sp.feather)),
        (plain("ui.removeOpacity", "Opacity", 0.0, 100.0, 100.0), "opacity", sel.as_ref().map_or(app.ui.remove_opacity as f64, |(_, sp)| sp.opacity)),
    ];
    for (spec, key, v) in sliders {
        let (out, cancelled) = field(ui, &spec, v, true);
        let scale = if key == "size" { 1000.0 } else { 1.0 };
        if interactive && let Some(v) = out.value {
            match key {
                "size" => app.ui.remove_size = (v / scale) as f32,
                "feather" => app.ui.remove_feather = v as f32,
                _ => app.ui.remove_opacity = v as f32,
            }
        }
        if cancelled {
            if let Some((photo, spot, drag)) = ui.data(|d| d.get_temp::<SpotSlider>(gesture_key))
                && photo == id
                && Some(spot) == selected
                && drag.control == spec.id
            {
                cancel_captured_slider(app, &drag);
                ui.data_mut(|d| d.remove::<SpotSlider>(gesture_key));
            }
        } else if interactive && let Some(index) = selected {
            let began = crate::panels::edit::apply_slider_out(app, &spec, out, |app, v| app.run("spot.update", json!({key: v / scale})));
            if began && let Some(drag) = app.ui.dragging_interaction.clone() {
                ui.data_mut(|d| d.insert_temp(gesture_key, (id, index, drag)));
            }
            if out.drag_stopped && ui.data(|d| d.get_temp::<SpotSlider>(gesture_key)).is_some_and(|(_, _, drag)| drag.control == spec.id) {
                ui.data_mut(|d| d.remove::<SpotSlider>(gesture_key));
            }
        }
    }
    if sel.is_some() {
        padded(ui, |ui| {
            ui.push_id(("remove-selected-actions", id, selected), |ui| {
                ui.horizontal(|ui| {
                    if text_button(ui, "spotRefresh", crate::i18n::tr("Refresh Source (/)"), false).clicked() && interactive {
                        let _ = app.run("spot.refreshSource", json!({}));
                    }
                    if text_button(ui, "spotDelete", crate::i18n::tr("Delete (⌫)"), false).clicked() && interactive {
                        let _ = app.run("spot.delete", json!({}));
                    }
                });
            });
        });
    }
    padded(ui, |ui| {
        let mut v = app.ui.visualize_spots;
        if crop_checkbox(ui, "check:remove.visualizeSpots", "Visualize Spots (A)", &mut v) && interactive {
            app.ui.visualize_spots = v;
        }
    });
    let spec = plain("ui.spotsThreshold", "Threshold", 0.0, 100.0, 50.0);
    let (out, _) = field(ui, &spec, app.ui.spots_threshold as f64, app.ui.visualize_spots);
    if interactive
        && app.ui.visualize_spots
        && let Some(v) = out.value
    {
        app.ui.spots_threshold = v as f32;
    }
    if lightcraft_pipeline::negative::enabled(&d) {
        film_defects(app, ui, id, interactive);
    }
    padded(ui, |ui| {
        tool_overlay_options(app, ui);
        ui.add_space(gap.row);
        ui.push_id(("remove-clear", id), |ui| {
            if !d.spots.is_empty() && text_button(ui, "removeClear", crate::i18n::tr("Delete all spots"), false).clicked() && interactive {
                // Preserve the original reverse indexed commands and their Undo steps.
                for i in (0..d.spots.len()).rev() {
                    let _ = app.run("spot.delete", json!({"index": i}));
                }
            }
        });
    });
}

/// Find Film Defects, for a converted negative: the button, whether to search the whole scan or the
/// crop, and the sensitivity. The scan is searched on a worker (`film_defects.rs`).
fn film_defects(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, interactive: bool) {
    divider(ui);
    if !crate::film_defects::SUPPORTED {
        padded(ui, |ui| {
            ui.push_id(("remove-film-defects", id), |ui| {
                ui.add_enabled_ui(false, |ui| text_button(ui, "findFilmDefects", crate::i18n::tr("Find Film Defects"), false));
                ui.small(crate::i18n::tr(crate::film_defects::UNSUPPORTED_IN_BROWSER));
            });
        });
        return;
    }
    padded(ui, |ui| {
        ui.push_id(("remove-film-defects", id), |ui| {
            let modes = [(false, "Whole scan", "scan"), (true, "Crop", "crop")];
            if let Some(v) = crate::widgets::labeled_dropdown(ui, "filmDefectArea", "Search", "", &modes, app.ui.film_defect_crop)
                && interactive
            {
                app.ui.film_defect_crop = v;
            }
            ui.add_space(4.0);
            let running = app.tasks.is_running(crate::film_defects::LABEL);
            let button = ui
                .add_enabled_ui(!running, |ui| {
                    let mut button = text_button(ui, "findFilmDefects", crate::i18n::tr("Find Film Defects"), false)
                        .on_hover_text(crate::i18n::tr("Heal the dust, hairs and scratches that are dark on a film scan, before conversion"));
                    button.response = button.response.on_disabled_hover_text(crate::i18n::tr(crate::film_defects::RUNNING));
                    button
                })
                .inner;
            // (a disabled button loses the keyboard focus: it gets it back when the search ends, unless the user went
            // elsewhere meanwhile: another control took the focus, the panel left the photo, or it was not drawn)
            let frame = ui.ctx().cumulative_frame_nr();
            if interactive
                && let Some((photo, drawn)) = app.ui.film_defects_refocus.take()
                && photo == id
                && frame.saturating_sub(drawn) <= 1
            {
                match ui.memory(|m| m.focused()) {
                    Some(focused) if focused != button.id => {}
                    _ if running => app.ui.film_defects_refocus = Some((id, frame)),
                    _ => button.request_focus(),
                }
            }
            if button.clicked() && interactive {
                // (until the slider is moved the command picks its own default for what it searches)
                let mut params = json!({});
                if let Some(v) = app.ui.film_defect_sensitivity {
                    params["sensitivity"] = json!(f64::from(v));
                }
                if app.ui.film_defect_crop {
                    params["area"] = json!("crop");
                }
                match app.run("spot.findFilmDefects", params) {
                    Ok(_) => app.ui.film_defects_refocus = button.has_focus().then_some((id, frame)),
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
        });
    });
    // what the command searches by default: an area gets 75, the whole scan 35; a photo without a crop is searched whole
    let cropped = app.ui.film_defect_crop && app.session.develop_of(id).is_some_and(|d| !d.crop.geometry.is_identity());
    let default = if cropped { 75.0 } else { 35.0 };
    let spec = lightcraft_develop::ControlSpec {
        id: "ui.filmDefectSensitivity",
        label: "Sensitivity",
        section: lightcraft_develop::Section::Detail,
        min: 0.0,
        max: 100.0,
        default,
        step: 1.0,
        decimals: 0,
        track: lightcraft_develop::Track::Plain,
    };
    let out = crate::widgets::slider_salted(
        ui,
        &spec,
        app.ui.film_defect_sensitivity.map_or(default, f64::from),
        interactive,
        None,
        egui::Id::unique(("film-defect-sensitivity", id)),
    );
    if interactive && let Some(v) = out.value {
        app.ui.film_defect_sensitivity = Some(v as f32);
    }
}

/// Tool Overlay: when the spot and mask pins show on the photo (Auto / Always / Selected / Never;
/// Shift+H steps through them). Remove and Masking panels.
pub(crate) fn tool_overlay_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use crate::state::{RightPanel, ToolOverlay};
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Trigger};
    use craft::ui::controls::disclosure::DisclosureGlyph;
    use craft::ui::menu::{Menu, MenuItem};

    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let owner = app.session.active();
    let masking = app.ui.right == RightPanel::Masking;
    let eligible = owner.is_some() && (!masking || app.ui.mask_pins);
    let current = app.ui.tool_overlay;
    let t = Tokens::get(ui.ctx());
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Tool Overlay")).color(t.text_dim));
        let face = Button::new(crate::i18n::tr("Tool Overlay"))
            .painted(crate::i18n::tr(current.label()).to_owned())
            .trailing_icon(DisclosureGlyph::dropdown())
            .tooltip(crate::i18n::tr("When pins show on the photo (Shift+H cycles)"))
            .id_salt(("tool-overlay", owner, masking))
            .enabled(real && eligible)
            .show(ui);
        if !real {
            return;
        }
        crate::widgets::register_response("dropdown:toolOverlay", face.response.rect, &face.response);
        // As in curve_footer, the real SDK button activation opens for pointer,
        // Enter and Space. The SDK owns menu focus, arrows, Tab and dismissal.
        let pass = ui.ctx().cumulative_pass_nr();
        let slot = face.response.id.with("menu-open");
        let mut open = ui
            .data(|data| data.get_temp::<(u64, bool)>(slot))
            .filter(|(last, _)| *last == pass || last.checked_add(1) == Some(pass))
            .is_some_and(|(_, open)| open)
            && eligible
            && ui.is_enabled();
        if eligible && ui.is_enabled() && face.clicked() {
            open = !open;
        }
        let body_interactive = open;
        Menu::new(crate::i18n::tr("Tool Overlay"))
            .id_salt(("tool-overlay-menu", owner, masking))
            .values()
            .tab_exits()
            .opened_by(&face.response, Trigger::Manual)
            .open(Bind::bound(&mut open))
            .show(ui, |ui, _| {
                // Menu measures this body inside the same parent pass. The outer
                // real flag cannot authorize aliases or actions in those callbacks.
                let body_real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
                // A closing layer may still paint; it must not keep live rows or
                // expose aliases after Escape, a pick, or parent disablement.
                if !body_interactive {
                    ui.disable();
                }
                for mode in ToolOverlay::ALL {
                    let row = MenuItem::new(crate::i18n::tr(mode.label()))
                        .id_salt(("tool-overlay-mode", owner, masking, mode.name()))
                        .entry_checked(mode == current);
                    let row = if mode == current { row.default_stop() } else { row };
                    let shown = row.show(ui);
                    if body_interactive && body_real {
                        crate::widgets::register_response(format!("toolOverlay:{}", mode.name()), shown.response.rect, &shown.response);
                        if ui.is_enabled() && shown.ran {
                            picked = Some(mode);
                        }
                    }
                }
            });
        ui.data_mut(|data| data.insert_temp(slot, (pass, open)));
    });
    if real
        && eligible
        && ui.is_enabled()
        && app.session.active() == owner
        && (app.ui.right == RightPanel::Masking) == masking
        && (!masking || app.ui.mask_pins)
        && let Some(mode) = picked
    {
        let _ = app.run("view.toolOverlay", json!({"mode": mode.name()}));
    }
}

#[cfg(test)]
#[path = "shared_tool_overlay_flow_tests.rs"]
mod shared_tool_overlay_flow_tests;

/// The photo, eye, eye count, the eye's geometry and its kind, which the numeric values belong to.
type RedEyeOwner = (PhotoId, usize, usize, [u64; 4], bool);

/// The engine interaction a Red Eye slider began, so only that drag's own interaction is cancelled.
#[derive(Clone)]
struct RedEyeGesture {
    owner: RedEyeOwner,
    drag: SliderInteraction,
}

/// The key of the gesture the real pass recorded.
fn red_eye_gesture_key() -> egui::Id {
    egui::Id::unique("red-eye-numeric-interaction-owner")
}

/// The key of the owner and pass the pass before ended at.
fn red_eye_previous_key() -> egui::Id {
    egui::Id::unique("red-eye-numeric-parent-pass")
}

/// The eye whose values the numeric sliders show, as the owner an interaction on it is bound to.
fn red_eye_target(app: &LightcraftApp, id: PhotoId, d: &lightcraft_develop::DevelopSettings) -> Option<RedEyeOwner> {
    let selected = app.ui.eye.min(d.red_eye.len().saturating_sub(1));
    d.red_eye
        .get(selected)
        .map(|eye| (id, selected, d.red_eye.len(), [eye.center.x.to_bits(), eye.center.y.to_bits(), eye.rx.to_bits(), eye.ry.to_bits()], eye.pet))
}

/// Cancels the gesture `spec`'s slider began when it cancelled the drag: only the exact engine
/// interaction this adapter began, and only for the eye the gesture belongs to.
fn red_eye_cancel(app: &mut LightcraftApp, ui: &mut egui::Ui, spec: &lightcraft_develop::ControlSpec, selected: Option<RedEyeOwner>) {
    if let Some(gesture) = ui.data(|data| data.get_temp::<RedEyeGesture>(red_eye_gesture_key()))
        && gesture.drag.control == spec.id
        && Some(gesture.owner) == selected
    {
        cancel_captured_slider(app, &gesture.drag);
        ui.data_mut(|data| data.remove::<RedEyeGesture>(red_eye_gesture_key()));
    }
}

/// The epoch of the numeric ownership, bumped whenever the eye, the interaction or this panel
/// changes. A gesture that no longer belongs to the pass's owner is cancelled here, before the
/// sliders draw.
fn red_eye_epoch(app: &mut LightcraftApp, ui: &mut egui::Ui, selected: Option<RedEyeOwner>, real: bool, interactive: bool) -> u64 {
    let (gesture_key, previous_key) = (red_eye_gesture_key(), red_eye_previous_key());
    let gesture = ui.data(|data| data.get_temp::<RedEyeGesture>(gesture_key));
    let pass = ui.ctx().cumulative_pass_nr();
    let previous = ui.data(|data| data.get_temp::<(Option<RedEyeOwner>, bool, u64, u64)>(previous_key));
    let gap = previous.is_some_and(|(_, _, seen, _)| seen.saturating_add(1) < pass);
    let rebound = previous.is_some_and(|(owner, enabled, _, _)| owner != selected || enabled != interactive);
    let lost = gesture.as_ref().is_some_and(|gesture| !captured_slider_is_live(app, &gesture.drag));
    let epoch = previous.map_or(0, |(_, _, _, epoch)| epoch.saturating_add(u64::from(gap || rebound || lost)));
    if real {
        if (gap || rebound || lost || !interactive || gesture.as_ref().is_some_and(|gesture| Some(gesture.owner) != selected))
            && let Some(gesture) = &gesture
        {
            // Cancel only the exact engine interaction this adapter began. A
            // foreign interaction with the same control name is not ours. The engine
            // keeps an edit committed after the drag's snapshot (Reset Edits run
            // mid-drag) instead of restoring over it.
            cancel_captured_slider(app, &gesture.drag);
            ui.data_mut(|data| data.remove::<RedEyeGesture>(gesture_key));
        }
        ui.data_mut(|data| data.insert_temp(previous_key, (selected, interactive, pass, epoch)));
    }
    epoch
}

pub(super) fn red_eye(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let d = app.session.develop_of(id).unwrap_or_default();
    // Numeric ownership belongs to the actual bound interaction. The earlier
    // mode/delete controls and commands only gain real-pass action eligibility.
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let interactive = real && ui.is_enabled() && app.session.active() == Some(id);
    let selected = red_eye_target(app, id, &d);
    let epoch = red_eye_epoch(app, ui, selected, real, interactive);
    header(ui, "Red Eye");
    padded(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (label, pet) in [("Red Eye", false), ("Pet Eye", true)] {
                if text_button(ui, &format!("eyeMode-{}", if pet { "pet" } else { "red" }), label, app.ui.eye_pet == pet).clicked() && interactive {
                    app.ui.eye_pet = pet;
                }
            }
        });
        ui.add_space(gap.item);
        ui.label(
            egui::RichText::new(crate::i18n::tr("Drag over an eye on the photo; the pupil inside is found automatically."))
                .color(Tokens::get(ui.ctx()).text_dim),
        );
    });
    let n = d.red_eye.len();
    if n == 0 {
        return;
    }
    if app.ui.eye >= n {
        app.ui.eye = n - 1;
    }
    let i = app.ui.eye;
    let eye = d.red_eye[i];
    divider(ui);
    crate::panels::edit::sub_title(
        ui,
        &crate::i18n::tr_format!(
            "{label} {index} of {n}",
            label = crate::i18n::tr(if eye.pet { "Pet Eye" } else { "Red Eye" }),
            index = i + 1,
            n = n
        ),
    );
    // find(indexed id) returns a TEMPLATE spec: retain the old unindexed
    // sliderLabel:/slider:/sliderValue: aliases; only the command payload is indexed.
    let field = |ui: &mut egui::Ui, spec: &lightcraft_develop::ControlSpec, value: f64| {
        // the record key callers read the row's parts under
        let row = crate::widgets::SliderRow {
            spec,
            value,
            enabled: interactive,
            label: None,
            salt: egui::Id::unique(("red-eye-field", selected, epoch)),
            record: Some(egui::Id::unique(("red-eye-field-record", id, i, spec.id))),
        };
        let out = crate::widgets::slider_row(ui, &row);
        (out, out.cancelled)
    };
    for k in ["pupilSize", "darken"] {
        let cid = format!("redEye.{i}.{k}");
        let Some(spec) = lightcraft_develop::controls::find(&cid) else { continue };
        let v = lightcraft_develop::controls::get(&d, &cid).unwrap_or(spec.default);
        let (out, cancelled) = field(ui, spec, v);
        if cancelled {
            red_eye_cancel(app, ui, spec, selected);
        } else if interactive {
            let began = crate::panels::edit::apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": cid, "value": v})));
            if began && let (Some(owner), Some(drag)) = (selected, app.ui.dragging_interaction.clone()) {
                ui.data_mut(|data| data.insert_temp(red_eye_gesture_key(), RedEyeGesture { owner, drag }));
            }
            if out.drag_stopped
                && ui.data(|data| data.get_temp::<RedEyeGesture>(red_eye_gesture_key())).is_some_and(|gesture| gesture.drag.control == spec.id)
            {
                ui.data_mut(|data| data.remove::<RedEyeGesture>(red_eye_gesture_key()));
            }
        }
    }
    padded(ui, |ui| {
        if eye.pet {
            let mut on = eye.catchlight.is_some();
            if crop_checkbox(ui, "check:redeye.catchlight", "Add Catchlight", &mut on) {
                let _ = app.run("redeye.catchlight", json!({"index": i, "on": on}));
            }
            ui.add_space(gap.row);
        }
        ui.horizontal(|ui| {
            if text_button(ui, "eyeDelete", crate::i18n::tr("Delete"), false).clicked() && interactive {
                let _ = app.run("redeye.delete", json!({"index": i}));
            }
            if n > 1 && text_button(ui, "eyeDeleteAll", crate::i18n::tr("Delete all"), false).clicked() && interactive {
                for k in (0..n).rev() {
                    let _ = app.run("redeye.delete", json!({"index": k}));
                }
            }
        });
    });
}

/// Upright that found nothing to correct says why, as a note over the photo.
pub(crate) fn upright_note(app: &mut LightcraftApp, ctx: &egui::Context, result: Option<&serde_json::Value>) {
    if let Some(note) = result.and_then(|r| r.get("note")).and_then(serde_json::Value::as_str) {
        app.toast_for(ctx, note.to_string(), 8.0);
    }
}

#[cfg(test)]
#[path = "crop_checkboxes_external155_tests.rs"]
mod crop_checkboxes_external155_tests;

#[cfg(test)]
#[path = "crop_aspect_flow_tests.rs"]
mod crop_aspect_flow_tests;

#[cfg(test)]
#[path = "remove_controls_flow_tests.rs"]
mod remove_controls_flow_tests;

#[cfg(test)]
#[path = "red_eye_controls_flow_tests.rs"]
mod red_eye_controls_flow_tests;

#[cfg(test)]
#[path = "crop_overlay_flow_tests.rs"]
mod crop_overlay_flow_tests;
