//! The scopes under the Edit panel's histogram (Window ▸ Vectorscope, Waveform), or in dock panels of their own.
//!
//! Any number of scopes can be on at once ([`crate::state::ScopeStack`]). A scope is under the histogram until it
//! is moved to a dock panel (`view.scopePlace`, or its settings menu); the dock workspace alone records its place
//! ([`crate::docking`]). Under the histogram one is drawn as it is, two or more as tabs of a strip over the plot
//! of the one in front. Only the plots that are drawn are measured, so a scope behind a tab costs nothing, and it
//! keeps its last plot to show at once when it comes forward.
//!
//! Unless the workspace is locked, a scope's tab can be dragged off the strip to a dock spot or a floating window
//! ([`crate::docking::ScopeDrag`]), and a scope's dock panel dragged back onto the strip or the histogram
//! ([`take_panels`]; Ctrl or Cmd at the release leaves it to the dock, which floats it). Both run `view.scopePlace`,
//! and a cancelled drag changes nothing.
//!
//! Every scope measures one small render of the photo ([`Slot::Scopes`], kept as
//! [`crate::render::ScopeFrame`]) in the colour space the user chose ([`crate::state::UiState::scope_space`],
//! sRGB unless set; each scope's settings menu), requested only while a scope is on. A measurement is
//! only ever drawn against its own space's graticule. Each kind draws itself
//! in its own module; a further scope joins as a [`Scope`] variant, a module here and
//! a measurement in `lightcraft_raster::scope`, reading the same frame.
//!
//! A plot measures the whole photo, or only an area the user selected ([`area`], shared by both scopes and kept
//! in photo coordinates). The plot keeps the last measurement while one of a new area is made.
//!
//! Hovering the photo marks the colour under the pointer on the scope, and the pixel readout under
//! the histogram ([`crate::panels::pixel_values`]) writes it out: both read it from the scopes'
//! frame at the same place in the cropped photo. The readout goes through [`hovered_color`], the scope's marker
//! through `marker`, which also applies the selected area (no marker outside it) and reads the colour with
//! `color_at` itself.

use craft::behavior::dock::Layout;
use craft::theme::TypeRole;
use craft::ui::contract::{DropMark, DropOperation, DropTarget, DropZone, ListDrag};
use craft::ui::docking::{DragUnit, GroupDrag, PanelDrag, PanelKey};
use craft::ui::runtime::drag;
use egui::{Pos2, Rect};
use lightcraft_catalog::PhotoId;

use crate::LightcraftApp;
use crate::docking::{Panel, ScopeDrag, ScopePlace, dragged_scopes};
use crate::render::{ScopeFrame, ScopeMeasurement, Slot};
use crate::state::{BeforeAfter, RightPanel, Scope};
use crate::theme::Tokens;

pub(super) mod area;
mod vectorscope;
mod waveform;

/// One scope the user can show: the table [`SCOPES`] drives the Window menu's check marks and the histogram's
/// right-click menu, so the two cannot drift. A further scope adds one row here.
pub(crate) struct ScopeRow {
    pub scope: Scope,
    /// The toggling command (it takes no params to toggle).
    pub command: &'static str,
    /// The English label, also the key of its translation.
    pub label: &'static str,
    /// The automation id of its row in the histogram's menu.
    pub widget: &'static str,
    /// What the menu announces after the scope is shown, and after it is hidden.
    pub shown_message: &'static str,
    pub hidden_message: &'static str,
    /// What the tabs announce when this scope comes to the front.
    pub front_message: &'static str,
    /// The automation id of its tab.
    pub tab_widget: &'static str,
}

pub(crate) const SCOPES: [ScopeRow; 2] = [
    ScopeRow {
        scope: Scope::Vectorscope,
        command: "view.vectorscope",
        label: "Vectorscope",
        widget: "histogramMenu:vectorscope",
        shown_message: "Vectorscope shown",
        hidden_message: "Vectorscope hidden",
        front_message: "Vectorscope in front",
        tab_widget: "scopeTab:vectorscope",
    },
    ScopeRow {
        scope: Scope::Waveform,
        command: "view.waveform",
        label: "Waveform",
        widget: "histogramMenu:waveform",
        shown_message: "Waveform shown",
        hidden_message: "Waveform hidden",
        front_message: "Waveform in front",
        tab_widget: "scopeTab:waveform",
    },
];

/// Whether `scope` is on (a tab under the histogram, or the one plot).
pub(crate) fn shown(ui: &crate::state::UiState, scope: Scope) -> bool {
    ui.scopes.is_on(scope)
}

fn row_of(scope: Scope) -> &'static ScopeRow {
    // (SCOPES has a row per scope)
    SCOPES.iter().find(|row| row.scope == scope).unwrap_or(&SCOPES[0])
}

/// The English label of `scope`, the key of its translation.
pub(crate) fn label_of(scope: Scope) -> &'static str {
    row_of(scope).label
}

/// Whether the toggling command `command` of a scope has its scope shown, `None` for any other command.
pub(crate) fn command_checked(ui: &crate::state::UiState, command: &str) -> Option<bool> {
    SCOPES.iter().find(|row| row.command == command).map(|row| shown(ui, row.scope))
}

/// How a scope's plot is sized: under the histogram, or in a dock panel with `height` points for it.
#[derive(Clone, Copy)]
pub(super) enum Mode {
    Strip,
    Docked { height: f32 },
}

