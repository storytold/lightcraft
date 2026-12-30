use super::{
    Align2, ControlSpec, DevelopSettings, Icon, LightcraftApp, PhotoId, Section, Sense, SliderOut, Tokens, Track, Value, controls, divider, json,
    pos2, section_header, vec2,
};
use crate::state::{InteractionOwner, SliderInteraction};
use crate::widgets::{PANEL_LEFT, panel_row, slider_on};
use craft::behavior::{EditEvent, GestureId};
use craft::theme::TypeRole;

/// Commit a slider interaction: begin → live updates → end, so a drag is one undo step, and a typed value, a key
/// step or a reset (which begin and stop at once) is one too. An abandoned drag cancels the interaction it began,
/// which restores the settings from before it without an undo step — unless an edit was committed to the photo
/// during the drag, which stays and is not restored over. Returns whether this pass began a drag that is still live.
pub fn apply_slider_out(
    app: &mut LightcraftApp,
    spec: &ControlSpec,
    out: SliderOut,
    mut set: impl FnMut(&mut LightcraftApp, f64) -> Result<Value, String>,
) -> bool {
    if out.cancelled {
        let _ = finish_drag(app, spec.id, "develop.cancelInteraction");
        return false;
    }
    // A begin that failed after installing its interaction still owns it, so the drag goes on and its release ends it.
    if out.drag_started && begin_drag(app, spec).0.is_none() {
        return false;
    }
    if let Some(v) = out.value
        && live_serial(app, spec.id).is_some()
    {
        let _ = set(app, v);
    }
    if out.drag_stopped {
        let _ = finish_drag(app, spec.id, "develop.endInteraction");
    }
    out.drag_started && !out.drag_stopped && live_serial(app, spec.id).is_some()
}

/// Replace or hide a target without cancelling a newer drag of the same slider.
pub(crate) fn cancel_captured_slider(app: &mut LightcraftApp, drag: &SliderInteraction) {
    let _ = finish_captured_drag(app, drag, "develop.cancelInteraction");
}

pub(crate) fn captured_slider_is_live(app: &LightcraftApp, drag: &SliderInteraction) -> bool {
    captured_serial(app, drag).is_some()
}

/// A slider that is no longer drawn never sees its release, so the drag it began would stay open: end it, as a
/// release would, when the control's slider goes away mid-drag (the applied profile was set to Color or deleted
/// while its Amount was being dragged).
pub(crate) fn end_hidden_drag(app: &mut LightcraftApp, id: &str) {
    let _ = finish_drag(app, id, "develop.endInteraction");
}

/// The drag this begin owns (if any) and how the begin went. The engine can fail the command after it installed the
/// new interaction (the save of the commit it queued failed): that interaction is still this drag's, so it is owned
/// rather than left open with nothing to end it. The error comes back with the drag: the SDK events return it to
/// their caller, while `apply_slider_out` has no error channel and, as before, does not report it.
type Begun = (Option<(SliderInteraction, PhotoId)>, Result<(), String>);

fn begin_drag(app: &mut LightcraftApp, spec: &ControlSpec) -> Begun {
    let before = app.session.interaction_serial();
    let run = app.run("develop.beginInteraction", json!({"label": spec.label}));
    let serial = match &run {
        Ok(begun) => begun["interaction"].as_u64(),
        // Only an interaction this begin installed: another serial, on the photo being edited.
        Err(_) => app.session.interaction.as_ref().filter(|i| Some(i.serial) != before && Some(i.photo) == app.session.active()).map(|i| i.serial),
    };
    let Some(interaction) = app.session.interaction.as_ref().filter(|i| Some(i.serial) == serial) else {
        let error = run.err().unwrap_or_else(|| crate::i18n::tr("The slider interaction is no longer active").to_string());
        return (None, Err(error));
    };
    let drag = SliderInteraction { control: spec.id, owner: InteractionOwner::of(interaction) };
    let photo = interaction.photo;
    app.ui.dragging_interaction = Some(drag.clone());
    app.ui.dragging_control = Some(spec.id.to_string());
    (Some((drag, photo)), run.map(|_| ()))
}

fn captured_serial(app: &LightcraftApp, drag: &SliderInteraction) -> Option<u64> {
    if app.ui.dragging_interaction.as_ref().is_some_and(|active| active.same_drag(drag)) { live_serial(app, drag.control) } else { None }
}

fn live_serial(app: &LightcraftApp, id: &str) -> Option<u64> {
    let drag = app.ui.dragging_interaction.as_ref()?;
    let interaction = app.session.interaction.as_ref()?;
    (drag.control == id && app.ui.dragging_control.as_deref() == Some(id) && drag.owner.owns(interaction)).then_some(interaction.serial)
}

/// Retire this control's shared drag even when the engine interaction has ended or been replaced.
fn finish_drag(app: &mut LightcraftApp, id: &str, command: &str) -> Result<(), String> {
    if !app.ui.dragging_interaction.as_ref().is_some_and(|drag| drag.control == id) {
        return Ok(());
    }
    let result = match live_serial(app, id) {
        Some(serial) => app.run(command, json!({"interaction": serial})).map(|_| ()),
        None => Ok(()),
    };
    // The histogram can take over a Light control and publish the same display marker.
    let histogram_owns = matches!(
        &app.gesture,
        Some(crate::panels::detail::Gesture::HistogramDrag { control, owner, .. })
            if *control == id && owner.0 == app.session.library_generation() && app.session.interaction_serial() == Some(owner.1)
    );
    if app.ui.dragging_control.as_deref() == Some(id) && !histogram_owns {
        app.ui.dragging_control = None;
    }
    app.ui.dragging_interaction = None;
    result
}

fn finish_captured_drag(app: &mut LightcraftApp, drag: &SliderInteraction, command: &str) -> Result<(), String> {
    if app.ui.dragging_interaction.as_ref().is_some_and(|active| active.same_drag(drag)) { finish_drag(app, drag.control, command) } else { Ok(()) }
}

/// An SDK gesture must still own the original photo and engine interaction when later events arrive.
#[derive(Clone)]
pub(super) struct SdkSliderDrag {
    gesture: GestureId,
    photo: PhotoId,
    drag: SliderInteraction,
}

