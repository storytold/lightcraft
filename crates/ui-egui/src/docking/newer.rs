//! The panels of a saved layout that this version doesn't have: left out of the layout in use, with their places kept
//! for the version that has them.

use craft::behavior::dock::{self, Action, DockPlacement, Layout, Location, PanelState, Permissions};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Panel, Workspace, permissions, validate};
use crate::UiState;
use crate::i18n::Locale;
use lightcraft_catalog::newer_settings::{KeptSettings, as_saved};

/// Largest layout, as compact JSON, kept for the version that saved it.
pub(super) const MAX_LAYOUT_BYTES: usize = 256 * 1024;
/// Most panels this version doesn't have in one layout.
pub(super) const MAX_UNKNOWN_PANELS: usize = 32;
/// The settings a layout is saved under. The second has every panel, and a version that reads it prefers it.
const KEYS: [&str; 2] = ["docking", "scopedDocking"];

/// A panel as a layout names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum Named {
    Ours(Panel),
    Other(String),
}

impl Named {
    fn is_ours(&self) -> bool {
        matches!(self, Self::Ours(_))
    }
}

/// [`Workspace`] with any panel names, in the same saved form.
#[derive(Clone, Serialize, Deserialize)]
struct AnyWorkspace {
    #[serde(flatten)]
    model: dock::Workspace<Named>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved: Option<Layout<Named>>,
    #[serde(default)]
    locked: bool,
}

/// A layout with panels this version doesn't have, as it was saved and as it is used here.
#[derive(Clone, Debug, PartialEq)]
pub struct NewerLayout {
    /// The layout settings as the file had them.
    original: Map<String, Value>,
    /// What this version read of them, as it saves a layout.
    used: Value,
    /// The unknown panels' places, in the order they were taken out, and the docked places of the floating ones.
    hidden: Vec<(Named, Location<Named>)>,
    floated: Vec<(Named, Location<Named>)>,
    /// Those that were shown.
    shown: Vec<Named>,
}

fn any_permissions(panel: &Named) -> Permissions {
    match panel {
        Named::Ours(panel) => permissions(panel),
        Named::Other(_) => Permissions::default(),
    }
}

/// The layout settings of a file, before they are read.
pub(super) fn layout_settings(fields: &Map<String, Value>) -> Map<String, Value> {
    KEYS.iter().filter_map(|key| Some(((*key).to_string(), fields.get(*key)?.clone()))).collect()
}

/// Reads `layout` without the panels this version doesn't have. `None` when it has none of those, is damaged, or is
/// larger than what is kept.
pub(super) fn read(layout: &Value, original: Map<String, Value>) -> Option<(Workspace, NewerLayout)> {
    if serde_json::to_vec(&original).map_or(usize::MAX, |text| text.len()) > MAX_LAYOUT_BYTES {
        return None;
    }
    let mut all: AnyWorkspace = serde_json::from_value(layout.clone()).ok()?;
    all.model.validate().ok()?;
    let shown = others(all.model.layout());
    // (closing them one by one costs the size of the layout each time)
    if shown.len() > MAX_UNKNOWN_PANELS {
        return None;
    }
    all.model.apply_all(shown.iter().cloned().map(Action::close), false, any_permissions).ok()?;
    let (hidden, ours_hidden): (Vec<_>, Vec<_>) = all.model.hidden().iter().cloned().partition(|(panel, _)| !panel.is_ours());
    let (floated, ours_floated): (Vec<_>, Vec<_>) = all.model.floated().iter().cloned().partition(|(panel, _)| !panel.is_ours());
    let in_saved = all.saved.as_ref().map(others).unwrap_or_default();
    if hidden.is_empty() && floated.is_empty() && in_saved.is_empty() && !names_others(&ours_hidden) && !names_others(&ours_floated) {
        return None;
    }
    if hidden.len().max(in_saved.len()) > MAX_UNKNOWN_PANELS {
        return None;
    }
    all.model = dock::Workspace::from_parts(all.model.layout().clone(), places_on_ours(ours_hidden, &hidden), places_on_ours(ours_floated, &hidden));
    if let Some(saved) = &mut all.saved {
        saved.apply_all(in_saved.into_iter().map(Action::close), any_permissions).ok()?;
    }
    let workspace: Workspace = serde_json::from_value(serde_json::to_value(&all).ok()?).ok()?;
    validate(&workspace).ok()?;
    let used = as_saved(&workspace).ok()?;
    Some((workspace, NewerLayout { original, used, hidden, floated, shown }))
}