/// Whether `scope` has a dock place: a panel in the layout, or a recorded place to reopen it at.
pub(crate) fn placed(app: &LightcraftApp, scope: Scope) -> bool {
    app.ui.docking.as_ref().is_some_and(|workspace| crate::docking::has_place(workspace, Panel::of_scope(scope)))
}

/// The scopes under the histogram, in the order they were turned on.
pub(crate) fn strip(app: &LightcraftApp) -> Vec<Scope> {
    app.ui.scopes.on().iter().copied().filter(|&scope| !placed(app, scope)).collect()
}

/// The scope in front under the histogram, if one is there.
pub(crate) fn strip_front(app: &LightcraftApp) -> Option<Scope> {
    let strip = strip(app);
    app.ui.scopes.front().filter(|front| strip.contains(front)).or_else(|| strip.last().copied())
}

/// The scopes that are on and showing in dock panels.
pub(crate) fn docked_exposed(app: &LightcraftApp) -> Vec<Scope> {
    if app.ui.docking.is_none() {
        return Vec::new();
    }
    app.ui.scopes.on().iter().copied().filter(|&scope| crate::docking::drawn_exposed(app, Panel::of_scope(scope))).collect()
}

/// The strip's front while the Tools panel shows Edit, where it is drawn.
fn strip_drawn(app: &LightcraftApp) -> Option<Scope> {
    strip_front(app).filter(|_| app.ui.right == RightPanel::Edit && crate::docking::drawn_exposed(app, Panel::Tools))
}

/// The scopes drawn now, the ones to measure.
pub(crate) fn drawn(app: &LightcraftApp) -> Vec<Scope> {
    if app.ui.fullscreen {
        return Vec::new();
    }
    strip_drawn(app).into_iter().chain(docked_exposed(app)).collect()
}

/// The one drawn scope that has the selected area's controls, so their ids and automation names stay unique.
fn controls_owner(app: &LightcraftApp) -> Option<Scope> {
    strip_drawn(app).or_else(|| docked_exposed(app).first().copied())
}

/// Whether there is somewhere for the selected area's controls to stay open.
pub(crate) fn area_available(app: &LightcraftApp) -> bool {
    controls_owner(app).is_some() || app.ui.right == RightPanel::Edit && strip_front(app).is_some()
}

/// The room around the tab strip, which is part of the scope card: its left and right are the card title's inset
/// (`left + 12`), above and below the tabs.
const TABS_INSET: i8 = 12;
const TABS_TOP: i8 = 6;
const TABS_BOTTOM: i8 = 2;

/// The long edge of the render the scopes measure, in pixels: enough for a smooth plot and a
/// point under the pointer that follows the photo's detail, small enough to keep up with a drag.
pub const EDGE: usize = 512;

/// Below the photo on screen (the loupe's own render) and the histograms' renders.
const PRIORITY: u32 = 80;

/// Ask for the scopes' frame of `id` while anything reads it: a scope is on, or the pixel
/// readout is on and the pointer is over the photo or a point is pinned on it (only then: the readout alone costs
/// no render while the pointer is elsewhere). Only the pass that draws for real asks.
pub(crate) fn request_frame(app: &mut LightcraftApp, ui: &egui::Ui, id: PhotoId) {
    // the Lab histogram, drawn just above, has asked for this same frame already
    if app.ui.histogram && app.ui.histogram_mode == crate::state::HistogramMode::Lab {
        return;
    }
    let read = || hovered_point(app, ui.ctx()).is_some() || !crate::pixel_pins::of(app, id).is_empty();
    let needed = !strip(app).is_empty() || (app.ui.pixel_values && read());
    if needed && crate::panels::detail::host::live(ui) {
        request(app, id);
    }
}

/// Draw the scopes under the histogram for photo `id`: nothing when none is there, the plot of the one that is, and
/// with several a strip of tabs (in the order they were turned on) over the plot of the one in front. A polite live
/// region says which one is in front.
pub(crate) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let Some(front) = strip_front(app) else { return };
    if strip(app).len() > 1 {
        tabs(app, ui, front);
    }
    // a tab may have brought another scope forward in this pass
    let Some(front) = strip_front(app) else { return };
    // what a screen reader says when another scope comes forward, also when hiding one leaves a single scope: a polite
    // live region whose text is the scope in front
    let says = ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover());
    says.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, crate::i18n::tr(row_of(front).front_message)));
    crate::widgets::announce_live(&says);
    announce_space(ui, app.ui.scope_space);
    plot(app, ui, id, front, Mode::Strip);
    if controls_owner(app) == Some(front) {
        area::controls(app, ui, id, row_of(front).command);
    }
}

fn plot(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, scope: Scope, mode: Mode) {
    match scope {
        Scope::Vectorscope => vectorscope::show(app, ui, id, mode),
        Scope::Waveform => waveform::show(app, ui, id, mode),
    }
}

