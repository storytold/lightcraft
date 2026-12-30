//! Application panel identities and persistence around the framework's docking: the panel layout is
//! craft-behavior's dock model (`craft::behavior::dock`), drawn by the framework's `DockArea`
//! (`craft::ui::patterns::dock`). Document contents remain owned by their existing view implementations.

use craft::behavior::dock::{
    Action, Column, ColumnLocation, DockEdge, DockError, DockPlacement, DockSide, Group, GroupLocation, Layout, Location, Node, PanelPlace,
    PanelState, Permissions, SplitSize, Target, node_at, tree_panels,
};
use craft::behavior::{Axis, CancelReason};
use craft::host::target::WindowKind;
use craft::ui::contract::{Bind, BodyCx, DropMark, DropOperation, DropTarget, DropZone, PlainData, SizeLimits, Tracked};
use craft::ui::docking::{
    DockConfig, DockDrag, DockPanels, DockSizes, DockTargets, DragUnit, FloatSpace, GroupAt, IconicSizes, PanelSpec, PanelSpecs, Placing,
    WindowColumn, float_drop, placed_rect, resolve_drop,
};
use craft::ui::patterns::dock::DockArea;
use craft::ui::runtime::drag;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::sync::Arc;

use crate::state::Scope;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Panel {
    Canvas,
    Library,
    Tools,
    Presets,
    Filmstrip,
    Vectorscope,
    Waveform,
}

impl Panel {
    pub const ALL: &[Self] = &[Self::Canvas, Self::Library, Self::Tools, Self::Presets, Self::Filmstrip, Self::Vectorscope, Self::Waveform];
    pub fn id(self) -> &'static str {
        match self {
            Self::Canvas => "canvas",
            Self::Library => "library",
            Self::Tools => "tools",
            Self::Presets => "presets",
            Self::Filmstrip => "filmstrip",
            Self::Vectorscope => "vectorscope",
            Self::Waveform => "waveform",
        }
    }
    /// The panel that shows `scope` outside the histogram.
    pub fn of_scope(scope: Scope) -> Self {
        match scope {
            Scope::Vectorscope => Self::Vectorscope,
            Scope::Waveform => Self::Waveform,
        }
    }
    /// The scope the panel shows, if it is a scope's.
    pub fn scope(self) -> Option<Scope> {
        match self {
            Self::Vectorscope => Some(Scope::Vectorscope),
            Self::Waveform => Some(Scope::Waveform),
            Self::Canvas | Self::Library | Self::Tools | Self::Presets | Self::Filmstrip => None,
        }
    }
    /// Whether the builds from before the scope panels know the panel, for the layout [`encode_prefs`] leaves them.
    fn in_older_builds(self) -> bool {
        matches!(self, Self::Canvas | Self::Library | Self::Tools | Self::Presets)
    }
    fn label(self) -> &'static str {
        match self {
            Self::Canvas => "Photos",
            Self::Library => "Library",
            Self::Tools => "Tools",
            Self::Presets => "Presets",
            Self::Filmstrip => "Filmstrip",
            Self::Vectorscope => "Vectorscope",
            Self::Waveform => "Waveform",
        }
    }
    /// The dock the panel opens in when it has no recorded place.
    fn home_side(self) -> DockEdge {
        if self == Self::Library { DockEdge::Start } else { DockEdge::End }
    }
    /// The width of the panel's own column in the default workspace.
    fn home_width(self) -> f32 {
        match self {
            Self::Canvas => crate::state::MIN_PHOTO_WIDTH,
            Self::Library => crate::state::LEFT_WIDTH.default,
            Self::Tools => crate::state::RIGHT_WIDTH.default,
            Self::Presets => PRESETS_WIDTH,
            Self::Filmstrip => crate::state::FILM_WIDTH.default,
            Self::Vectorscope | Self::Waveform => SCOPE_WIDTH,
        }
    }
}

const PRESETS_WIDTH: f32 = 300.0;
/// A scope's own column, and its height under the photo view.
const SCOPE_WIDTH: f32 = 300.0;
const SCOPE_BELOW_HEIGHT: f32 = 240.0;
/// A scope's floating window, when no rect is given.
const SCOPE_FLOAT: egui::Vec2 = egui::vec2(380.0, 270.0);

/// The least height of the filmstrip's body, under its header.
const FILM_BODY_MIN: f32 = 86.0;

/// The name of the dock area that draws the panels; its root id comes from it, so it is not translated.
const AREA: &str = "Panels";

/// The arrangement generation saved as `UiState::docking_version`. Settings without it hold the
/// side panels in split frames; they start again from [`default_workspace`].
pub const DOCKING_VERSION: u32 = 1;

/// Decodes disk preferences. The second value is true when a damaged arrangement was dropped.
/// Obsolete arrangements reset silently. Runtime commands use the strict UiState decoder.
pub fn decode_prefs(bytes: &[u8]) -> Result<(crate::UiState, bool), String> {
    decode_prefs_migrating(bytes).map(|(ui, recovered, _)| (ui, recovered))
}

/// [`decode_prefs`], with the file's contents rewritten so older builds can read them when it holds an early
/// Last Used click zoom ([`crate::startup::migrate_click_zoom`]).
pub fn decode_prefs_migrating(bytes: &[u8]) -> Result<(crate::UiState, bool, Option<Vec<u8>>), String> {
    let mut saved: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let fields = saved.as_object_mut().ok_or("settings must be an object")?;
    let migration = crate::startup::migrate_click_zoom(fields);
    drop_outdated(fields);
    let recovered = fields.get("docking").is_some_and(|value| match serde_json::from_value::<Option<Workspace>>(value.clone()) {
        Ok(Some(workspace)) => validate(&workspace).is_err(),
        Ok(None) => false,
        Err(_) => true,
    });
    if recovered {
        fields.remove("docking");
    }
    crate::startup::migrate_legacy_seen_version(fields);
    let ui = serde_json::from_value(saved).map_err(|error| error.to_string())?;
    Ok((ui, recovered, migration))
}

/// Encodes disk preferences with a readable fallback for builds that predate scope panels, and with them the
/// filmstrip's panel. Those builds ignore `scopedDocking` and may discard it when they save preferences.
pub fn encode_prefs(ui: &crate::UiState) -> serde_json::Result<Vec<u8>> {
    // Older builds read `showClipping` as true or false and refuse the whole file for anything else. The warnings are
    // off whenever settings load, so those of one end alone are saved as off.
    if matches!(ui.show_clipping, crate::state::ClippingWarnings::One(_)) {
        return encode_prefs(&crate::UiState { show_clipping: crate::state::ClippingWarnings::Both(false), ..ui.clone() });
    }
    let Some(workspace) = &ui.docking else { return serde_json::to_vec_pretty(ui) };
    let scoped = serde_json::to_value(workspace)?;
    if !contains_scope_id(&scoped) {
        return serde_json::to_vec_pretty(ui);
    }

    let fallback = Workspace {
        model: DockModel::from_parts(
            layout_without_scopes(workspace.layout())?,
            locations_without_scopes(workspace, workspace.hidden()),
            locations_without_scopes(workspace, workspace.floated()),
        ),
        saved: workspace.saved.as_ref().map(layout_without_scopes).transpose()?,
        locked: workspace.locked,
    };

    let mut settings = serde_json::to_value(ui)?;
    settings["docking"] = serde_json::to_value(fallback)?;
    settings["scopedDocking"] = scoped;
    serde_json::to_vec_pretty(&settings)
}

fn layout_without_scopes(layout: &Layout<Panel>) -> serde_json::Result<Layout<Panel>> {
    let actions = Panel::ALL.iter().copied().filter(|panel| !panel.in_older_builds() && layout.contains(panel)).map(Action::close);
    let mut fallback = layout.clone();
    fallback.apply_all(actions, permissions).map_err(<serde_json::Error as serde::ser::Error>::custom)?;
    Ok(fallback)
}

/// The recorded places older builds can read ([`Panel::in_older_builds`]): those of the scopes and the filmstrip are
/// left out, and a place that refers to one of them moves to the panel that one hung on ([`surviving_anchor`]), so the
/// panel reopens near where it was. One that has no such panel is left out and reopens at its home place.
fn locations_without_scopes(workspace: &Workspace, locations: &[(Panel, Location<Panel>)]) -> Vec<(Panel, Location<Panel>)> {
    locations
        .iter()
        .filter(|(panel, _)| panel.in_older_builds())
        .filter_map(|(panel, location)| {
            let mut location = location.clone();
            if let Some(anchor) = location.anchor.filter(|anchor| !anchor.in_older_builds()) {
                location.anchor = Some(surviving_anchor(workspace, anchor)?);
            }
            location.sibling.retain(|panel| panel.in_older_builds());
            location.closed_with.retain(|panel| panel.in_older_builds());
            if let DockPlacement::Tab { before, .. } = &mut location.placement
                && before.is_some_and(|panel| !panel.in_older_builds())
            {
                *before = None;
            }
            // the photo view takes no tabs, so a place over it is not one a panel can come back to
            let over_canvas = location.anchor == Some(Panel::Canvas)
                && matches!(location.placement, DockPlacement::Tab { .. } | DockPlacement::Split(DockSide::Center));
            (!over_canvas).then_some((*panel, location))
        })
        .collect()
}

/// The panel older builds know that `panel`'s place hangs on: its anchor, or past others they do not know, theirs. Read
/// from the layout while it is shown, else from its recorded place.
fn surviving_anchor(workspace: &Workspace, panel: Panel) -> Option<Panel> {
    let mut at = panel;
    for _ in Panel::ALL {
        let location =
            workspace.layout().location(&at).ok().or_else(|| {
                workspace.hidden().iter().chain(workspace.floated()).find(|(panel, _)| *panel == at).map(|(_, location)| location.clone())
            })?;
        let anchor = location.anchor?;
        if anchor.in_older_builds() {
            return Some(anchor);
        }
        at = anchor;
    }
    None
}

// Scan the workspace's wire representation so references in recorded locations count too.
fn contains_scope_id(value: &Value) -> bool {
    match value {
        Value::String(id) => Scope::ALL.into_iter().any(|scope| Panel::of_scope(scope).id() == id.as_str()),
        Value::Array(entries) => entries.iter().any(contains_scope_id),
        Value::Object(fields) => fields.values().any(contains_scope_id),
        _ => false,
    }
}

/// Restores a scope workspace from saved preferences and drops arrangements from before
/// [`DOCKING_VERSION`], so the app starts from the default workspace when the layout is outdated.
/// Returns true when an arrangement was dropped.
pub fn drop_outdated(settings: &mut serde_json::Map<String, Value>) -> bool {
    if let Some(workspace) = settings.remove("scopedDocking") {
        settings.insert("docking".into(), workspace);
    }
    if settings.get("dockingVersion").and_then(Value::as_u64).is_some_and(|version| version >= u64::from(DOCKING_VERSION)) {
        return false;
    }
    settings.insert("dockingVersion".into(), json!(DOCKING_VERSION));
    settings.remove("docking").is_some_and(|docking| !docking.is_null())
}

fn permissions(panel: &Panel) -> Permissions {
    // Panels open and split beside the photo view, but never join it as tabs.
    if *panel == Panel::Canvas { Permissions::PROTECTED.accepts_splits(true) } else { Permissions::default() }
}

fn tabs(panel: Panel) -> Node<Panel> {
    Node::tabs(vec![panel], 0)
}

fn split(axis: Axis, size: SplitSize, first: Node<Panel>, second: Node<Panel>) -> Node<Panel> {
    Node::split(axis, size, first, second)
}

/// `[x, y, width, height]`, as the control channel and saved settings write a rect.
fn rect4(rect: [f32; 4]) -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(rect[0], rect[1]), egui::vec2(rect[2], rect[3]))
}

/// `rect` with its width replaced by `width`, keeping its position and height.
fn with_width(rect: egui::Rect, width: f32) -> egui::Rect {
    egui::Rect::from_min_size(rect.min, egui::vec2(width, rect.height()))
}

type DockModel = craft::behavior::dock::Workspace<Panel>;

/// LightCraft's saved workspace. The framework edits the panel arrangement; the application
/// keeps its lock and optional saved layout alongside it, at their existing preference keys.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(flatten)]
    model: DockModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<Layout<Panel>>,
    #[serde(default)]
    pub locked: bool,
}

/// The persisted workspace in [`crate::UiState`].
pub type Docked = Workspace;

impl Workspace {
    pub const VERSION: u32 = DockModel::VERSION;

    pub fn new(layout: Layout<Panel>) -> Self {
        DockModel::new(layout).into()
    }

    fn replace_hidden(&mut self, hidden: Vec<(Panel, Location<Panel>)>) {
        self.model = DockModel::from_parts(self.layout().clone(), hidden, self.floated().to_vec());
    }
}

impl From<DockModel> for Workspace {
    fn from(model: DockModel) -> Self {
        Self { model, saved: None, locked: false }
    }
}

impl std::ops::Deref for Workspace {
    type Target = DockModel;
    fn deref(&self) -> &DockModel {
        &self.model
    }
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The model's revision and generation counters are process-local.
        f.debug_struct("Workspace")
            .field("layout", self.layout())
            .field("hidden", &self.hidden())
            .field("floated", &self.floated())
            .field("saved", &self.saved)
            .field("locked", &self.locked)
            .finish()
    }
}

/// The app's arrangement, or the one its panel settings make when it has none yet.
fn current(app: &crate::LightcraftApp) -> Workspace {
    app.ui.docking.clone().unwrap_or_else(|| from_ui(app))
}

fn column(panel: Panel, width: f32) -> Column<Panel> {
    Column::new(vec![Group::new(vec![panel], 0)]).with_width(width)
}

/// Library in a start dock and Tools in an end dock beside the photo, and the filmstrip, `film`
/// points high, under the photo between them. Presets has a column of its own on Tools' photo side
/// rather than a group under Tools: both are tall lists that are read side by side while trying
/// presets, and stacking them would halve both.
fn docked(left: f32, right: f32, film: f32) -> Workspace {
    let start = Node::dock(DockEdge::Start, vec![column(Panel::Library, left)]);
    let end = Node::dock(DockEdge::End, vec![column(Panel::Tools, right), column(Panel::Presets, PRESETS_WIDTH)]);
    let photo = split(Axis::Y, SplitSize::FixedSecond(film), tabs(Panel::Canvas), tabs(Panel::Filmstrip));
    Workspace::new(Layout::new(
        Some(split(Axis::X, SplitSize::FixedFirst(left), start, split(Axis::X, SplitSize::FixedSecond(right + PRESETS_WIDTH), photo, end))),
        Vec::new(),
    ))
}

pub fn default_workspace() -> Workspace {
    docked(crate::state::LEFT_WIDTH.default, crate::state::RIGHT_WIDTH.default, crate::state::FILM_HEIGHT.default)
}

/// Where a panel without a usable recorded place opens: its own column at its dock's window
/// edge, Presets and the scopes on the photo side of Tools while Tools is in the end dock, or the
/// filmstrip under the photo. A scope whose fellow is in a dock column of nothing but scopes goes
/// under it there.
fn home(layout: &Layout<Panel>, panel: Panel) -> Location<Panel> {
    if panel == Panel::Filmstrip {
        let mut location = Location::new(Some(Panel::Canvas), DockPlacement::Split(DockSide::Bottom));
        location.size = Some(SplitSize::FixedSecond(crate::state::FILM_HEIGHT.default));
        return location;
    }
    let column = ColumnLocation::new(Some(panel.home_side()), Some(panel.home_width()), false, None);
    let docked_at =
        |other: Panel| layout.location(&other).ok().and_then(|location| location.group).and_then(|group| group.column).and_then(|c| c.side);
    let other = panel.scope().and_then(|own| Scope::ALL.into_iter().find(|&s| s != own)).map(Panel::of_scope);
    let by_tools = (panel == Panel::Presets || panel.scope().is_some()) && docked_at(Panel::Tools) == Some(DockEdge::End);
    let (beside, placement) = match other.filter(|&other| in_scope_column(layout, other)) {
        Some(other) => (Some(other), DockPlacement::group(true, None)),
        None if by_tools => (Some(Panel::Tools), DockPlacement::column(true)),
        None => (None, DockPlacement::tab(None)),
    };
    let mut location = Location::new(beside, placement);
    location.group = Some(GroupLocation::new(false, None, Some(column)));
    location
}

fn error(error: DockError) -> String {
    error.to_string()
}

/// The shared checks plus LightCraft's own: saved settings cannot float, hide, share or
/// collapse the photo view, nor send a hidden panel back onto it.
pub fn validate(workspace: &Workspace) -> Result<(), String> {
    workspace.model.validate().map_err(error)?;
    if let Some(saved) = &workspace.saved {
        saved.validate().map_err(error)?;
    }
    let mut nodes: Vec<_> = workspace.layout().root.iter().collect();
    let mut alone = false;
    while let Some(node) = nodes.pop() {
        match node {
            Node::Split { first, second, .. } => {
                nodes.push(first);
                nodes.push(second);
            }
            Node::Tabs { panels, .. } => alone |= panels.as_slice() == [Panel::Canvas],
            _ => {}
        }
    }
    if !alone {
        return Err("The document view must stay docked in a group of its own".into());
    }
    if workspace.hidden().iter().any(|(_, location)| {
        location.anchor == Some(Panel::Canvas) && matches!(location.placement, DockPlacement::Tab { .. } | DockPlacement::Split(DockSide::Center))
    }) {
        return Err("A hidden panel cannot restore over the document view".into());
    }
    Ok(())
}