fn others(layout: &Layout<Named>) -> Vec<Named> {
    layout.panels().into_iter().filter(|panel| !panel.is_ours()).cloned().collect()
}

fn names_others(places: &[(Named, Location<Named>)]) -> bool {
    places.iter().any(|(_, place)| {
        let before = match &place.placement {
            DockPlacement::Tab { before, .. } => before.as_ref(),
            _ => None,
        };
        place.anchor.iter().chain(before).chain(&place.sibling).chain(&place.closed_with).any(|panel| !panel.is_ours())
    })
}

/// The places of this version's closed panels, each on a panel it has: one beside an unknown panel moves to what that
/// panel was beside. One that leads to no such panel is left out, and the panel reopens at its usual place.
fn places_on_ours(places: Vec<(Named, Location<Named>)>, unknown: &[(Named, Location<Named>)]) -> Vec<(Named, Location<Named>)> {
    let on_ours = |mut place: Location<Named>| {
        // (each step passes one unknown panel: more steps than there are would go round in a circle)
        for _ in 0..=unknown.len() {
            let Some(other) = place.anchor.as_ref().filter(|anchor| !anchor.is_ours()) else { break };
            place.anchor = Some(unknown.iter().find(|(panel, _)| panel == other)?.1.anchor.clone()?);
        }
        if place.anchor.as_ref().is_some_and(|anchor| !anchor.is_ours()) {
            return None;
        }
        place.sibling.retain(Named::is_ours);
        place.closed_with.retain(Named::is_ours);
        if let DockPlacement::Tab { before, .. } = &mut place.placement
            && before.as_ref().is_some_and(|panel| !panel.is_ours())
        {
            *before = None;
        }
        // the photo view takes no tabs (see `validate`)
        let over_canvas = place.anchor == Some(Named::Ours(Panel::Canvas))
            && matches!(place.placement, DockPlacement::Tab { .. } | DockPlacement::Split(dock::DockSide::Center));
        (!over_canvas).then_some(place)
    };
    places.into_iter().filter_map(|(panel, place)| Some((panel, on_ours(place)?))).collect()
}

impl NewerLayout {
    /// Writes the layout for the version that saved it into `settings`, which hold `workspace`, the layout in use. An
    /// unchanged layout goes back as it was. One that was rearranged here is written with the unknown panels put back
    /// at their places, beside the layout this version reads.
    pub(super) fn restore(&self, workspace: &Workspace, settings: &mut Map<String, Value>) {
        if as_saved(workspace).is_ok_and(|now| now == self.used) {
            settings.retain(|key, _| !KEYS.contains(&key.as_str()));
            settings.extend(self.original.clone());
            return;
        }
        match self.with_unknown(workspace).and_then(|all| serde_json::to_value(&all).ok()) {
            Some(all) => {
                settings.insert("scopedDocking".into(), all);
            }
            None => log::warn!("the panels a newer version saved couldn't be put back into the layout"),
        }
    }