/// Draw `scope` in its dock panel: the plot grows with the panel, over the area's controls when it has them. It
/// measures the active photo in every view and Tools mode.
pub(crate) fn show_docked(app: &mut LightcraftApp, ui: &mut egui::Ui, scope: Scope) {
    let t = Tokens::get(ui.ctx());
    let rect = ui.max_rect();
    let Some(id) = app.session.active() else {
        ui.allocate_rect(rect, egui::Sense::hover());
        super::empty_message(ui, rect, "Nothing to measure", "Select a photo");
        return;
    };
    if crate::panels::detail::host::live(ui) {
        request(app, id);
    }
    ui.painter().rect_filled(rect, 0.0, t.field);
    let room = ui.available_height();
    // the controls' height, as they were last drawn, comes off the plot's
    let key = egui::Id::unique(("lc-scope-docked-controls", scope));
    let controls = ui.data(|d| d.get_temp::<f32>(key)).unwrap_or(0.0);
    egui::ScrollArea::vertical().id_salt(("scope-docked", scope)).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let owner = controls_owner(app) == Some(scope);
        if owner {
            announce_space(ui, app.ui.scope_space);
        }
        plot(app, ui, id, scope, Mode::Docked { height: room - controls });
        let top = ui.cursor().top();
        if owner {
            area::controls(app, ui, id, row_of(scope).command);
        }
        let height = ui.cursor().top() - top;
        if crate::panels::detail::host::live(ui) && (height - controls).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(key, height));
            ui.ctx().request_repaint();
        }
    });
}

/// The settings menus' rows that move `scope` from `current` to another place; the one chosen leaves it in `picked`.
pub(super) fn place_rows(ui: &mut egui::Ui, scope: Scope, current: ScopePlace, locked: bool, picked: &mut Option<ScopePlace>) {
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::menu::MenuItem;

    craft::ui::display::Divider::horizontal().show(ui);
    let live = crate::panels::detail::host::live(ui);
    for place in [ScopePlace::Column, ScopePlace::Below, ScopePlace::Floating, ScopePlace::Histogram] {
        if place == current {
            continue;
        }
        let label = match place {
            ScopePlace::Column => crate::i18n::tr("Move to Its Own Column"),
            ScopePlace::Below => crate::i18n::tr("Move Below the Photo View"),
            ScopePlace::Floating => crate::i18n::tr("Float"),
            ScopePlace::Histogram => crate::i18n::tr("Back to the Histogram"),
            ScopePlace::Docked => continue,
        };
        let shown = MenuItem::new(label.to_owned()).id_salt(("scope-place", place.name())).enabled(!locked).show(ui);
        if live {
            crate::widgets::register_response(
                format!("scopePlace:{}:{}", Panel::of_scope(scope).id(), place.name()),
                shown.response.rect,
                &shown.response,
            );
            if shown.ran {
                *picked = Some(place);
            }
        }
    }
}

/// What a move says once done.
fn moved_message(scope: Scope, place: ScopePlace) -> &'static str {
    use crate::i18n::tr;
    match (scope, place) {
        (Scope::Vectorscope, ScopePlace::Column) => tr("Vectorscope moved to its own column"),
        (Scope::Vectorscope, ScopePlace::Below) => tr("Vectorscope moved below the photo view"),
        (Scope::Vectorscope, ScopePlace::Floating) => tr("Vectorscope floating"),
        (Scope::Vectorscope, ScopePlace::Docked) => tr("Vectorscope moved to a dock panel"),
        (Scope::Vectorscope, ScopePlace::Histogram) => tr("Vectorscope back under the histogram"),
        (Scope::Waveform, ScopePlace::Column) => tr("Waveform moved to its own column"),
        (Scope::Waveform, ScopePlace::Below) => tr("Waveform moved below the photo view"),
        (Scope::Waveform, ScopePlace::Floating) => tr("Waveform floating"),
        (Scope::Waveform, ScopePlace::Docked) => tr("Waveform moved to a dock panel"),
        (Scope::Waveform, ScopePlace::Histogram) => tr("Waveform back under the histogram"),
    }
}

/// Move `scope` as its settings menu asked.
pub(super) fn move_scope(app: &mut LightcraftApp, ui: &egui::Ui, scope: Scope, place: ScopePlace) {
    run_place(app, ui.ctx(), scope, serde_json::json!({"scope": scope, "place": place.name()}));
}

/// Run `view.scopePlace` with `params`, which move `scope`, and say where it ended up. Keyboard focus follows it to its
/// dock panel.
pub(crate) fn run_place(app: &mut LightcraftApp, ctx: &egui::Context, scope: Scope, params: serde_json::Value) {
    match place_scope(app, ctx, scope, params) {
        Ok(place) => app.toast(ctx, moved_message(scope, place)),
        Err(error) => app.toast(ctx, error),
    }
}

/// Run `view.scopePlace` with `params`, which move `scope`, without saying so: the place it ended up in.
fn place_scope(app: &mut LightcraftApp, ctx: &egui::Context, scope: Scope, params: serde_json::Value) -> Result<ScopePlace, String> {
    let result = app.run("view.scopePlace", params)?;
    let place = result["place"].as_str().and_then(ScopePlace::parse).unwrap_or(ScopePlace::Histogram);
    if place != ScopePlace::Histogram {
        app.dock_focus = Some(Panel::of_scope(scope));
        ctx.request_repaint();
    }
    Ok(place)
}

/// The strip and the histogram over it, as the place a scope's dock panel is dropped to come back.
struct StripTarget<'a> {
    layout: &'a Layout<Panel>,
    area: Rect,
}

impl StripTarget<'_> {
    fn take(&self, unit: &DragUnit<Panel>, op: DropOperation) -> Option<Vec<Scope>> {
        if !matches!(op, DropOperation::Move) {
            return None;
        }
        dragged_scopes(self.layout, unit)
    }
}