fn apply(workspace: &mut Workspace, action: Action<Panel>) -> Result<(), String> {
    apply_all(workspace, vec![action])
}

/// Every action in order, or none: the workspace changes only when all of them apply and the
/// result passes [`validate`].
fn apply_all(workspace: &mut Workspace, actions: Vec<Action<Panel>>) -> Result<(), String> {
    let mut next = workspace.clone();
    next.model.apply_all(actions, next.locked, permissions).map_err(error)?;
    validate(&next)?;
    *workspace = next;
    Ok(())
}

/// What a command that would close a panel answers in a locked workspace.
pub(crate) fn locked_close_error() -> String {
    crate::i18n::tr("Unlock the workspace to close panels").into()
}

/// Shows a panel at its recorded place, else in its dock column ([`home`]). A panel that
/// already has the asked visibility keeps its tab selection.
fn set_visible(workspace: &mut Workspace, panel: Panel, visible: bool) -> Result<(), String> {
    if workspace.layout().contains(&panel) == visible {
        return Ok(());
    }
    if !visible {
        return if workspace.locked { Err(locked_close_error()) } else { apply(workspace, Action::close(panel)) };
    }
    validate(workspace)?;
    // A recorded place that can't be rebuilt falls back to joining the fallback's tabs. The
    // photo view takes no tabs, so that is refused and the panel goes to its home column below.
    if workspace.hidden().iter().any(|(hidden, _)| *hidden == panel) {
        let mut next = workspace.clone();
        if next.model.set_visible(panel, true, Some(Panel::Canvas), next.locked, permissions).is_ok() && validate(&next).is_ok() {
            *workspace = next;
            return Ok(());
        }
    }
    let location = home(workspace.layout(), panel);
    open_at(workspace, panel, location)
}

/// Opens a panel that is not in the layout at `location`.
fn open_at(workspace: &mut Workspace, panel: Panel, location: Location<Panel>) -> Result<(), String> {
    let mut hidden: Vec<_> = workspace.hidden().iter().filter(|(hidden, _)| *hidden != panel).cloned().collect();
    hidden.push((panel, location));
    let mut next = workspace.clone();
    next.replace_hidden(hidden);
    next.model.set_visible(panel, true, Some(Panel::Canvas), next.locked, permissions).map_err(error)?;
    validate(&next)?;
    *workspace = next;
    Ok(())
}

/// Membership is passive state; an explicit command also exposes the panel's body. A scope's panel also expands the
/// column it is in when that is collapsed to icons ([`Action::reveal`]), as `view.scopeFront` says; any other panel
/// keeps its column as the user left it.
fn reveal(workspace: &mut Workspace, panel: Panel) -> Result<(), String> {
    set_visible(workspace, panel, true)?;
    if panel.scope().is_some() {
        return apply(workspace, Action::reveal(panel));
    }
    apply(workspace, Action::activate(panel))?;
    if workspace.layout().panel_state(&panel) != PanelState::Front {
        // A minimized window or group opens again; where nothing is minimized the action is
        // refused and the layout stays as it is.
        let _ = apply(workspace, Action::set_minimized(panel, false));
    }
    Ok(())
}

pub fn exposed_in(workspace: &Workspace, panel: Panel) -> bool {
    workspace.layout().panel_state(&panel) == PanelState::Front
}

/// Whether a scope's panel is in the layout or has a recorded place to reopen at.
pub(crate) fn has_place(workspace: &Workspace, panel: Panel) -> bool {
    workspace.layout().contains(&panel) || workspace.hidden().iter().any(|(hidden, _)| *hidden == panel)
}

/// Where a scope is: under the histogram, or how its dock panel sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopePlace {
    Histogram,
    Column,
    Below,
    Floating,
    /// Any other arrangement the user dragged it to.
    Docked,
}

impl ScopePlace {
    pub fn name(self) -> &'static str {
        match self {
            Self::Histogram => "histogram",
            Self::Column => "column",
            Self::Below => "below",
            Self::Floating => "floating",
            Self::Docked => "docked",
        }
    }

    /// A place a scope can be moved to, by name.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Histogram, Self::Column, Self::Below, Self::Floating, Self::Docked].into_iter().find(|place| place.name() == name)
    }
}

/// The panels under `node`.
fn panels_in(node: &Node<Panel>) -> Vec<Panel> {
    Layout::new(Some(node.clone()), Vec::new()).panels().into_iter().copied().collect()
}

/// Whether `panel` is split out under the photo view, with nothing but scopes beside it.
fn under_photo(layout: &Layout<Panel>, panel: Panel) -> bool {
    let mut nodes: Vec<_> = layout.root.iter().collect();
    while let Some(node) = nodes.pop() {
        if let Node::Split { axis, first, second, .. } = node {
            let below = panels_in(second);
            if *axis == Axis::Y && below.contains(&panel) && below.iter().all(|p| p.scope().is_some()) && panels_in(first).contains(&Panel::Canvas) {
                return true;
            }
            nodes.push(first);
            nodes.push(second);
        }
    }
    false
}