impl SdkSliderDrag {
    fn serial(&self, app: &LightcraftApp) -> Option<u64> {
        if app.session.active() == Some(self.photo) { captured_serial(app, &self.drag) } else { None }
    }

    pub(super) fn is_live(&self, app: &LightcraftApp) -> bool {
        self.serial(app).is_some()
    }

    pub(super) fn cancel(&self, app: &mut LightcraftApp) -> Result<(), String> {
        finish_captured_drag(app, &self.drag, "develop.cancelInteraction")
    }
}

pub(super) fn apply_sdk_slider_event(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    key: egui::Id,
    spec: &ControlSpec,
    event: &EditEvent<f64>,
    mut set: impl FnMut(&mut LightcraftApp, f64, u64) -> Result<(), String>,
) -> Result<(), String> {
    match event {
        EditEvent::Begin { id, .. } => {
            let (begun, began) = begin_drag(app, spec);
            if let Some((drag, photo)) = begun {
                ctx.data_mut(|data| data.insert_temp(key, SdkSliderDrag { gesture: *id, photo, drag }));
            }
            return began;
        }
        EditEvent::Set { after, .. } => {
            let (begun, began) = begin_drag(app, spec);
            let Some((drag, _)) = begun else { return began };
            ctx.data_mut(|data| data.remove::<SdkSliderDrag>(key));
            if let Some(serial) = captured_serial(app, &drag) {
                let result = set(app, *after, serial);
                let ended = finish_captured_drag(app, &drag, "develop.endInteraction");
                return began.and(result).and(ended);
            }
            return began;
        }
        EditEvent::Update { id, .. } | EditEvent::Commit { id, .. } | EditEvent::Cancel { id, .. } => {
            let Some(active) =
                ctx.data(|data| data.get_temp::<SdkSliderDrag>(key)).filter(|active| active.gesture == *id && active.drag.control == spec.id)
            else {
                return Ok(());
            };
            if let Some(serial) = active.serial(app) {
                match event {
                    EditEvent::Update { value, .. } => return set(app, *value, serial),
                    EditEvent::Commit { after, .. } => {
                        ctx.data_mut(|data| data.remove::<SdkSliderDrag>(key));
                        let result = set(app, *after, serial);
                        let ended = finish_captured_drag(app, &active.drag, "develop.endInteraction");
                        return result.and(ended);
                    }
                    _ => {}
                }
            }
            ctx.data_mut(|data| data.remove::<SdkSliderDrag>(key));
            return active.cancel(app);
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn control(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, id: &str, enabled: bool) {
    control_override(app, ui, d, id, enabled, None);
}

/// [`control`] with the slider's `label_override`: the Channel Mixer's rows say just "Red", "Green" or
/// "Blue" under their output's sub-title, while the control's own label ("Red from Blue") stays for
/// menus, history and scripting, and is what a screen reader hears.
pub(crate) fn control_override(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    d: &DevelopSettings,
    id: &str,
    enabled: bool,
    label_override: Option<&str>,
) {
    let Some(spec) = controls::find(id) else { return };
    let v = controls::get(d, id).unwrap_or(spec.default);
    // a typed draft or a gesture belongs to the photo it began on
    let out = match label_override {
        Some(short) => crate::widgets::slider_short(ui, spec, v, enabled, short, egui::Id::unique(app.session.active())),
        None => slider_on(ui, spec, v, enabled, None, egui::Id::unique(app.session.active()), app.ui.settings.temp_scale),
    };
    apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": id, "value": v})));
}

/// Relative temperature scale for rendered (non-raw) files: −100..100 ↔ Kelvin via mired shift.
pub(super) const REL_TEMP: ControlSpec = ControlSpec {
    id: "wb.tempRel",
    label: "Temp",
    section: Section::Color,
    min: -100.0,
    max: 100.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: Track::Temp,
};

pub(super) const REL_TINT: ControlSpec = ControlSpec {
    id: "wb.tintRel",
    label: "Tint",
    section: Section::Color,
    min: -100.0,
    max: 100.0,
    default: 0.0,
    step: 1.0,
    decimals: 0,
    track: Track::Tint,
};

pub(super) fn k_to_rel(k: f64) -> f64 {
    ((1e6 / 6500.0 - 1e6 / k) / 0.8).clamp(-100.0, 100.0)
}

pub(super) fn rel_to_k(r: f64) -> f64 {
    1e6 / (1e6 / 6500.0 - r * 0.8)
}

/// The rows of the profile dropdown (a framework menu under the Profile opener): Favorites, Recent, one submenu per
/// group, then the favourite toggle and Browse…. The framework keeps the menu and each submenu inside the window and
/// scrolls them when their rows don't fit (issue #2059: a folder of many imported profiles).
pub(super) fn profile_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::menu::{Menu, MenuItem};
    use lightcraft_engine::presets::{PROFILES, profile_groups};
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let cur = d.profile.id.as_str();
    // (clicked, hovered)
    let mut pick: (Option<String>, Option<String>) = (None, None);
    let notes: Vec<(String, String)> = app
        .session
        .lut_profiles
        .iter()
        .filter_map(|p| app.session.imported_profile_report(&p.id).as_ref().and_then(crate::menus::profile_row_note).map(|n| (p.id.clone(), n)))
        .collect();
    let item = |app: &mut LightcraftApp, ui: &mut egui::Ui, key: &str, id: &str, name: &str, pick: &mut (Option<String>, Option<String>)| {
        let label =
            if key == "group" { crate::i18n::profile_label(id, name).to_owned() } else { crate::i18n::profile_label_alone(id, name).into_owned() };
        let row = MenuItem::new(label).id_salt(("profile-row", key, id)).entry_checked(id == cur).show(ui);
        if let Some(look) = lightcraft_engine::camera_looks::find(id) {
            let _ = row.response.clone().on_hover_text(crate::i18n::tr(&look.description));
        }
        // what can't be used of an imported profile (its colour table, and why) or the camera it is for
        if let Some(note) = notes.iter().find(|(p, _)| p == id).map(|(_, n)| n.clone()) {
            let _ = row.response.clone().on_hover_text(note);
        }
        if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
            crate::widgets::register_response(format!("profileMenu:{key}:{id}"), row.response.rect, &row.response);
            if row.ran {
                pick.0 = Some(id.to_string());
            }
            if row.response.hovered() {
                pick.1 = Some(id.to_string());
            }
            super::super::profiles::profile_context_menu(app, ui, &row.response, id, name);
        }
    };
    // (the profiles this photo can take: an imported one made for another camera is left out of every list, its
    // favourite kept for a photo from its camera)
    for (title, key, ids) in [("Favorites", "fav", app.session.profile_favorites.clone()), ("Recent", "recent", app.session.profile_recent.clone())] {
        let list = app.session.offered_shortcuts(&ids);
        if list.is_empty() {
            continue;
        }
        let _ = MenuItem::heading(crate::i18n::tr(title).to_owned()).id_salt(("profile-heading", key)).show(ui);
        for (id, name, _) in &list {
            item(app, ui, key, id, name, &mut pick);
        }
        crate::widgets::menu_divider(ui);
    }
    for g in profile_groups() {
        let row = ui.push_id(("profile-group", g), |ui| {
            Menu::submenu_row(ui, crate::i18n::tr(g).to_owned(), |ui, _| {
                for p in PROFILES.iter().filter(|p| p.group == g) {
                    item(app, ui, "group", p.id, p.name, &mut pick);
                }
                publish_level(ui, 2);
            })
        });
        if real {
            crate::widgets::register_response(format!("profileMenu:groupMenu:{g}"), row.inner.response.rect, &row.inner.response);
        }
    }
    let looks =
        app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| lightcraft_engine::camera_looks::for_photo(p)).unwrap_or_default();
    if let Some(first) = looks.first() {
        let g = first.group.as_str();
        let row = ui.push_id(("profile-look-group", g), |ui| {
            Menu::submenu_row(ui, crate::i18n::tr(g).to_owned(), |ui, _| {
                for look in &looks {
                    item(app, ui, "group", &look.id, &look.name, &mut pick);
                }
                publish_level(ui, 2);
            })
        });
        if real {
            crate::widgets::register_response(format!("profileMenu:lookGroupMenu:{g}"), row.inner.response.rect, &row.inner.response);
        }
    }
    // imported profile groups: LUT folders, then camera profiles
    // (those made for another camera than this photo's are left out)
    let imported = app.session.offered_profiles();
    let mut lut_groups: Vec<String> = Vec::new();
    for (_, _, g) in &imported {
        if !lut_groups.contains(g) {
            lut_groups.push(g.clone());
        }
    }
    for g in &lut_groups {
        // a folder's name as it is, and its own widget id even when it matches a built-in group
        let row = ui.push_id(("profile-lut-group", g.as_str()), |ui| {
            Menu::submenu_row(ui, g.clone(), |ui, _| {
                for (id, name, _) in imported.iter().filter(|p| &p.2 == g) {
                    item(app, ui, "group", id, name, &mut pick);
                }
                publish_level(ui, 2);
            })
        });
        if real {
            crate::widgets::register_response(format!("profileMenu:lutGroupMenu:{g}"), row.inner.response.rect, &row.inner.response);
        }
        // an imported folder of LUT profiles: Rename Group… / Delete Group…, as in the browser (not the camera profiles' group)
        if real {
            super::super::profiles::profile_group_menu(app, ui, &row.inner.response, g);
        }
    }
    crate::widgets::menu_divider(ui);
    if let Some((name, _)) = app.session.profile_info(cur) {
        let fav = app.session.profile_favorites.iter().any(|f| f == cur);
        let label = if fav {
            crate::i18n::tr_format!("Remove “{}” from Favorites", crate::i18n::profile_label_alone(cur, name))
        } else {
            crate::i18n::tr_format!("Add “{}” to Favorites", crate::i18n::profile_label_alone(cur, name))
        };
        if crate::widgets::menu_row(ui, "profile-toggle-favorite", Some("profileMenu:toggleFavorite"), &label, None, false, true) {
            let _ = app.run("profile.favorite", json!({"id": cur}));
        }
    }
    if crate::widgets::menu_row(ui, "profile-browse", Some("profileMenu:browse"), crate::i18n::tr("Browse…"), None, false, true) {
        let _ = app.run("panel.profiles", json!({}));
    }
    // only profiles: .cube and .dcp files, folders and zips (File ▸ Import Profiles & Presets… takes presets too)
    // (off where the host has no file dialog)
    let can_import = crate::pick::can_pick_profiles(app);
    if crate::widgets::menu_row(ui, "profile-import", Some("profileMenu:import"), crate::i18n::tr("Import Profiles…"), None, false, can_import) {
        let _ = app.run("file.importProfiles", json!({}));
    }
    if !real {
        return;
    }
    publish_level(ui, 1);
    // resting on a profile previews it in the loupe
    if let Some(hovered_id) = &pick.1
        && hovered_id != cur
        && let Some((name, _)) = app.session.profile_info(hovered_id)
    {
        let mut s = d.clone();
        s.profile.id = hovered_id.clone();
        s.profile.amount = 100.0;
        app.hover_preview = Some(crate::HoverPreview {
            label: crate::i18n::tr_format!("Profile: {}", crate::i18n::profile_label_alone(hovered_id, name)),
            settings: s,
        });
    }
    if let Some(id) = pick.0 {
        let _ = app.run("develop.profile", json!({"id": id}));
    }
}