impl DropTarget<PanelDrag> for StripTarget<'_> {
    type Drop = Vec<Scope>;

    fn accept(&self, payload: &PanelDrag, _: Pos2, op: DropOperation) -> Option<Vec<Scope>> {
        let panel = Scope::ALL.into_iter().map(Panel::of_scope).find(|panel| PanelKey::of(panel) == payload.panel)?;
        self.take(&DragUnit::Panel(panel), op)
    }

    fn mark(&self, _: &Vec<Scope>) -> DropMark {
        DropMark::region(self.area)
    }
}

impl DropTarget<GroupDrag<Panel>> for StripTarget<'_> {
    type Drop = Vec<Scope>;

    fn accept(&self, payload: &GroupDrag<Panel>, _: Pos2, op: DropOperation) -> Option<Vec<Scope>> {
        self.take(&payload.unit, op)
    }

    fn mark(&self, _: &Vec<Scope>) -> DropMark {
        DropMark::region(self.area)
    }
}

/// Takes the dock panels of scopes dropped on `rect`, the histogram and the strip under it.
pub(crate) fn take_panels(app: &mut LightcraftApp, ui: &egui::Ui, rect: Rect) {
    if !crate::panels::detail::host::live(ui) || app.drawing_offscreen || !rect.is_positive() {
        return;
    }
    let area = rect.intersect(ui.clip_rect());
    app.scope_strip = Some(area);
    // Ctrl or Cmd at the release means "do not dock": the dock's own target takes it, as it did before this one
    if drag::drop_modifiers(ui.ctx()).cmd {
        return;
    }
    if app.ui.docking.as_ref().is_none_or(|workspace| workspace.locked) {
        return;
    }
    // the unit is named in the layout the dock drew, where a narrow window merges columns the saved one keeps apart
    let dropped = {
        let Some(drawn) = crate::docking::drawn_workspace(app) else { return };
        let target = StripTarget { layout: drawn.layout(), area };
        let zone = DropZone::new(ui.layer_id(), area);
        let owner = egui::Id::unique("lc-scope-strip-drop");
        drag::zone_target::<GroupDrag<Panel>, _>(ui, owner, zone, &target).or_else(|| drag::zone_target::<PanelDrag, _>(ui, owner, zone, &target))
    };
    let mut back = Vec::new();
    let mut failed = None;
    for scope in dropped.into_iter().flatten() {
        match place_scope(app, ui.ctx(), scope, serde_json::json!({"scope": scope, "place": ScopePlace::Histogram.name()})) {
            Ok(_) => back.push(scope),
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    // one drop, one toast: the app keeps a single slot, so one per scope would leave only the last
    match (failed, back.as_slice()) {
        (Some(error), _) => app.toast(ui.ctx(), error),
        (None, [scope]) => app.toast(ui.ctx(), moved_message(*scope, ScopePlace::Histogram)),
        (None, [_, _, ..]) => app.toast(ui.ctx(), crate::i18n::tr("Vectorscope and Waveform back under the histogram")),
        (None, []) => {}
    }
}

/// The tab strip of the scopes under the histogram, `front` shown. One Tab stop: arrows move the focus along the tabs, a click,
/// Space or Enter brings one forward, through `view.scopeFront` (and only in the pass that acts for real).
fn tabs(app: &mut LightcraftApp, ui: &mut egui::Ui, front: Scope) {
    use std::borrow::Cow;

    use craft::behavior::{SelectionChange, keyed};
    use craft::ui::contract::{CollectionEvent, ShowCollection as _};
    use craft::ui::tabs::{Tab, TabKind, TabStrip};

    let names: Vec<(Scope, String)> = strip(app).into_iter().map(|s| (s, crate::i18n::tr(label_of(s)).to_owned())).collect();
    let source = keyed(&names[..], |t: &(Scope, String)| t.0).with_text(|t| Cow::Borrowed(t.1.as_str()));
    // part of the scope card below: its fill and the hairline across its top (between it and what is above), the first tab
    // where the card's title starts
    let t = crate::theme::Tokens::get(ui.ctx());
    let width = ui.available_width();
    let locked = app.ui.docking.as_ref().is_some_and(|workspace| workspace.locked);
    let framed = egui::Frame::new()
        .fill(t.field)
        .inner_margin(egui::Margin { left: TABS_INSET, right: TABS_INSET, top: TABS_TOP, bottom: TABS_BOTTOM })
        .show(ui, |ui| {
            ui.set_width(width - f32::from(TABS_INSET) * 2.0);
            let tabs = TabStrip::new(crate::i18n::tr("Scopes").to_owned()).kind(TabKind::Text).shown(front).natural_height(true);
            // a tab drags out to the dock, unless the workspace is locked
            tabs.drag_payload(move |drag: &ListDrag<Scope>| (!locked).then_some(ScopeDrag(drag.grabbed)))
                .show_items(ui, &source, &mut |key, _| Tab::new(names.iter().find(|t| t.0 == *key).map_or_else(String::new, |t| t.1.clone())))
        });
    let out = framed.inner;
    let card = framed.response.rect;
    ui.painter().line_segment([card.left_top(), card.right_top()], egui::Stroke::new(1.0, t.divider));
    // SDK measurement renders the strip too: it may neither publish invisible automation targets nor run a command
    if !crate::panels::detail::host::live(ui) {
        return;
    }
    // (the strip's one response stands for each tab: the click lands on the tab's own rect)
    for (scope, rect) in &out.tab_rects {
        crate::widgets::register_response(row_of(*scope).tab_widget, *rect, &out.response.response);
    }
    let mut picked = None;
    for event in &out.response.events {
        if let CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } = event
            && let Some(scope) = keys.last()
        {
            picked = Some(*scope);
        }
    }
    if let Some(scope) = picked.filter(|s| *s != front) {
        let _ = app.run("view.scopeFront", serde_json::json!({"scope": scope}));
    }
}

/// Ask for the scopes' render of `id` as the loupe shows it: cropped, soft-proofed and with hidden
/// grading wheels hidden and without the edit the loupe's Alt preview of a Colour Mixer band leaves out, a draft
/// while a control is being dragged, in the scopes' colour space.
pub(crate) fn request(app: &mut LightcraftApp, id: PhotoId) -> Option<u64> {
    let job = job(app, id)?;
    let key = job.key;
    // a frame still being measured from before Alt changed is not taken over the one asked for now
    app.renderer.want_preview_state(Slot::Scopes, Some(key), super::detail::previews_saturated_grading(app, id));
    app.renderer.request(Slot::Scopes, job, PRIORITY);
    Some(key)
}

/// The job that makes the scopes' frame of `id`.
fn job(app: &mut LightcraftApp, id: PhotoId) -> Option<lightcraft_engine::media::RenderJob> {
    let job = app.session.render_job(id, EDGE, EDGE, false, true)?;
    let job = if app.session.interaction.is_some() { job.draft() } else { job };
    // the loupe's Alt preview of a Colour Mixer band leaves that band's edit out: the scopes measure the same photo,
    // without the preview's grey
    let overlay = super::detail::view_overlay(app, &job.settings);
    let job = if matches!(overlay, lightcraft_pipeline::Overlay::MixerBand { .. }) { job.without_overlay_edits(overlay) } else { job };
    Some(super::detail::view_edits(app, job.with_proof(app.ui.soft_proof.then_some(app.ui.proof)).with_space(app.ui.scope_space)))
}

/// The perspective correction the scopes' frame of `id` has just been rendered with, when the edit only names an automatic
/// one (as imported settings do) and the render worked it out from the photo. It is worked out again from the same pixels,
/// which the photo's cache has by now: on the desktop that finds the render's own analysis.
pub(crate) fn solved_upright(
    session: &mut lightcraft_engine::Session,
    id: PhotoId,
) -> Option<(lightcraft_develop::Upright, lightcraft_geom::Homography)> {
    use lightcraft_pipeline::upright::{auto_transform, needs_resolution};
    if !needs_resolution(&session.catalog.photo(id)?.develop) {
        return None;
    }
    let job = session.render_job(id, EDGE, EDGE, false, true)?;
    let lightcraft_engine::media::SourceRef::Loaded(source) = &job.source else { return None };
    let mode = job.settings.geometry.upright;
    Some((mode, auto_transform(&source.image, &source.info_or(job.info.clone()), &job.settings, mode)))
}

/// The scopes' next render request for `id`, as (colour space, soft proof).
#[cfg(test)]
pub(crate) fn requested(
    app: &mut LightcraftApp,
    id: PhotoId,
) -> Option<(lightcraft_engine::pipeline::OutputSpace, Option<lightcraft_engine::pipeline::Proof>)> {
    job(app, id).map(|j| (j.request.space, j.request.proof))
}

/// The scopes' frame for `id`, once one has been measured (the last one while the next renders).
fn frame(app: &LightcraftApp, id: PhotoId) -> Option<&ScopeFrame> {
    app.renderer.scope_frame.as_ref().filter(|f| f.photo == id)
}

/// What `scope` can say about its photo: measured (the last measurement while the next is made, also
/// one of an older frame of a scope that has just come forward),
/// still on its way, or not to be had. A measurement in another colour space than the one now chosen is
/// not one: it is never drawn against this space's graticule, so the scope says it is measuring, or that it
/// can't be had when the render in this space failed.
enum State<'a> {
    Measured(&'a ScopeMeasurement),
    Measuring,
    Unavailable,
}

fn state(app: &LightcraftApp, id: PhotoId, scope: Scope) -> State<'_> {
    let area = app.ui.scope_region.for_photo(Some(id)).area;
    // the last measurement of this photo in this space, of whichever area
    let last = app.renderer.scope_measurement(scope).filter(|m| m.photo == id && m.space == app.ui.scope_space);
    if let Some(m) = last.filter(|m| m.area == area) {
        return State::Measured(m);
    }
    // while the area changes (a drag, a field edit) the last measurement stays until the next one arrives
    let meanwhile = || last.map_or(State::Measuring, |m| State::Measured(m));
    // the last render of this photo for the scopes failed, and none is on its way
    let failed = app.renderer.failure_of(Slot::Scopes, id).is_some() && !app.renderer.is_pending(Slot::Scopes);
    match frame(app, id) {
        Some(_) if app.renderer.scope_measure_failed(scope) => State::Unavailable,
        // a frame of another space is never measured for this one: only the render in this space could be
        Some(f) if f.space != app.ui.scope_space && failed => State::Unavailable,
        Some(_) => meanwhile(),
        None if failed => State::Unavailable,
        // a video has no render to measure
        None if app.session.catalog.photo(id).is_some_and(|p| p.is_video()) => State::Unavailable,
        None => meanwhile(),
    }
}