/// Whether `panel` is in a dock column that holds nothing but scopes.
fn in_scope_column(layout: &Layout<Panel>, panel: Panel) -> bool {
    let mut nodes: Vec<_> = layout.root.iter().collect();
    while let Some(node) = nodes.pop() {
        match node {
            Node::Split { first, second, .. } => nodes.extend([&**first, &**second]),
            Node::Dock { columns, .. }
                if columns.iter().any(|column| {
                    let panels = || column.groups.iter().flat_map(|group| group.panels.iter());
                    panels().any(|&p| p == panel) && panels().all(|p| p.scope().is_some())
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Where `scope` is, or for one that is off, where it opens again.
pub(crate) fn scope_place(app: &crate::LightcraftApp, scope: Scope) -> ScopePlace {
    let panel = Panel::of_scope(scope);
    let Some(workspace) = app.ui.docking.as_ref().filter(|workspace| has_place(workspace, panel)) else {
        return ScopePlace::Histogram;
    };
    let reopened;
    let layout = if workspace.layout().contains(&panel) {
        workspace.layout()
    } else {
        let mut trial = workspace.clone();
        trial.locked = false;
        if set_visible(&mut trial, panel, true).is_err() {
            return ScopePlace::Docked;
        }
        reopened = trial;
        reopened.layout()
    };
    scope_place_in(layout, panel)
}

fn scope_place_in(layout: &Layout<Panel>, panel: Panel) -> ScopePlace {
    if layout.floating.iter().any(|window| window.contains(&panel)) {
        ScopePlace::Floating
    } else if in_scope_column(layout, panel) {
        ScopePlace::Column
    } else if under_photo(layout, panel) {
        ScopePlace::Below
    } else {
        ScopePlace::Docked
    }
}

/// A floating scope's default window, near the bottom left of the photo area.
fn default_float(app: &crate::LightcraftApp, layout: &Layout<Panel>, fellow: Panel) -> egui::Rect {
    let bounds = app
        .egui_ctx
        .as_ref()
        .and_then(|ctx| ctx.data(|data| data.get_temp::<(egui::Rect, f32, bool)>(float_bounds_key())))
        .filter(|(area, ..)| area.is_positive());
    let library = if app.ui.left_panel { app.ui.left_width } else { 0.0 };
    let origin = bounds.map_or(egui::pos2(80.0, 80.0), |(area, ..)| egui::pos2(area.left() + library + 16.0, area.bottom() - SCOPE_FLOAT.y - 16.0));
    let fit = |rect| bounds.map_or(rect, |(area, ..)| craft::ui::contract::keep_inside(rect, area));
    let window = fit(egui::Rect::from_min_size(origin, SCOPE_FLOAT));
    let Some(other) = layout.floating.iter().find(|other| other.contains(&fellow)) else { return window };
    let other = fit(other.rect);
    if window.min.distance_sq(other.min) > 1.0 {
        return window;
    }
    // Place the windows side by side when possible. Otherwise stagger their title bars.
    let beside = window.translate(egui::vec2(other.width() + 16.0, 0.0));
    if bounds.is_none_or(|(area, ..)| area.contains_rect(beside)) {
        return beside;
    }
    let offset = egui::vec2(32.0, -32.0);
    let shifted = fit(window.translate(offset));
    if shifted.min == window.min { fit(window.translate(-offset)) } else { shifted }
}

/// Resolve the hidden fellow's old location before replacing the record it depends on.
fn preserve_scope_place(workspace: &mut Workspace, panel: Panel, destination: Option<ScopePlace>) -> Result<(), String> {
    let Some(index) =
        workspace.hidden().iter().position(|(hidden, location)| *hidden != panel && hidden.scope().is_some() && location.anchor == Some(panel))
    else {
        return Ok(());
    };
    let fellow = workspace.hidden()[index].0;
    let mut trial = workspace.clone();
    // Only the requested action is subject to the workspace lock.
    trial.locked = false;
    set_visible(&mut trial, fellow, true)?;
    if destination.is_some_and(|place| matches!(place, ScopePlace::Below | ScopePlace::Column) && scope_place_in(trial.layout(), fellow) == place) {
        return Ok(());
    }
    // Reopening a whole group can also restore the moving panel. Capture the fellow on its own.
    set_visible(&mut trial, panel, false)?;
    let mut hidden = workspace.hidden().to_vec();
    hidden[index].1 = trial.layout().location(&fellow).map_err(error)?;
    workspace.replace_hidden(hidden);
    Ok(())
}

/// Moves `scope` to `place` and turns it on; the docked place is at `to`. All or nothing: a locked workspace or an
/// arrangement that can't be made changes nothing.
pub(crate) fn place_scope(
    app: &mut crate::LightcraftApp,
    scope: Scope,
    place: ScopePlace,
    rect: Option<[f32; 4]>,
    to: Option<Target<Panel>>,
) -> Result<(), String> {
    let mut workspace = current(app);
    if workspace.locked {
        return Err(crate::i18n::tr("Unlock the workspace to move panels").into());
    }
    sync(&mut workspace, &app.ui)?;
    validate(&workspace)?;
    let panel = Panel::of_scope(scope);
    let fellow = match scope {
        Scope::Vectorscope => Panel::Waveform,
        Scope::Waveform => Panel::Vectorscope,
    };
    if workspace.layout().contains(&panel) {
        apply(&mut workspace, Action::close(panel))?;
    }
    preserve_scope_place(&mut workspace, panel, Some(place))?;
    workspace.model.forget_hidden(|hidden| *hidden == panel);
    let location = match place {
        ScopePlace::Histogram => None,
        ScopePlace::Column => Some(home(workspace.layout(), panel)),
        ScopePlace::Below => Some(if under_photo(workspace.layout(), fellow) {
            Location::new(Some(fellow), DockPlacement::Split(DockSide::End))
        } else {
            let mut location = Location::new(Some(Panel::Canvas), DockPlacement::Split(DockSide::Bottom));
            location.size = Some(SplitSize::FixedSecond(SCOPE_BELOW_HEIGHT));
            location
        }),
        // a docked target is reached from a floating window, which it can be taken out of to anywhere
        ScopePlace::Floating | ScopePlace::Docked => {
            let mut location = Location::new(None, DockPlacement::tab(None));
            location.floating = Some(rect.map_or_else(|| default_float(app, workspace.layout(), fellow), rect4));
            Some(location)
        }
    };
    match location {
        Some(location) => {
            let under_strip = place == ScopePlace::Below && strip_under_photo(workspace.layout());
            open_at(&mut workspace, panel, location)?;
            if under_strip {
                // the scope goes under the filmstrip too, as it does when the strip opens after it
                let under = DockPlacement::Split(DockSide::Bottom);
                keep_strip_size(&mut workspace, &app.ui, |workspace| apply(workspace, Action::move_beside(Panel::Filmstrip, Panel::Canvas, under)))?;
            }
            if let Some(to) = to {
                apply(&mut workspace, Action::move_panel(panel, to))?;
            }
            app.ui.scopes.turn_on(scope);
            app.dock_revealed = Some(panel);
        }
        None => app.ui.scopes.show(scope),
    }
    commit(app, workspace);
    Ok(())
}

/// Installs a workspace a command made.
fn commit(app: &mut crate::LightcraftApp, workspace: Workspace) {
    cancel_replaced_gesture(app, Some(&workspace));
    publish_visibility(app, &workspace);
    app.ui.docking = Some(workspace);
    if let Some(ctx) = &app.egui_ctx {
        ctx.request_repaint();
    }
}

/// Opens or closes the dock panel of a scope that has a dock place, turning it on or off with it.
pub(crate) fn set_scope_shown(app: &mut crate::LightcraftApp, scope: Scope, show: bool) -> Result<(), String> {
    let mut workspace = current(app);
    let panel = Panel::of_scope(scope);
    sync(&mut workspace, &app.ui)?;
    if show {
        reveal(&mut workspace, panel)?;
        app.ui.scopes.turn_on(scope);
        app.dock_revealed = Some(panel);
    } else {
        set_visible(&mut workspace, panel, false)?;
        app.ui.scopes.hide(scope);
    }
    cancel_replaced_gesture(app, Some(&workspace));
    app.ui.docking = Some(workspace);
    Ok(())
}

/// Brings a docked scope's panel to the front.
pub(crate) fn reveal_scope(app: &mut crate::LightcraftApp, scope: Scope) -> Result<(), String> {
    let mut workspace = current(app);
    let panel = Panel::of_scope(scope);
    sync(&mut workspace, &app.ui)?;
    reveal(&mut workspace, panel)?;
    app.dock_revealed = Some(panel);
    commit(app, workspace);
    Ok(())
}

/// A scope's tab, dragged off the strip under the histogram.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScopeDrag(pub Scope);

impl DockDrag<Panel> for ScopeDrag {
    fn unit(&self, _layout: &Layout<Panel>) -> Option<DragUnit<Panel>> {
        Some(DragUnit::Panel(Panel::of_scope(self.0)))
    }
}

/// The scopes a dock drag of `unit` moves, or `None` when it moves any other panel too. The ones showing in their
/// groups come last, so the one that was in front is also in front once they are back under the histogram (each move
/// there brings its scope forward). `layout` is the one the dock drew, where the unit was named.
pub(crate) fn dragged_scopes(layout: &Layout<Panel>, unit: &DragUnit<Panel>) -> Option<Vec<Scope>> {
    let (panels, showing): (Vec<Panel>, Vec<Panel>) = match unit {
        DragUnit::Panel(panel) => (vec![*panel], Vec::new()),
        DragUnit::Group(lead) => {
            let place = layout.place(lead)?;
            match (layout.group(&place), layout.node_of(&place)) {
                (Some(group), _) => (group.panels.clone(), group.active_panel().copied().into_iter().collect()),
                (None, Some(Node::Tabs { panels, active, .. })) => (panels.clone(), panels.get(*active).copied().into_iter().collect()),
                _ => return None,
            }
        }
        DragUnit::Window(lead) => {
            let window = layout.floating.iter().find(|window| window.contains(lead))?;
            (window.panels().copied().collect(), window.groups().iter().filter_map(|group| group.active_panel().copied()).collect())
        }
        DragUnit::Column(lead) => {
            let column = layout.column(&layout.place(lead)?)?;
            (column.panels().copied().collect(), column.groups.iter().filter_map(|group| group.active_panel().copied()).collect())
        }
        _ => return None,
    };
    let (last, first): (Vec<Panel>, Vec<Panel>) = panels.into_iter().partition(|panel| showing.contains(panel));
    first.into_iter().chain(last).map(Panel::scope).collect::<Option<Vec<_>>>().filter(|scopes| !scopes.is_empty())
}

/// Where a scope's tab may be let go over the dock area: a dock spot, else a floating window. A spot that names panels
/// the narrow window's merged columns put in other groups than the saved layout has them in is a floating window too.
struct TabTarget<'a> {
    ctx: &'a egui::Context,
    dock: egui::Id,
    /// The layout the area shows, with the scope's panel floating: the spots are resolved against it.
    layout: &'a Layout<Panel>,
    /// The saved layout, which `view.scopePlace` applies the target to. The area's own differs from it where a narrow
    /// window draws columns merged as tabs.
    saved: &'a Layout<Panel>,
    /// The strip and histogram, where letting go leaves the tab as it was.
    strip: Option<egui::Rect>,
    space: &'a FloatSpace<Panel>,
    sizes: DockSizes,
    rtl: bool,
}

/// The `view.scopePlace` params a release makes, and what is marked for it.
struct TabDrop {
    params: Value,
    mark: DropMark,
}

/// The dock column and group `panel` is in, the part of a layout a target that names it depends on. `None` when it is in
/// none.
fn surroundings(layout: &Layout<Panel>, panel: &Panel) -> Option<(Option<Vec<Panel>>, Option<Vec<Panel>>)> {
    let place = layout.place(panel)?;
    let column = layout.column(&place).map(|column| column.panels().copied().collect());
    let group = layout.group(&place).map(|group| group.panels.clone());
    Some((column, group))
}

/// Whether the panels `to` names (its anchor, and the tab it goes before) have the same column and group in both
/// layouts, and the filmstrip the same side of the photo, so that it means the same in each. A target with no anchor
/// does.
fn same_surroundings(drawn: &Layout<Panel>, saved: &Layout<Panel>, to: &Target<Panel>) -> bool {
    let Target::At { anchor, placement, .. } = to else { return true };
    let before = match placement {
        DockPlacement::Tab { before, .. } => before.as_ref(),
        _ => None,
    };
    let strip_axis = |layout| strip_size(layout).map(|(axis, _)| axis);
    (*anchor != Panel::Filmstrip || strip_axis(drawn) == strip_axis(saved))
        && [Some(anchor), before].into_iter().flatten().all(|panel| surroundings(drawn, panel) == surroundings(saved, panel))
}

impl TabTarget<'_> {
    fn floating(&self, scope: Scope, at: egui::Pos2) -> Option<TabDrop> {
        let unit = DragUnit::Panel(Panel::of_scope(scope));
        let float = float_drop(&unit, self.space, at, Some(SCOPE_FLOAT), None, self.rtl);
        let Action::Float { rect, .. } = float.action else { return None };
        let rect = [rect.left(), rect.top(), rect.width(), rect.height()];
        Some(TabDrop { params: json!({"scope": scope, "place": "floating", "rect": rect}), mark: float.mark })
    }

    fn docked(&self, scope: Scope, at: egui::Pos2, action: Action<Panel>) -> Option<TabDrop> {
        let panel = Panel::of_scope(scope);
        let to = match &action {
            Action::Move { anchor, placement, .. } => Target::at(*anchor, placement.clone()),
            Action::MovePanel { to, .. } => to.clone(),
            _ => return None,
        };
        // a spot the saved layout does not have as it is drawn would be refused, or land elsewhere than marked
        if !same_surroundings(self.layout, self.saved, &to) {
            return self.floating(scope, at);
        }
        let params = json!({"scope": scope, "place": "docked", "to": serde_json::to_value(to).ok()?});
        let mut after = self.layout.clone();
        let region = after.apply_with_permissions(action, permissions).ok().and_then(|_| {
            let room = DockTargets::<Panel>::room(self.ctx, self.dock)?;
            let specs = specs();
            let spec = |panel: &Panel| specs.spec(panel);
            let protected = |panel: &Panel| permissions(panel).is_protected();
            placed_rect(&after, &[panel], room, &Placing::new(self.sizes, &spec, &protected), self.rtl)
        });
        let mark = match region {
            Some(region) => DropMark::region(region),
            None => {
                let (spot, applies) = DockTargets::<Panel>::resolve(self.ctx, self.dock, at)?;
                spot.mark(applies, self.rtl)?
            }
        };
        Some(TabDrop { params, mark })
    }
}

impl DropTarget<ScopeDrag> for TabTarget<'_> {
    type Drop = TabDrop;

    fn accept(&self, payload: &ScopeDrag, at: egui::Pos2, op: DropOperation) -> Option<TabDrop> {
        if !matches!(op, DropOperation::Move) || self.strip.is_some_and(|strip| strip.contains(at)) {
            return None;
        }
        // Ctrl or Cmd held at the release floats it, as for a docked panel.
        if drag::drop_modifiers(self.ctx).cmd {
            return self.floating(payload.0, at);
        }
        match resolve_drop(self.ctx, self.dock, self.layout, at, payload, &permissions) {
            Some(action) => self.docked(payload.0, at, action),
            None => self.floating(payload.0, at),
        }
    }

    fn mark(&self, drop: &TabDrop) -> DropMark {
        drop.mark
    }
}

/// Takes a scope's tab let go over the dock `area`, which shows `shown`, the `saved` workspace as fitted to the window.
fn drop_scope_tab(
    app: &mut crate::LightcraftApp,
    ui: &egui::Ui,
    shown: &Workspace,
    saved: &Workspace,
    area: &egui::Response,
    space: &FloatSpace<Panel>,
) {
    let Some(dragged) = drag::active::<ScopeDrag>(ui.ctx()) else { return };
    let panel = Panel::of_scope(dragged.0);
    // under the histogram the panel is in no layout, and the spots are resolved for a panel that is in one
    let mut trial = shown.clone();
    trial.locked = false;
    if !trial.layout().contains(&panel) {
        let mut location = Location::new(None, DockPlacement::tab(None));
        location.floating = Some(egui::Rect::from_min_size(area.rect.min, SCOPE_FLOAT));
        if open_at(&mut trial, panel, location).is_err() {
            return;
        }
    }
    let target = TabTarget {
        ctx: ui.ctx(),
        dock: area.id,
        layout: trial.layout(),
        saved: saved.layout(),
        strip: app.scope_strip,
        space,
        sizes: DockSizes::of_scope(ui),
        rtl: craft::ui::runtime::env::Env::of(ui).direction.is_rtl(),
    };
    let zone = DropZone::new(ui.layer_id(), area.rect);
    if let Some(dropped) = drag::zone_target::<ScopeDrag, _>(ui, egui::Id::unique("lc-scope-tab-drop"), zone, &target) {
        crate::panels::scopes::run_place(app, ui.ctx(), dragged.0, dropped.params);
    }
}

/// `ui.dock` params: a raw dock action, or an operation.
#[derive(Deserialize)]
#[serde(untagged)]
enum UiDock {
    Action { action: Action<Panel> },
    Operation(DockOperation),
}

/// A `ui.dock` operation, tagged by `operation`. `move` takes `target` (the anchor), `zone`
/// (default `center`) and `before`, which only applies to a center or tab move.
#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "camelCase")]
enum DockOperation {
    /// Show a panel at its last location and select it.
    Open {
        panel: Panel,
    },
    Close {
        panel: Panel,
    },
    Activate {
        panel: Panel,
    },
    Float {
        panel: Panel,
        rect: [f32; 4],
    },
    MoveFloating {
        panel: Panel,
        rect: [f32; 4],
    },
    Move {
        panel: Panel,
        target: Panel,
        #[serde(default)]
        zone: Option<ZoneName>,
        #[serde(default, deserialize_with = "present")]
        before: Option<Option<Panel>>,
    },
    SetStackOpen {
        panel: Panel,
        open: bool,
    },
    /// `height` is required; `null` clears it.
    ResizeStack {
        panel: Panel,
        #[serde(deserialize_with = "required")]
        height: Option<f32>,
    },
    ResizeSplit {
        path: Vec<bool>,
        size: SplitSize,
    },
}

/// A drop zone by name, as the control channel writes it. PascalCase names also parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ZoneName {
    Tab,
    #[serde(alias = "Center")]
    Center,
    #[serde(alias = "Left")]
    Left,
    #[serde(alias = "Right")]
    Right,
    #[serde(alias = "Top")]
    Top,
    #[serde(alias = "Bottom")]
    Bottom,
    Above,
    Below,
}

/// A present field, `null` included: `Some(None)` for `null`, `None` when absent.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// A required field that may be `null`.
fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<T, D::Error> {
    T::deserialize(deserializer)
}

/// Where a `move` puts the panel relative to `anchor`: `zone` (default `center`) and `before`,
/// with the side zones mapped onto the anchor's container ([`DockPlacement::for_zone`]).
fn placement(layout: &Layout<Panel>, anchor: &Panel, zone: Option<ZoneName>, before: Option<Option<Panel>>) -> Result<DockPlacement<Panel>, String> {
    let side = |side: DockSide| DockPlacement::for_zone(layout, anchor, side).map_err(error);
    match (zone.unwrap_or(ZoneName::Center), before) {
        (ZoneName::Tab | ZoneName::Center, Some(before)) => Ok(DockPlacement::tab(before)),
        (ZoneName::Tab, None) => Ok(DockPlacement::tab(None)),
        (ZoneName::Center, None) => Ok(DockPlacement::Split(DockSide::Center)),
        (_, Some(_)) => Err(error(DockError::InvalidPlacement)),
        (ZoneName::Left, None) => side(DockSide::Start),
        (ZoneName::Right, None) => side(DockSide::End),
        (ZoneName::Top, None) => side(DockSide::Top),
        (ZoneName::Bottom, None) => side(DockSide::Bottom),
        (ZoneName::Above, None) => Ok(DockPlacement::group(false, None)),
        (ZoneName::Below, None) => Ok(DockPlacement::group(true, None)),
    }
}

impl DockOperation {
    /// The dock action of an operation on a shown panel.
    fn action(self, layout: &Layout<Panel>) -> Result<Action<Panel>, String> {
        Ok(match self {
            Self::Open { panel } | Self::Activate { panel } => {
                if !layout.contains(&panel) {
                    return Err(error(DockError::MissingPanel));
                }
                if panel.scope().is_some() { Action::reveal(panel) } else { Action::activate(panel) }
            }
            Self::Close { panel } => Action::close(panel),
            Self::Float { panel, rect } => Action::float(panel, rect4(rect)),
            Self::MoveFloating { panel, rect } => Action::move_floating(panel, rect4(rect)),
            Self::Move { panel, target, zone, before } => Action::move_beside(panel, target, placement(layout, &target, zone, before)?),
            Self::SetStackOpen { panel, open } => Action::set_stack_open(panel, open),
            Self::ResizeStack { panel, height } => Action::resize_stack(panel, height),
            Self::ResizeSplit { path, size } => Action::resize_split(path, size),
        })
    }
}

/// Moves a single scope without taking a hidden scope's reopening location with it.
fn apply_dock_action(workspace: &mut Workspace, action: Action<Panel>) -> Result<(), String> {
    let panel = match &action {
        Action::Move { panel, .. } | Action::MovePanel { panel, .. } | Action::Float { panel, .. } | Action::Restore { panel, .. }
            if panel.scope().is_some() =>
        {
            *panel
        }
        Action::MoveGroup { .. } | Action::MoveColumn { .. } | Action::MoveWindow { .. } => return apply_container_move(workspace, action),
        _ => return apply(workspace, action),
    };
    let mut next = workspace.clone();
    preserve_scope_place(&mut next, panel, None)?;
    apply(&mut next, action)?;
    if next.layout() != workspace.layout() {
        *workspace = next;
    }
    Ok(())
}

/// Moves a group, column or floating window. A shown scope inside it that ends elsewhere is handled as a single
/// moved scope is: a hidden scope anchored on it keeps its own place, unless that is where the moved container
/// puts the scope's kind of place as well.
fn apply_container_move(workspace: &mut Workspace, action: Action<Panel>) -> Result<(), String> {
    let mut after = workspace.clone();
    apply(&mut after, action.clone())?;
    let mut next = workspace.clone();
    for scope in Scope::ALL {
        let panel = Panel::of_scope(scope);
        if workspace.layout().contains(&panel)
            && after.layout().contains(&panel)
            && workspace.layout().location(&panel).ok() != after.layout().location(&panel).ok()
        {
            preserve_scope_place(&mut next, panel, Some(scope_place_in(after.layout(), panel)))?;
        }
    }
    apply(&mut next, action)?;
    if next.layout() != workspace.layout() {
        *workspace = next;
    }
    Ok(())
}

/// Applies one `ui.dock` command, returning the panel it selected for the window to show.
fn run(workspace: &mut Workspace, params: &Value) -> Result<Option<Panel>, String> {
    validate(workspace)?;
    if !params.is_object() {
        return Err("ui.dock params must be an object".into());
    }
    let command: UiDock = serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
    let action = match command {
        // Activating a closed panel shows it at its last location first.
        UiDock::Operation(DockOperation::Activate { panel }) if panel.scope().is_none() && !workspace.layout().contains(&panel) => {
            let mut next = workspace.clone();
            next.model.set_visible(panel, true, None, next.locked, permissions).map_err(error)?;
            apply(&mut next, Action::activate(panel))?;
            *workspace = next;
            return Ok(Some(panel));
        }
        // Opening any other panel shows it at its place and brings it forward, its column as it is.
        UiDock::Operation(DockOperation::Open { panel }) if panel.scope().is_none() => return reveal(workspace, panel).map(|()| Some(panel)),
        // A closed scope reopens at its recorded place or in its home column.
        UiDock::Operation(DockOperation::Open { panel } | DockOperation::Activate { panel }) if !workspace.layout().contains(&panel) => {
            return reveal(workspace, panel).map(|()| Some(panel));
        }
        UiDock::Action { action } => action,
        UiDock::Operation(operation) => {
            // Moving or floating a scope that is not shown opens it first.
            let closed = match &operation {
                DockOperation::Move { panel, .. } | DockOperation::Float { panel, .. } => Some(*panel),
                _ => None,
            }
            .filter(|panel| panel.scope().is_some() && !workspace.layout().contains(panel));
            if let Some(panel) = closed {
                let mut next = workspace.clone();
                let hidden_fellow = workspace.hidden().iter().find(|(hidden, _)| *hidden != panel && hidden.scope().is_some());
                set_visible(&mut next, panel, true)?;
                // A closed group can reopen together. Only the requested scope is being moved.
                if let Some(&(fellow, _)) = hidden_fellow {
                    set_visible(&mut next, fellow, false)?;
                }
                let action = operation.action(next.layout())?;
                apply_dock_action(&mut next, action)?;
                *workspace = next;
                return Ok(None);
            }
            operation.action(workspace.layout())?
        }
    };
    let selected = match &action {
        Action::Activate { panel, .. } | Action::Reveal { panel, .. } | Action::Open { panel, .. } | Action::OpenAt { panel, .. } => Some(*panel),
        _ => None,
    };
    apply_dock_action(workspace, action)?;
    Ok(selected)
}

fn from_ui(app: &crate::LightcraftApp) -> Workspace {
    docked(
        crate::state::LEFT_WIDTH.clamp(app.ui.left_width),
        crate::state::RIGHT_WIDTH.clamp(app.ui.right_width),
        crate::state::FILM_HEIGHT.clamp(app.ui.film_height),
    )
}

/// The path of the split the filmstrip's frame is in, and whether it is its second child.
pub(crate) fn strip_split(layout: &Layout<Panel>) -> Option<(Vec<bool>, bool)> {
    let place = layout.place(&Panel::Filmstrip)?;
    let (second, split) = place.tree_path()?.split_last()?;
    Some((split.to_vec(), *second))
}

/// Whether the filmstrip is right under the photo, with nothing else in between or beside it.
fn strip_under_photo(layout: &Layout<Panel>) -> bool {
    let place = layout.location(&Panel::Filmstrip);
    place.is_ok_and(|place| place.placement == DockPlacement::Split(DockSide::Bottom) && place.sibling == [Panel::Canvas])
}

/// The size the filmstrip's place gives it, and the axis it is along: its height above or below the
/// photo, its width beside it. No size where the place has none of its own yet. `None` where the size
/// is not the filmstrip's: closed, floating, in a frame or dock column it shares, or next to other panels
/// only.
fn strip_size(layout: &Layout<Panel>) -> Option<(Axis, Option<f32>)> {
    let place = layout.place(&Panel::Filmstrip)?;
    if let Some(column) = layout.column(&place) {
        let docked = matches!(place, PanelPlace::Dock { .. });
        return (docked && column.panels().all(|panel| *panel == Panel::Filmstrip)).then_some((Axis::X, column.width));
    }
    let (is_second, parent) = place.tree_path()?.split_last()?;
    let Node::Split { axis, size, first, second, .. } = node_at(layout.root.as_ref()?, parent)? else { return None };
    let (frame, beside) = if *is_second { (second, first) } else { (first, second) };
    if tree_panels(frame) != [&Panel::Filmstrip] || !tree_panels(beside).contains(&&Panel::Canvas) {
        return None;
    }
    let points = match (*size, *is_second) {
        (SplitSize::FixedFirst(points), false) | (SplitSize::FixedSecond(points), true) => Some(points),
        _ => None,
    };
    Some((*axis, points))
}

/// A filmstrip above or below the photo.
struct StripRow {
    /// Its split, as [`strip_split`] has it.
    split: (Vec<bool>, bool),
    /// The height that split gives it, whichever way it is stored.
    height: f32,
    /// The height it and the photo share when it is as high as it may be: all but what other panels above or below the
    /// photo take.
    shared: f32,
}

/// The filmstrip above or below the photo in a dock area `high` points high.
fn strip_row(layout: &Layout<Panel>, high: f32) -> Option<StripRow> {
    strip_size(layout).filter(|(axis, _)| *axis == Axis::Y)?;
    let split = strip_split(layout)?;
    let photo = layout.place(&Panel::Canvas)?;
    let (mut node, path) = (layout.root.as_ref()?, photo.tree_path()?);
    // On the way down to the photo it has `room - part * strip` points: `part` is 0 down to the strip's split, 1 right
    // inside it, and less where a split further in shares them out. A strip at its FILM_SHARE of what the two share
    // leaves them `shared`.
    let shared = |room: f32, part: f32| room / (1.0 - crate::state::FILM_SHARE * (1.0 - part));
    let (mut height, mut room, mut part) = (0.0, high, 0.0);
    for (depth, &in_second) in path.iter().enumerate() {
        let Node::Split { axis, size, first, second, .. } = node else { break };
        if *axis == Axis::Y {
            let before = room;
            match (*size, in_second) {
                (SplitSize::FixedFirst(other), true) | (SplitSize::FixedSecond(other), false) => room -= other,
                (SplitSize::Ratio(share), _) => {
                    let share = if in_second { 1.0 - share } else { share };
                    (room, part) = (room * share, part * share);
                }
                // a height of its own, unless there is less for it
                (SplitSize::FixedFirst(own), false) | (SplitSize::FixedSecond(own), true) if shared(own, 0.0) < shared(room, part) => {
                    (room, part) = (own, 0.0);
                }
                _ => {}
            }
            if path[..depth] == split.0 {
                height = before - room;
                (room, part) = (before, 1.0);
            }
        }
        node = if in_second { second } else { first };
    }
    Some(StripRow { split, height, shared: shared(room, part) })
}

/// The width of a filmstrip that shares the photo's room, rather than a dock column's. Its least where its split
/// stores a share or the photo's width: the dock area then gives it no more than the photo's minimum leaves.
fn strip_beside_photo(workspace: &Workspace) -> Option<f32> {
    let layout = workspace.layout();
    layout.place(&Panel::Filmstrip)?.tree_path()?;
    let (_, width) = strip_size(layout).filter(|(axis, _)| *axis == Axis::X)?;
    Some(width.unwrap_or(crate::state::FILM_WIDTH.min))
}

/// Gives the filmstrip `height` or `width`, whichever its place has.
fn resize_strip(workspace: &mut Workspace, height: Option<f32>, width: Option<f32>) -> Result<(), String> {
    let layout = workspace.layout();
    let Some((axis, _)) = strip_size(layout) else { return Ok(()) };
    let Some(points) = (if axis == Axis::X { width } else { height }) else { return Ok(()) };
    let action = match strip_split(layout) {
        Some((split, second)) => Action::resize_split(split, if second { SplitSize::FixedSecond(points) } else { SplitSize::FixedFirst(points) }),
        None => Action::resize_column(Panel::Filmstrip, points),
    };
    apply(workspace, action)
}

/// The size the split the filmstrip's frame is in stores.
fn strip_split_size(layout: &Layout<Panel>) -> Option<SplitSize> {
    match node_at(layout.root.as_ref()?, &strip_split(layout)?.0)? {
        Node::Split { size, .. } => Some(*size),
        _ => None,
    }
}

/// Runs `edit` and gives the filmstrip the size it last had that way round where that puts it in a new place, or in its
/// place anew. A share of the room that `edit` leaves alone stays.
fn keep_strip_size<T>(workspace: &mut Workspace, ui: &crate::UiState, edit: impl FnOnce(&mut Workspace) -> Result<T, String>) -> Result<T, String> {
    let place = |workspace: &Workspace| (workspace.layout().place(&Panel::Filmstrip), strip_size(workspace.layout()).map(|(axis, _)| axis));
    // other panels can change where in the tree a split is, not what it stores
    let split = |workspace: &Workspace| {
        let layout = workspace.layout();
        (strip_size(layout).map(|(axis, _)| axis), strip_split(layout).map(|(_, second)| second), strip_split_size(layout))
    };
    let before = (place(workspace), split(workspace));
    let done = edit(workspace)?;
    let anew = match strip_size(workspace.layout()) {
        Some((_, Some(_))) => before.0 != place(workspace),
        Some((_, None)) => before.1 != split(workspace),
        None => false,
    };
    if anew {
        resize_strip(workspace, Some(ui.film_height), Some(ui.film_width))?;
    }
    Ok(done)
}

/// Whether `params` of `ui.dock` give a split a size, which stands as it is.
fn sizes_split(params: &Value) -> bool {
    matches!(
        serde_json::from_value(params.clone()),
        Ok(UiDock::Action { action: Action::ResizeSplit { .. } } | UiDock::Operation(DockOperation::ResizeSplit { .. }))
    )
}

/// Whether the view on show has a filmstrip: the grids and People show the photos themselves.
fn view_has_strip(app: &crate::LightcraftApp) -> bool {
    !app.ui.view.is_grid() && app.ui.view != crate::state::ViewMode::People
}

/// `workspace` without the filmstrip, as a view that has none shows it; the saved layout keeps the
/// panel where it is. Also the split its frame leaves with it: the path of that split and which
/// child is left in its place, for [`saved_path`].
fn without_strip(workspace: &Workspace) -> (Workspace, Option<(Vec<bool>, bool)>) {
    let mut shown = workspace.clone();
    // only what is drawn changes, so a lock does not matter
    if shown.model.apply(Action::close(Panel::Filmstrip), false, permissions).is_err() {
        return (workspace.clone(), None);
    }
    let layout = workspace.layout();
    let gone = layout.place(&Panel::Filmstrip).and_then(|place| {
        let (PanelPlace::Node(path) | PanelPlace::Dock { path, .. }) = &place else { return None };
        let frame = node_at(layout.root.as_ref()?, path)?;
        let (second, split) = path.split_last()?;
        // a frame it shares stays, and its split with it
        (tree_panels(frame) == [&Panel::Filmstrip]).then(|| (split.to_vec(), !*second))
    });
    (shown, gone)
}

/// A split's path in the saved layout, from its path in the one [`without_strip`] shows.
fn saved_path(path: Vec<bool>, gone: Option<&(Vec<bool>, bool)>) -> Vec<bool> {
    match gone {
        Some((at, kept)) if path.starts_with(at) => [at.as_slice(), &[*kept], &path[at.len()..]].concat(),
        _ => path,
    }
}

/// `workspace` with the filmstrip under the photo at `height`, as a window too narrow for one beside it shows it;
/// the saved layout keeps its place. Also what [`without_strip`] says of the frame it left.
fn strip_below(workspace: &Workspace, height: f32) -> Option<(Workspace, Option<(Vec<bool>, bool)>)> {
    let (mut shown, gone) = without_strip(workspace);
    let below = DockPlacement::Split(DockSide::Bottom);
    shown.model.apply(Action::open_at(Panel::Filmstrip, Panel::Canvas, below), false, permissions).ok()?;
    resize_strip(&mut shown, Some(height), Some(height)).ok()?;
    Some((shown, gone))
}

/// The filmstrip's place in the layout the dock draws, before the dock columns give way to a narrow window.
struct StripInView {
    workspace: Workspace,
    /// What [`without_strip`] says of the frame it left.
    gone: Option<(Vec<bool>, bool)>,
    /// Whether it is under the photo, where the saved layout has it beside the photo.
    moved: bool,
}

/// `workspace` as the view on show has it in a dock area `room` points wide: without the filmstrip in a view that has
/// none, and with one beside the photo that does not fit there under the photo.
fn strip_in_view(app: &crate::LightcraftApp, workspace: &Workspace, room: f32) -> StripInView {
    let (drawn, gone) = if view_has_strip(app) { (workspace.clone(), None) } else { without_strip(workspace) };
    if strip_beside_photo(&drawn).is_some()
        && !fits_at_minimum(&drawn, room)
        && let Some((workspace, gone)) = strip_below(&drawn, app.ui.film_height)
    {
        return StripInView { workspace, gone, moved: true };
    }
    StripInView { workspace: drawn, gone, moved: false }
}

/// Makes a filmstrip above or below the photo no higher than [`crate::state::film_height`] lets it be in a dock area
/// `high` points high.
fn cap_strip(workspace: &mut Workspace, high: f32) {
    if let Some(StripRow { height, shared, .. }) = strip_row(workspace.layout(), high)
        && let fits = crate::state::film_height(height, shared)
        && fits < height
    {
        let _ = resize_strip(workspace, Some(fits), Some(fits));
    }
}

/// Whether `action` puts something at the filmstrip. Not at the edge of the whole area, where the anchor is only any
/// docked panel.
fn lands_on_strip(action: &Action<Panel>) -> bool {
    matches!(
        action,
        Action::Move { anchor: Panel::Filmstrip, placement, .. }
        | Action::MovePanel { to: Target::At { anchor: Panel::Filmstrip, placement, .. }, .. }
        | Action::MoveGroup { to: Target::At { anchor: Panel::Filmstrip, placement, .. }, .. }
        | Action::MoveColumn { to: Target::At { anchor: Panel::Filmstrip, placement, .. }, .. }
        | Action::MoveWindow { to: Target::At { anchor: Panel::Filmstrip, placement, .. }, .. }
            if !matches!(placement, DockPlacement::Edge(_))
    )
}

fn sync(workspace: &mut Workspace, ui: &crate::UiState) -> Result<(), String> {
    let panels = [
        (Panel::Library, ui.left_panel),
        (Panel::Tools, ui.right != crate::state::RightPanel::None),
        (Panel::Presets, ui.presets),
        (Panel::Filmstrip, ui.filmstrip),
    ];
    // A scope without a dock place is under the histogram: it is never opened here. The ones to show go first, as
    // reopening one of a group closed together brings back the others.
    let mut scopes: Vec<_> = Scope::ALL
        .into_iter()
        .map(|scope| (Panel::of_scope(scope), ui.scopes.is_on(scope)))
        .filter(|(panel, _)| has_place(workspace, *panel))
        .collect();
    scopes.sort_by_key(|(_, visible)| !*visible);
    if panels.iter().chain(&scopes).all(|(panel, visible)| workspace.layout().contains(panel) == *visible) {
        return Ok(());
    }
    // Apply pending visibility changes together. A refused close in a locked workspace leaves
    // the other panels and their recorded places alone as well.
    let mut next = workspace.clone();
    // (a layout saved before the filmstrip was a panel gets it in its home, under the photo)
    keep_strip_size(&mut next, ui, |next| panels.into_iter().chain(scopes).try_for_each(|(panel, visible)| set_visible(next, panel, visible)))?;
    *workspace = next;
    Ok(())
}

/// Refuses a `ui.set` that brings another layout into a locked workspace and leaves it locked, so that a whole layout
/// does not move, float or close what a command may not. Also one that differs only in a size or a front tab: those
/// have their own commands. A damaged layout can still be replaced.
pub(crate) fn check_lock(now: &crate::UiState, next: &crate::UiState) -> Result<(), String> {
    let Some(now) = now.docking.as_ref().filter(|now| now.locked && validate(now).is_ok()) else { return Ok(()) };
    // no layout at all would come back as a new, unlocked one
    if next.docking.as_ref().is_none_or(|next| next.locked && now.layout() != next.layout()) {
        return Err("Unlock the workspace to change its layout".into());
    }
    Ok(())
}

/// Puts the panel visibility `state` asks for into its layout at once, so that the reply to a `ui.set` with `params`
/// says what came of it. A locked layout keeps its panels: closing one the request names is refused, and one it does
/// not name shows as the layout has it.
pub(crate) fn set_visibility(state: &mut crate::UiState, params: &Value) -> Result<(), String> {
    let Some(mut workspace) = state.docking.take() else { return Ok(()) };
    if workspace.locked {
        let kept = |key: &str, panel| params.get(key).is_none() && workspace.layout().contains(&panel);
        state.left_panel |= kept("leftPanel", Panel::Library);
        state.presets |= kept("presets", Panel::Presets);
        state.filmstrip |= kept("filmstrip", Panel::Filmstrip);
        if state.right == crate::state::RightPanel::None && kept("right", Panel::Tools) {
            state.right = crate::state::RightPanel::Edit;
        }
        Scope::ALL.into_iter().filter(|&scope| kept("scopes", Panel::of_scope(scope))).for_each(|scope| state.scopes.turn_on(scope));
    }
    let synced = sync(&mut workspace, state);
    state.docking = Some(workspace);
    synced
}

fn publish_visibility(app: &mut crate::LightcraftApp, workspace: &Workspace) {
    let layout = workspace.layout();
    app.ui.left_panel = layout.contains(&Panel::Library);
    app.ui.presets = layout.contains(&Panel::Presets);
    app.ui.filmstrip = layout.contains(&Panel::Filmstrip);
    match strip_size(layout) {
        Some((Axis::X, Some(width))) => app.ui.film_width = crate::state::FILM_WIDTH.clamp(width),
        Some((Axis::Y, Some(height))) => app.ui.film_height = crate::state::FILM_HEIGHT.clamp(height),
        _ => {}
    }
    for scope in Scope::ALL {
        let panel = Panel::of_scope(scope);
        if !has_place(workspace, panel) {
            continue;
        }
        if layout.contains(&panel) {
            app.ui.scopes.turn_on(scope);
        } else {
            app.ui.scopes.hide(scope);
        }
    }
    if !layout.contains(&Panel::Tools) {
        app.ui.right = crate::state::RightPanel::None;
    } else if app.ui.right == crate::state::RightPanel::None {
        app.ui.right = crate::state::RightPanel::Edit;
    }
    for (panel, width, limits) in
        [(Panel::Library, &mut app.ui.left_width, crate::state::LEFT_WIDTH), (Panel::Tools, &mut app.ui.right_width, crate::state::RIGHT_WIDTH)]
    {
        let Ok(location) = layout.location(&panel) else {
            continue;
        };
        let column = location.group.as_ref().and_then(|group| group.column);
        let value = match (location.floating, column, &location.placement, location.size) {
            (Some(rect), ..) => Some(rect.width()),
            (None, Some(column), ..) => column.width,
            (None, None, DockPlacement::Split(DockSide::Start), Some(SplitSize::FixedFirst(width)))
            | (None, None, DockPlacement::Split(DockSide::End), Some(SplitSize::FixedSecond(width))) => Some(width),
            // A vertical split stores height, and the opposite fixed side sizes a sibling.
            _ => None,
        };
        if let Some(value) = value {
            *width = limits.clamp(value);
        }
    }
}

pub(crate) fn exposed(app: &crate::LightcraftApp, panel: Panel) -> bool {
    app.ui.docking.as_ref().is_none_or(|workspace| exposed_in(workspace, panel))
}

/// The layout a toggle of `panel` goes by: the drawn one, as in a narrow window the panel can be a tab behind another
/// though the saved layout gives it a place of its own. The saved one for the filmstrip in a view without it.
fn toggled_in(app: &crate::LightcraftApp, panel: Panel) -> Option<std::borrow::Cow<'_, Workspace>> {
    if panel == Panel::Filmstrip && !view_has_strip(app) {
        return app.ui.docking.as_ref().map(std::borrow::Cow::Borrowed);
    }
    drawn_workspace(app)
}

