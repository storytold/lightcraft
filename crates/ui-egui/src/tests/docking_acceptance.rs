//! Dock changes exercise the same real catalog and command handlers as the application.
use crate::{LightcraftApp, Services, docking::Panel, headless::Headless, state::RightPanel};
use egui::{Event, Modifiers, PointerButton};
use serde_json::json;

fn app() -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.left_panel = true;
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    for _ in 0..5 {
        h.step();
    }
    h
}
fn dock(h: &mut Headless, p: serde_json::Value) {
    h.app.run("ui.dock", p).unwrap();
    for _ in 0..4 {
        h.step();
    }
}
fn is_open(h: &Headless, panel: Panel) -> bool {
    h.app.ui.docking.as_ref().unwrap().layout().contains(&panel)
}
fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(key, _)| key == id).unwrap().1
}
/// The bounds of the AccessKit node with `role` and `label` in the last settled tree (AccessKit
/// must be on: `h.view.ctx.enable_accesskit()` a few frames before).
fn access_rect(h: &Headless, role: egui::accesskit::Role, label: &str) -> egui::Rect {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    let node = tree
        .update()
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == role && node.label().is_some_and(|name| name == label))
        .unwrap_or_else(|| panic!("no {role:?} named {label}"));
    let bounds = node.bounds().expect("the node has bounds");
    egui::Rect::from_min_max(egui::pos2(bounds.x0 as f32, bounds.y0 as f32), egui::pos2(bounds.x1 as f32, bounds.y1 as f32))
}
/// The AccessKit node with `role` and `label` in the last settled tree (AccessKit must be on).
fn access_node(h: &Headless, role: egui::accesskit::Role, label: &str) -> egui::accesskit::NodeId {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    tree.update()
        .nodes
        .iter()
        .find(|(_, node)| node.role() == role && node.label().is_some_and(|name| name == label))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("no {role:?} named {label}"))
}
/// A point on the divider at the inner edge of the Library's dock column.
fn library_divider(h: &Headless) -> egui::Pos2 {
    let column = crate::docking::column_rect(&h.view.ctx, Panel::Library).expect("the Library's dock column is drawn");
    egui::pos2(column.right() + 1.0, column.center().y)
}

#[test]
fn the_gaps_between_dock_panes_show_chrome_not_the_dark_clear_colour() {
    let mut h = app();
    let image = h.snapshot(std::time::Duration::from_secs(5));
    let pixel = |p: egui::Pos2| image.pixels[p.y as usize * image.size[0] + p.x as usize];
    // each panel's own chrome just inside its edge stroke, and the dock's gap (two points wide) just outside it
    let right = rect(&h, "panel:right_panel");
    let left = rect(&h, "panel:left_panel");
    for (panel, inside, gap) in [
        ("Tools", egui::pos2(right.left() + 3.0, right.center().y), egui::pos2(right.left() - 1.0, right.center().y)),
        ("Library", egui::pos2(left.right() - 3.0, left.center().y), egui::pos2(left.right() + 1.0, left.center().y)),
    ] {
        assert_eq!(pixel(gap), pixel(inside), "the gap beside {panel} at {gap:?} is not chrome");
    }
}
fn release(h: &mut Headless, pos: egui::Pos2) {
    h.app.synthetic.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.app.synthetic.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
}

/// Collapses `panel`'s column to its icon rail and opens the panel as a flyout from its icon, in a window too
/// short for the panel's contents.
fn open_flyout(panel: Panel, label: &str) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.left_panel = true;
    app.ui.presets = panel == Panel::Presets;
    app.ui.right = RightPanel::Edit;
    let mut h = Headless::new(app, [1280.0, 440.0], 1.0);
    h.view.ctx.enable_accesskit();
    for _ in 0..5 {
        h.step();
    }
    dock(&mut h, json!({"action": craft::behavior::dock::Action::set_iconic(panel, true)}));
    // (tabs and toolbar buttons may share the panel's name: the icon is the button in its collapsed column)
    let column = crate::docking::column_rect(&h.view.ctx, panel).expect("the collapsed column is drawn");
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    let icon = tree
        .update()
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::Button && node.label().is_some_and(|name| name == label))
        .filter_map(|(_, node)| node.bounds())
        .map(|b| egui::pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0))
        .find(|center| column.contains(*center))
        .unwrap_or_else(|| panic!("no {label} icon in {column:?}"));
    release(&mut h, icon);
    for _ in 0..4 {
        h.step();
    }
    h
}