/// Whether the scope in front has a measurement to draw for `id` right now (an older frame's counts).
#[cfg(test)]
pub(crate) fn measured_now(app: &LightcraftApp, id: PhotoId) -> bool {
    app.ui.scopes.front().is_some_and(|scope| matches!(state(app, id, scope), State::Measured(_)))
}

/// A point on the plot, unlike the independent Pixel Values readout, is relative to the selection.
fn marker(app: &LightcraftApp, ctx: &egui::Context, id: PhotoId, state: &State<'_>) -> Option<([u8; 3], [f32; 2])> {
    // While an area changes the plot can still be showing the previous measurement.
    let State::Measured(measured) = state else { return None };
    let point = hovered_point(app, ctx)?;
    if let Some(area) = measured.area {
        // A partially covered edge pixel counts, but the marker stays inside the selection.
        area.relative(point)?;
    }
    let local = match measured.sampled_area {
        Some(area) => area.relative(point)?,
        None => point,
    };
    let frame = frame(app, id).filter(|frame| frame.space == app.ui.scope_space)?;
    Some((lightcraft_raster::scope::color_at(&frame.image, point)?, local))
}

/// The colour of the photo under the pointer, encoded in the colour space of the scopes' frame of `id`
/// (returned with it), once that frame is rendered.
pub(crate) fn hovered_color(app: &LightcraftApp, ctx: &egui::Context, id: PhotoId) -> Option<([u8; 3], lightcraft_engine::pipeline::OutputSpace)> {
    color_at(app, id, hovered_point(app, ctx)?)
}