/// Whether `panel` is in front where the window draws it, for a toggle that brings it forward otherwise.
pub(crate) fn in_front(app: &crate::LightcraftApp, panel: Panel) -> bool {
    toggled_in(app, panel).is_none_or(|workspace| exposed_in(&workspace, panel))
}

/// Whether `panel` is in a column collapsed to icons, where bringing it forward ([`reveal`]) shows nothing.
pub(crate) fn in_icons(app: &crate::LightcraftApp, panel: Panel) -> bool {
    toggled_in(app, panel).is_some_and(|workspace| workspace.layout().opens_in_flyout(&panel))
}

pub(crate) fn reveal_command(app: &mut crate::LightcraftApp, id: &str) -> Result<(), String> {
    let panel = if id == "panel.presets" && app.ui.presets {
        Some(Panel::Presets)
    } else if id == "app.showInFolders" || id == "view.leftPanel" && app.ui.left_panel {
        // (Show in Folders scrolls the sidebar)
        Some(Panel::Library)
    } else if id == "view.filmstrip" && app.ui.filmstrip {
        Some(Panel::Filmstrip)
    } else if (id.starts_with("panel.") && id != "panel.close" && id != "panel.presets"
        || id == "view.rightPanel"
        || id == "view.colorMixer"
        || id == "photo.convertNegative"
        || id.starts_with("section.")
        || id.starts_with("tool.") && id != "tool.none" && id != "tool.wbOptions")
        && app.ui.right != crate::state::RightPanel::None
    {
        Some(Panel::Tools)
    } else {
        None
    };
    if let Some(panel) = panel {
        let mut workspace = current(app);
        sync(&mut workspace, &app.ui)?;
        reveal(&mut workspace, panel)?;
        cancel_replaced_gesture(app, Some(&workspace));
        app.ui.docking = Some(workspace);
        app.dock_revealed = Some(panel);
        // wherever the command ran, a pass follows that brings the panel to the front ([`show`])
        if let Some(ctx) = &app.egui_ctx {
            ctx.request_repaint();
        }
    }
    Ok(())
}