#[test]
fn a_panel_opened_from_a_collapsed_column_scrolls_by_wheel_and_scrollbar() {
    for (panel, label, prefix, id) in [
        (Panel::Tools, "Tools", "section:", "section:light"),
        (Panel::Presets, "Presets", "presetGroup:", "presetGroup:"),
        (Panel::Library, "Library", "source:", "source:recentlyDeleted"),
    ] {
        for wheel in [true, false] {
            let mut h = open_flyout(panel, label);
            assert!(h.app.widgets.iter().any(|(key, r)| key.starts_with(prefix) && r.bottom() > h.size.y), "{label} overflows");
            let (id, before) = h.app.widgets.iter().find(|(key, _)| key.starts_with(id)).cloned().expect("the panel's content is drawn");
            let at = egui::pos2(before.right() - 4.0, before.center().y);
            h.app.synthetic.push(Event::PointerMoved(if wheel { before.center() } else { at }));
            for _ in 0..3 {
                h.step();
            }
            if wheel {
                h.app.synthetic.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, -3.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                });
            } else {
                h.app.synthetic.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
                h.step();
                for step in 1..=4 {
                    h.app.synthetic.push(Event::PointerMoved(at + egui::vec2(0.0, 20.0 * step as f32)));
                    h.step();
                }
                h.app.synthetic.push(Event::PointerButton {
                    pos: at + egui::vec2(0.0, 80.0),
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                });
            }
            for _ in 0..30 {
                h.step();
            }
            let after = rect(&h, &id);
            let gesture = if wheel { "the wheel" } else { "the scrollbar" };
            assert!(after.is_finite(), "{label}: {gesture} leaves {id} drawn: {after:?}");
            // (the bottom edge: a row's registered rect is clipped to what shows of it; from before the press, as one
            // beside the thumb jumps there, maybe to the end already)
            assert!(after.bottom() < before.bottom() - 10.0, "{label}: {gesture} scrolls {id} up: {before:?} -> {after:?}");
        }
    }
}

#[test]
fn window_menu_reopens_closed_panels_in_their_dock_columns() {
    use craft::behavior::dock::DockEdge as Side;
    let mut h = app();
    let columns = |h: &Headless, side| {
        crate::docking::columns(h.app.ui.docking.as_ref().unwrap(), side).into_iter().map(|(_, groups)| groups).collect::<Vec<_>>()
    };
    let end = vec![vec![vec![Panel::Tools]], vec![vec![Panel::Presets]]];
    h.app.run("panel.presets", json!({})).unwrap();
    h.step();
    assert_eq!(columns(&h, Side::End), end, "Presets opens on Tools' photo side");
    dock(&mut h, json!({"operation":"close","panel":"tools"}));
    assert_eq!(h.app.ui.right, RightPanel::None);
    h.app.run("panel.edit", json!({})).unwrap();
    h.step();
    assert_eq!(columns(&h, Side::End), end, "Tools reopens at the window edge");
    let width = crate::docking::columns(h.app.ui.docking.as_ref().unwrap(), Side::Start).first().unwrap().0;
    dock(&mut h, json!({"operation":"close","panel":"library"}));
    assert!(!h.app.ui.left_panel);
    h.app.run("view.leftPanel", json!({})).unwrap();
    h.step();
    assert_eq!(crate::docking::columns(h.app.ui.docking.as_ref().unwrap(), Side::Start), [(width, vec![vec![Panel::Library]])]);
}

#[test]
fn a_panel_closed_with_its_group_reopens_alone_in_a_locked_workspace() {
    for (command, opened, other) in [("view.leftPanel", Panel::Library, Panel::Presets), ("panel.presets", Panel::Presets, Panel::Library)] {
        let case = format!("{command} after closing {opened:?} with {other:?}");
        let mut h = app();
        dock(&mut h, json!({"operation": "open", "panel": opened}));
        dock(&mut h, json!({"operation": "open", "panel": other}));
        dock(&mut h, json!({"operation": "move", "panel": other, "target": opened, "zone": "center"}));
        dock(&mut h, json!({"action": {"CloseGroup": {"panel": opened}}}));
        assert!(!is_open(&h, opened) && !is_open(&h, other), "{case}: the group is closed");
        h.app.ui.docking.as_mut().unwrap().locked = true;
        h.app.run(command, json!({})).unwrap();
        h.step();
        h.step();
        assert!(is_open(&h, opened), "{case}: the requested panel opens");
        assert!(!is_open(&h, other), "{case}: the other one stays closed");
        assert!(h.app.ui.docking.as_ref().unwrap().locked, "{case}: still locked");
    }
}

#[test]
fn a_locked_workspace_keeps_an_open_panel_that_is_switched_off() {
    let mut h = app();
    h.app.ui.docking.as_mut().unwrap().locked = true;
    h.app.ui.left_panel = false;
    h.step();
    assert!(is_open(&h, Panel::Library) && h.app.ui.left_panel);
}