    fn with_unknown(&self, workspace: &Workspace) -> Option<AnyWorkspace> {
        let mut all: AnyWorkspace = serde_json::from_value(serde_json::to_value(workspace).ok()?).ok()?;
        let front: Vec<Named> = all.model.layout().panels().into_iter().filter(|panel| is_front(&all, panel)).cloned().collect();
        let with = |own: &[(Named, Location<Named>)], other: &[(Named, Location<Named>)]| own.iter().chain(other).cloned().collect();
        all.model =
            dock::Workspace::from_parts(all.model.layout().clone(), with(all.model.hidden(), &self.hidden), with(all.model.floated(), &self.floated));
        all.model.validate().ok()?;
        // The last one taken out goes back first: an earlier one's place can be beside it. One whose place is gone
        // stays closed, with its place.
        for panel in self.shown.iter().rev() {
            let canvas = Some(Named::Ours(Panel::Canvas));
            if let Err(error) = all.model.apply(Action::open(panel.clone(), canvas), false, any_permissions) {
                log::info!("a panel of a newer version stays closed in the saved layout: {error}");
            }
        }
        // opening a panel puts it in front of its group: the one the user left in front stays there
        for panel in front {
            if !is_front(&all, &panel) {
                all.model.apply(Action::activate(panel), false, any_permissions).ok()?;
            }
        }
        // the layout saved aside, when it is still the one the file had
        let (saved, used) = (workspace.saved.as_ref(), self.used.get("saved"));
        if let Some(original) = self.original.get(KEYS[1]).or_else(|| self.original.get(KEYS[0])).and_then(|layout| layout.get("saved"))
            && saved.and_then(|saved| as_saved(saved).ok()).as_ref() == used
        {
            all.saved = serde_json::from_value(original.clone()).ok()?;
        }
        Some(all)
    }
}

fn is_front(workspace: &AnyWorkspace, panel: &Named) -> bool {
    workspace.model.layout().panel_state(panel) == PanelState::Front
}

/// What the settings file held for a newer version, to save again beside this version's settings. Empty for a file this
/// version understands.
#[derive(Clone, Debug, Default)]
pub struct NewerSettings {
    settings: KeptSettings,
    layout: Option<NewerLayout>,
}

impl NewerSettings {
    /// Reads the settings in `saved`, whose panel layout is readable or gone. `layout` is what was left out of that.
    pub(super) fn read(mut saved: Value, layout: Option<NewerLayout>) -> serde_json::Result<UiState> {
        let mut settings = KeptSettings::default();
        // (the groups whose readers fall back to the group's defaults for one value they don't know)
        settings.read_group::<lightcraft_engine::prep::PrepSettings>(&mut saved, &["settings", "backgroundPrep"]);
        settings.read_group::<lightcraft_engine::cmd::crop_aspects::CropAspects>(&mut saved, &["settings", "cropAspects"]);
        settings.read_group::<crate::state::LoupeInfo>(&mut saved, &["settings", "loupeInfo"]);
        let mut ui: UiState = settings.read(&mut saved)?;

        // as the host and the first logic pass leave them
        let mut in_use = ui.clone().sanitized();
        in_use.settings.crop_aspects = in_use.settings.crop_aspects.sanitized();
        in_use.settings.background_prep = in_use.settings.background_prep.sanitized();
        let (read, in_use) = (as_saved(&ui)?, as_saved(&in_use)?);
        settings.settle(&read, &in_use);
        // (choices that are checked against what this version offers only once they are read)
        for path in [&["maskOpenGroups"][..], &["settings", "previewLimit"], &["settings", "cropAspects", "hidden"]] {
            settings.keep_unoffered(&read, &in_use, path);
        }
        ui.newer = std::sync::Arc::new(Self { settings, layout });
        Ok(ui)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.layout.is_none()
    }

    /// Writes what was kept into `saved`, the settings of `ui` as this version saves them.
    pub(super) fn restore(&self, ui: &UiState, saved: &mut Value) {
        self.settings.restore(saved);
        if let (Some(layout), Some(workspace), Some(fields)) = (&self.layout, &ui.docking, saved.as_object_mut()) {
            layout.restore(workspace, fields);
        }
    }

    /// Whether the user has to be told ([`newer_settings_notice`]): a setting is at its default or a panel is left out.
    pub fn leaves_out(&self) -> bool {
        self.settings.replaced_a_value() || self.layout.is_some()
    }
}

