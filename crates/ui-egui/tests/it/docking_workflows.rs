//! Real library/tool panel moves preserve the selected tool and saved arrangement.
use craft::behavior::dock::{DockEdge, Node};
use egui::{Event, Modifiers, PointerButton, vec2};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use lightcraft_ui_egui::{LightcraftApp, Services, UiState, docking::Panel, state::RightPanel};
use serde_json::json;
use std::time::{Duration, Instant};

fn harness(state: Option<UiState>, width: f32, scale: f32) -> Harness<'static, LightcraftApp> {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    // a headless host never gains the first-run tour: its modal would take the pointer the drags aim at
    app.headless_host = true;
    if let Some(state) = state {
        app.ui = state;
    } else {
        app.ui.left_panel = true;
        app.ui.right = RightPanel::Edit;
    }
    let mut h = Harness::builder()
        .with_size(vec2(width, 900.0))
        .with_pixels_per_point(scale)
        // the framework runtime (docking, keys, AccessKit) installs before the first pass, as the app's host does
        .with_context_setup(|ctx| LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()).install_framework(ctx))
        .build_ui_state(
            |ui, app: &mut LightcraftApp| {
                app.logic(&ui.ctx().clone());
                app.ui(ui);
            },
            app,
        );
    h.run_steps(8);
    h
}