#[test]
fn the_color_mixer_command_brings_tools_forward() {
    let mut h = app();
    dock(&mut h, json!({"operation":"move","panel":"tools","target":"library","zone":"center"}));
    dock(&mut h, json!({"operation":"activate","panel":"library"}));
    assert!(!crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Tools));
    h.app.run("view.colorMixer", json!({})).unwrap();
    assert!(crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Tools), "the mixer is shown, not left behind Library");
}

#[test]
fn the_convert_negative_command_brings_tools_forward() {
    let mut h = app();
    dock(&mut h, json!({"operation":"move","panel":"tools","target":"library","zone":"center"}));
    dock(&mut h, json!({"operation":"activate","panel":"library"}));
    assert!(!crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Tools));
    h.app.run("photo.convertNegative", json!({})).unwrap();
    assert_eq!(h.app.ui.right, RightPanel::Negative);
    assert!(crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Tools), "the panel is shown, not left behind Library");
}

#[test]
fn inactive_same_mode_commands_reveal_without_closing_or_editing() {
    let mut h = app();
    dock(&mut h, json!({"operation":"move","panel":"tools","target":"library","zone":"center"}));
    for command in ["panel.crop", "panel.crop", "tool.brush", "section.light", "panel.profiles"] {
        dock(&mut h, json!({"operation":"activate","panel":"library"}));
        let undo = h.app.session.undo.len();
        let photos = serde_json::to_value(h.app.session.catalog.photos().map(|photo| photo.as_ref()).collect::<Vec<_>>()).unwrap();
        h.app.run(command, json!({})).unwrap();
        assert!(crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Tools), "{command}");
        assert_ne!(h.app.ui.right, RightPanel::None);
        assert_eq!(h.app.session.undo.len(), undo);
        assert_eq!(serde_json::to_value(h.app.session.catalog.photos().map(|photo| photo.as_ref()).collect::<Vec<_>>()).unwrap(), photos);
        h.step();
    }
    h.app.ui.presets = true;
    h.step();
    dock(&mut h, json!({"operation":"move","panel":"presets","target":"library","zone":"center"}));
    dock(&mut h, json!({"operation":"activate","panel":"library"}));
    h.app.run("panel.presets", json!({})).unwrap();
    assert!(crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Presets));
    dock(&mut h, json!({"operation":"activate","panel":"library"}));
    dock(&mut h, json!({"operation":"open","panel":"presets"}));
    assert!(crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Presets));
}

#[test]
fn crop_canvas_double_click_reveals_edit_in_actual_custom_workspace() {
    // This exercises Canvas input and dock routing, not native-resolution rendering.
    // Keep the real file alive until after the headless renderer is dropped.
    let photo_files = crate::tests_fixtures::SyntheticLibrary::new("dock-crop-double-click");
    let mut fixture_app = photo_files.app();
    fixture_app.ui.left_panel = true;
    let mut h = Headless::new(fixture_app, [1400.0, 1000.0], 1.0);
    for _ in 0..5 {
        h.step();
    }
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.run("panel.crop", json!({})).unwrap();
    assert!(h.settle(std::time::Duration::from_secs(120)), "the file-backed photo settles before pointer input");
    let active = h.app.session.active().expect("the fixture photo is active");
    assert!(
        h.app.renderer.textures.get(&crate::render::Slot::Main).is_some_and(|tex| tex.photo == active && tex.size[0] > 0 && tex.size[1] > 0),
        "the actual detail render is present before Canvas input"
    );
    h.app.ui.presets = true;
    h.step();
    dock(&mut h, json!({"operation":"move","panel":"tools","target":"presets","zone":"center"}));
    dock(&mut h, json!({"operation":"activate","panel":"presets"}));
    assert_eq!(h.app.ui.right, RightPanel::Crop);
    assert!(!crate::docking::exposed_in(h.app.ui.docking.as_ref().unwrap(), Panel::Tools));
    let library = h.app.ui.docking.as_ref().unwrap().layout().location(&Panel::Library).unwrap();
    let id = h.app.session.active().unwrap();
    let photo = serde_json::to_value(h.app.session.catalog.photo(id).unwrap().as_ref()).unwrap();
    let undo = h.app.session.undo.len();
    let center = h.app.image_rect.expect("crop photo is rendered").center();
    release(&mut h, center);
    release(&mut h, center);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(h.app.ui.right, RightPanel::Edit, "the real Canvas double-click completes Crop");
    let workspace = h.app.ui.docking.as_ref().unwrap();
    assert!(crate::docking::exposed_in(workspace, Panel::Tools), "tool.done reveals Tools after the Canvas callback");
    assert_eq!(workspace.layout().location(&Panel::Tools).unwrap().anchor, Some(Panel::Presets));
    assert_eq!(workspace.layout().location(&Panel::Library).unwrap(), library);
    assert_eq!(h.app.session.active(), Some(id));
    assert_eq!(h.app.session.undo.len(), undo);
    assert_eq!(serde_json::to_value(h.app.session.catalog.photo(id).unwrap().as_ref()).unwrap(), photo);
}