/// A docked row cannot own a floating frame. For overlapping floating panels, trust egui's stacking
/// order except where a new, moved or resized frame (as drawn) holds the pointer before its layer has caught up: a
/// row in a floating panel rejects such a frame of any other window, whether it covers the row partly or fully.
pub(crate) fn panel_drop_target(ui: &egui::Ui, rect: egui::Rect, pointer: Option<egui::Pos2>) -> bool {
    visible_target(ui, rect, pointer, |ctx, visible, pos| {
        let Some(dock) = drawn_dock(ctx) else { return under_floating_window(ctx, visible, pos) };
        let on_dock = dock.layer == ui.layer_id();
        let own = if on_dock { None } else { ctx.data(|data| data.get_temp::<Option<u64>>(own_window_key())).flatten() };
        any_floating_frame(ctx, |frame| frame.drawn.contains(pos) && (on_dock || (dock.changed.contains(&frame.id) && own != Some(frame.id))))
    })
}

/// Check the target's actual egui layer even while a different widget owns the drag.
pub(crate) fn drop_target(ui: &egui::Ui, rect: egui::Rect, pointer: Option<egui::Pos2>) -> bool {
    visible_target(ui, rect, pointer, under_floating_window)
}

/// [`drop_target`] for a target of the document view, which never lies inside a floating dock window: any floating
/// window under the pointer covers it, also one that is large enough to hold the whole target.
pub(crate) fn document_drop_target(ui: &egui::Ui, rect: egui::Rect, pointer: Option<egui::Pos2>) -> bool {
    visible_target(ui, rect, pointer, |ctx, _, pos| floating_frame_at(ctx, pos))
}

fn visible_target(
    ui: &egui::Ui,
    rect: egui::Rect,
    pointer: Option<egui::Pos2>,
    covered: impl Fn(&egui::Context, egui::Rect, egui::Pos2) -> bool,
) -> bool {
    pointer.is_some_and(|pos| {
        let visible = rect.intersect(ui.clip_rect());
        visible.contains(pos) && ui.ctx().layer_id_at(pos) == Some(ui.layer_id()) && !covered(ui.ctx(), visible, pos)
    })
}

fn float_bounds_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-float-bounds")
}

/// The framework keeps floating windows inside the dock bounds without updating their saved rects.
/// Preserve the integrated title bar's protection for windows placed across the top of the body: it reaches up to the
/// window's saved top, above where the frame is drawn.
pub(crate) fn floating_window_at(ctx: &egui::Context, pos: egui::Pos2) -> bool {
    any_floating_frame(ctx, |frame| frame.protected.contains(pos))
}

/// Whether a floating dock window covers `pos` where it is drawn, for a drop: the frame as the current pass draws it,
/// without the title bar's protection above it.
pub(crate) fn floating_frame_at(ctx: &egui::Context, pos: egui::Pos2) -> bool {
    any_floating_frame(ctx, |frame| frame.drawn.contains(pos))
}

/// A floating dock window's frame: where the area draws it, and that rect reaching up to the window's saved top.
struct Frame {
    id: u64,
    drawn: egui::Rect,
    protected: egui::Rect,
}

/// Where [`show`] keeps the layout and dock layer the area draws in this pass, with the number of the pass.
fn drawn_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-drawn")
}

#[derive(Clone)]
struct DrawnDock {
    pass: u64,
    workspace: Arc<Workspace>,
    layer: egui::LayerId,
    /// Each floating window's id and the frame it is drawn in this pass.
    frames: Vec<(u64, egui::Rect)>,
    /// The floating windows whose drawn frame is new or differs from the pass just before, so that egui's layer for
    /// them may not match what is on screen yet.
    changed: Vec<u64>,
}

/// Where [`Content::body`] keeps the id of the floating window whose panel it draws, while it draws.
fn own_window_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-own-window")
}

fn drawn_dock(ctx: &egui::Context) -> Option<DrawnDock> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|data| data.get_temp::<DrawnDock>(drawn_key())).filter(|dock| dock.pass == pass)
}

/// The workspace whose floating windows are the ones on screen now: the layout the current pass draws, once the dock
/// has begun to draw it; before that (the title bar comes first) the layout the last pass left, without the filmstrip
/// in a view that shows none.
fn floating_layout(ctx: &egui::Context) -> Option<Arc<Workspace>> {
    drawn_dock(ctx).map(|dock| dock.workspace).or_else(|| {
        let (rendered, strip) = ctx.data(|data| (data.get_temp::<Option<Arc<Workspace>>>(rendered_key()), data.get_temp(strip_shown_key())));
        rendered.flatten().map(|rendered| if strip == Some(false) { Arc::new(without_strip(&rendered).0) } else { rendered })
    })
}

/// Whether `test` holds for the frame of a floating dock window, as the pass draws it.
fn any_floating_frame(ctx: &egui::Context, test: impl Fn(Frame) -> bool) -> bool {
    let bounds = ctx.data(|data| data.get_temp::<(egui::Rect, f32, bool)>(float_bounds_key()));
    let Some(layout) = floating_layout(ctx) else { return false };
    layout.layout().floating.iter().any(|window| floating_frame(ctx, window, bounds).is_some_and(&test))
}

/// The frame of a floating dock window as the area draws it, within `bounds` as the area recorded them (`(bounds,
/// chrome, rtl)`), or its saved rect before the area has recorded any. `None` for a window without panels.
fn floating_frame(ctx: &egui::Context, window: &craft::behavior::dock::Floating<Panel>, bounds: Option<(egui::Rect, f32, bool)>) -> Option<Frame> {
    let Some((bounds, chrome, rtl)) = bounds else { return Some(Frame { id: window.id, drawn: window.rect, protected: window.rect }) };
    // DockArea uses the first panel's limits for the entire floating frame, before fitting it to the body.
    let &anchor = window.panels().next()?;
    let limits = panel_limits(anchor).around(egui::vec2(0.0, chrome));
    let frame = egui::Rect::from_min_size(window.rect.min, limits.clamp(window.rect.size()));
    let frame = held_frame(ctx, window, frame, (bounds, chrome, rtl)).unwrap_or(frame);
    let drawn = craft::ui::contract::keep_inside(frame, bounds).intersect(bounds);
    let mut protected = drawn;
    protected.min.y = protected.min.y.min(window.rect.top());
    Some(Frame { id: window.id, drawn, protected })
}

/// Where DockArea draws a window whose column is collapsed to icons, or whose every group is minimized: the column
/// fixes the height (and for icons the width), while the saved rect keeps the expanded size. `frame` is the rect
/// within the panel limits, `(bounds, chrome, rtl)` what the area recorded. `None` for any other window.
fn held_frame(
    ctx: &egui::Context,
    window: &craft::behavior::dock::Floating<Panel>,
    frame: egui::Rect,
    (bounds, chrome, rtl): (egui::Rect, f32, bool),
) -> Option<egui::Rect> {
    let column = &window.column;
    if !column.iconic && !column.groups.iter().all(|group| group.minimized) {
        return None;
    }
    let sizes = IconicSizes::of(ctx);
    let spec_of = |panel: &Panel| Specs { language: String::new() }.spec(panel);
    let edge = window.edge.unwrap_or_else(|| WindowColumn::nearer_edge(window.rect, bounds, rtl));
    if column.iconic {
        let size = egui::vec2(sizes.column.width(column, &spec_of), sizes.icons_height(column));
        // a collapsed column's width is its own: it hangs from the saved rect
        WindowColumn::collapsed(edge, size, sizes.column.iconic_bounds(column, &spec_of)).shown(window.rect, chrome, rtl)
    } else {
        WindowColumn::minimized(edge, sizes.column.minimized_height(column)?).shown(frame, chrome, rtl)
    }
}

/// The print view's geometry check for a floating window covering a target outside that window.
fn under_floating_window(ctx: &egui::Context, rect: egui::Rect, pos: egui::Pos2) -> bool {
    any_floating_frame(ctx, |frame| frame.drawn.contains(pos) && !frame.drawn.contains_rect(rect))
}

/// Ends the dock's running gestures without a drop: a tab or group drag, and a held divider or
/// floating-window move, which would otherwise go on resizing a layout that was replaced.
fn cancel_gestures(ctx: &egui::Context) {
    craft::ui::runtime::drag::cancel(ctx, CancelReason::HostChanged);
    craft::ui::runtime::edit::cancel_all(ctx, CancelReason::HostChanged);
}

/// Explicit host commands replace the snapshot before rendering. Cancel only their old
/// gestures; actions returned by the renderer must keep continuous resizing alive.
pub(crate) fn cancel_replaced_gesture(app: &crate::LightcraftApp, workspace: Option<&Workspace>) {
    let replaced = match (app.ui.docking.as_ref(), workspace) {
        (Some(old), Some(next)) => old.locked != next.locked || old.layout() != next.layout() || old.hidden() != next.hidden(),
        (None, None) => false,
        _ => true,
    };
    if replaced && let Some(ctx) = &app.tasks.repaint {
        cancel_gestures(ctx);
    }
}

pub fn command(app: &mut crate::LightcraftApp, reset: bool, params: &Value) -> Result<Value, String> {
    command_impl(app, reset, params, false)
}

fn command_impl(app: &mut crate::LightcraftApp, reset: bool, params: &Value, renderer_action: bool) -> Result<Value, String> {
    let mut workspace = current(app);
    let selected = if reset {
        workspace = default_workspace();
        // the default layout brings the strip's height; its width beside the photo is only here
        app.ui.film_width = crate::state::FILM_WIDTH.default;
        // The usual LightCraft starting workspace shows its current tool beside the photo.
        set_visible(&mut workspace, Panel::Library, false)?;
        set_visible(&mut workspace, Panel::Presets, false)?;
        None
    } else {
        sync(&mut workspace, &app.ui)?;
        if sizes_split(params) { run(&mut workspace, params)? } else { keep_strip_size(&mut workspace, &app.ui, |workspace| run(workspace, params))? }
    };
    if !renderer_action {
        cancel_replaced_gesture(app, Some(&workspace));
        if let Some(panel) = selected {
            app.dock_revealed = Some(panel);
            if let Some(ctx) = &app.egui_ctx {
                ctx.request_repaint();
            }
        }
    }
    publish_visibility(app, &workspace);
    app.ui.docking = Some(workspace);
    Ok(json!({"docking": app.ui.docking}))
}

/// The panels' names, limits and rights in the interface language: the spec model the dock reads,
/// kept in a `Tracked` so the dock reads it again only when the language changes.
#[derive(Clone, Debug, PartialEq, PlainData)]
struct Specs {
    language: String,
}

impl PanelSpecs<Panel> for Specs {
    fn spec(&self, panel: &Panel) -> PanelSpec {
        let spec = PanelSpec::new(crate::i18n::tr(panel.label()).to_string()).limits(panel_limits(*panel));
        // LightCraft's panels frame and pad their own content, as they did before the dock: the dock shows their
        // bodies edge to edge, without its panel padding (only a document's group does that; LightCraft has no OS
        // windows for the kind to change). A framework gap: no body-padding option of its own.
        match panel {
            Panel::Canvas => spec.canvas(),
            // Tools lays out its own body. A dock measurement pass would rebuild its memoized sliders. The filmstrip's
            // cells are laid out in LightCraft's own spacing.
            Panel::Tools | Panel::Filmstrip => spec.window_kind(WindowKind::Document).host_body(),
            _ => spec.window_kind(WindowKind::Document),
        }
    }

    fn permissions(&self, panel: &Panel) -> Permissions {
        permissions(panel)
    }
}

thread_local! {
    /// The workspace the dock shows, the same `Arc` while the layout and the closed panels' places stay
    /// the same, so the dock's derived values follow its revision; and the spec model in the language it
    /// was built for.
    static SHOWN: RefCell<Option<Arc<DockModel>>> = const { RefCell::new(None) };
    static SPECS: RefCell<Option<Arc<Tracked<Specs>>>> = const { RefCell::new(None) };
}

/// Room the dock takes beyond its columns' minimum widths: a column's card inset, and the gap between a dock and the
/// photo. Generous rather than exact (the framework's values follow the theme), so a fit that counts them never
/// leaves the columns spilling over the photo.
const COLUMN_CHROME: f32 = 16.0;
const DOCK_GAP: f32 = 8.0;

/// One docked column as the fit sees it: a panel of its first group, its stored width and the least width its
/// panels allow.
struct DockedColumn {
    first: Panel,
    width: f32,
    min: f32,
}

/// The docked columns that have a width of their own, and how many docks hold them.
fn docked_columns(workspace: &Workspace) -> (Vec<DockedColumn>, usize) {
    let mut docked = Vec::new();
    let mut docks = 0;
    let mut nodes: Vec<_> = workspace.layout().root.iter().collect();
    while let Some(node) = nodes.pop() {
        match node {
            Node::Split { first, second, .. } => nodes.extend([&**first, &**second]),
            Node::Dock { columns, .. } => {
                let before = docked.len();
                for column in columns {
                    let panels = || column.groups.iter().flat_map(|group| group.panels.iter().copied());
                    if let (Some(width), Some(first)) = (column.width, panels().next()) {
                        let min = panels().map(|panel| panel_limits(panel).min.x).fold(0.0, f32::max);
                        docked.push(DockedColumn { first, width, min });
                    }
                }
                docks += usize::from(docked.len() > before);
            }
            _ => {}
        }
    }
    (docked, docks)
}

/// `workspace` with its dock columns, and a filmstrip beside the photo, narrowed to leave the photo
/// [`crate::state::MIN_PHOTO_WIDTH`] of `room`: each gives way in proportion to its width above its minimum.
/// Unchanged when everything fits.
fn narrowed(workspace: &Workspace, room: f32) -> Workspace {
    let (docked, _) = docked_columns(workspace);
    let strip = strip_beside_photo(workspace);
    let above_min = |width: f32| (width - crate::state::FILM_WIDTH.min).max(0.0);
    let excess = docked.iter().map(|column| column.width).sum::<f32>() + strip.unwrap_or(0.0) + crate::state::MIN_PHOTO_WIDTH - room;
    let give = docked.iter().map(|column| (column.width - column.min).max(0.0)).sum::<f32>() + strip.map_or(0.0, above_min);
    // (`>` rather than `>=` so a NaN width or room leaves the workspace as it is)
    let narrows = room.is_finite() && excess > 0.0 && give > 0.0;
    if !narrows {
        return workspace.clone();
    }
    let share = (excess / give).min(1.0);
    let mut narrowed = workspace.clone();
    for DockedColumn { first, width, min } in docked {
        let _ = apply(&mut narrowed, Action::resize_column(first, width - (width - min).max(0.0) * share));
    }
    // (one at its least gives nothing, and a split that stores a share keeps it)
    if let Some(width) = strip.filter(|width| above_min(*width) > 0.0) {
        let width = width - above_min(width) * share;
        let _ = resize_strip(&mut narrowed, Some(width), Some(width));
    }
    narrowed
}

/// Whether the docked columns, and a filmstrip beside the photo, at their minimum widths leave the photo its minimum
/// in `room`. Always when `room` is not a number.
fn fits_at_minimum(workspace: &Workspace, room: f32) -> bool {
    let (docked, docks) = docked_columns(workspace);
    let columns: f32 = docked.iter().map(|column| column.min + COLUMN_CHROME).sum();
    let strip = strip_beside_photo(workspace).map_or(0.0, |_| crate::state::FILM_WIDTH.min + DOCK_GAP);
    // (a NaN room counts as fitting; written without a negated comparison, which clippy rejects on floats)
    room.is_nan() || columns + strip + docks as f32 * DOCK_GAP + crate::state::MIN_PHOTO_WIDTH <= room
}

/// `workspace` with the photo-side column of one dock that has two or more merged into the column outside it, its
/// panels as tabs of that column's first group, which keeps the tab that was in front, or `front` if that joined it.
/// `None` when no dock has two columns.
fn merged_innermost(workspace: &Workspace, front: Option<Panel>) -> Option<Workspace> {
    let mut nodes: Vec<_> = workspace.layout().root.iter().collect();
    while let Some(node) = nodes.pop() {
        match node {
            Node::Split { first, second, .. } => nodes.extend([&**first, &**second]),
            Node::Dock { columns, .. } => {
                let [.., outer, inner] = columns.as_slice() else { continue };
                let Some(group) = outer.groups.first() else { continue };
                let Some(target) = group.panels.first().copied() else { continue };
                let moving: Vec<Panel> = inner.groups.iter().flat_map(|group| group.panels.iter().copied()).collect();
                let shown = front.filter(|panel| moving.contains(panel)).or_else(|| group.active_panel().copied()).unwrap_or(target);
                let mut merged = workspace.clone();
                // only what is drawn merges, never the saved layout: a lock must not keep the docks over the photo
                merged.locked = false;
                for panel in moving {
                    apply(&mut merged, Action::move_beside(panel, target, DockPlacement::tab(None))).ok()?;
                }
                apply(&mut merged, Action::activate(shown)).ok()?;
                return Some(merged);
            }
            _ => {}
        }
    }
    None
}