fn drag(h: &mut Harness<'_, LightcraftApp>, from: egui::Pos2, to: egui::Pos2) {
    h.event(Event::PointerMoved(from));
    h.run_steps(2);
    h.event(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(2);
    for step in 1..=8 {
        h.event(Event::PointerMoved(from.lerp(to, step as f32 / 8.0)));
        h.run_steps(1);
    }
    h.event(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(4);
}

fn settle_photo(h: &mut Harness<'_, LightcraftApp>) {
    let started = Instant::now();
    let mut quiet = 0;
    while quiet < 4 {
        if h.state().renderer.in_flight_without_prefetch() > 0 {
            h.state_mut().renderer.wait_for_worker(Duration::from_millis(250));
        }
        h.run_steps(1);
        // Neighbouring-photo prefetch does not contribute pixels to this capture.
        if h.state().renderer.in_flight_without_prefetch() == 0 && h.state().loupe_shown.is_some_and(|(_, source)| source == "render") {
            quiet += 1;
        } else {
            quiet = 0;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the synthetic photo and panel thumbnails must finish rendering before capture: loupe {:?}, pending {:?}",
            h.state().loupe_shown,
            h.state().renderer.pending_slots()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn real_drag_float_close_reopen_and_state_reload_keep_photo_tool_mode() {
    let mut h = harness(None, 1400.0, 1.0);
    let source = h.get_by_role_and_label(egui::accesskit::Role::Tab, "Tools").rect().center();
    let target = h.get_by_role_and_label(egui::accesskit::Role::Tab, "Library").rect().center();
    drag(&mut h, source, target);
    assert_eq!(h.state().ui.docking.as_ref().unwrap().layout().location(&Panel::Tools).unwrap().anchor, Some(Panel::Library));
    h.get_by_role_and_label(egui::accesskit::Role::Tab, "Tools").click_button(PointerButton::Secondary);
    h.run_steps(3);
    // The framework dock's group menu: "Float" and "Close" rows.
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Float").click();
    h.run_steps(5);
    let rect = h.state().ui.docking.as_ref().unwrap().layout().floating.iter().find(|g| g.contains(&Panel::Tools)).unwrap().rect;
    h.get_by_role_and_label(egui::accesskit::Role::Tab, "Tools").click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close").click();
    h.run_steps(4);
    assert_eq!(h.state().ui.right, RightPanel::None);
    h.state_mut().ui.right = RightPanel::Crop;
    h.run_steps(4);
    assert_eq!(h.state().ui.docking.as_ref().unwrap().layout().floating.iter().find(|g| g.contains(&Panel::Tools)).unwrap().rect, rect);
    let saved = serde_json::to_string(&h.state().ui).unwrap();
    let expected = serde_json::to_value(&h.state().ui.docking).unwrap();
    let mut reloaded = harness(Some(serde_json::from_str(&saved).unwrap()), 1400.0, 1.0);
    assert_eq!(serde_json::to_value(&reloaded.state().ui.docking).unwrap(), expected);
    assert_eq!(reloaded.state().ui.right, RightPanel::Crop);
    reloaded.state_mut().run("ui.dock", json!({"operation":"move","panel":"tools","target":"library","zone":"center"})).unwrap();
    reloaded.run_steps(4);
    assert_eq!(reloaded.state().ui.right, RightPanel::Crop);
    reloaded.state_mut().run("ui.dock", json!({"operation":"close","panel":"library"})).unwrap();
    reloaded.run_steps(3);
    assert!(!reloaded.state().ui.left_panel);
    assert_eq!(reloaded.state().ui.right, RightPanel::Crop);
}

/// The filmstrip's tab is dragged to each side of the photo and back below it, as a person would.
#[test]
fn the_filmstrip_is_dragged_to_every_side_of_the_photo() {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.view = lightcraft_ui_egui::state::ViewMode::Detail;
    h.run_steps(8);
    for side in ["left", "right", "top", "bottom"] {
        let tab = h.get_by_role_and_label(egui::accesskit::Role::Tab, "Filmstrip").rect().center();
        let photo = h.state().canvas_rect.expect("the photo's area");
        let to = match side {
            "left" => photo.left_center() + vec2(20.0, 0.0),
            "right" => photo.right_center() - vec2(20.0, 0.0),
            "top" => photo.center_top() + vec2(0.0, 20.0),
            // under the bottom bar, at the window's edge
            _ => egui::pos2(photo.center().x, 880.0),
        };
        drag(&mut h, tab, to);
        h.run_steps(4);
        let photo = h.state().canvas_rect.expect("the photo's area");
        let strip = h.state().widgets.iter().rev().find(|(id, _)| id == "filmstrip").map(|(_, r)| *r).expect("the filmstrip is drawn");
        assert!(
            match side {
                "left" => strip.right() <= photo.left(),
                "right" => strip.left() >= photo.right(),
                "top" => strip.bottom() <= photo.top(),
                _ => strip.top() >= photo.bottom(),
            },
            "{side}: {strip:?} {photo:?}"
        );
        assert_eq!(strip.height() > strip.width(), matches!(side, "left" | "right"), "{side}: {strip:?}");
    }
}

#[test]
fn dragging_a_group_by_its_bar_moves_the_whole_group() {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.run_steps(4);
    h.state_mut().run("ui.dock", json!({"operation":"move","panel":"presets","target":"tools","zone":"center"})).unwrap();
    h.run_steps(6);
    // The framework names each group's drag bar "Move tab group"; the Tools and Presets group is the
    // one in the end dock, furthest from the window's start edge.
    let bar = h
        .query_all_by_label("Move tab group")
        .map(|node| node.rect())
        .max_by(|a, b| a.center().x.total_cmp(&b.center().x))
        .expect("the Tools and Presets group draws its drag bar");
    let target = h.get_by_role_and_label(egui::accesskit::Role::Tab, "Library").rect().center();
    drag(&mut h, bar.center(), target);
    let mut library = start_dock(&h).into_iter().flatten().find(|panels| panels.contains(&Panel::Library)).unwrap();
    library.sort_by_key(|panel| panel.id());
    assert_eq!(library, [Panel::Library, Panel::Presets, Panel::Tools], "both panels of the dragged group joined Library");
    assert_eq!(h.state().ui.right, RightPanel::Edit);
}

/// The start dock's columns from the window edge inwards, each as its groups' panels.
fn start_dock(h: &Harness<'_, LightcraftApp>) -> Vec<Vec<Vec<Panel>>> {
    let layout = h.state().ui.docking.as_ref().unwrap().layout();
    let mut nodes: Vec<_> = layout.root.iter().collect();
    while let Some(node) = nodes.pop() {
        match node {
            Node::Split { first, second, .. } => nodes.extend([&**first, &**second]),
            Node::Dock { side: DockEdge::Start, columns, .. } => {
                return columns.iter().map(|column| column.groups.iter().map(|group| group.panels.clone()).collect()).collect();
            }
            _ => {}
        }
    }
    Vec::new()
}

/// In a dock column, a group's top third stacks above it, its photo-side third adds a column
/// there and its middle joins its tabs.
#[test]
fn a_tab_dropped_on_a_dock_group_stacks_adds_a_column_or_joins_by_where_it_lands() {
    let cases: [(fn(egui::Rect) -> egui::Pos2, Vec<Vec<Vec<Panel>>>); 3] = [
        (|r| egui::pos2(r.center().x, r.top() + r.height() / 6.0), vec![vec![vec![Panel::Tools], vec![Panel::Library]]]),
        (|r| egui::pos2(r.right() - r.width() / 6.0, r.center().y), vec![vec![vec![Panel::Library]], vec![vec![Panel::Tools]]]),
        (|r| r.center(), vec![vec![vec![Panel::Library, Panel::Tools]]]),
    ];
    for (at, expected) in cases {
        let mut h = harness(None, 1400.0, 1.0);
        let library = h.state().widgets.iter().find(|(id, _)| id == "panel:left_panel").unwrap().1;
        let source = h.get_by_role_and_label(egui::accesskit::Role::Tab, "Tools").rect().center();
        drag(&mut h, source, at(library));
        assert_eq!(start_dock(&h), expected, "dropped at {:?} of {library:?}", at(library));
        lightcraft_ui_egui::docking::validate(h.state().ui.docking.as_ref().unwrap()).unwrap();
        assert_eq!(h.state().ui.right, RightPanel::Edit);
    }
}

#[test]
fn invalid_docking_requests_preserve_layout_and_selected_tool() {
    let mut h = harness(None, 1400.0, 1.0);
    let before = serde_json::to_value(&h.state().ui.docking).unwrap();
    for params in [
        json!({"operation":"close","panel":"canvas"}),
        json!({"operation":"move","panel":"tools","target":"canvas","zone":"center"}),
        json!({"operation":"float","panel":"tools","rect":[0,0,-1,100]}),
        json!({"operation":"move","panel":"unknown","target":"library","zone":"center"}),
    ] {
        assert!(h.state_mut().run("ui.dock", params).is_err());
        assert_eq!(serde_json::to_value(&h.state().ui.docking).unwrap(), before);
        assert_eq!(h.state().ui.right, RightPanel::Edit);
    }
}

#[test]
fn docking_renders_real_photo_panels_default_floating_and_redocked() {
    for width in [900.0, 1400.0] {
        for scale in [1.0, 2.0] {
            let mut h = harness(None, width, scale);
            for state in ["default", "floating", "redocked"] {
                if state == "floating" {
                    h.state_mut().run("ui.dock", json!({"operation":"float","panel":"tools","rect":[120,90,320,600]})).unwrap();
                } else if state == "redocked" {
                    h.state_mut().run("ui.dock", json!({"operation":"move","panel":"tools","target":"library","zone":"center"})).unwrap();
                }
                h.run_steps(8);
                settle_photo(&mut h);
                lightcraft_ui_egui::docking::validate(h.state().ui.docking.as_ref().unwrap()).unwrap();
                if let Ok(directory) = std::env::var("CRAFT_UI_DOCKING_DIR") {
                    std::fs::create_dir_all(&directory).unwrap();
                    h.render().unwrap().save(format!("{directory}/light-{width}-{scale}-{state}.png")).unwrap();
                }
            }
        }
    }
}

#[test]
fn tool_rail_menu_closes_a_collapsed_panel_without_closing_presets() {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.run_steps(4);
    h.state_mut().run("ui.dock", json!({"action": {"SetIconic": {"panel": "tools", "iconic": true}}})).unwrap();
    h.run_steps(4);
    let before = serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap();
    let undo = h.state().session.undo.len();
    h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Edit")
        .click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").click();
    h.run_steps(5);
    assert_eq!(h.state().ui.right, RightPanel::None);
    assert!(h.state().ui.presets);
    assert!(!h.state().ui.docking.as_ref().unwrap().layout().contains(&Panel::Tools));
    assert_eq!(h.state().session.undo.len(), undo);
    assert_eq!(serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap(), before);
}

#[test]
fn tool_rail_keyboard_menu_closes_tools_and_keeps_presets_open() {
    use egui::accesskit::Role;

    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.run_steps(4);
    h.get_by_role_and_label(Role::Toolbar, "Tool strip").get_by_role_and_label(Role::Button, "Edit").focus();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::SHIFT, egui::Key::F10);
    h.run_steps(4);
    h.key_press(egui::Key::Home);
    h.run_steps(2);
    assert!(h.get_by_role_and_label(Role::MenuItem, "Close panel").is_focused());
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    assert_eq!(h.state().ui.right, RightPanel::None);
    assert!(h.state().ui.presets);
}

#[test]
fn tool_rail_menu_groups_panels_and_close_keeps_the_other_tab_across_reload() {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.run_steps(4);
    h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Edit")
        .click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Move to group").hover();
    h.run_steps(5);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Presets").click();
    h.run_steps(5);
    let workspace = h.state().ui.docking.as_ref().unwrap();
    assert_eq!(workspace.layout().location(&Panel::Tools).unwrap().anchor, Some(Panel::Presets));
    assert_eq!(h.state().ui.right, RightPanel::Edit);
    h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Presets")
        .click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").click();
    h.run_steps(5);
    assert!(!h.state().ui.presets);
    assert_eq!(h.state().ui.right, RightPanel::Edit);
    let state: UiState = serde_json::from_str(&serde_json::to_string(&h.state().ui).unwrap()).unwrap();
    let mut reloaded = harness(Some(state), 1400.0, 1.0);
    reloaded.state_mut().run("panel.presets", json!({})).unwrap();
    reloaded.run_steps(4);
    assert_eq!(reloaded.state().ui.docking.as_ref().unwrap().layout().location(&Panel::Presets).unwrap().anchor, Some(Panel::Tools));
}

#[test]
fn tool_rail_menu_respects_locked_workspaces_and_missing_group_targets() {
    for (source, label) in [(Panel::Tools, "Edit"), (Panel::Presets, "Presets")] {
        for (target_open, locked) in [(true, false), (true, true), (false, false)] {
            let mut h = harness(None, 1400.0, 1.0);
            h.state_mut().ui.presets = source == Panel::Presets || target_open;
            h.state_mut().ui.right = if source == Panel::Tools || target_open { RightPanel::Edit } else { RightPanel::None };
            h.run_steps(4);
            h.state_mut().ui.docking.as_mut().unwrap().locked = locked;
            h.run_steps(3);
            let before = serde_json::to_value(&h.state().ui.docking).unwrap();
            h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
                .get_by_role_and_label(egui::accesskit::Role::Button, label)
                .click_button(PointerButton::Secondary);
            h.run_steps(3);
            assert_eq!(
                h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").accesskit_node().is_disabled(),
                locked,
                "{source:?}, target open={target_open}"
            );
            assert_eq!(
                h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Move to group").accesskit_node().is_disabled(),
                locked || !target_open,
                "{source:?}, target open={target_open}, locked={locked}"
            );
            if source == Panel::Presets
                && target_open
                && let Ok(directory) = std::env::var("CRAFT_UI_DOCKING_DIR")
            {
                std::fs::create_dir_all(&directory).unwrap();
                settle_photo(&mut h);
                let path = format!("{directory}/presets-menu-{}", if locked { "locked" } else { "unlocked" });
                h.render().unwrap().save(format!("{path}.png")).unwrap();
                std::fs::write(format!("{path}.txt"), format!("{:#?}", h.root())).unwrap();
            }
            assert_eq!(serde_json::to_value(&h.state().ui.docking).unwrap(), before);
        }
    }
}

#[test]
fn tool_rail_menu_moves_presets_into_tools_and_reopens_it_there_after_reload() {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.run_steps(4);
    h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Presets")
        .click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Move to group").hover();
    h.run_steps(5);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Tools").click();
    h.run_steps(5);
    assert_eq!(h.state().ui.docking.as_ref().unwrap().layout().location(&Panel::Presets).unwrap().anchor, Some(Panel::Tools));
    assert!(h.state().ui.presets);
    assert_eq!(h.state().ui.right, RightPanel::Edit);
    let expected = serde_json::to_value(&h.state().ui.docking).unwrap();
    let state: UiState = serde_json::from_str(&serde_json::to_string(&h.state().ui).unwrap()).unwrap();
    let mut reloaded = harness(Some(state), 1400.0, 1.0);
    assert_eq!(serde_json::to_value(&reloaded.state().ui.docking).unwrap(), expected);
    reloaded
        .get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Presets")
        .click_button(PointerButton::Secondary);
    reloaded.run_steps(3);
    reloaded.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").click();
    reloaded.run_steps(4);
    assert!(!reloaded.state().ui.presets);
    assert_eq!(reloaded.state().ui.right, RightPanel::Edit);
    reloaded
        .get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Presets")
        .click();
    reloaded.run_steps(4);
    assert!(reloaded.state().ui.presets);
    assert_eq!(reloaded.state().ui.right, RightPanel::Edit);
    assert_eq!(reloaded.state().ui.docking.as_ref().unwrap().layout().location(&Panel::Presets).unwrap().anchor, Some(Panel::Tools));
}

#[test]
fn tool_rail_menu_does_not_dispatch_close_for_either_closed_panel() {
    for (panel, label) in [(Panel::Tools, "Edit"), (Panel::Presets, "Presets")] {
        let mut h = harness(None, 1400.0, 1.0);
        h.state_mut().ui.presets = true;
        h.run_steps(4);
        let close = json!({"operation": "close", "panel": panel});
        h.state_mut().run("ui.dock", close.clone()).unwrap();
        h.run_steps(4);
        // A dispatched close of this absent panel is an error, which panel_menu would toast.
        // Together with unchanged layout, no toast detects a dispatch even when it cannot close anything.
        assert!(h.state_mut().run("ui.dock", close).is_err());
        h.state_mut().ui.toast = None;
        let workspace = serde_json::to_value(&h.state().ui.docking).unwrap();
        let modes = (h.state().ui.right, h.state().ui.presets);
        let photos = serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap();
        let undo = h.state().session.undo.len();
        h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
            .get_by_role_and_label(egui::accesskit::Role::Button, label)
            .click_button(PointerButton::Secondary);
        h.run_steps(3);
        assert!(h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").accesskit_node().is_disabled());
        assert!(h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Move to group").accesskit_node().is_disabled());
        h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").click();
        h.run_steps(4);
        assert_eq!(serde_json::to_value(&h.state().ui.docking).unwrap(), workspace);
        assert_eq!((h.state().ui.right, h.state().ui.presets), modes);
        assert_eq!(serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap(), photos);
        assert_eq!(h.state().session.undo.len(), undo);
        assert!(h.state().ui.toast.is_none(), "{panel:?}: disabled Close must not dispatch ui.dock");
    }
}

#[test]
fn tool_rail_menu_can_close_open_presets_without_a_selected_photo() {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.state_mut().run("library.select", json!({"ids": []})).unwrap();
    h.run_steps(4);
    assert!(h.state().session.active().is_none());
    h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Presets")
        .click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").click();
    h.run_steps(4);
    assert!(!h.state().ui.presets);
    assert_eq!(h.state().ui.right, RightPanel::Edit);
    h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
        .get_by_role_and_label(egui::accesskit::Role::Button, "Edit")
        .click_button(PointerButton::Secondary);
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "Close panel").click();
    h.run_steps(4);
    assert_eq!(h.state().ui.right, RightPanel::None);
}

fn primary_click_harness(mode: RightPanel, selected: bool, locked: bool) -> Harness<'static, LightcraftApp> {
    let mut h = harness(None, 1400.0, 1.0);
    h.state_mut().ui.presets = true;
    h.state_mut().ui.right = mode;
    h.state_mut().run("library.select", json!({"ids": if selected { vec![21] } else { vec![] }})).unwrap();
    h.run_steps(4);
    h.state_mut().run("ui.dock", json!({"operation": "float", "panel": "library", "rect": [80.0, 90.0, 320.0, 500.0]})).unwrap();
    let workspace = h.state_mut().ui.docking.as_mut().unwrap();
    workspace.saved = Some(workspace.layout().clone());
    workspace.locked = locked;
    h.run_steps(3);
    h.state_mut().ui.toast = None;
    h
}

#[test]
fn hide_commands_refuse_in_a_locked_workspace_and_keep_the_tool_mode() {
    let mut h = primary_click_harness(RightPanel::Crop, true, true);
    let before = h.state().ui.docking.clone();
    let filmstrip = h.state().ui.filmstrip;
    for command in ["view.rightPanel", "view.leftPanel", "view.allPanels"] {
        assert!(h.state_mut().run(command, json!({})).is_err(), "{command} must say it did not close the panels");
        h.run_steps(3);
        assert_eq!(h.state().ui.right, RightPanel::Crop, "{command}");
        assert!(h.state().ui.presets && h.state().ui.left_panel, "{command}");
        assert_eq!(h.state().ui.filmstrip, filmstrip, "{command}");
        assert_eq!(h.state().ui.docking, before, "{command}");
        assert!(
            h.state().ui.right_hidden == RightPanel::None && h.state().ui.hidden_panels.is_none(),
            "{command} remembered a hide that never happened"
        );
    }
}

#[test]
fn tool_rail_primary_click_presets_preserves_a_locked_workspace() {
    for selected in [false, true] {
        for locked in [true, false] {
            let mut h = primary_click_harness(RightPanel::Edit, selected, locked);
            let before = h.state().ui.docking.clone();
            h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
                .get_by_role_and_label(egui::accesskit::Role::Button, "Presets")
                .click();
            h.run_steps(4);
            assert_eq!(h.state().ui.presets, locked, "selected={selected}, locked={locked}");
            assert_eq!(h.state().ui.right, RightPanel::Edit);
            if locked {
                assert_eq!(h.state().ui.docking, before, "a refused close must not reset the saved arrangement or unlock it");
                assert_eq!(
                    h.state().ui.toast.as_ref().map(|toast| toast.0.as_str()),
                    Some("Unlock the workspace to close panels"),
                    "the refused close is said"
                );
            }
        }
    }
}

#[test]
fn tool_rail_primary_click_tools_preserves_a_locked_workspace() {
    for (mode, label) in [
        (RightPanel::Edit, "Edit"),
        (RightPanel::Crop, "Crop & Geometry"),
        (RightPanel::Remove, "Remove"),
        (RightPanel::Masking, "Masking"),
        (RightPanel::RedEye, "Red Eye"),
        (RightPanel::Versions, "Versions"),
        (RightPanel::Activity, "History & Activity"),
        (RightPanel::Keywords, "Keywords"),
        (RightPanel::Info, "Info"),
    ] {
        for selected in [false, true] {
            for locked in [true, false] {
                // Open the mode on a closed column, so toggling it off really closes Tools.
                let mut h = primary_click_harness(RightPanel::None, selected, false);
                let command = format!("panel.{}", serde_json::to_value(mode).unwrap().as_str().unwrap().to_lowercase());
                h.state_mut().run(&command, json!({})).unwrap();
                h.run_steps(3);
                h.state_mut().ui.docking.as_mut().unwrap().locked = locked;
                h.state_mut().ui.toast = None;
                let before = h.state().ui.docking.clone();
                let photos = serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap();
                let undo = h.state().session.undo.len();
                h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
                    .get_by_role_and_label(egui::accesskit::Role::Button, label)
                    .click();
                h.run_steps(4);
                assert_eq!(h.state().ui.right, if locked { mode } else { RightPanel::None }, "{mode:?}, selected={selected}, locked={locked}");
                assert!(h.state().ui.presets);
                if locked {
                    assert_eq!(h.state().ui.docking, before, "{mode:?}: preserve the arrangement and lock");
                    assert_eq!(
                        h.state().ui.toast.as_ref().map(|toast| toast.0.as_str()),
                        Some("Unlock the workspace to close panels"),
                        "{mode:?}: the refused close is said, with no layout-recovery error or false Off toast"
                    );
                    assert_eq!(h.state().session.undo.len(), undo);
                    assert_eq!(serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap(), photos);
                }
            }
        }
    }
}

#[test]
fn tool_rail_primary_click_can_open_and_activate_panels_while_locked() {
    for (panel, label) in [(Panel::Presets, "Presets"), (Panel::Tools, "Edit")] {
        let mut h = primary_click_harness(RightPanel::Edit, true, false);
        let mut expected = h.state().ui.docking.clone().unwrap();
        expected.locked = true;
        h.state_mut().run("ui.dock", json!({"operation": "close", "panel": panel})).unwrap();
        h.state_mut().ui.docking.as_mut().unwrap().locked = true;
        h.run_steps(3);
        h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip").get_by_role_and_label(egui::accesskit::Role::Button, label).click();
        h.run_steps(4);
        assert_eq!(h.state().ui.docking.as_ref().unwrap(), &expected, "{panel:?}: opening is allowed while locked");
    }
    let mut h = primary_click_harness(RightPanel::Edit, true, false);
    h.state_mut().run("ui.dock", json!({"operation": "move", "panel": "presets", "target": "tools", "zone": "center"})).unwrap();
    h.state_mut().ui.docking.as_mut().unwrap().locked = true;
    h.run_steps(3);
    for (label, panel) in [("Edit", Panel::Tools), ("Presets", Panel::Presets)] {
        h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip").get_by_role_and_label(egui::accesskit::Role::Button, label).click();
        h.run_steps(4);
        let workspace = h.state().ui.docking.as_ref().unwrap();
        assert!(workspace.locked);
        assert!(lightcraft_ui_egui::docking::exposed_in(workspace, panel));
        assert_eq!(workspace.layout().location(&Panel::Presets).unwrap().anchor, Some(Panel::Tools));
        assert_eq!(workspace.layout().floating.len(), 1);
        assert!(h.state().ui.presets);
        assert_eq!(h.state().ui.right, RightPanel::Edit);
    }
}

#[test]
fn tool_rail_primary_click_can_change_the_tool_while_locked() {
    for selected in [false, true] {
        let mut h = primary_click_harness(RightPanel::Profiles, selected, true);
        let before = h.state().ui.docking.clone();
        // Edit is highlighted for Profiles too, but this click changes mode instead of closing Tools.
        h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip").get_by_role_and_label(egui::accesskit::Role::Button, "Edit").click();
        h.run_steps(4);
        assert_eq!(h.state().ui.right, RightPanel::Edit);
        assert_eq!(h.state().ui.docking, before);
        if selected {
            h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
                .get_by_role_and_label(egui::accesskit::Role::Button, "Crop & Geometry")
                .click();
            h.run_steps(4);
            assert_eq!(h.state().ui.right, RightPanel::Crop);
            assert_eq!(h.state().ui.docking, before);
            // Turning Crop off restores Edit here; it is not a request to close the column.
            h.get_by_role_and_label(egui::accesskit::Role::Toolbar, "Tool strip")
                .get_by_role_and_label(egui::accesskit::Role::Button, "Crop & Geometry")
                .click();
            h.run_steps(4);
            assert_eq!(h.state().ui.right, RightPanel::Edit);
            assert_eq!(h.state().ui.docking, before);
        }
    }
}

#[test]
fn panel_close_preserves_locked_panels_and_their_saved_places() {
    for (tools, presets) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut h = primary_click_harness(RightPanel::Edit, false, false);
        for (open, panel) in [(tools, Panel::Tools), (presets, Panel::Presets)] {
            if !open {
                h.state_mut().run("ui.dock", json!({"operation":"close", "panel":panel})).unwrap();
            }
        }
        h.state_mut().ui.docking.as_mut().unwrap().locked = true;
        h.run_steps(4);
        let before = h.state().ui.docking.clone();
        let modes = (h.state().ui.right, h.state().ui.presets);
        let photos = serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap();
        let undo = h.state().session.undo.len();
        let result = h.state_mut().run("panel.close", json!({}));
        h.run_steps(4);
        assert_eq!(h.state().ui.docking, before, "tools={tools} presets={presets}: preserve the locked workspace");
        assert_eq!((h.state().ui.right, h.state().ui.presets), modes);
        assert_eq!(result.is_err(), tools || presets, "refuse an actual close, allow an already closed workspace");
        assert_eq!(serde_json::to_value(h.state().session.catalog.photos().map(|p| p.as_ref()).collect::<Vec<_>>()).unwrap(), photos);
        assert_eq!(h.state().session.undo.len(), undo);
        h.state_mut().ui.docking.as_mut().unwrap().locked = false;
        h.state_mut().run("panel.close", json!({})).unwrap();
        h.run_steps(4);
        assert_eq!((h.state().ui.right, h.state().ui.presets), (RightPanel::None, false));
        let before = before.unwrap();
        let closed = h.state().ui.docking.as_ref().unwrap();
        assert_eq!(closed.saved, before.saved);
        assert_eq!(closed.layout().floating, before.layout().floating);
        // Restore Presets first: a closed Tools column may remember Presets as its neighbour.
        for (was_open, panel) in [(presets, Panel::Presets), (tools, Panel::Tools)] {
            if was_open {
                h.state_mut().run("ui.dock", json!({"operation":"open", "panel":panel})).unwrap();
            }
        }
        h.run_steps(4);
        let reopened = h.state().ui.docking.as_ref().unwrap().layout();
        for panel in [Panel::Tools, Panel::Presets] {
            assert_eq!(reopened.location(&panel), before.layout().location(&panel), "{panel:?}, tools={tools} presets={presets}");
        }
    }
}

/// The panel menu's commands about a group mean the tabs on show: they leave a filmstrip the view hides where it is, and
/// reach every tab a narrow window put there (wanikhawar on #6560).
#[test]
fn closing_a_group_closes_the_tabs_it_shows() {
    use egui::accesskit::Role;

    let shown = |h: &Harness<'_, LightcraftApp>, panel| h.state().ui.docking.as_ref().unwrap().layout().contains(&panel);
    let choose = |h: &mut Harness<'_, LightcraftApp>, tab: &str, row: &str| {
        h.get_by_role_and_label(Role::Tab, tab).click_button(PointerButton::Secondary);
        h.run_steps(4);
        h.get_by_role_and_label(Role::MenuItem, row).click();
        h.run_steps(6);
    };
    for (view, row, library) in [
        ("view.photoGrid", "Close Other Panels in Group", true),
        ("view.photoGrid", "Close Tab Group", false),
        ("view.people", "Close Other Panels in Group", true),
    ] {
        let mut h = harness(None, 1400.0, 1.0);
        for panel in ["presets", "filmstrip"] {
            h.state_mut().run("ui.dock", json!({"operation":"open","panel":panel})).unwrap();
            h.state_mut().run("ui.dock", json!({"operation":"move","panel":panel,"target":"library","zone":"center"})).unwrap();
        }
        h.state_mut().run(view, json!({})).unwrap();
        h.run_steps(6);
        choose(&mut h, "Library", row);
        assert_eq!((shown(&h, Panel::Library), shown(&h, Panel::Presets)), (library, false), "{view} {row}");
        assert!(shown(&h, Panel::Filmstrip), "{view} {row}: hidden there, not closed");
        h.state_mut().run("view.detail", json!({})).unwrap();
        h.run_steps(6);
        assert!(h.query_by_role_and_label(Role::Tab, "Filmstrip").is_some(), "{view} {row}: back in Detail");
    }

    // Presets has a column of its own that a narrow window merges into that of Tools
    let mut h = harness(None, 1500.0, 1.0);
    h.state_mut().run("ui.dock", json!({"operation":"open","panel":"presets"})).unwrap();
    h.run_steps(6);
    h.set_size(egui::vec2(900.0, 900.0));
    h.run_steps(8);
    let left = |name| h.get_by_role_and_label(Role::Tab, name).rect().left();
    assert!((left("Presets") - left("Tools")).abs() < 200.0, "Presets is a tab beside Tools");
    choose(&mut h, "Tools", "Close Other Panels in Group");
    assert_eq!([Panel::Library, Panel::Presets, Panel::Tools].map(|panel| shown(&h, panel)), [true, false, true]);
}