/// Publishes the visible rect of a menu level drawn in `ui` as `menu-level:<depth>`, as the menu bar's levels do: its
/// rows, less what a level taller than the window scrolled out of sight (the scroll strips belong to the level).
fn publish_level(ui: &egui::Ui, depth: usize) {
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return;
    }
    let strip = vec2(0.0, 16.0);
    crate::widgets::register(ui, format!("menu-level:{depth}"), ui.min_rect().intersect(ui.clip_rect().expand2(strip)));
}

pub fn sub_title(ui: &mut egui::Ui, title: &str) {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    ui.painter().text(
        pos2(r.left() + PANEL_LEFT, r.center().y + 4.0),
        Align2::LEFT_CENTER,
        crate::i18n::tr(title),
        Tokens::role(ui, TypeRole::BodyStrong),
        t.text_label,
    );
}

pub(super) fn section(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    d: &DevelopSettings,
    id: &str,
    title: &str,
    body: impl FnOnce(&mut LightcraftApp, &mut egui::Ui, &DevelopSettings),
) {
    use craft::ui::contract::{Props as _, ShowContainer as _};
    use craft::ui::menu::Menu;

    let open = app.ui.section_open(id);
    // a dot after the title shows a section that differs from the photo's starting settings (issue #5674)
    let edited = app.session.active().and_then(|photo| app.session.catalog.photo(photo)).is_some_and(|photo| {
        let mut base = photo.import_defaults();
        // as `Photo::is_edited`: a photo without an import look doesn't record which Remove Hot Pixels default it got
        if photo.import_look.is_none() {
            base.detail.nr_outliers = photo.develop.detail.nr_outliers;
        }
        // the photo's stored settings, not `d`: the panel's copy shows the white balance in effect, which the stored
        // import settings don't
        photo.develop.panel_differs(&base, id)
    });
    let (resp, toggled) = section_header(ui, id, title, open, Some(d.section_enabled(id)), edited);
    if let Some(on) = toggled {
        let _ = app.run("develop.sectionEnabled", json!({"section": id, "enabled": on}));
    } else if resp.clicked() {
        // ⌥-click opens just this section, as in Lightroom Classic
        let solo = ui.input(|i| i.modifiers.alt);
        if let Err(e) = app.run(&format!("section.{id}"), json!({"solo": solo})) {
            app.toast(ui.ctx(), e);
        }
    }
    Menu::context(crate::i18n::tr(title).to_owned(), &resp).id_salt(("develop-section-menu", id)).show(ui, |ui, menu| {
        use craft::behavior::Proposal;
        use craft::ui::choice::Checkbox;
        use craft::ui::contract::{Bind, Show as _, Sizing};
        use craft::ui::layout_components::Row;

        let current = app.ui.single_panel;
        let item =
            || Checkbox::new(Bind::given(current)).id_salt(("section-solo-mode", id)).label(crate::i18n::tr("Solo Mode")).sizing(Sizing::FillWidth);
        if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
            // The Checkbox leaf measures only its box. Measure the full labelled flow in a public content-sized layout.
            // Container measurement is an invisible sizing run; it applies no action and publishes no live target here.
            let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
            let size = Row::new().measure_in(&child, Proposal::Ideal, |ui, _| item().show(ui));
            ui.allocate_exact_size(size, Sense::hover());
            return;
        }
        let shown = item().show(ui);
        crate::widgets::register_response("sectionMenu:solo", shown.response.interact_rect, &shown.response);
        if let Some(solo) = shown.events.committed().copied().filter(|on| ui.is_enabled() && *on != current) {
            // The existing command also keeps the last open section. A local bool assignment is not equivalent.
            if let Err(e) = app.run("view.soloSections", json!({"on": solo})) {
                app.toast(ui.ctx(), e);
            }
            menu.request_close();
        }
    });
    if open {
        body(app, ui, d);
    }
    divider(ui);
}