/// `workspace` as it is shown in `room`, which the saved layout is left as: its dock columns narrowed to leave the
/// photo [`crate::state::MIN_PHOTO_WIDTH`] ([`narrowed`]); and, where even their minimum widths do not fit, the
/// photo-side column of a dock with several merged into the one outside it as tabs ([`merged_innermost`]) until they
/// do, so the photo narrows to its minimum instead of the docks drawing over it. `front` is the tab last chosen in a
/// merged group.
fn fitted(workspace: &Workspace, room: f32, front: Option<Panel>) -> Workspace {
    let mut base = workspace.clone();
    loop {
        let shown = narrowed(&base, room);
        if fits_at_minimum(&base, room) {
            return shown;
        }
        match merged_innermost(&base, front) {
            Some(merged) => base = merged,
            None => return shown,
        }
    }
}

/// `workspace` as the dock draws it in `room` ([`fitted`]), and the tab to keep in front from now on when a panel a
/// command `revealed` changes it: one the saved layout shows and `front` would leave behind another tab of merged
/// columns. In a layout that already shows it, or once the panel is closed again, nothing is kept, so a reveal in a
/// wide window does not choose the tab of a narrow one later.
fn laid_out(workspace: &Workspace, room: f32, front: Option<Panel>, revealed: Option<Panel>) -> (Workspace, Option<Panel>) {
    let fit = fitted(workspace, room, front);
    match revealed {
        Some(panel) if exposed_in(workspace, panel) && !exposed_in(&fit, panel) => (fitted(workspace, room, Some(panel)), Some(panel)),
        _ => (fit, None),
    }
}

/// Whether `panel` shows in the layout the dock would draw now, including the open flyout and any columns
/// merged at the last pass's width. Before any pass, the saved layout's answer.
pub(crate) fn drawn_exposed(app: &crate::LightcraftApp, panel: Panel) -> bool {
    drawn_workspace(app)
        .is_none_or(|workspace| exposed_in(&workspace, panel) || (app.dock_flyout == Some(panel) && workspace.layout().opens_in_flyout(&panel)))
}

/// The workspace as the dock draws it: the saved one, or the copy a view without a filmstrip or a narrower window
/// shows, fitted to the last pass's width ([`strip_in_view`], [`laid_out`]), with the strip as high as saved. `None`
/// before there is a workspace.
pub(crate) fn drawn_workspace(app: &crate::LightcraftApp) -> Option<std::borrow::Cow<'_, Workspace>> {
    let workspace = app.ui.docking.as_ref()?;
    Some(match app.dock_room {
        Some(room) if !fits_at_minimum(workspace, room) || !view_has_strip(app) => {
            let drawn = strip_in_view(app, workspace, room).workspace;
            std::borrow::Cow::Owned(laid_out(&drawn, room, app.dock_front, app.dock_revealed).0)
        }
        _ => std::borrow::Cow::Borrowed(workspace),
    })
}

/// `workspace` as the dock shows it: the kept `Arc` while it is equal.
fn shown_workspace(workspace: &DockModel) -> Arc<DockModel> {
    SHOWN.with(|shown| {
        let mut shown = shown.borrow_mut();
        match shown.as_ref().filter(|kept| ***kept == *workspace) {
            Some(kept) => Arc::clone(kept),
            None => {
                let made = Arc::new(workspace.clone());
                *shown = Some(Arc::clone(&made));
                made
            }
        }
    })
}

/// The spec model in the current interface language, the same one while the language stays.
fn specs() -> Arc<Tracked<Specs>> {
    let language = crate::i18n::language().code();
    SPECS.with(|specs| {
        let mut specs = specs.borrow_mut();
        match specs.as_ref().filter(|kept| kept.language == language) {
            Some(kept) => Arc::clone(kept),
            None => {
                let made = Arc::new(Tracked::new(Specs { language: language.to_owned() }));
                *specs = Some(Arc::clone(&made));
                made
            }
        }
    })
}

/// How LightCraft's dock behaves: a panel dropped at an empty window edge makes a dock, the photo
/// takes no tabs, and floating panels stay in the app window (they had no OS windows before).
fn dock_config() -> DockConfig {
    DockConfig::default().side_edge_zones(false).new_dock_zones(true).close_others_item(true).native_windows(false)
}

/// The panel bodies, and the photo view's place: the photo is drawn after the dock, so tool and
/// preset panels publish hover previews before the photo consumes them.
struct Content<'a> {
    app: &'a mut crate::LightcraftApp,
    canvas: Option<egui::Ui>,
    /// Whether the filmstrip runs down, where its side of the photo decides it.
    strip_upright: Option<bool>,
    dock_height: f32,
}

impl DockPanels<Panel> for Content<'_> {
    fn body(&mut self, panel: &Panel, ui: &mut egui::Ui, _: &mut BodyCx<'_>) {
        // A flyout first measures its body at infinite height. A scroll area drawn then shares its state with the
        // one on screen (the same id), so it would reset the offset, or store a NaN one during a scrollbar drag.
        // Report the room the panel fills and draw nothing.
        if craft::ui::runtime::measure::active(ui.ctx()) {
            if *panel != Panel::Canvas {
                let (room, window) = (ui.available_size(), ui.ctx().content_rect().size());
                let or_window = |room: f32, window: f32| if room.is_finite() { room } else { window };
                ui.allocate_space(egui::vec2(or_window(room.x, window.x), or_window(room.y, window.y)));
            }
            return;
        }
        // A row in a floating panel is not covered by that panel's own window ([`panel_drop_target`]).
        let own = drawn_dock(ui.ctx())
            .and_then(|dock| dock.workspace.layout().floating.iter().find(|window| window.contains(panel)).map(|window| window.id));
        ui.ctx().data_mut(|data| data.insert_temp(own_window_key(), own));
        let app = &mut *self.app;
        match panel {
            // The photo view's group is the host's (`group_view`).
            Panel::Canvas => {}
            Panel::Library => {
                crate::widgets::announce_region(ui, egui::accesskit::Role::Navigation, crate::i18n::tr(Panel::Library.label()));
                crate::widgets::register(ui, "panel:left_panel", ui.max_rect());
                crate::panels::left::show(app, ui);
            }
            Panel::Tools => {
                crate::widgets::announce_region(ui, egui::accesskit::Role::Complementary, crate::i18n::tr(Panel::Tools.label()));
                crate::widgets::register(ui, "panel:right_panel", ui.max_rect());
                crate::panels::right::show(app, ui);
            }
            Panel::Presets => {
                crate::widgets::announce_region(ui, egui::accesskit::Role::Complementary, crate::i18n::tr(Panel::Presets.label()));
                crate::panels::presets::show(app, ui);
            }
            Panel::Filmstrip => {
                // floating or sharing a frame it has no side, and runs along its longer one
                let size = ui.max_rect().size();
                let upright = self.strip_upright.unwrap_or(size.y > size.x);
                crate::panels::detail::filmstrip(app, ui, upright);
            }
            Panel::Vectorscope | Panel::Waveform => {
                if let Some(scope) = panel.scope() {
                    crate::widgets::announce_region(ui, egui::accesskit::Role::Complementary, crate::i18n::tr(panel.label()));
                    crate::widgets::register(ui, format!("panel:{}", panel.id()), ui.max_rect());
                    crate::panels::scopes::show_docked(app, ui, scope);
                }
            }
        }
        ui.ctx().data_mut(|data| data.insert_temp(own_window_key(), None::<u64>));
    }

    fn group_view(&mut self, panels: &[Panel], active: usize, ui: &mut egui::Ui, at: GroupAt, _: &mut BodyCx<'_>) -> Option<f32> {
        if matches!(at, GroupAt::Measure(_)) && panels.get(active) == Some(&Panel::Tools) {
            // Tools scrolls in the space it is given. Size its auto-height flyout from the current
            // dock so it can fill that space even before the hosted body has drawn.
            return Some(self.dock_height);
        }
        if !panels.contains(&Panel::Canvas) {
            return None;
        }
        // The photo view fills its frame; protected, it never sits in a flyout, which is what measures.
        let GroupAt::Show(rect) = at else { return Some(0.0) };
        let child = ui.new_child(egui::UiBuilder::new().id_salt("photo-view").max_rect(rect));
        crate::widgets::announce_region(&child, egui::accesskit::Role::Main, crate::i18n::tr(Panel::Canvas.label()));
        self.canvas = Some(child);
        Some(rect.height())
    }
}

/// The side panels' automation rects (`panel:left_panel`, `panel:right_panel`) span their dock column, as the old
/// side panels did: the framework group pads its body, so the body's own rect is narrower than the width the panel
/// was given. Registered while the body draws, widened here once the area has placed the columns; a panel that is
/// not first in a docked column (floating, a flyout, a split) keeps its body's rect.
fn register_column_widths(ctx: &egui::Context, columns: &[(Panel, egui::Rect)]) {
    ctx.data_mut(|data| {
        let registry = data.get_temp_mut_or_default::<crate::widgets::Registry>(egui::Id::unique("lc-registry"));
        for (name, panel) in [("panel:left_panel", Panel::Library), ("panel:right_panel", Panel::Tools)] {
            let Some(column) = columns.iter().find(|(first, _)| *first == panel).map(|(_, rect)| *rect) else { continue };
            for (_, rect) in registry.rects.iter_mut().filter(|(id, _)| id == name) {
                *rect = egui::Rect::from_x_y_ranges(column.x_range(), rect.y_range());
            }
        }
    });
}

/// Where the last pass placed each dock column, named by a panel of its first group (tests find
/// the column edges there).
#[cfg(test)]
fn columns_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-columns")
}

/// The rect the last pass gave the dock column whose first group holds `panel`.
#[cfg(test)]
pub(crate) fn column_rect(ctx: &egui::Context, panel: Panel) -> Option<egui::Rect> {
    ctx.data(|data| data.get_temp::<Vec<(Panel, egui::Rect)>>(columns_key()))?.into_iter().find(|(first, _)| *first == panel).map(|(_, rect)| rect)
}

/// Draw the docked workspace: restore or fall back from an invalid layout, sync panel
/// visibility, render the panels and the current view in the canvas, then apply the docking
/// actions. If the layout changed during the pass, any in-flight dock gesture is cancelled and
/// the docking actions it produced are not applied.
pub fn show(app: &mut crate::LightcraftApp, ui: &mut egui::Ui) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let mut workspace = current(app);
    if let Err(error) = validate(&workspace) {
        app.ui.toast = Some((crate::i18n::tr_format!("Panel layout could not be restored: {error}", error = error), app.tick_now() + 8.0, None));
        workspace = from_ui(app);
    }
    if let Err(error) = sync(&mut workspace, &app.ui) {
        // A locked workspace can refuse a legacy visibility request. Keep the valid layout.
        publish_visibility(app, &workspace);
        app.ui.toast = Some((crate::i18n::tr_format!("Panel move was not applied: {error}", error = error), app.tick_now() + 8.0, None));
    }
    // Legacy visibility commands may replace the layout before this render starts.
    cancel_replaced_gesture(app, Some(&workspace));
    // A command between passes (ui.set, panel.close, ui.dock, a reset) may have replaced the layout the area last
    // drew: a divider or window move still held from then must not go on editing the replacement. Cancelled here, in
    // the pass, where the area's gestures see it before they run.
    // A press held from before the replacement edits nothing until it is let go: its actions were aimed at the old
    // layout (the area may go on reporting a divider drag the cancel has not reached yet).
    let held = ui.input(|i| i.pointer.any_down());
    let mut stale_press = held && ui.data(|d| d.get_temp::<bool>(stale_press_key())).unwrap_or(false);
    if rendered_differs(ui.ctx(), &workspace) {
        cancel_gestures(ui.ctx());
        stale_press |= held;
    }
    ui.data_mut(|d| d.insert_temp(stale_press_key(), stale_press));
    // Tool/Canvas callbacks dispatch app commands and must see the real workspace.
    app.ui.docking = Some(workspace.clone());
    // A window too narrow for the docks' widths and the photo's minimum shows the docks narrower, each giving way in
    // proportion to what it has above its minimum, as the side panels did; the saved widths stay.
    let egui::Vec2 { x: room, y: high } = ui.available_size();
    let StripInView { workspace: mut drawn, gone, moved } = strip_in_view(app, &workspace, room);
    cap_strip(&mut drawn, high);
    // a panel a command revealed comes to the front of the group this pass merged it into (a screenshot's own draw
    // leaves it for the window's)
    let revealed = if app.drawing_offscreen { app.dock_revealed } else { app.dock_revealed.take() };
    let (fit, kept) = laid_out(&drawn, room, app.dock_front, revealed);
    // what [`drawn_exposed`] reads; the logic before this pass measured with the last pass's, so it runs again when
    // they change
    let before = (app.dock_room.map(f32::to_bits), app.dock_front);
    app.dock_room = Some(room);
    app.dock_front = kept.or(app.dock_front);
    if !app.drawing_offscreen && before != (Some(room.to_bits()), app.dock_front) {
        ui.ctx().request_repaint();
    }
    let shown = shown_workspace(&fit);
    // the windows this pass draws are the ones a drop over the document view or a panel is measured against, not
    // the layout the last pass left (a command between passes may have replaced it)
    let pass = ui.ctx().cumulative_pass_nr();
    let layer = ui.layer_id();
    // The frames as drawn (panel limits, a collapsed or minimized column, the dock bounds), not the saved rects: a
    // window restored or expanded keeps its saved rect. Measured before `data_mut`, which they read the context in.
    let bounds = ui.ctx().data(|data| data.get_temp::<(egui::Rect, f32, bool)>(float_bounds_key()));
    let frames: Vec<(u64, egui::Rect)> =
        drawn.layout().floating.iter().filter_map(|window| floating_frame(ui.ctx(), window, bounds)).map(|frame| (frame.id, frame.drawn)).collect();
    ui.ctx().data_mut(|data| {
        // The last drawn layout predates the actions the renderer returned. Their effects appear this pass. When the
        // dock was not drawn in the pass just before, nothing is known of what was on screen: every window is changed.
        let previous = data.get_temp::<DrawnDock>(drawn_key()).filter(|dock| dock.pass.checked_add(1) == Some(pass));
        let changed = frames.iter().filter(|frame| previous.as_ref().is_none_or(|dock| !dock.frames.contains(frame))).map(|&(id, _)| id).collect();
        data.insert_temp(drawn_key(), DrawnDock { pass, workspace: Arc::new(drawn), layer, frames, changed });
    });
    let specs = specs();
    // the Info panel's map is this frame's only (`map.state` reports none once it is gone)
    app.mini_map = None;
    // the strip under the histogram says where it is as it draws (a screenshot's own draw leaves the window's)
    if !app.drawing_offscreen {
        app.scope_strip = None;
    }
    // the Map view's location filter narrows the photos only while it is shown
    crate::panels::map::sync_location_filter(app);
    // a track log read on a worker thread lands here
    crate::panels::map::tracks::poll(app, ui.ctx());
    // a panel its menu moved takes the keyboard focus (a screenshot's own draw leaves it for the window's)
    let focus = if app.drawing_offscreen { None } else { app.dock_focus.take() };
    let was_open = app.dock_flyout;
    let mut open = was_open.filter(|panel| fit.layout().opens_in_flyout(panel));
    let (output, canvas) = {
        let strip_upright = strip_size(shown.layout()).map(|(axis, _)| axis == Axis::X);
        let mut content = Content { app: &mut *app, canvas: None, strip_upright, dock_height: high };
        let mut area = if workspace.locked {
            DockArea::read_only(AREA, &shown, &*specs, &mut content, dock_config())
        } else {
            DockArea::new(AREA, Bind::given(shown), &*specs, &mut content, dock_config())
        };
        if let Some(panel) = focus {
            area = area.focus(panel);
        }
        let output = area.flyout(Bind::bound(&mut open)).show(ui);
        (output, content.canvas.take())
    };
    if open != was_open {
        app.dock_flyout = open;
        ui.ctx().request_repaint();
    }
    // a tab chosen in a group the narrow window merged stays in front while the columns stay merged
    if !stale_press
        && let Some(panel) =
            output.actions.iter().rev().find_map(|action| if let Action::Activate { panel, .. } = action { Some(*panel) } else { None })
        && app.dock_front.replace(panel) != Some(panel)
    {
        ui.ctx().request_repaint();
    }
    if let Some(invalid) = &output.error {
        log::warn!("the panel layout was not drawn: {}", invalid.error);
    }
    #[cfg(test)]
    ui.ctx().data_mut(|data| data.insert_temp(columns_key(), output.columns.clone()));
    if let Some(space) = &output.float_space {
        let rtl = craft::ui::runtime::env::Env::of(ui).direction.is_rtl();
        ui.data_mut(|data| data.insert_temp(float_bounds_key(), (space.area, space.chrome, rtl)));
    }
    register_column_widths(ui.ctx(), &output.columns);
    if let Some(mut canvas) = canvas {
        let ui = &mut canvas;
        #[cfg(test)]
        crate::widgets::register(ui, "panel:photoView", ui.max_rect());
        crate::panels::bottombar::show(app, ui);
        let bg = match app.ui.view {
            // View ▸ Appearance ▸ Loupe Background: the colour behind the photo in the Detail view
            crate::state::ViewMode::Detail => app.ui.settings.loupe_background.color().unwrap_or(t.canvas),
            crate::state::ViewMode::Compare | crate::state::ViewMode::Survey | crate::state::ViewMode::Reference => t.canvas,
            _ => t.grid_bg,
        };
        crate::panels::compare::prepare(app);
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| match app.ui.view {
            crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid => crate::panels::grid::show(app, ui),
            crate::state::ViewMode::Detail => crate::panels::detail::show(app, ui),
            crate::state::ViewMode::Compare | crate::state::ViewMode::Survey | crate::state::ViewMode::Reference => {
                crate::panels::compare::show(app, ui)
            }
            crate::state::ViewMode::People => crate::panels::people::show(app, ui),
            crate::state::ViewMode::Map => crate::panels::map::show(app, ui),
        });
    }
    // no map drawn for two frames: the tile service stops fetching (only what is in view)
    crate::panels::map::tiles::end_frame(&app.session, ui.ctx());
    // after the photo view, so that a tab let go over it floats there
    if !workspace.locked
        && !app.drawing_offscreen
        && let Some(space) = &output.float_space
    {
        drop_scope_tab(app, ui, &fit, &workspace, &output.response, space);
    }

    let rendered = workspace;
    let mut workspace = current(app);
    let synced = sync(&mut workspace, &app.ui);
    let stale = workspace.locked != rendered.locked || workspace.layout() != rendered.layout() || workspace.hidden() != rendered.hidden();
    if stale {
        cancel_gestures(ui.ctx());
    }
    publish_visibility(app, &workspace);
    if let Err(error) = synced {
        // A panel body changed a visibility flag a locked workspace refuses: the layout stands.
        app.ui.toast = Some((crate::i18n::tr_format!("Panel move was not applied: {error}", error = error), app.tick_now() + 8.0, None));
    }
    app.ui.docking = Some(workspace);
    if stale {
        remember_rendered(ui.ctx(), app);
        return;
    }
    // The area writes nothing itself: the user's changes come back as actions, applied through
    // `ui.dock` as a command's are, then the panel bodies' requests.
    let actions = if stale_press { Vec::new() } else { output.actions };
    let strip_row = strip_row(fit.layout(), high);
    for action in actions.into_iter().chain(output.requested) {
        let action = match action {
            Action::ResizeSplit { path, size, .. } => {
                // the divider at the strip stops where the strip does
                let strip = strip_row.as_ref().filter(|strip| strip.split.0 == path);
                let size = match (size, strip) {
                    (SplitSize::FixedSecond(height), Some(StripRow { split: (_, true), shared, .. })) => {
                        let height = crate::state::film_height(height, *shared);
                        if moved {
                            // a narrow window put the strip under the photo: its height there, its place as saved
                            app.ui.film_height = height;
                            continue;
                        }
                        SplitSize::FixedSecond(height)
                    }
                    (SplitSize::FixedFirst(height), Some(StripRow { split: (_, false), shared, .. })) => {
                        SplitSize::FixedFirst(crate::state::film_height(height, *shared))
                    }
                    _ => size,
                };
                Action::resize_split(saved_path(path, gone.as_ref()), size)
            }
            action => action,
        };
        for action in closing_shown(app, fit.layout(), action) {
            apply_drawn(app, action, moved);
        }
    }
    remember_rendered(ui.ctx(), app);
}