/// The colour of `id` at `point`, a fraction of the cropped photo's width and height, as [`hovered_color`] gives it.
pub(crate) fn color_at(app: &LightcraftApp, id: PhotoId, point: [f32; 2]) -> Option<([u8; 3], lightcraft_engine::pipeline::OutputSpace)> {
    let frame = frame(app, id)?;
    Some((lightcraft_raster::scope::color_at(&frame.image, point)?, frame.space))
}

/// A space's short name for a scope's header (English; translated where shown): `label` without the
/// "compatible" of the profile it stands for. "Adobe RGB (1998)" is kept whole: the naming standard lists it as
/// a compatibility name (`standards/naming.md` in craft-contrib), not the bare "Adobe RGB".
pub(crate) fn space_short(space: lightcraft_engine::pipeline::OutputSpace) -> &'static str {
    use lightcraft_engine::pipeline::OutputSpace;
    match space {
        OutputSpace::AdobeRgb => "Adobe RGB (1998)",
        other => other.label(),
    }
}

/// What a scope header grows by when its colour space's name takes a line of its own under its other labels
/// ([`space_wraps`]).
pub(super) const SPACE_LINE: f32 = 16.0;
/// The room between a scope header's labels, and before the settings button at its right end.
const LABEL_GAP: f32 = 6.0;

/// Whether the colour space's name goes on a line of its own under a scope header `width` points wide whose other
/// labels are `labels` (its name first): when the space isn't sRGB (whose name isn't shown) and the name would
/// otherwise run under the settings button at the header's right end. It is never cut or shortened.
pub(super) fn space_wraps(
    ui: &egui::Ui,
    t: &crate::theme::Tokens,
    width: f32,
    labels: &[String],
    space: lightcraft_engine::pipeline::OutputSpace,
) -> bool {
    if space == lightcraft_engine::pipeline::OutputSpace::Srgb {
        return false;
    }
    let wide = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), Tokens::role(ui, TypeRole::Body), t.text_dim).size().x;
    let used: f32 = labels.iter().map(|label| wide(label) + LABEL_GAP).sum();
    // (12 in from the left; the settings button takes the 30 at the right end, and a gap stays before it)
    12.0 + used + wide(crate::i18n::tr(space_short(space))) > width - 30.0 - LABEL_GAP
}

/// Paint a scope header's labels along its first line from `at` (its left end, the line's middle): its name
/// (`labels[0]`), then what it says of its settings, dimmed; and the colour space's name when it isn't sRGB (said in
/// words, not only by the plot), after them or, when `wraps` ([`space_wraps`]), on the line under them.
pub(super) fn paint_header_labels(
    p: &egui::Painter,
    at: Pos2,
    t: &crate::theme::Tokens,
    labels: &[String],
    space: lightcraft_engine::pipeline::OutputSpace,
    wraps: bool,
) {
    let mut right = at.x - LABEL_GAP;
    for (i, label) in labels.iter().enumerate() {
        let color = if i == 0 { t.text_label } else { t.text_dim };
        right =
            p.text(egui::pos2(right + LABEL_GAP, at.y), egui::Align2::LEFT_CENTER, label, Tokens::role_ctx(p.ctx(), TypeRole::Body), color).right();
    }
    if space != lightcraft_engine::pipeline::OutputSpace::Srgb {
        let to = if wraps { egui::pos2(at.x, at.y + SPACE_LINE) } else { egui::pos2(right + LABEL_GAP, at.y) };
        p.text(to, egui::Align2::LEFT_CENTER, crate::i18n::tr(space_short(space)), Tokens::role_ctx(p.ctx(), TypeRole::Body), t.text_dim);
    }
}