// ------------------------------------------------------------------------------ HDR

/// The Light panel's HDR settings while HDR editing is on (the switch itself is the HDR button
/// next to B&W): Visualize HDR range and the headroom limit. They slide open and shut with the
/// histogram's change of layout; another photo shows its own at once.
pub(super) fn hdr_row(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings, id: PhotoId) {
    super::hdr_flow::drawer(ui, egui::Id::unique(("hdrSettings", id)), d.hdr.enabled, |ui| hdr_settings(app, ui, d));
}

fn hdr_settings(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    egui::Frame::NONE.inner_margin(panel_row(ui)).show(ui, |ui| {
        use craft::behavior::Proposal;
        use craft::ui::choice::Checkbox;
        use craft::ui::contract::{Bind, Props as _, Show as _, Sizing};

        let current = app.ui.hdr_visualize;
        let help = "Grey below SDR white; yellow, orange, red, magenta up to 1, 2, 3 and over 3 stops above it";
        let checkbox = || {
            // This is a global app preference, not a photo develop value. No per-photo copy is kept.
            Checkbox::new(Bind::given(current))
                .id_salt("hdr-visualize")
                .label(crate::i18n::tr("Visualize HDR"))
                .tooltip(crate::i18n::tr(help))
                .sizing(Sizing::FillWidth)
        };
        if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
            // The animated parent still receives geometry, but speculative passes must not mount or activate the control.
            let child = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
            let size = checkbox().measure_in(&child, Proposal::Ideal);
            ui.allocate_exact_size(size, egui::Sense::hover());
            return;
        }
        let shown = checkbox().show(ui);
        crate::widgets::register_response("check:hdrVisualize", shown.response.interact_rect, &shown.response);
        if let Some(on) = shown.events.committed().copied().filter(|on| ui.is_enabled() && *on != current) {
            app.ui.hdr_visualize = on;
        }
    });
    control(app, ui, d, "hdr.maxEv", true);
}