/// What to tell the user about `file` when [`NewerSettings::leaves_out`] something of it.
pub fn newer_settings_notice(language: Locale, file: &str) -> String {
    language
        .tr("This version of LightCraft can't use some of the settings in {file}, probably because a newer version saved them. Default settings are in use for those, and panels this version doesn't have are left out. They are kept in the file for the newer version. Your other settings loaded.")
        .replace("{file}", file)
}

/// Whether the layout settings say that a newer version, with another way to arrange panels, saved them.
pub fn is_newer_layout(ui: &UiState) -> bool {
    ui.docking_version > super::DOCKING_VERSION
}

/// What to tell the user about `file` when its whole layout couldn't be read and [`is_newer_layout`].
pub fn newer_layout_notice(language: Locale, file: &str) -> String {
    language
        .tr("A newer version of LightCraft saved the panel layout in {file}, and this version can't read it. The default layout is in use and your other settings loaded. The file is left as it is for the newer version, so settings won't be saved this session.")
        .replace("{file}", file)
}

#[cfg(test)]
mod tests {
    use super::super::{apply, decode_prefs, default_workspace, encode_prefs, rect4, set_visible};
    use super::*;
    use craft::behavior::dock::DockEdge;
    use serde_json::json;

    const FUTURE: &str = "panelFromTheFuture";

    /// The wire form of `layout` with one panel's name replaced wherever it stands.
    fn renamed(layout: &Value, from: &str, to: &str) -> Value {
        serde_json::from_str(&layout.to_string().replace(&format!("\"{from}\""), &format!("\"{to}\""))).unwrap()
    }

    /// A settings file a version with one more panel saved: `workspace`, with its waveform panel as the new one.
    fn newer_file(workspace: &Workspace) -> Value {
        let mut file = serde_json::to_value(UiState { thumb_size: 210.0, ..Default::default() }).unwrap();
        file["docking"] = renamed(&as_saved(workspace).unwrap(), "waveform", FUTURE);
        file
    }

    fn load(file: &Value) -> UiState {
        let (ui, recovered) = decode_prefs(&serde_json::to_vec(file).unwrap()).unwrap();
        assert!(!recovered);
        ui
    }

    /// What the newer version reads of the file saved here.
    fn back_in_newer(ui: &UiState) -> Workspace {
        let file: Value = serde_json::from_slice(&encode_prefs(ui).unwrap()).unwrap();
        let layout = file.get("scopedDocking").unwrap_or(&file["docking"]);
        let workspace: Workspace = serde_json::from_value(renamed(layout, FUTURE, "waveform")).unwrap();
        validate(&workspace).unwrap();
        workspace
    }

    /// Layouts with the new panel in a column of its own, in front of and behind another panel's tab, in a window, closed,
    /// under another closed panel's place, and only in the layout saved aside.
    fn layouts() -> Vec<Workspace> {
        let mut column = default_workspace();
        set_visible(&mut column, Panel::Waveform, true).unwrap();
        let mut tab = column.clone();
        apply(&mut tab, Action::move_beside(Panel::Waveform, Panel::Tools, DockPlacement::tab(None))).unwrap();
        let mut behind = tab.clone();
        apply(&mut behind, Action::activate(Panel::Tools)).unwrap();
        let mut window = column.clone();
        apply(&mut window, Action::float(Panel::Waveform, rect4([12.0, 34.0, 390.0, 450.0]))).unwrap();
        let mut closed = column.clone();
        set_visible(&mut closed, Panel::Waveform, false).unwrap();
        let mut beside_closed = column.clone();
        beside_closed.replace_hidden(vec![(Panel::Vectorscope, Location::new(Some(Panel::Waveform), DockPlacement::group(true, None)))]);
        let mut aside = default_workspace();
        aside.saved = Some(column.layout().clone());
        vec![column, tab, behind, window, closed, beside_closed, aside]
    }