// Release in the first pass with a new window, before its egui layer has settled over the dock.
fn release_under_new_window(h: &mut Headless, key: &str, panel: &str, ids: &[u64]) {
    let row = rect(h, key);
    let pos = row.center();
    h.app.synthetic.push(Event::PointerButton {
        pos: egui::pos2(700.0, 500.0),
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    h.step();
    h.app.synthetic.push(Event::PointerMoved(pos));
    h.step();
    h.app.ui.dragging_photos = Some(ids.to_vec());
    let selection = h.app.session.selection.clone();
    let revision = h.app.session.catalog.revision;
    let undo = h.app.session.undo.len();
    h.app.run("ui.dock", json!({"operation":"float","panel":panel,"rect":[row.left()-20.0,row.top()-40.0,480,500]})).unwrap();
    h.app.synthetic.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    let row = rect(h, key);
    assert!(row.contains(pos));
    assert!(crate::docking::floating_frame_at(&h.view.ctx, row.left_top()));
    assert!(crate::docking::floating_frame_at(&h.view.ctx, row.right_bottom()));
    assert_eq!(h.app.session.selection, selection);
    assert_eq!(h.app.session.catalog.revision, revision);
    assert_eq!(h.app.session.undo.len(), undo);
}

#[test]
fn fully_covered_album_rejects_photos_but_floating_library_accepts_them() {
    let mut h = app();
    let album = h.app.run("album.create", json!({"name":"A Dock Target","addSelected":false})).unwrap()["id"].as_u64().unwrap();
    h.step();
    h.step();
    let key = format!("source:album:{album}");
    let ids: Vec<_> = h.app.session.visible_cloned().iter().take(2).map(|id| id.0).collect();
    release_under_new_window(&mut h, &key, "tools", &ids);
    assert!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
    dock(&mut h, json!({"operation":"float","panel":"library","rect":[500,100,350,750]}));
    let target = rect(&h, &key).center();
    h.app.ui.dragging_photos = Some(ids.clone());
    release(&mut h, target);
    assert_eq!(
        h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos,
        ids.into_iter().map(lightcraft_catalog::PhotoId).collect::<Vec<_>>()
    );
}

#[test]
fn a_window_moved_over_a_floating_album_blocks_release_until_library_is_raised() {
    let mut h = app();
    let album = h.app.run("album.create", json!({"name":"A Dock Target","addSelected":false})).unwrap()["id"].as_u64().unwrap();
    let key = format!("source:album:{album}");
    dock(&mut h, json!({"operation":"float","panel":"library","rect":[400,100,400,750]}));
    dock(&mut h, json!({"operation":"float","panel":"tools","rect":[900,100,330,700]}));
    let row = rect(&h, &key);
    let pos = row.center();
    let exposed = row.left_center() + egui::vec2(32.0, 0.0);
    let owner = h.view.ctx.layer_id_at(pos).unwrap();
    let id = h.app.session.visible_cloned()[0];
    h.app.synthetic.push(Event::PointerButton {
        pos: egui::pos2(840.0, 500.0),
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    h.step();
    h.app.synthetic.push(Event::PointerMoved(pos));
    h.step();
    assert_eq!(h.view.ctx.layer_id_at(pos), Some(owner));
    h.app.ui.dragging_photos = Some(vec![id.0]);
    let selection = h.app.session.selection.clone();
    let undo = h.app.session.undo.len();
    h.app.run("ui.dock", json!({"operation":"moveFloating","panel":"tools","rect":[pos.x-40.0,row.top()-60.0,330,700]})).unwrap();
    h.app.synthetic.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    assert!(rect(&h, &key).contains(pos));
    assert!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
    assert_eq!(h.app.session.selection, selection);
    assert_eq!(h.app.session.undo.len(), undo);

    // Raise the Library through its exposed side. The same partial intersection is now behind it.
    h.step();
    assert_ne!(h.view.ctx.layer_id_at(pos), Some(owner));
    assert_eq!(h.view.ctx.layer_id_at(exposed), Some(owner));
    release(&mut h, exposed);
    assert_eq!(h.view.ctx.layer_id_at(pos), Some(owner));
    h.app.ui.dragging_photos = Some(vec![id.0]);
    release(&mut h, pos);
    assert_eq!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos, vec![id]);
}

/// Drags `ids` over the row `key` of the floating Library, runs `command`, and lets the photos go in the pass that
/// follows it. Returns the pass's pointer position after checking that the row is still under it and that nothing
/// was selected or put on the Undo history.
fn release_after_command(h: &mut Headless, key: &str, press: egui::Pos2, ids: &[u64], command: serde_json::Value) -> egui::Pos2 {
    let pos = rect(h, key).center();
    h.app.synthetic.push(Event::PointerButton { pos: press, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.app.synthetic.push(Event::PointerMoved(pos));
    h.step();
    h.app.ui.dragging_photos = Some(ids.to_vec());
    let selection = h.app.session.selection.clone();
    let revision = h.app.session.catalog.revision;
    let undo = h.app.session.undo.len();
    h.app.run("ui.dock", command).unwrap();
    h.app.synthetic.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.step();
    assert!(rect(h, key).contains(pos));
    assert_eq!(h.app.session.selection, selection);
    assert_eq!(h.app.session.catalog.revision, revision);
    assert_eq!(h.app.session.undo.len(), undo);
    pos
}

#[test]
fn a_window_floated_over_part_of_a_floating_album_blocks_release() {
    let mut h = app();
    let album = h.app.run("album.create", json!({"name":"A Dock Target","addSelected":false})).unwrap()["id"].as_u64().unwrap();
    let key = format!("source:album:{album}");
    dock(&mut h, json!({"operation":"float","panel":"library","rect":[100,100,400,750]}));
    let row = rect(&h, &key);
    let ids = [h.app.session.visible_cloned()[0].0];
    let command = json!({"operation":"float","panel":"tools","rect":[row.center().x - 40.0, row.top() - 60.0, 330, 700]});
    let pos = release_after_command(&mut h, &key, egui::pos2(900.0, 500.0), &ids, command);
    // Tools covers the pointer but not the row's left end
    assert!(rect(&h, "panel:right_panel").contains(pos));
    assert!(!rect(&h, "panel:right_panel").contains(rect(&h, &key).left_center()));
    assert!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
}

#[test]
fn a_window_moved_over_the_whole_floating_album_row_blocks_release() {
    let mut h = app();
    let album = h.app.run("album.create", json!({"name":"A Dock Target","addSelected":false})).unwrap()["id"].as_u64().unwrap();
    let key = format!("source:album:{album}");
    dock(&mut h, json!({"operation":"float","panel":"library","rect":[100,100,400,750]}));
    dock(&mut h, json!({"operation":"float","panel":"tools","rect":[900,100,330,700]}));
    let row = rect(&h, &key);
    let ids = [h.app.session.visible_cloned()[0].0];
    let command = json!({"operation":"moveFloating","panel":"tools","rect":[row.left() - 20.0, row.top() - 40.0, 480, 500]});
    let library = h.view.ctx.layer_id_at(row.center()).expect("Library is under the row");
    let pos = release_after_command(&mut h, &key, egui::pos2(1300.0, 500.0), &ids, command);
    let row = rect(&h, &key);
    for point in [row.left_top(), row.right_bottom(), pos] {
        assert!(crate::docking::floating_frame_at(&h.view.ctx, point));
    }
    // once the moved window's layer has settled, one layer other than Library's is on top of the row's corners and
    // of the pointer (Library's frame also holds these points, so the frame check above does not tell the two apart)
    h.step();
    let tools = h.view.ctx.layer_id_at(pos).expect("a layer is under the pointer");
    assert_ne!(tools, library);
    for point in [row.left_top(), row.right_bottom()] {
        assert_eq!(h.view.ctx.layer_id_at(point), Some(tools));
    }
    assert!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
}

#[test]
fn a_minimized_window_restored_over_part_of_a_floating_album_blocks_release() {
    let mut h = app();
    let album = h.app.run("album.create", json!({"name":"A Dock Target","addSelected":false})).unwrap()["id"].as_u64().unwrap();
    let key = format!("source:album:{album}");
    dock(&mut h, json!({"operation":"float","panel":"library","rect":[100,100,400,750]}));
    let row = rect(&h, &key);
    let pos = row.center();
    dock(&mut h, json!({"operation":"float","panel":"tools","rect":[pos.x - 40.0, row.top() - 60.0, 330, 700]}));
    dock(&mut h, json!({"action": craft::behavior::dock::Action::set_minimized(Panel::Tools, true)}));
    // the strip does not reach the pointer: the saved rect is the expanded one, the frame on screen the strip
    let library = h.view.ctx.layer_id_at(pos);
    assert_eq!(library, h.view.ctx.layer_id_at(row.left_center()));
    let ids = [h.app.session.visible_cloned()[0].0];
    let command = json!({"action": craft::behavior::dock::Action::set_minimized(Panel::Tools, false)});
    release_after_command(&mut h, &key, egui::pos2(900.0, 500.0), &ids, command);
    assert!(rect(&h, "panel:right_panel").contains(pos));
    assert!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
}

#[test]
fn fully_covered_keyword_rejects_photos_but_floating_tools_accepts_them() {
    let mut h = app();
    h.app.run("panel.keywords", json!({})).unwrap();
    h.app.run("keyword.create", json!({"name":"A Dock Keyword"})).unwrap();
    h.app.ui.presets = true;
    h.step();
    h.step();
    let key = "keywordRow:A Dock Keyword";
    let id = h.app.session.visible_cloned()[0];
    let before = h.app.session.catalog.photo(id).unwrap().meta.keywords.clone();
    release_under_new_window(&mut h, key, "presets", &[id.0]);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.keywords, before);
    dock(&mut h, json!({"operation":"float","panel":"tools","rect":[500,100,350,750]}));
    let target = rect(&h, key).center();
    h.app.ui.dragging_photos = Some(vec![id.0]);
    release(&mut h, target);
    assert!(h.app.session.catalog.photo(id).unwrap().meta.keywords.iter().any(|word| word.as_str() == "A Dock Keyword"));
}

#[test]
fn floating_panel_blocks_photo_album_drop_then_uncovered_target_adds_exact_selection() {
    let mut h = app();
    let album = h.app.run("album.create", json!({"name":"A Dock Target", "addSelected":false})).unwrap()["id"].as_u64().unwrap();
    h.step();
    h.step();
    let row = rect(&h, &format!("source:album:{album}"));
    let ids: Vec<_> = h.app.session.visible_cloned().iter().take(2).map(|id| id.0).collect();
    dock(&mut h, json!({"operation":"float","panel":"tools","rect":[row.left()-10.0,row.top()-30.0,330,500]}));
    let undo = h.app.session.undo.len();
    h.app.ui.dragging_photos = Some(ids.clone());
    release(&mut h, row.center());
    assert!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
    assert_eq!(h.app.session.undo.len(), undo);
    dock(&mut h, json!({"operation":"moveFloating","panel":"tools","rect":[800,100,330,500]}));
    h.app.ui.dragging_photos = Some(ids.clone());
    release(&mut h, row.center());
    assert_eq!(
        h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos,
        ids.into_iter().map(lightcraft_catalog::PhotoId).collect::<Vec<_>>()
    );
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

#[test]
fn preset_hover_survives_float_movement_without_mutating_photo() {
    let mut h = app();
    h.app.run("panel.presets", json!({})).unwrap();
    dock(&mut h, json!({"operation":"float","panel":"presets","rect":[500,100,300,700]}));
    let undo = h.app.session.undo.len();
    let photos = serde_json::to_value(h.app.session.catalog.photos().map(|photo| photo.as_ref()).collect::<Vec<_>>()).unwrap();
    for x in [500, 650] {
        dock(&mut h, json!({"operation":"moveFloating","panel":"presets","rect":[x,100,300,700]}));
        let row = h.app.widgets.iter().find(|(id, _)| id.starts_with("preset:")).unwrap().1;
        h.app.synthetic.push(Event::PointerMoved(row.center()));
        h.step();
        h.step();
        assert!(h.app.hover_preview.is_some());
        assert_eq!(h.app.session.undo.len(), undo);
        assert_eq!(serde_json::to_value(h.app.session.catalog.photos().map(|photo| photo.as_ref()).collect::<Vec<_>>()).unwrap(), photos);
    }
    h.app.synthetic.push(Event::PointerMoved(egui::pos2(5.0, 5.0)));
    h.step();
    h.step();
    assert!(h.app.hover_preview.is_none());
}

fn key(h: &mut Headless, key: egui::Key) {
    h.app.synthetic.push(Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.step();
    h.app.synthetic.push(Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.step();
}

#[test]
fn dock_tab_keeps_activation_keys_and_global_command_remains_reachable() {
    let mut h = app();
    h.view.ctx.enable_accesskit();
    h.app.run("app.setShortcut", json!({"id":"panel.crop","shortcut":"K"})).unwrap();
    dock(&mut h, json!({"operation":"move","panel":"tools","target":"library","zone":"center"}));
    let before = h.app.ui.right;
    h.app.run("panel.crop", json!({})).unwrap();
    h.step();
    h.step();
    // A click on the renderer's actual Tools tab shows it and leaves the keyboard focus where it was (the framework's
    // dock tabs keep focus on a press, so the document's keys go on working); the keyboard reaches the tab by focus.
    let tab = access_rect(&h, egui::accesskit::Role::Tab, "Tools").center();
    release(&mut h, tab);
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Crop, "clicking the shown tab keeps the tool");
    let node = access_node(&h, egui::accesskit::Role::Tab, "Tools");
    h.app.synthetic.push(Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Focus,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: node,
        data: None,
    }));
    for _ in 0..3 {
        h.step();
    }
    assert!(craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_some(), "the Tools tab has the keyboard focus");
    key(&mut h, egui::Key::Enter);
    assert_eq!(h.app.ui.right, RightPanel::Crop, "Enter activates the tab without tool.done");
    key(&mut h, egui::Key::K);
    // toggled off, Crop gives back the panel it took the place of (KEY-INFO / UiState::toggle_panel)
    assert_eq!(h.app.ui.right, before, "the global crop toggle is reachable from tab focus");
    assert_ne!(before, RightPanel::Crop);
}

#[test]
fn content_text_edit_retains_command_keys_and_typed_text() {
    let mut h = app();
    h.app.run("app.setShortcut", json!({"id":"panel.crop","shortcut":"K"})).unwrap();
    h.app.run("panel.keywords", json!({})).unwrap();
    h.step();
    h.step();
    let result = h.request("ui.clickWidget", json!({"id":"field:keywordFilter"}), std::time::Duration::from_secs(20));
    assert_eq!(result["ok"], true, "{result}");
    key(&mut h, egui::Key::K);
    h.app.synthetic.push(Event::Text("dock search".into()));
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Keywords);
    assert_eq!(h.view.ctx.data(|data| data.get_temp::<String>(egui::Id::unique("keyword-list-filter"))).as_deref(), Some("dock search"));
}

#[test]
fn floating_presets_block_keyword_photo_drop_then_uncovered_target_changes_exact_metadata() {
    let mut h = app();
    h.app.run("panel.keywords", json!({})).unwrap();
    h.app.run("keyword.create", json!({"name":"A Dock Keyword"})).unwrap();
    h.step();
    h.step();
    let row = rect(&h, "keywordRow:A Dock Keyword");
    h.app.ui.presets = true;
    h.step();
    let ids: Vec<_> = h.app.session.visible_cloned().iter().take(2).map(|id| id.0).collect();
    dock(&mut h, json!({"operation":"float","panel":"presets","rect":[row.left()-10.0,row.top()-30.0,300,500]}));
    let undo = h.app.session.undo.len();
    let before: Vec<_> = ids.iter().map(|id| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).unwrap().meta.keywords.clone()).collect();
    h.app.ui.dragging_photos = Some(ids.clone());
    release(&mut h, row.center());
    for (id, expected) in ids.iter().zip(&before) {
        assert_eq!(&h.app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).unwrap().meta.keywords, expected);
    }
    assert_eq!(h.app.session.undo.len(), undo);
    dock(&mut h, json!({"operation":"moveFloating","panel":"presets","rect":[400,100,300,500]}));
    h.app.ui.dragging_photos = Some(ids.clone());
    release(&mut h, row.center());
    for (id, mut expected) in ids.iter().zip(before) {
        expected.push("A Dock Keyword".into());
        let mut actual = h.app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).unwrap().meta.keywords.clone();
        expected.sort();
        actual.sort();
        assert_eq!(actual, expected);
    }
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

#[test]
fn covered_folder_rejects_album_move_and_uncovered_folder_nests_exact_album() {
    let mut h = app();
    let folder = h.app.run("album.create", json!({"name":"A Dock Folder","folder":true})).unwrap()["id"].as_u64().unwrap();
    let child = h.app.run("album.create", json!({"name":"B Dock Album","addSelected":false})).unwrap()["id"].as_u64().unwrap();
    h.step();
    h.step();
    let row = rect(&h, &format!("source:folder:{folder}"));
    dock(&mut h, json!({"operation":"float","panel":"tools","rect":[row.left()-10.0,row.top()-30.0,330,500]}));
    let undo = h.app.session.undo.len();
    h.app.ui.dragging_album = Some(child);
    release(&mut h, row.center());
    assert_eq!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(child)).unwrap().parent, None);
    assert_eq!(h.app.session.undo.len(), undo);
    dock(&mut h, json!({"operation":"moveFloating","panel":"tools","rect":[800,100,330,500]}));
    h.app.ui.dragging_album = Some(child);
    release(&mut h, row.center());
    assert_eq!(h.app.session.catalog.album(lightcraft_catalog::AlbumId(child)).unwrap().parent, Some(lightcraft_catalog::AlbumId(folder)));
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