/// Quick Develop (grid with several photos selected): relative steps applied to every selected
/// photo from its own value.
pub(super) fn quick_develop(app: &mut LightcraftApp, ui: &mut egui::Ui, n: usize) {
    use std::hash::{Hash as _, Hasher as _};
    // This one workflow needs the old bordered rectangular atom face, not the SDK's
    // square ghost IconButton. Only that face/measurement is local; the supported
    // component lifecycle owns input, focus, cancellation and accessibility.
    mod quick_arrow {
        use craft::behavior::Metrics;
        use craft::theme::{State, Stateful, States};
        use craft::ui::contract::{Common, Component, Cx, MeasureCx, PaintUi, Props as _, Role, Show as _, Styled as _};
        use craft::ui::primitives::{Glyph, IconSpec};
        use craft::ui::style::{ComponentStyle, FocusLook, StyleColor, StyleCx, UiTokens};
        use egui::{Color32, Painter, Rect, Response, Stroke, Ui, Vec2, vec2};

        use crate::icons::Icon;

        #[derive(Clone, Debug, PartialEq, ComponentStyle)]
        struct ArrowStyle {
            #[style(focus)]
            focus: FocusLook,
            #[style(metrics)]
            metrics: Metrics,
            glyph: Stateful<StyleColor>,
        }

        #[derive(craft::ui::contract::MemoProps)]
        struct ArrowGlyph(Icon);
        impl Glyph for ArrowGlyph {
            fn paint(&self, painter: &Painter, _: &UiTokens, rect: Rect, color: Color32, _: bool) {
                crate::icons::paint(painter, rect, self.0, color);
            }
        }

        #[derive(Component)]
        struct QuickArrow {
            #[common]
            common: Common,
            #[style_key]
            focus: Color32,
            #[style_key]
            ink: [Color32; 4],
            widgets: egui::style::Widgets,
            padding: egui::Margin,
            framed: bool,
            gap: f32,
            size: Vec2,
            opacity: f32,
            glyph: ArrowGlyph,
        }

        impl Component for QuickArrow {
            const ROLE: Role = Role::BUTTON;
            const OVERLAYS: bool = false;
            const PARTS: bool = false;
            const SHOWS_LABEL: bool = false;
            type Style = ArrowStyle;
            type Output = Response;

            fn style(cx: &StyleCx<'_>, key: QuickArrowStyleKey) -> ArrowStyle {
                let [rest, hover, pressed, disabled] = key.ink.map(|c| cx.color(craft::theme::Rgba::from(c)));
                ArrowStyle {
                    focus: FocusLook::new(Stroke::new(2.0, key.focus), -2.0),
                    metrics: Metrics::new(),
                    glyph: Stateful::new(rest).off(States::new(rest, hover, pressed, disabled)),
                }
            }
            fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
                self.size
            }
            fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
                let visual = match cx.state().state {
                    State::Rest => &self.widgets.inactive,
                    State::Hover => &self.widgets.hovered,
                    State::Pressed => &self.widgets.active,
                    State::Disabled => &self.widgets.noninteractive,
                };
                if self.framed {
                    // Match egui's native button frame, including state-dependent stroke,
                    // corners and expansion without moving the measured layout rectangle.
                    let mut frame = egui::Frame {
                        fill: visual.weak_bg_fill,
                        corner_radius: visual.corner_radius,
                        inner_margin: self.padding,
                        ..Default::default()
                    }
                    .apply_stroke_and_expansion_without_layout_shift(visual.bg_stroke, visual.expansion);
                    frame.fill = frame.fill.gamma_multiply(self.opacity);
                    frame.stroke.color = frame.stroke.color.gamma_multiply(self.opacity);
                    ui.reserve_slot(cx.visible).extend(&cx.response.ctx, vec![frame.paint(cx.rect - frame.total_margin())]);
                }
                // The original arrow_button has an empty text atom followed by the 16 pt
                // vector. Keep its native icon gap/offset rather than silently recentering it.
                let icon_rect = Rect::from_center_size(cx.rect.center() + vec2(self.gap / 2.0, 0.0), Vec2::splat(16.0));
                ui.draw().icon(icon_rect, &IconSpec::glyph(&self.glyph).color(cx.resolve(&cx.style.glyph)));
            }
            fn finish(self, cx: Cx<'_, Self>) -> Response {
                cx.response.clone()
            }
        }

        pub(super) fn show(ui: &mut Ui, owner: u64, control: &str, direction: &str, icon: Icon, label: String) -> bool {
            let widgets = ui.visuals().widgets.clone();
            let ink = [
                widgets.inactive.fg_stroke.color,
                widgets.hovered.fg_stroke.color,
                widgets.active.fg_stroke.color,
                widgets.noninteractive.fg_stroke.color,
            ];
            let framed = ui.visuals().button_frame;
            let padding = if framed { ui.spacing().button_padding.into() } else { egui::Margin::ZERO };
            let gap = ui.spacing().icon_spacing;
            let font = ui.style().override_font_id.clone().unwrap_or_else(|| egui::TextStyle::Body.resolve(ui.style()));
            let empty_text = ui.painter().layout_no_wrap(String::new(), font, ui.visuals().text_color()).size();
            let size = (vec2(empty_text.x + gap + 16.0, empty_text.y.max(16.0)) + padding.sum()).max(vec2(0.0, ui.spacing().interact_size.y));
            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            // `measure::run` may wrap an otherwise ordinary Ui. The installed SDK's
            // press lifecycle tests Ui sizing, so a dispatch-only guard after show_at
            // is too late: that measured press can survive to a real release. Keep
            // the identical layout allocation, but create no control/lifecycle here.
            if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
                return false;
            }
            let response = QuickArrow {
                common: Common::new(),
                focus: crate::theme::Tokens::get(ui.ctx()).focus,
                ink,
                widgets,
                padding,
                framed,
                gap,
                size,
                opacity: ui.opacity(),
                glyph: ArrowGlyph(icon),
            }
            .id_salt(("quick-develop-arrow", owner, control, direction))
            .label(label.clone())
            .tooltip(label)
            .show_at(ui, rect);
            crate::widgets::register_response(format!("button:quick-{control}-{direction}"), rect, &response);
            craft::ui::contract::clicked(&response)
        }
    }

    // Hash the target context once per draw, not once per arrow. Ordinary edits and
    // Undo/Redo keep it stable; library/active/selection/view handoffs get a new owner.
    let mut context = std::collections::hash_map::DefaultHasher::new();
    (app.session.library_generation(), std::mem::discriminant(&app.ui.view), app.session.active(), &app.session.selection.ids).hash(&mut context);
    let owner = context.finish();
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.section)).show(ui, |ui| {
        ui.label(
            egui::RichText::new(crate::i18n::tr_format!("Quick Develop · {n} photos", n = n))
                .font(Tokens::role(ui, TypeRole::Body))
                .color(t.text_label),
        );
        ui.add_space(gap.row);
        let rows: [(&str, &str, f64, f64); 9] = [
            ("Exposure", "light.exposure", 1.0 / 3.0, 1.0),
            ("Contrast", "light.contrast", 5.0, 20.0),
            ("Highlights", "light.highlights", 5.0, 20.0),
            ("Shadows", "light.shadows", 5.0, 20.0),
            ("Whites", "light.whites", 5.0, 20.0),
            ("Blacks", "light.blacks", 5.0, 20.0),
            ("Clarity", "effects.clarity", 5.0, 20.0),
            ("Vibrance", "color.vibrance", 5.0, 20.0),
            ("Temp", "wb.temp", 100.0, 500.0),
        ];
        egui::Grid::new("quick-develop").num_columns(5).spacing([gap.inline, gap.row]).show(ui, |ui| {
            for (label, ctl, small, big) in rows {
                ui.label(egui::RichText::new(crate::i18n::tr(label)).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
                // Keep the existing automation ids while drawing all step arrows as vectors.
                for (txt, icon, d) in [
                    ("◀◀", Icon::ChevronDoubleLeft, -big),
                    ("◀", Icon::ChevronLeft, -small),
                    ("▶", Icon::ChevronRight, small),
                    ("▶▶", Icon::ChevronDoubleRight, big),
                ] {
                    let tooltip = crate::i18n::tr_format!("{label} {d:+} on every selected photo", d = d, label = crate::i18n::tr(label));
                    let clicked = { quick_arrow::show(ui, owner, ctl, txt, icon, tooltip) };
                    if clicked && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                        let _ = app.run("develop.quickAdjust", json!({"control": ctl, "delta": d}));
                    }
                }
                ui.end_row();
            }
        });
    });
}