    #[test]
    fn a_layout_with_an_unknown_panel_loads_without_it_and_goes_back_unchanged() {
        for workspace in layouts() {
            let file = newer_file(&workspace);
            let mut ui = load(&file);
            assert!(ui.newer.leaves_out());
            let layout = ui.docking.as_ref().unwrap().layout();
            for &panel in Panel::ALL {
                assert_eq!(layout.contains(&panel), panel != Panel::Waveform && workspace.layout().contains(&panel), "{panel:?} in {workspace:?}");
            }
            assert!(!as_saved(&ui.docking).unwrap().to_string().contains(FUTURE));
            ui.thumb_size += 10.0;
            let saved: Value = serde_json::from_slice(&encode_prefs(&ui).unwrap()).unwrap();
            assert_eq!(saved["docking"], file["docking"]);
            assert_eq!(saved["thumbSize"], 220.0);
        }
    }

    /// The user rearranges the panels here: the newer version finds that arrangement with its own panel where it was.
    #[test]
    fn a_rearranged_layout_gets_the_unknown_panel_back_at_its_place() {
        let change = |workspace: &mut Workspace| {
            apply(workspace, Action::resize_column(Panel::Tools, 345.0)).unwrap();
            apply(workspace, Action::float(Panel::Library, rect4([40.0, 50.0, 300.0, 420.0]))).unwrap();
        };
        for workspace in layouts() {
            let mut ui = load(&newer_file(&workspace));
            change(ui.docking.as_mut().unwrap());
            let mut expected = workspace.clone();
            change(&mut expected);
            let back = back_in_newer(&ui);
            for &panel in Panel::ALL {
                let state = |workspace: &Workspace| (workspace.layout().panel_state(&panel), workspace.layout().location(&panel).ok());
                // (a panel that was behind the new one's tab was in front here, and stays there)
                let covered = panel != Panel::Canvas && expected.layout().panel_state(&panel) == PanelState::Open;
                if !covered && panel != Panel::Waveform {
                    assert_eq!(state(&back), state(&expected), "{panel:?} in {expected:?}");
                }
            }
            let place = |workspace: &Workspace| workspace.layout().location(&Panel::Waveform).ok();
            assert_eq!(place(&back), place(&expected));
            assert_eq!(super::super::has_place(&back, Panel::Waveform), super::super::has_place(&expected, Panel::Waveform));
            assert_eq!(back.saved, expected.saved);

            // what this version reads beside it, and what it loads again, is the arrangement the user left
            let file: Value = serde_json::from_slice(&encode_prefs(&ui).unwrap()).unwrap();
            assert_eq!(file["docking"]["layout"], as_saved(ui.docking.as_ref().unwrap().layout()).unwrap(), "a version before this one reads it too");
            assert_eq!(load(&file).docking.unwrap().layout(), ui.docking.as_ref().unwrap().layout());
        }
    }

    /// The panel the unknown one was beside moved to the other side: the unknown one goes with it, and nothing is lost.
    #[test]
    fn an_unknown_panel_follows_the_one_it_was_beside() {
        for workspace in layouts() {
            let mut ui = load(&newer_file(&workspace));
            apply(ui.docking.as_mut().unwrap(), Action::move_beside(Panel::Presets, Panel::Library, DockPlacement::group(true, None))).unwrap();
            let back = back_in_newer(&ui);
            for &panel in Panel::ALL {
                assert_eq!(back.layout().contains(&panel), workspace.layout().contains(&panel), "{panel:?} in {workspace:?}");
            }
            let file: Value = serde_json::from_slice(&encode_prefs(&ui).unwrap()).unwrap();
            assert_eq!(load(&file).docking.unwrap().layout(), ui.docking.as_ref().unwrap().layout());
        }
    }