/// An action that closes several panels of a group or window, as the panels `shown` has there: the saved one can hold a
/// filmstrip the view hides, or less than a narrow window merged into it. Any other action stands.
fn closing_shown(app: &crate::LightcraftApp, shown: &Layout<Panel>, action: Action<Panel>) -> Vec<Action<Panel>> {
    let closed = shown.closed_by(&action).unwrap_or_default();
    if closed.is_empty() || current(app).layout().closed_by(&action).is_ok_and(|saved| saved == closed) {
        return vec![action];
    }
    closed.into_iter().map(Action::close).collect()
}

/// Applies an action of the area's to the saved layout, or says why not. A drop on the strip a narrow window put under
/// the photo (`strip_moved`) is aimed at the strip the user sees, so it stays there.
fn apply_drawn(app: &mut crate::LightcraftApp, action: Action<Panel>, strip_moved: bool) {
    let saved = current(app);
    if strip_moved
        && lands_on_strip(&action)
        && let Some((under, _)) = strip_below(&saved, app.ui.film_height)
    {
        app.ui.docking = Some(under);
    }
    if let Err(error) =
        serde_json::to_value(action).map_err(|error| error.to_string()).and_then(|action| command_impl(app, false, &json!({"action": action}), true))
    {
        app.ui.docking = Some(saved);
        app.ui.toast = Some((crate::i18n::tr_format!("Panel move was not applied: {error}", error = error), app.tick_now() + 8.0, None));
    }
}

/// Where [`show`] keeps the workspace as its pass left it, its own actions applied.
fn rendered_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-rendered")
}

/// Where [`show`] notes that the held press began before the layout was replaced.
fn stale_press_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-stale-press")
}

/// Where [`show`] keeps whether the view has a filmstrip.
fn strip_shown_key() -> egui::Id {
    egui::Id::unique("lightcraft-dock-strip-shown")
}

/// Keeps the workspace the pass leaves, so the next pass can tell a replacement made between passes.
fn remember_rendered(ctx: &egui::Context, app: &crate::LightcraftApp) {
    let rendered = app.ui.docking.clone().map(Arc::new);
    ctx.data_mut(|data| {
        data.insert_temp(rendered_key(), rendered);
        data.insert_temp(strip_shown_key(), view_has_strip(app));
    });
}

/// Whether `workspace` lays the panels out otherwise than the last pass left them: something outside the dock
/// replaced the layout in between. `false` before any pass drew the dock.
fn rendered_differs(ctx: &egui::Context, workspace: &Workspace) -> bool {
    let Some(last) = ctx.data(|data| data.get_temp::<Option<Arc<Workspace>>>(rendered_key())) else { return false };
    last.is_none_or(|last| last.locked != workspace.locked || last.layout() != workspace.layout() || last.hidden() != workspace.hidden())
}

/// Keep the established ui.set width controls connected to the panel's dock column, floating
/// window or parent split.
pub(crate) fn set_widths(state: &mut crate::UiState, params: &Value) -> Result<(), String> {
    state.left_width = crate::state::LEFT_WIDTH.clamp(state.left_width);
    state.right_width = crate::state::RIGHT_WIDTH.clamp(state.right_width);
    state.film_height = crate::state::FILM_HEIGHT.clamp(state.film_height);
    state.film_width = crate::state::FILM_WIDTH.clamp(state.film_width);
    let Some(workspace) = state.docking.as_mut() else {
        return Ok(());
    };
    validate(workspace)?;
    // the other one is only remembered: written back, it would replace a split that stores a share or the photo's size
    let named = |key: &str, size: f32| params.get(key).is_some().then_some(size);
    resize_strip(workspace, named("filmHeight", state.film_height), named("filmWidth", state.film_width))?;
    for (key, panel, width) in [("leftWidth", Panel::Library, state.left_width), ("rightWidth", Panel::Tools, state.right_width)] {
        if params.get(key).is_none() {
            continue;
        }
        if workspace.hidden().iter().any(|(id, _)| *id == panel) {
            let mut hidden = workspace.hidden().to_vec();
            if let Some((_, location)) = hidden.iter_mut().find(|(id, _)| *id == panel) {
                if let Some(rect) = &mut location.floating {
                    *rect = with_width(*rect, width);
                }
                if let Some(column) = location.group.as_mut().and_then(|group| group.column.as_mut()) {
                    column.width = Some(width);
                } else {
                    match location.placement {
                        DockPlacement::Split(DockSide::Start) => location.size = Some(SplitSize::FixedFirst(width)),
                        DockPlacement::Split(DockSide::End) => location.size = Some(SplitSize::FixedSecond(width)),
                        _ => {} // Width controls do not rewrite a saved vertical split's height.
                    }
                }
            }
            workspace.replace_hidden(hidden);
            continue;
        }
        if let Some(window) = workspace.layout().floating.iter().find(|window| window.contains(&panel)) {
            let rect = with_width(window.rect, width);
            apply(workspace, Action::move_floating(panel, rect))?;
            continue;
        }
        if workspace.layout().location(&panel).is_ok_and(|location| location.group.is_some_and(|group| group.column.is_some())) {
            apply(workspace, Action::resize_column(panel, width))?;
            continue;
        }
        let mut change = None;
        {
            let mut nodes = workspace.layout().root.as_ref().map(|node| vec![(node, Vec::new())]).unwrap_or_default();
            while let Some((node, path)) = nodes.pop() {
                if let Node::Split { axis, first, second, .. } = node {
                    let contains = |node: &Node<Panel>| match node {
                        Node::Tabs { panels, .. } => panels.contains(&panel),
                        Node::Stack { entries, .. } => entries.iter().any(|entry| entry.panel == panel),
                        _ => false,
                    };
                    if *axis == Axis::X {
                        if contains(first) {
                            change = Some(Action::resize_split(path.clone(), SplitSize::FixedFirst(width)));
                        }
                        if contains(second) {
                            change = Some(Action::resize_split(path.clone(), SplitSize::FixedSecond(width)));
                        }
                    }
                    let mut second_path = path.clone();
                    second_path.push(true);
                    let mut first_path = path;
                    first_path.push(false);
                    nodes.push((second, second_path));
                    nodes.push((first, first_path));
                }
            }
        }
        if let Some(action) = change {
            apply(workspace, action)?;
        }
    }
    Ok(())
}

fn panel_limits(panel: Panel) -> SizeLimits {
    let (min, max_width) = match panel {
        Panel::Canvas => (egui::vec2(crate::state::MIN_PHOTO_WIDTH, 160.0), SizeLimits::BOUND),
        Panel::Library => (egui::vec2(crate::state::LEFT_WIDTH.min, 120.0), crate::state::LEFT_WIDTH.max),
        Panel::Tools => (egui::vec2(crate::state::RIGHT_WIDTH.min, 120.0), crate::state::RIGHT_WIDTH.max),
        Panel::Presets => (egui::vec2(250.0, 120.0), 520.0),
        // it lies along any side, so neither direction has a limit of its own
        Panel::Filmstrip => (egui::vec2(crate::state::FILM_WIDTH.min, FILM_BODY_MIN), SizeLimits::BOUND),
        Panel::Vectorscope | Panel::Waveform => (egui::vec2(200.0, 160.0), SizeLimits::BOUND),
    };
    SizeLimits::new(min, egui::vec2(max_width, SizeLimits::BOUND))
}