#[test]
fn covered_keyword_rejects_hierarchy_move_and_uncovered_target_moves_exact_keyword() {
    let mut h = app();
    h.app.run("panel.keywords", json!({})).unwrap();
    h.app.run("keyword.create", json!({"name":"A Dock Parent"})).unwrap();
    h.app.run("keyword.create", json!({"name":"B Dock Child"})).unwrap();
    h.app.ui.presets = true;
    h.step();
    h.step();
    let row = rect(&h, "keywordRow:A Dock Parent");
    dock(&mut h, json!({"operation":"float","panel":"presets","rect":[row.left()-10.0,row.top()-30.0,300,500]}));
    let undo = h.app.session.undo.len();
    h.app.ui.dragging_keyword = Some("B Dock Child".into());
    release(&mut h, row.center());
    assert!(h.app.session.catalog.has_keyword("B Dock Child"));
    assert!(!h.app.session.catalog.has_keyword("A Dock Parent|B Dock Child"));
    assert_eq!(h.app.session.undo.len(), undo);
    dock(&mut h, json!({"operation":"moveFloating","panel":"presets","rect":[400,100,300,500]}));
    h.app.ui.dragging_keyword = Some("B Dock Child".into());
    release(&mut h, row.center());
    assert!(!h.app.session.catalog.has_keyword("B Dock Child"));
    assert!(h.app.session.catalog.has_keyword("A Dock Parent|B Dock Child"));
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

#[test]
fn reset_during_held_divider_drag_keeps_replacement_layout_on_later_movement() {
    let mut h = app();
    let from = library_divider(&h);
    let before = h.app.ui.docking.as_ref().unwrap().layout().clone();
    h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.app.synthetic.push(Event::PointerMoved(from + egui::vec2(40.0, 0.0)));
    // (the dock applies a divider's move in the pass after the one that brought it)
    h.step();
    h.step();
    assert_ne!(*h.app.ui.docking.as_ref().unwrap().layout(), before, "fixture performs a real divider resize");
    let resized = h.app.ui.docking.as_ref().unwrap().layout().clone();
    h.app.synthetic.push(Event::PointerMoved(from + egui::vec2(55.0, 0.0)));
    h.step();
    h.step();
    assert_ne!(*h.app.ui.docking.as_ref().unwrap().layout(), resized, "renderer-generated actions preserve continuous dragging");
    let undo = h.app.session.undo.len();
    h.app.run("ui.dock.reset", json!({})).unwrap();
    let reset = serde_json::to_value(&h.app.ui.docking).unwrap();
    h.app.synthetic.push(Event::PointerMoved(from + egui::vec2(90.0, 0.0)));
    h.step();
    assert_eq!(serde_json::to_value(&h.app.ui.docking).unwrap(), reset, "a held old divider cannot resize the replacement tree");
    h.app.synthetic.push(Event::PointerButton {
        pos: from + egui::vec2(90.0, 0.0),
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.step();
    assert_eq!(serde_json::to_value(&h.app.ui.docking).unwrap(), reset);
    assert_eq!(h.app.session.undo.len(), undo);
}

fn held_divider_replacement_route(route: &str) {
    let mut h = app();
    let from = library_divider(&h);
    let before = serde_json::to_value(&h.app.ui.docking).unwrap();
    let photos = serde_json::to_value(h.app.session.catalog.photos().map(|photo| photo.as_ref()).collect::<Vec<_>>()).unwrap();
    h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.app.synthetic.push(Event::PointerMoved(from + egui::vec2(40.0, 0.0)));
    // (the dock applies a divider's move in the pass after the one that brought it)
    h.step();
    h.step();
    assert_ne!(serde_json::to_value(&h.app.ui.docking).unwrap(), before, "fixture performs a real divider resize");
    let undo = h.app.session.undo.len();
    match route {
        "ui.set" => {
            let response = h.request("ui.set", json!({"rightWidth":410.0}), std::time::Duration::from_secs(20));
            assert_eq!(response["ok"], true, "{response}");
            assert_eq!(h.app.ui.right_width, 410.0);
        }
        "panel.close" => {
            h.app.run("panel.close", json!({})).unwrap();
            h.step();
        }
        "public-action" => {
            let action =
                craft::behavior::dock::Action::float(Panel::Tools, egui::Rect::from_min_size(egui::pos2(800.0, 100.0), egui::vec2(330.0, 500.0)));
            h.app.run("ui.dock", json!({"action":action})).unwrap();
            h.step();
        }
        _ => panic!("unknown test route"),
    }
    let replacement = serde_json::to_value(&h.app.ui.docking).unwrap();
    h.app.synthetic.push(Event::PointerMoved(from + egui::vec2(90.0, 0.0)));
    h.step();
    assert_eq!(serde_json::to_value(&h.app.ui.docking).unwrap(), replacement, "{route} cancels the previous divider gesture");
    assert_eq!(h.app.session.undo.len(), undo);
    assert_eq!(serde_json::to_value(h.app.session.catalog.photos().map(|photo| photo.as_ref()).collect::<Vec<_>>()).unwrap(), photos);
}
#[test]
fn actual_ui_set_width_replacement_cancels_held_divider() {
    held_divider_replacement_route("ui.set");
}
#[test]
fn panel_close_sync_replacement_cancels_held_divider() {
    held_divider_replacement_route("panel.close");
}
#[test]
fn externally_serialized_action_replacement_cancels_held_divider() {
    held_divider_replacement_route("public-action");
}