/// The preview-only notice's Reload from Disk: re-read the photo's file (a raw a newer version can
/// decode, whose drive was offline when the library opened) in the background; a toast says what
/// came of it once it's done (`crate::reload`).
pub(crate) fn reload_preview_only(app: &mut LightcraftApp, ctx: &egui::Context, id: PhotoId) {
    match app.run("photo.reload", json!({"ids": [id.0]})) {
        Err(e) => crate::reload::report_error(app, ctx, e),
        Ok(r) if r["background"] == true => {}
        // No file was scheduled. The background callback reports individual file errors.
        Ok(_) if app.session.catalog.photo(id).is_some_and(|p| p.preview_only.is_none()) => {
            app.toast(ctx, crate::i18n::tr("This raw is now developed from its raw data"));
        }
        Ok(_) => {
            let damaged =
                app.session.catalog.photo(id).is_some_and(|p| p.preview_only.as_deref().is_some_and(lightcraft_engine::files::preview_only_damaged));
            app.toast(ctx, crate::reload::still_preview_only_text(damaged));
        }
    }
}

/// The preview-only notice of a panel (`key`: edit, info) for photo `id`, shown from `reason`, and what its
/// buttons do. It offers submitting a sample file only where one could help: an unsupported variant
/// whose original is known to be there, asked of the availability cache without waiting on the file
/// (`lightcraft_engine::files::raw_sample_offered`); the link appears once the worker has found it.
pub(crate) fn preview_only_panel_notice(app: &mut LightcraftApp, ui: &mut egui::Ui, key: &str, id: PhotoId, reason: &str) {
    let availability = &app.session.media.availability;
    let sample = app.session.catalog.photo(id).is_some_and(|p| lightcraft_engine::files::raw_sample_offered(reason, &p.source, availability));
    let clicks = crate::widgets::preview_only_notice(ui, key, reason, sample);
    if clicks.sample
        && let Err(e) = crate::links::open(app, lightcraft_engine::files::RAW_SAMPLE_URL)
    {
        app.toast(ui.ctx(), e);
    }
    if clicks.reload {
        reload_preview_only(app, ui.ctx(), id);
    }
}

/// Which of the Edit header's buttons were clicked.
#[derive(Default)]
pub(super) struct HeaderClicks {
    pub(super) auto: bool,
    pub(super) fix: bool,
    pub(super) bw: bool,
    pub(super) hdr: bool,
    pub(super) reset: bool,
}

/// The Edit header's buttons: Auto, B&W and HDR on the left, Reset on the right. A button that doesn't fit on the
/// row starts the next one (long translations in a narrow panel, such as German *Zurücksetzen* beside HDR), so none
/// covers another. Auto Fix uses the space beside Reset when Reset wraps and the two fit together.
pub(super) fn header_buttons(ui: &mut egui::Ui, bw: bool, hdr: bool, reset_tip: &str, fixing: bool) -> HeaderClicks {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let between = gap.item;
    let mut clicks = HeaderClicks::default();
    let avail = ui.available_width();
    let left = [("auto", "Auto", false), ("bw", "B&W", bw), ("hdr", "HDR", hdr)];
    // rows of `left` indices, filled greedily; `used` is the width taken on the current (last) row
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut row: Vec<usize> = Vec::new();
    let mut used = 0.0;
    for (i, (_, label, _)) in left.iter().enumerate() {
        let w = crate::widgets::text_button_size(ui, label);
        if row.is_empty() {
            used = w;
        } else if used + between + w > avail {
            rows.push(std::mem::take(&mut row));
            used = w;
        } else {
            used += between + w;
        }
        row.push(i);
    }
    rows.push(row);
    let reset_width = crate::widgets::text_button_size(ui, "Reset");
    let reset_on_last = used + between + reset_width <= avail;
    let fix = crate::button::Button::new("Auto Fix")
        .icon(Icon::Wand)
        .small()
        .busy(fixing)
        .widget("button:fix")
        .tooltip("Correct light and colour cast in one step");
    let share_reset = !reset_on_last && fix.desired_size(ui).x + between + reset_width <= avail;
    let reset = |ui: &mut egui::Ui, clicks: &mut HeaderClicks| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            clicks.reset = crate::widgets::text_button_quiet(ui, "reset", crate::i18n::tr("Reset"), false).on_hover_text(reset_tip).clicked();
        });
    };
    let last = rows.len() - 1;
    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            ui.add_space(gap.row);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = between;
            // Match widths when the longest translated label fits every slot. Otherwise
            // keep natural widths so short labels can give the longest one room.
            let room = if r == last && reset_on_last { avail - reset_width - between } else { avail };
            let slot = ((room + between) / row.len() as f32 - between).floor();
            let equal = row.iter().all(|&i| crate::widgets::text_button_size(ui, left[i].1) <= slot);
            for &i in row {
                let (id, label, active) = left[i];
                let label = crate::i18n::tr(label);
                let resp = if equal {
                    crate::widgets::text_button_wide(ui, id, label, active, slot)
                } else {
                    crate::widgets::text_button(ui, id, label, active)
                };
                let help = match id {
                    "auto" => "Adjust light and color for each selected photo. White balance stays unchanged.",
                    "bw" => "Toggle black and white. The selected profile stays active.",
                    _ => "Edit in HDR: highlights above SDR white, for HDR exports and displays",
                };
                let clicked = resp.on_hover_text(crate::i18n::tr(help)).clicked();
                match id {
                    "auto" => clicks.auto = clicked,
                    "bw" => clicks.bw = clicked,
                    _ => clicks.hdr = clicked,
                }
            }
            if r == last && reset_on_last {
                reset(ui, &mut clicks);
            }
        });
    }
    ui.add_space(gap.row);
    if share_reset {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = between;
            clicks.fix = fix.min_width((avail - reset_width - between).floor()).show(ui).clicked();
            reset(ui, &mut clicks);
        });
    } else {
        if !reset_on_last {
            ui.horizontal(|ui| reset(ui, &mut clicks));
            ui.add_space(gap.row);
        }
        clicks.fix = fix.min_width(avail).show(ui).clicked();
    }
    clicks
}