/// The settings menus' "Color Space" group: one radio row per space of [`crate::state::SCOPE_SPACES`], `current`
/// checked. The one chosen leaves its `space` params in `picked` (for the scope's own command). Each row is the
/// automation widget `{widget}:{id}` (`vectorscopeSpace:displayP3`).
pub(super) fn space_rows(
    ui: &mut egui::Ui,
    widget: &str,
    setting: &'static str,
    current: lightcraft_engine::pipeline::OutputSpace,
    picked: &mut Option<serde_json::Value>,
) {
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::menu::MenuItem;

    MenuItem::heading(crate::i18n::tr("Color Space").to_owned()).show(ui);
    // SDK measurement renders these rows too: it may neither publish invisible automation targets nor run a command
    let live = crate::panels::detail::host::live(ui);
    for space in crate::state::SCOPE_SPACES {
        let shown = MenuItem::new(crate::i18n::tr(space.label()).to_owned())
            .id_salt((setting, space.id()))
            .radio_mark(current == space)
            .keep_open(true)
            .show(ui);
        if live {
            crate::widgets::register_response(format!("{widget}:{}", space.id()), shown.response.rect, &shown.response);
        }
        if shown.ran {
            *picked = Some(serde_json::json!({"space": space.id()}));
        }
    }
}

/// A polite live region whose text is the colour space the scopes measure in, so a screen reader says it when
/// the choice changes (from either scope's menu, or `view.vectorscope` / `view.waveform` `space`) while the
/// focus stays where it is. Text that stays the same is not read again.
fn announce_space(ui: &mut egui::Ui, space: lightcraft_engine::pipeline::OutputSpace) {
    let text = crate::i18n::tr_format!("Scopes measure in {space}", space = crate::i18n::tr(space.label()));
    let says = ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover());
    says.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.clone()));
    crate::widgets::announce_live(&says);
}

/// The point of the photo under the pointer, as a fraction of the cropped photo's width and
/// height, while the pointer is over the edited photo in the loupe.
pub(crate) fn hovered_point(app: &LightcraftApp, ctx: &egui::Context) -> Option<[f32; 2]> {
    shown_point(app, ctx, ctx.pointer_hover_pos()?)
}

/// [`hovered_point`] for any place on screen.
pub(crate) fn shown_point(app: &LightcraftApp, ctx: &egui::Context, at: Pos2) -> Option<[f32; 2]> {
    if app.ui.view != crate::state::ViewMode::Detail {
        return None;
    }
    let before_held = ctx.input(|i| i.key_down(egui::Key::Backslash));
    let canvas = app.canvas_rect?;
    let pane = app.after_pane.unwrap_or(canvas);
    frame_point(at, app.image_rect?, canvas, pane, app.ui.before_after, before_held)
}

/// Where `pos` falls on the photo drawn at `img` in the loupe's `canvas`, as a fraction of the
/// photo's width and height. `None` off the photo, outside `pane` (where the edited photo is shown:
/// the After pane of a two-view Before/After, otherwise the canvas), and over the Before view
/// (another rendering of the photo than the one the scopes measure).
fn frame_point(pos: Pos2, img: Rect, canvas: Rect, pane: Rect, mode: BeforeAfter, before_held: bool) -> Option<[f32; 2]> {
    if !edited_area(img, canvas, pane, mode).contains(pos) || img.width() <= 0.0 || img.height() <= 0.0 {
        return None;
    }
    if mode == BeforeAfter::Original || before_held {
        return None;
    }
    Some([(pos.x - img.left()) / img.width(), (pos.y - img.top()) / img.height()])
}