    /// The running app shows the panels it has and makes the layout its own; an agent's `ui.set` rebuilds the settings.
    /// What the newer version saved is still in the file after both.
    #[test]
    fn the_running_app_keeps_what_the_newer_version_saved() {
        let mut file = newer_file(&layouts()[0]);
        file["leftPanel"] = json!(true);
        file["rightPanel"] = json!("new");
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.ui = load(&file).sanitized();
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        for _ in 0..3 {
            h.step();
        }
        let set = h.request("ui.set", json!({"thumbSize": 150.0}), std::time::Duration::from_secs(20));
        assert_eq!(h.app.ui.thumb_size, 150.0, "{set:?}");
        h.step();
        let layout = h.app.ui.docking.as_ref().unwrap().layout();
        assert!(layout.contains(&Panel::Library) && layout.contains(&Panel::Tools));
        let saved: Value = serde_json::from_slice(&encode_prefs(&h.app.ui).unwrap()).unwrap();
        assert_eq!(saved["rightPanel"], "new");
        assert!(back_in_newer(&h.app.ui).layout().contains(&Panel::Waveform));
    }

    /// The layout of a version that keeps `docking` readable for older ones, as this version does for its scopes.
    #[test]
    fn an_unknown_panel_beside_a_scope_keeps_both_saved_layouts() {
        let mut workspace = default_workspace();
        set_visible(&mut workspace, Panel::Vectorscope, true).unwrap();
        set_visible(&mut workspace, Panel::Waveform, true).unwrap();
        let mut file: Value = serde_json::from_slice(&encode_prefs(&UiState { docking: Some(workspace), ..Default::default() }).unwrap()).unwrap();
        file["scopedDocking"] = renamed(&file["scopedDocking"], "waveform", FUTURE);
        let mut ui = load(&file);
        let saved: Value = serde_json::from_slice(&encode_prefs(&ui).unwrap()).unwrap();
        assert_eq!((&saved["docking"], &saved["scopedDocking"]), (&file["docking"], &file["scopedDocking"]));
        apply(ui.docking.as_mut().unwrap(), Action::resize_column(Panel::Library, 345.0)).unwrap();
        let back = back_in_newer(&ui);
        assert!(back.layout().contains(&Panel::Vectorscope) && back.layout().contains(&Panel::Waveform));
        assert_eq!(super::super::columns(&back, DockEdge::Start)[0].0, 345.0);
    }

    /// A newer generation of arrangements that this version can read stays one: the newer version doesn't convert it again.
    #[test]
    fn the_generation_of_a_newer_layout_is_kept() {
        let mut file = newer_file(&layouts()[0]);
        file["dockingVersion"] = json!(super::super::DOCKING_VERSION + 1);
        file["sidebarOrderVersion"] = json!(crate::sidebar::ORDER_VERSION + 1);
        let mut ui = load(&file).sanitized();
        apply(ui.docking.as_mut().unwrap(), Action::resize_column(Panel::Library, 345.0)).unwrap();
        let saved: Value = serde_json::from_slice(&encode_prefs(&ui).unwrap()).unwrap();
        for key in ["dockingVersion", "sidebarOrderVersion"] {
            assert_eq!(saved[key], file[key], "{key}");
        }
    }

    /// Past either limit the layout counts as one that can't be restored, which leaves the file alone.
    #[test]
    fn a_layout_with_more_than_is_kept_is_not_taken_apart() {
        let window = |i: usize| json!({"id": i, "rect": [0.0, 0.0, 300.0, 200.0], "column": {"width": 300.0, "groups": [{"panels": [format!("new{i}")], "active": 0}]}});
        let recovered = |windows: usize, padding: usize| {
            let mut file = newer_file(&default_workspace());
            file["docking"]["layout"]["floating"] = (0..windows).map(window).collect();
            file["docking"]["padding"] = "x".repeat(padding).into();
            decode_prefs(&serde_json::to_vec(&file).unwrap()).unwrap().1
        };
        assert!(!recovered(MAX_UNKNOWN_PANELS, 0));
        assert!(recovered(MAX_UNKNOWN_PANELS + 1, 0));
        assert!(recovered(1, MAX_LAYOUT_BYTES));
    }
}