/// The Reset button's tooltip with the reset shortcut as this platform writes it (issue #1751).
pub(super) fn reset_tip(keymap: &crate::shortcuts::Keymap, mac: bool) -> String {
    let base = crate::i18n::tr("Reset all edits");
    match crate::shortcuts::shortcut_of(keymap, "develop.reset") {
        Some(sc) => format!("{base} ({})", crate::menubar::shortcut_text(sc, mac)),
        None => base.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B&W toggles the treatment even when the profile itself keeps the photo monochrome.
    #[test]
    fn edit_header_bw_help_explains_that_the_profile_stays_active() {
        use std::time::Duration;

        let timeout = Duration::from_secs(20);
        for (id, bw) in [("lc.mono", false), ("lc.bw.mono-rich", true), ("lc.color", false), ("lc.color", true)] {
            let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
            let mut h = crate::headless::Headless::new(app, [1180.0, 800.0], 1.0);
            h.app.run("develop.profile", json!({"id": id})).unwrap();
            h.app.run("develop.treatment", json!({"bw": bw})).unwrap();
            let setup = h.request("ui.set", json!({"view": "detail", "right": "edit"}), timeout);
            assert_eq!(setup["ok"], true, "{setup}");
            let hover = h.request("ui.hoverWidget", json!({"id": "button:bw"}), timeout);
            assert_eq!(hover["ok"], true, "{hover}");
            assert!(h.step_until(timeout, |h| h.painted_text().iter().any(|t| t.contains("selected profile"))), "{id}, bw={bw}");
            assert!(!h.painted_text().iter().any(|t| t.contains("Restore color")), "{id}, bw={bw}");
        }
    }

    /// The Edit header's buttons never cover each other or run past the panel, in any language: a button that doesn't
    /// fit starts the next row, and Reset stays right-aligned. Before, Reset covered HDR in 11 of the 18 languages at
    /// the default 222 pt (German *Zurücksetzen* among them) and in all but the two Chinese ones at some width. 200 pt
    /// is about the narrowest panel (`RIGHT_WIDTH.min` less the margins).
    #[test]
    fn edit_header_buttons_do_not_overlap_in_any_language() {
        use crate::i18n::Locale;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let mut wrapped = Vec::new();
        for &locale in Locale::ALL {
            crate::i18n::set_language(locale);
            for width in [200.0, 222.0, 260.0, 400.0] {
                let mut rects = Vec::new();
                for frame in 0..2 {
                    let raw = crate::headless::HeadlessView::raw_input(vec2(width, 200.0), 1.0, frame as f64 / 60.0, vec![]);
                    let mut out = ctx.run_ui(raw, |ui| {
                        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                            header_buttons(ui, false, false, "", false);
                        });
                    });
                    out.textures_delta.clear();
                    rects = crate::widgets::take_registry(&ctx);
                }
                let get = |id: &str| rects.iter().find(|(i, _)| i == id).map(|(_, r)| *r).unwrap();
                let buttons = ["button:auto", "button:bw", "button:hdr", "button:reset"].map(get);
                let fix = get("button:fix");
                assert!(fix.right() <= width + 0.5, "{locale:?} {width}: Auto Fix past the edge: {fix:?}");
                for (i, a) in buttons.iter().enumerate() {
                    assert!(!a.intersects(fix.shrink(0.5)), "{locale:?} {width}: {a:?} overlaps Auto Fix {fix:?}");
                    assert!(a.right() <= width + 0.5, "{locale:?} {width}: button {i} past the edge: {a:?}");
                    for b in &buttons[i + 1..] {
                        assert!(!a.intersects(b.shrink(0.5)), "{locale:?} {width}: {a:?} overlaps {b:?}");
                    }
                }
                let [_, _, hdr, reset] = buttons;
                assert!((reset.right() - width).abs() < 0.5, "{locale:?} {width}: Reset stays right-aligned: {reset:?}");
                if reset.top() > hdr.top() {
                    if locale == Locale::En && width == 200.0 {
                        assert!((reset.center().y - fix.center().y).abs() < 1.0, "avoid a row with only Reset when both fit");
                    }
                    wrapped.push((locale, width));
                }
            }
        }
        crate::i18n::set_language(Locale::En);
        assert!(wrapped.contains(&(Locale::De, 222.0)), "German wraps in the default panel: {wrapped:?}");
        // English keeps its single row from the default width up
        assert!(!wrapped.iter().any(|&(l, w)| l == Locale::En && w >= 222.0), "{wrapped:?}");
    }

    /// The SDK `Begin` and `Set` events return the begin's error, both when the begin installed its interaction
    /// before failing (the drag owns it, so its release or cancel ends it, and a `Set` applies and ends at once) and
    /// when the engine rejected it.
    #[test]
    fn an_sdk_begin_that_errs_returns_the_error_to_the_caller() {
        use craft::behavior::{CancelReason, Mixed};
        use lightcraft_catalog::{Op, Photo, PhotoId, Source, fault};
        use std::sync::atomic::{AtomicBool, Ordering};

        for ending in ["release", "cancel", "set"] {
            let dir = tempfile::tempdir().unwrap();
            let library_dir = dir.path().canonicalize().unwrap().join("library");
            fault::write_on_caller(&library_dir, true);
            let mut session = lightcraft_engine::Session::new();
            session.open_library(&library_dir, false).unwrap();
            let photo = Photo::new(PhotoId(1), Source::File { path: "photo.jpg".into() }, "photo.jpg", "JPEG", 100, 80, "2026-10-12");
            session.commit("Import", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            session.persist().unwrap();
            let mut app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
            app.run("library.select", json!({"ids": [1]})).expect("select the photo");
            // beginning another interaction commits this one, which queues a log entry
            app.run("develop.beginInteraction", json!({"label": "Client edit"})).expect("the client's interaction");
            app.run("develop.set", json!({"control": "light.contrast", "value": 25.0})).expect("the client's edit");
            let client = app.session.interaction_serial().expect("the client's serial");
            let ctx = egui::Context::default();
            let key = egui::Id::unique("sdk-begin-error");
            let spec = controls::find("light.exposure").expect("the Exposure control");
            let gesture = GestureId::new(1);
            let mut set = |app: &mut LightcraftApp, v: f64, serial: u64| {
                app.run("develop.set", json!({"control": "light.exposure", "value": v, "interaction": serial})).map(|_| ())
            };
            let event = if ending == "set" {
                EditEvent::set(Mixed::Same(0.0), 1.5, spec.label.into(), None)
            } else {
                EditEvent::begin(gesture, Mixed::Same(0.0), spec.label.into(), None)
            };
            // only the first write fails, so the error returned can only be the begin's
            let failed = AtomicBool::new(false);
            fault::install(
                &library_dir,
                std::sync::Arc::new(move |_| if failed.swap(true, Ordering::SeqCst) { Ok(()) } else { Err(std::io::Error::other("disk full")) }),
            );
            let began = apply_sdk_slider_event(&mut app, &ctx, key, spec, &event, &mut set);
            fault::remove(&library_dir);
            fault::write_on_caller(&library_dir, false);
            let error = began.expect_err(ending);
            assert!(error.contains("disk full"), "{ending}: {error}");
            assert_ne!(app.session.interaction_serial(), Some(client), "{ending}: the begin replaced the client's interaction");
            if ending != "set" {
                let drag = ctx.data(|data| data.get_temp::<SdkSliderDrag>(key)).expect(ending);
                assert!(drag.is_live(&app), "{ending}: the gesture owns the interaction");
                let update = EditEvent::update(gesture, 1.5);
                apply_sdk_slider_event(&mut app, &ctx, key, spec, &update, &mut set).expect(ending);
                let last = if ending == "cancel" {
                    EditEvent::cancel(gesture, CancelReason::Escape, Some(Mixed::Same(0.0)))
                } else {
                    EditEvent::commit(gesture, Mixed::Same(0.0), 1.5)
                };
                apply_sdk_slider_event(&mut app, &ctx, key, spec, &last, &mut set).expect(ending);
            }
            let photo = app.session.active().expect("an active photo");
            let exposure = controls::get(&app.session.develop_of(photo).unwrap_or_default(), spec.id).unwrap_or(spec.default);
            assert_eq!(exposure, if ending == "cancel" { 0.0 } else { 1.5 }, "{ending}");
            assert!(app.session.interaction.is_none(), "{ending}: no interaction is left open");
            assert!(ctx.data(|data| data.get_temp::<SdkSliderDrag>(key)).is_none(), "{ending}: the gesture is over");
            assert!(app.ui.dragging_control.is_none() && app.ui.dragging_interaction.is_none(), "{ending}");
        }

        // a begin the engine rejects installs nothing: its error comes back and there is nothing to own
        for ending in ["begin", "set"] {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
            let photo = app.session.visible_cloned()[0];
            app.run("library.select", json!({"ids": [photo.0]})).expect("select the photo");
            let ctx = egui::Context::default();
            let key = egui::Id::unique("sdk-begin-error");
            let mut spec = *controls::find("light.exposure").expect("the Exposure control");
            // The engine rejects this reserved history label before it begins anything.
            spec.label = lightcraft_catalog::IMPORT_STEP;
            let event = if ending == "set" {
                EditEvent::set(Mixed::Same(0.0), 1.5, spec.label.into(), None)
            } else {
                EditEvent::begin(GestureId::new(1), Mixed::Same(0.0), spec.label.into(), None)
            };
            let began = apply_sdk_slider_event(&mut app, &ctx, key, &spec, &event, |_, _, _| Ok(()));
            assert!(began.is_err(), "{ending}: {began:?}");
            assert!(app.session.interaction.is_none(), "{ending}");
            assert!(ctx.data(|data| data.get_temp::<SdkSliderDrag>(key)).is_none(), "{ending}");
            assert!(app.ui.dragging_control.is_none() && app.ui.dragging_interaction.is_none(), "{ending}");
        }
    }
}

#[cfg(test)]
#[path = "quick_develop_flow_tests.rs"]
mod quick_develop_flow_tests;

#[cfg(test)]
#[path = "hdr_visualize_flow_tests.rs"]
mod hdr_visualize_flow_tests;

#[cfg(test)]
#[path = "section_solo_flow_tests.rs"]
mod section_solo_flow_tests;