/// The part of the screen that shows the edited photo, drawn at `img` in the loupe's `canvas`: `pane` is as in
/// [`frame_point`], and a wipe shows the Before left of (or above) its line.
pub(crate) fn edited_area(img: Rect, canvas: Rect, pane: Rect, mode: BeforeAfter) -> Rect {
    let mut area = img.intersect(canvas).intersect(pane);
    let line = crate::region::wipe_line(img, canvas);
    match mode {
        BeforeAfter::Split => area.min.x = area.min.x.max(line.x),
        BeforeAfter::SplitTopBottom => area.min.y = area.min.y.max(line.y),
        _ => {}
    }
    area
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn a_waveform_marker_stays_on_the_drawn_plot_until_the_new_area_is_measured() {
        use crate::headless::Headless;
        use std::time::Duration;
        let library = crate::tests_fixtures::SyntheticLibrary::with_dimensions("marker-bounds", 1, [512, 384]);
        let mut h = Headless::new(library.app(), [1400.0, 1000.0], 1.0);
        let id = h.app.session.visible_cloned()[0];
        let wait = Duration::from_secs(60);
        let opened = h.request("ui.set", serde_json::json!({"view":"detail","right":"edit"}), wait);
        assert_eq!(opened["ok"], true, "{opened}");
        h.app.run("view.waveform", serde_json::json!({"show":true})).unwrap();
        assert!(h.step_until(wait, |h| measured_now(&h.app, id)));
        assert!(h.settle(wait));
        let width = h.app.renderer.scope_frame.as_ref().unwrap().image.width as f32;
        let column = (width / 2.0).floor();
        let point = (column + 2.0) / width;
        let rect = h.app.image_rect.unwrap();
        h.events.push(egui::Event::PointerMoved(pos2(rect.left() + rect.width() * point, rect.center().y)));
        h.step();
        let x = |h: &Headless| marker(&h.app, &h.view.ctx, id, &state(&h.app, id, Scope::Waveform)).unwrap().1[0];
        let full = x(&h);
        assert!((full - point).abs() < 0.001);
        // The narrow request covers six columns, starting at the left edge of column.
        let area = [(column + 0.2) / width, 0.0, (column + 5.2) / width, 1.0];
        h.app.run("view.waveform", serde_json::json!({"show":true,"area":area})).unwrap();
        assert_eq!(x(&h), full, "a new request cannot move the marker on an old plot");
        assert!(h.settle(wait));
        assert!((x(&h) - 2.0 / 6.0).abs() < 0.001, "the marker is relative to the sampled columns");
        let outside = (column + 0.1) / width;
        h.events.push(egui::Event::PointerMoved(pos2(rect.left() + rect.width() * outside, rect.center().y)));
        h.step();
        assert!(hovered_point(&h.app, &h.view.ctx).is_some());
        assert!(marker(&h.app, &h.view.ctx, id, &state(&h.app, id, Scope::Waveform)).is_none(), "the edge pixel extends beyond the selected area");
    }

    /// The point under the pointer is its place on the photo, also zoomed in past the canvas; off
    /// the photo, or over the Before side of a Before/After view, there is none.
    #[test]
    fn the_pointer_reads_the_after_photo_only() {
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 300.0));
        let img = Rect::from_min_max(pos2(50.0, 50.0), pos2(350.0, 250.0));
        let at = |pos, mode, held| frame_point(pos, img, canvas, canvas, mode, held);
        let p = at(pos2(125.0, 100.0), BeforeAfter::Off, false).unwrap_or_default();
        assert!((p[0] - 0.25).abs() < 1e-6 && (p[1] - 0.25).abs() < 1e-6, "{p:?}");
        assert_eq!(at(pos2(20.0, 100.0), BeforeAfter::Off, false), None, "off the photo");
        assert_eq!(at(pos2(125.0, 100.0), BeforeAfter::Original, false), None, "the Before view");
        assert_eq!(at(pos2(125.0, 100.0), BeforeAfter::Off, true), None, "\\ held: the Before view");
        // a wipe: Before left of the line (and above it, stacked), After on the other side
        assert_eq!(at(pos2(125.0, 100.0), BeforeAfter::Split, false), None);
        assert!(at(pos2(300.0, 100.0), BeforeAfter::Split, false).is_some());
        assert_eq!(at(pos2(300.0, 100.0), BeforeAfter::SplitTopBottom, false), None);
        assert!(at(pos2(300.0, 200.0), BeforeAfter::SplitTopBottom, false).is_some());
        // zoomed in, the photo reaches past the canvas: only what is on screen counts
        let zoomed = Rect::from_min_max(pos2(-400.0, -300.0), pos2(800.0, 600.0));
        let center = frame_point(pos2(200.0, 150.0), zoomed, canvas, canvas, BeforeAfter::Off, false).unwrap_or_default();
        assert!((center[0] - 0.5).abs() < 1e-6 && (center[1] - 0.5).abs() < 1e-6, "{center:?}");
        assert_eq!(frame_point(pos2(500.0, 150.0), zoomed, canvas, canvas, BeforeAfter::Off, false), None, "past the canvas");
        // side by side, zoomed in: the After photo reaches into the Before pane, but is drawn only in its own
        let after = Rect::from_min_max(pos2(206.0, 0.0), pos2(400.0, 300.0));
        let side = |pos| frame_point(pos, zoomed, canvas, after, BeforeAfter::SideBySide, false);
        assert_eq!(side(pos2(100.0, 150.0)), None, "the Before pane");
        assert!(side(pos2(300.0, 150.0)).is_some(), "the After pane");
    }

    /// The scopes measure the photo the loupe's Alt preview of a Colour Mixer band shows: without that band's edit.
    #[test]
    fn the_scopes_leave_out_the_edit_the_alt_preview_leaves_out() {
        let library = crate::tests_fixtures::SyntheticLibrary::with_dimensions("scope-alt", 1, [64, 48]);
        let mut app = library.app();
        let id = app.session.visible_cloned()[0];
        app.session.execute("develop.set", &serde_json::json!({"values": {"mixer.orange.hue": 40, "mixer.blue.hue": 30}})).unwrap();
        app.ui.right = crate::state::RightPanel::Edit;
        let mixer = |app: &mut LightcraftApp| job(app, id).unwrap().settings.mixer;
        let edited = mixer(&mut app);
        let key = job(&mut app, id).unwrap().key;
        app.ui.dragging_control = Some("mixer.orange.hue".into());
        assert_eq!(mixer(&mut app), edited, "no Alt: the photo as edited");
        app.ui.alt_held = true;
        let shown = mixer(&mut app);
        assert_eq!(shown.orange, lightcraft_develop::Hsl::default(), "Alt on the band's slider: its edit is left out");
        assert_eq!(shown.blue, edited.blue);
        assert_ne!(job(&mut app, id).unwrap().key, key, "the measurement is asked for again");
        app.ui.dragging_control = Some("light.contrast".into());
        assert_eq!(mixer(&mut app), edited, "another control's Alt preview leaves the mixer alone");
    }
}