/// The columns of the dock on `side`, from the window edge inwards: width and the panels of
/// each group. A column without a width of its own reads as NaN.
#[cfg(test)]
pub(crate) fn columns(workspace: &Workspace, side: DockEdge) -> Vec<(f32, Vec<Vec<Panel>>)> {
    let mut nodes: Vec<_> = workspace.layout().root.iter().collect();
    while let Some(node) = nodes.pop() {
        match node {
            Node::Split { first, second, .. } => nodes.extend([&**first, &**second]),
            Node::Dock { side: dock, columns, .. } if *dock == side => {
                return columns
                    .iter()
                    .map(|column| (column.width.unwrap_or(f32::NAN), column.groups.iter().map(|group| group.panels.clone()).collect()))
                    .collect();
            }
            _ => {}
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::behavior::dock::StackEntry;

    fn app_with_widths() -> crate::LightcraftApp {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.left_width = 333.0;
        app.ui.right_width = 410.0;
        app
    }

    fn tools_split(axis: Axis, size: SplitSize, first: bool) -> Workspace {
        let rest = split(
            Axis::X,
            SplitSize::FixedFirst(333.0),
            tabs(Panel::Library),
            split(Axis::X, SplitSize::FixedSecond(300.0), tabs(Panel::Canvas), tabs(Panel::Presets)),
        );
        let root = if first { split(axis, size, tabs(Panel::Tools), rest) } else { split(axis, size, rest, tabs(Panel::Tools)) };
        Workspace::new(Layout::new(Some(root), Vec::new()))
    }

    #[test]
    fn a_target_named_in_merged_columns_is_not_taken_for_the_saved_layout() {
        let saved = default_workspace();
        let narrow = fitted(&saved, 600.0, None);
        let in_tools = |workspace: &Workspace| workspace.layout().group(&workspace.layout().place(&Panel::Tools).unwrap()).unwrap().panels.clone();
        assert_eq!(in_tools(&narrow), [Panel::Tools, Panel::Presets], "Presets is drawn as a tab of Tools");
        assert_eq!(in_tools(&saved), [Panel::Tools], "and is in a column of its own");
        let between = Target::at(Panel::Tools, DockPlacement::tab(Some(Panel::Presets)));
        assert!(!same_surroundings(narrow.layout(), saved.layout(), &between));
        let beside = Target::at(Panel::Tools, DockPlacement::column(true));
        assert!(!same_surroundings(narrow.layout(), saved.layout(), &beside));
        // what the merge leaves alone means the same in both, as does a window wide enough for the saved layout
        let library = Target::at(Panel::Library, DockPlacement::tab(None));
        assert!(same_surroundings(narrow.layout(), saved.layout(), &library));
        let wide = fitted(&saved, 4000.0, None);
        assert!(same_surroundings(wide.layout(), saved.layout(), &between));
        // a filmstrip saved beside the photo and drawn under it
        let mut beside = saved.clone();
        apply(&mut beside, Action::move_beside(Panel::Filmstrip, Panel::Canvas, DockPlacement::Split(DockSide::Start))).unwrap();
        let (under, _) = strip_below(&beside, 142.0).unwrap();
        let at_strip = Target::at(Panel::Filmstrip, DockPlacement::Split(DockSide::End));
        assert!(!same_surroundings(under.layout(), beside.layout(), &at_strip));
        assert!(same_surroundings(saved.layout(), saved.layout(), &at_strip));
    }

    #[test]
    fn explicit_reveal_opens_collapsed_tools_and_survives_reload() {
        let mut app = app_with_widths();
        app.ui.right = crate::state::RightPanel::Crop;
        let entries = [Panel::Tools, Panel::Library, Panel::Presets]
            .into_iter()
            .map(|panel| {
                let mut entry = StackEntry::new(panel);
                entry.open = panel != Panel::Tools;
                entry.height = Some(180.0);
                entry
            })
            .collect();
        app.ui.docking = Some(Workspace::new(Layout::new(
            Some(split(Axis::X, SplitSize::FixedSecond(350.0), tabs(Panel::Canvas), Node::stack(entries))),
            Vec::new(),
        )));
        let undo = app.session.undo.len();
        app.run("panel.crop", json!({})).unwrap();
        assert_eq!(app.ui.right, crate::state::RightPanel::Crop);
        let workspace = app.ui.docking.as_ref().unwrap();
        assert!(exposed_in(workspace, Panel::Tools));
        assert_eq!(app.session.undo.len(), undo);
        let saved = serde_json::to_string(workspace).unwrap();
        let reloaded: Workspace = serde_json::from_str(&saved).unwrap();
        validate(&reloaded).unwrap();
        assert!(exposed_in(&reloaded, Panel::Tools));
    }

    #[test]
    fn legacy_width_publication_ignores_heights_and_sibling_widths() {
        for (axis, size, first) in [
            (Axis::Y, SplitSize::FixedFirst(180.0), true),
            (Axis::Y, SplitSize::FixedSecond(180.0), false),
            (Axis::X, SplitSize::FixedSecond(180.0), true),
            (Axis::X, SplitSize::FixedFirst(180.0), false),
        ] {
            let workspace = tools_split(axis, size, first);
            validate(&workspace).unwrap();
            let mut app = app_with_widths();
            publish_visibility(&mut app, &workspace);
            assert_eq!((app.ui.left_width, app.ui.right_width), (333.0, 410.0), "{axis:?} {size:?}, first={first}");
        }
    }

    #[test]
    fn legacy_width_publication_reads_own_split_and_floating_widths() {
        for (size, first) in [(SplitSize::FixedFirst(310.0), true), (SplitSize::FixedSecond(310.0), false)] {
            let workspace = tools_split(Axis::X, size, first);
            let mut app = app_with_widths();
            publish_visibility(&mut app, &workspace);
            assert_eq!((app.ui.left_width, app.ui.right_width), (333.0, 310.0));
        }
        let mut workspace = default_workspace();
        apply(&mut workspace, Action::float(Panel::Tools, rect4([12.0, 34.0, 390.0, 450.0]))).unwrap();
        let mut app = app_with_widths();
        publish_visibility(&mut app, &workspace);
        assert_eq!(app.ui.right_width, 390.0);
    }

    #[test]
    fn legacy_width_update_preserves_hidden_top_panel_height() {
        let mut workspace = default_workspace();
        apply(&mut workspace, Action::move_beside(Panel::Tools, Panel::Canvas, DockPlacement::Split(DockSide::Top))).unwrap();
        set_visible(&mut workspace, Panel::Tools, false).unwrap();
        let height = workspace.hidden().iter().find(|(panel, _)| *panel == Panel::Tools).unwrap().1.size;
        let mut state = crate::UiState { docking: Some(workspace), right_width: 410.0, ..Default::default() };
        set_widths(&mut state, &json!({"rightWidth":410.0})).unwrap();
        assert_eq!(state.docking.as_ref().unwrap().hidden().iter().find(|(panel, _)| *panel == Panel::Tools).unwrap().1.size, height);
    }

    /// Settings written before workspaces had a version: `{layout, hidden}`, a floating
    /// window as one group, hidden locations without dock state.
    #[test]
    fn version_one_workspace_file_loads_and_reopens_its_hidden_panel() {
        let v1 = json!({
            "layout": {
                "root": {"Split": {
                    "axis": "Horizontal",
                    "size": {"FixedFirst": 300.0},
                    "first": {"Tabs": {"panels": ["library"], "active": 0}},
                    "second": {"Tabs": {"panels": ["canvas"], "active": 0}}
                }},
                "floating": [{"panels": ["tools"], "active": 0, "rect": [120.0, 90.0, 320.0, 600.0]}]
            },
            "hidden": [["presets", {
                "floating": null,
                "anchor": "canvas",
                "placement": {"Split": "Right"},
                "size": {"FixedSecond": 280.0},
                "stack": null,
                "sibling": ["canvas"]
            }]]
        });
        let mut workspace: Workspace = serde_json::from_value(v1).unwrap();
        validate(&workspace).unwrap();
        assert_eq!(workspace.version(), 1);
        let window = workspace.layout().floating.first().unwrap();
        assert!(window.contains(&Panel::Tools));
        assert_eq!(window.rect, rect4([120.0, 90.0, 320.0, 600.0]));
        assert!(exposed_in(&workspace, Panel::Library));
        set_visible(&mut workspace, Panel::Presets, true).unwrap();
        let location = workspace.layout().location(&Panel::Presets).unwrap();
        assert_eq!((location.anchor, location.size), (Some(Panel::Canvas), Some(SplitSize::FixedSecond(280.0))));
        let saved = serde_json::to_value(&workspace).unwrap();
        // The dock model writes its own format version (4 since floating windows are columns).
        assert_eq!(saved["version"], Workspace::VERSION);
        assert_eq!(saved["layout"]["floating"][0]["panels"], json!(["tools"]), "a one-group window keeps the v1 shape");
    }

    #[test]
    fn default_workspace_docks_library_at_the_start_tools_and_presets_at_the_end_and_the_strip_under_the_photo() {
        let workspace = default_workspace();
        validate(&workspace).unwrap();
        assert_eq!(columns(&workspace, DockEdge::Start), [(crate::state::LEFT_WIDTH.default, vec![vec![Panel::Library]])]);
        assert_eq!(
            columns(&workspace, DockEdge::End),
            [(crate::state::RIGHT_WIDTH.default, vec![vec![Panel::Tools]]), (PRESETS_WIDTH, vec![vec![Panel::Presets]])],
            "Presets has its own column on Tools' photo side"
        );
        let Some(Node::Split { second, .. }) = &workspace.layout().root else { panic!("{:?}", workspace.layout().root) };
        let Node::Split { first, .. } = &**second else { panic!("{second:?}") };
        let Node::Split { axis: Axis::Y, first, second, .. } = &**first else { panic!("{first:?}") };
        assert_eq!((&**first, &**second), (&tabs(Panel::Canvas), &tabs(Panel::Filmstrip)), "the photo between the docks, the filmstrip under it");
        assert!(workspace.layout().floating.is_empty());
        let app = app_with_widths();
        let workspace = from_ui(&app);
        assert_eq!(columns(&workspace, DockEdge::Start).first().map(|column| column.0), Some(333.0));
        assert_eq!(columns(&workspace, DockEdge::End).first().map(|column| column.0), Some(410.0));
    }

    #[test]
    fn dock_column_widths_publish_and_follow_width_controls() {
        let mut app = app_with_widths();
        let workspace = docked(300.0, 310.0, 180.0);
        publish_visibility(&mut app, &workspace);
        assert_eq!((app.ui.left_width, app.ui.right_width), (300.0, 310.0));
        let mut state = crate::UiState { docking: Some(workspace), left_width: 350.0, right_width: 400.0, ..Default::default() };
        set_visible(state.docking.as_mut().unwrap(), Panel::Library, false).unwrap();
        set_widths(&mut state, &json!({"leftWidth":350.0, "rightWidth":400.0})).unwrap();
        let workspace = state.docking.as_mut().unwrap();
        assert_eq!(columns(workspace, DockEdge::End).first().map(|column| column.0), Some(400.0), "Tools' column");
        set_visible(workspace, Panel::Library, true).unwrap();
        assert_eq!(columns(workspace, DockEdge::Start), [(350.0, vec![vec![Panel::Library]])], "the closed Library's column");
    }

    #[test]
    fn a_panel_without_a_recorded_place_opens_in_its_dock() {
        let root = split(Axis::X, SplitSize::FixedSecond(300.0), tabs(Panel::Canvas), Node::dock(DockEdge::End, vec![column(Panel::Tools, 300.0)]));
        let mut workspace = Workspace::new(Layout::new(Some(root), Vec::new()));
        set_visible(&mut workspace, Panel::Presets, true).unwrap();
        set_visible(&mut workspace, Panel::Library, true).unwrap();
        validate(&workspace).unwrap();
        assert_eq!(columns(&workspace, DockEdge::Start), [(crate::state::LEFT_WIDTH.default, vec![vec![Panel::Library]])]);
        assert_eq!(columns(&workspace, DockEdge::End), [(300.0, vec![vec![Panel::Tools]]), (PRESETS_WIDTH, vec![vec![Panel::Presets]])]);
        // Without Tools in the end dock, Presets takes the dock's window edge.
        let mut workspace = default_workspace();
        set_visible(&mut workspace, Panel::Presets, false).unwrap();
        workspace.model.forget_hidden(|_| true);
        apply(&mut workspace, Action::float(Panel::Tools, rect4([12.0, 34.0, 390.0, 450.0]))).unwrap();
        set_visible(&mut workspace, Panel::Presets, true).unwrap();
        assert_eq!(columns(&workspace, DockEdge::End), [(PRESETS_WIDTH, vec![vec![Panel::Presets]])]);
    }

    fn saved_settings(docking: Value, version: Option<u32>) -> serde_json::Map<String, Value> {
        let ui = crate::UiState { thumb_size: 210.0, filmstrip: false, presets: true, ..Default::default() };
        let mut saved = serde_json::to_value(&ui).unwrap();
        let fields = saved.as_object_mut().unwrap();
        fields.insert("docking".into(), docking);
        match version {
            Some(version) => fields.insert("dockingVersion".into(), json!(version)),
            None => fields.remove("dockingVersion"),
        };
        fields.clone()
    }

    #[test]
    fn scoped_prefs_load_in_older_builds_and_restore_the_full_workspace_in_current_builds() {
        #[derive(Clone, PartialEq, Eq, Hash, Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum LegacyPanel {
            Canvas,
            Library,
            Tools,
            Presets,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct LegacyPrefs {
            docking: LegacyWorkspace,
            thumb_size: f32,
        }
        #[derive(Deserialize)]
        struct LegacyWorkspace {
            #[serde(flatten)]
            model: craft::behavior::dock::Workspace<LegacyPanel>,
            saved: Option<Layout<LegacyPanel>>,
            locked: bool,
        }

        let mut ordinary = default_workspace();
        set_visible(&mut ordinary, Panel::Presets, false).unwrap();
        let library_rect = rect4([24.0, 56.0, 430.0, 510.0]);
        apply(&mut ordinary, Action::float(Panel::Library, library_rect)).unwrap();
        let mut ui = crate::UiState { docking: Some(ordinary.clone()), thumb_size: 210.0, presets: false, ..Default::default() };
        assert_eq!(encode_prefs(&ui).unwrap(), serde_json::to_vec_pretty(&ui).unwrap());

        let mut docked = ordinary.clone();
        set_visible(&mut docked, Panel::Waveform, true).unwrap();
        let mut saved = ordinary.clone();
        saved.saved = Some(docked.layout().clone());

        let mut hidden = docked.clone();
        set_visible(&mut hidden, Panel::Waveform, false).unwrap();
        let mut floating = docked.clone();
        apply(&mut floating, Action::float(Panel::Waveform, rect4([12.0, 34.0, 390.0, 450.0]))).unwrap();
        // a place on a scope that is shown moves to what the scope hangs on; one on a scope with no place is left out
        let mut projected = docked.clone();
        projected.replace_hidden(vec![(Panel::Presets, Location::new(Some(Panel::Waveform), DockPlacement::column(true)))]);
        let mut anchored = ordinary;
        anchored.replace_hidden(vec![(Panel::Presets, Location::new(Some(Panel::Vectorscope), DockPlacement::column(true)))]);

        for (mut workspace, keeps_hidden) in [(docked, true), (floating, true), (hidden, true), (saved, true), (projected, true), (anchored, false)] {
            workspace.locked = true;
            validate(&workspace).unwrap();
            ui.docking = Some(workspace.clone());
            let bytes = encode_prefs(&ui).unwrap();
            let legacy: LegacyPrefs = serde_json::from_slice(&bytes).unwrap();
            let model = &legacy.docking.model;
            model.validate().unwrap();
            assert!(model.layout().contains(&LegacyPanel::Canvas));
            assert!(!model.layout().contains(&LegacyPanel::Presets));
            assert_eq!(model.hidden().iter().any(|(panel, _)| *panel == LegacyPanel::Presets), keeps_hidden);
            let library = model.layout().floating.iter().find(|window| window.contains(&LegacyPanel::Library)).unwrap();
            assert_eq!(library.rect, library_rect);
            assert!(model.floated().iter().any(|(panel, _)| *panel == LegacyPanel::Library));
            assert_eq!(legacy.docking.saved.is_some(), workspace.saved.is_some());
            if let Some(saved) = &legacy.docking.saved {
                saved.validate().unwrap();
                assert!(saved.floating.iter().any(|window| window.contains(&LegacyPanel::Library) && window.rect == library_rect));
            }
            assert!(legacy.docking.locked);
            assert_eq!(legacy.thumb_size, ui.thumb_size);

            let mut prefs: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(prefs["scopedDocking"], serde_json::to_value(&workspace).unwrap());

            assert!(!drop_outdated(prefs.as_object_mut().unwrap()));
            let loaded: crate::UiState = serde_json::from_value(prefs).unwrap();
            assert_eq!(loaded.docking, Some(workspace));
        }
    }

    #[test]
    fn a_saved_split_frame_layout_without_a_docking_version_loads_as_the_default_docks() {
        let frames = split(
            Axis::X,
            SplitSize::FixedFirst(333.0),
            tabs(Panel::Library),
            split(Axis::X, SplitSize::FixedSecond(410.0), tabs(Panel::Canvas), tabs(Panel::Tools)),
        );
        let frames = Workspace::new(Layout::new(Some(frames), Vec::new()));
        validate(&frames).unwrap();
        for version in [None, Some(0)] {
            let mut fields = saved_settings(serde_json::to_value(&frames).unwrap(), version);
            assert!(drop_outdated(&mut fields));
            let ui: crate::UiState = serde_json::from_value(Value::Object(fields)).unwrap();
            assert!(ui.docking.is_none());
            assert_eq!(ui.docking_version, DOCKING_VERSION);
            assert_eq!((ui.thumb_size, ui.filmstrip, ui.presets), (210.0, false, true), "other settings stay");
            let mut app = app_with_widths();
            app.ui = ui;
            command(&mut app, false, &json!({"operation":"activate","panel":"tools"})).unwrap();
            let workspace = app.ui.docking.as_ref().unwrap();
            assert!(!workspace.layout().contains(&Panel::Library), "the Library panel stays closed");
            assert_eq!(
                columns(workspace, DockEdge::End),
                [(crate::state::RIGHT_WIDTH.default, vec![vec![Panel::Tools]]), (PRESETS_WIDTH, vec![vec![Panel::Presets]])]
            );
        }
    }

    #[test]
    fn a_saved_dock_layout_without_the_canvas_requires_recovery() {
        let workspace = Workspace::new(Layout::new(Some(tabs(Panel::Tools)), Vec::new()));
        let fields = saved_settings(serde_json::to_value(&workspace).unwrap(), Some(DOCKING_VERSION));
        let (ui, recovered) = decode_prefs(&serde_json::to_vec(&fields).unwrap()).unwrap();
        assert!(recovered);
        assert!(ui.docking.is_none());
    }

    #[test]
    fn a_saved_dock_layout_round_trips() {
        let mut workspace = default_workspace();
        apply(&mut workspace, Action::resize_column(Panel::Tools, 333.0)).unwrap();
        apply(&mut workspace, Action::move_beside(Panel::Presets, Panel::Library, DockPlacement::group(true, None))).unwrap();
        set_visible(&mut workspace, Panel::Library, false).unwrap();
        // The framework-only format has neither of LightCraft's optional workspace preferences.
        let sdk_only = serde_json::to_value(&workspace.model).unwrap();
        let mut legacy = sdk_only.clone();
        let saved = default_workspace().layout().clone();
        legacy["version"] = json!(2);
        legacy["locked"] = json!(true);
        legacy["saved"] = serde_json::to_value(&saved).unwrap();
        for (wire, locked) in [(sdk_only, false), (legacy, true)] {
            let mut fields = saved_settings(wire, Some(DOCKING_VERSION));
            assert!(!drop_outdated(&mut fields));
            let ui: crate::UiState = serde_json::from_value(Value::Object(fields)).unwrap();
            let loaded = ui.docking.unwrap();
            validate(&loaded).unwrap();
            let mut again: Workspace = serde_json::from_value(serde_json::to_value(&loaded).unwrap()).unwrap();
            assert_eq!(again.model, workspace.model, "the saved arrangement uses the current dock format");
            assert_eq!(again.locked, locked);
            assert_eq!(again.saved.as_ref(), locked.then_some(&saved));
            let before = again.clone();
            assert_eq!(run(&mut again, &json!({"operation": "close", "panel": "tools"})).is_err(), locked);
            if locked {
                assert_eq!(again, before, "the restored lock protects the arrangement");
            }
        }
        assert_eq!(serde_json::to_value(crate::UiState::default()).unwrap()["dockingVersion"], DOCKING_VERSION, "saves write the version");
    }

    #[test]
    fn a_panel_whose_saved_place_is_gone_opens_in_its_dock() {
        let root = split(Axis::X, SplitSize::FixedSecond(300.0), tabs(Panel::Canvas), tabs(Panel::Tools));
        // Presets, the panel Library went back beside, is neither shown nor hidden.
        let location: Location<Panel> = serde_json::from_value(json!({
            "floating": null,
            "anchor": "presets",
            "placement": {"Split": "Left"},
            "size": {"FixedFirst": 280.0},
            "stack": null,
            "sibling": ["presets"]
        }))
        .unwrap();
        let mut workspace = DockModel::from_parts(Layout::new(Some(root), Vec::new()), vec![(Panel::Library, location)], Vec::new()).into();
        validate(&workspace).unwrap();
        set_visible(&mut workspace, Panel::Library, true).unwrap();
        validate(&workspace).unwrap();
        assert_eq!(columns(&workspace, DockEdge::Start), [(crate::state::LEFT_WIDTH.default, vec![vec![Panel::Library]])]);
    }

    /// `ui.dock` operations parse as before: zones by name, `before` only with a tab or center
    /// move, and a missing panel or malformed params refused without a change.
    #[test]
    fn ui_dock_operations_parse_and_refuse_bad_params() {
        let mut workspace = default_workspace();
        run(&mut workspace, &json!({"operation":"move","panel":"presets","target":"tools","zone":"center"})).unwrap();
        assert_eq!(columns(&workspace, DockEdge::End).first().map(|column| column.1.clone()), Some(vec![vec![Panel::Tools, Panel::Presets]]));
        let before = workspace.clone();
        for params in [
            json!([]),
            json!({"operation":"move","panel":"library","target":"tools","zone":"left","before":"tools"}),
            json!({"operation":"resizeStack","panel":"tools"}),
            json!({"operation":"nothing","panel":"tools"}),
            json!({"operation":"float","panel":"tools","rect":[0,0,0,100]}),
        ] {
            assert!(run(&mut workspace, &params).is_err(), "{params}");
            assert_eq!(workspace, before, "{params}");
        }
        run(&mut workspace, &json!({"operation":"float","panel":"tools","rect":[20,30,300,400]})).unwrap();
        let window = workspace.layout().floating.iter().find(|window| window.contains(&Panel::Tools)).unwrap();
        assert_eq!(window.rect, rect4([20.0, 30.0, 300.0, 400.0]));
    }
}
