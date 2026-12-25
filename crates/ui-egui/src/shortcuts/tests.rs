fn library() -> crate::headless::Headless {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    for id in 1..=4 {
        let photo = Photo::new(
            PhotoId(id),
            Source::File { path: format!("/lightcraft-shortcuts/{id}.jpg") },
            &format!("{id}.jpg"),
            "JPEG",
            100,
            100,
            "2026-10-08",
        );
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    session.execute("library.select", &json!({"ids": [1]})).unwrap();
    let app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
    let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    for _ in 0..3 {
        h.step();
    }
    h
}

fn key(h: &mut crate::headless::Headless, key: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": key, "shift": shift}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn repeated_shift_arrows_extend_the_selection_without_copying_the_view() {
    use lightcraft_catalog::PhotoId;

    let mut h = library();
    let copies = h.app.session.visible_copies();
    key(&mut h, "left", true);
    assert_eq!(h.app.session.active(), Some(PhotoId(1)));
    for _ in 0..4 {
        key(&mut h, "right", true);
    }
    assert_eq!(h.app.session.active(), Some(PhotoId(4)));
    key(&mut h, "left", true);
    assert_eq!(h.app.session.active(), Some(PhotoId(3)));
    assert_eq!(h.app.session.selection.ids, [PhotoId(1), PhotoId(2), PhotoId(3), PhotoId(4)]);
    assert_eq!(h.app.session.visible_copies(), copies);

    h.app.session.execute("library.sort", &json!({"ascending": false, "group": "none"})).unwrap();
    key(&mut h, "right", true);
    assert_eq!(h.app.session.active(), Some(PhotoId(2)), "follow the new order from photo 3");
}

/// Press the default Select Only Active Photo chord (the command key on every platform).
fn select_only_active_chord(h: &mut crate::headless::Headless) {
    let r = h.request("ui.key", json!({"key": "D", "cmd": true, "shift": true}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
}

/// On macOS ⌃⌘F (window full screen) is not ⌘F (Find) with Control held, and a bare ⌃F is not
/// window full screen: Control counts as Command only where Ctrl *is* Command (Windows, Linux).
/// The menu bar takes both keys itself; this is what the handler does when it gets them (no native
/// menu, `LIGHTCRAFT_NO_NATIVE_MENU`).
#[cfg(target_os = "macos")]
#[test]
fn control_command_f_is_window_full_screen_and_not_find_and_control_f_is_nothing() {
    let mut h = library();
    let t = std::time::Duration::from_secs(20);
    h.request("ui.key", json!({"key": "f", "ctrl": true}), t);
    h.step();
    assert!(!h.app.window_is_fullscreen, "⌃F alone is not window full screen");
    h.request("ui.key", json!({"key": "f", "cmd": true, "ctrl": true}), t);
    h.step();
    assert!(h.app.window_is_fullscreen, "⌃⌘F is");
    assert!(!h.app.ui.focus_search && !h.app.text_focus, "and it doesn't also run Find (⌘F)");
}

/// On macOS a Control binding (⌃H, HDR…) is Control alone: ⌃⌘H, which is Command's, doesn't run it.
#[cfg(target_os = "macos")]
#[test]
fn a_control_binding_does_not_match_with_command_held_on_macos() {
    let mut h = library();
    let t = std::time::Duration::from_secs(20);
    h.app.session.execute("library.select", &json!({"ids": [1, 2, 3]})).unwrap();
    h.request("ui.key", json!({"key": "h", "cmd": true, "ctrl": true}), t);
    h.step();
    assert!(h.app.ui.dialog.is_none(), "⌃⌘H is not ⌃H");
    h.request("ui.key", json!({"key": "h", "ctrl": true}), t);
    h.step();
    assert!(h.app.ui.dialog.is_some(), "⌃H opens HDR…");
}

/// ⌃⌘F, the macOS default of window full screen, survives Restore and recording: Control is never
/// Command there, so the saved text keeps both, and Find (⌘F) keeps its own key.
#[cfg(target_os = "macos")]
#[test]
fn control_command_f_survives_restore_and_recording_without_taking_finds_key() {
    let mut keymap = crate::shortcuts::Keymap::new();
    crate::shortcuts::assign(&mut keymap, "view.enterFullScreen", None).unwrap();
    assert_eq!(crate::shortcuts::shortcut_of(&keymap, "view.enterFullScreen"), None, "cleared");
    let lost = crate::shortcuts::reset(&mut keymap, "view.enterFullScreen").unwrap();
    assert!(lost.is_empty(), "Restore takes no other command's key: {lost:?}");
    assert_eq!(crate::shortcuts::shortcut_of(&keymap, "view.enterFullScreen"), Some("Ctrl+Cmd+F"));
    assert_eq!(crate::shortcuts::shortcut_of(&keymap, "view.focusSearch"), Some("Cmd+F"));
    // recording the chord: the dialog hands over what `format` writes for the key press
    let recorded = crate::shortcuts::format(egui::Modifiers { ctrl: true, mac_cmd: true, command: true, ..Default::default() }, egui::Key::F);
    assert_eq!(recorded.as_deref().and_then(crate::shortcuts::parse), crate::shortcuts::parse("Ctrl+Cmd+F"));
    let lost = crate::shortcuts::assign(&mut keymap, "view.enterFullScreen", recorded.as_deref()).unwrap();
    assert!(lost.is_empty(), "recording ⌃⌘F takes no other command's key: {lost:?}");
    assert_eq!(crate::shortcuts::shortcut_of(&keymap, "view.focusSearch"), Some("Cmd+F"));
}

#[test]
fn select_only_active_keeps_the_active_photo_and_the_edit_undo_step() {
    use crate::state::ViewMode;
    use lightcraft_catalog::PhotoId;
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid, ViewMode::Detail] {
        let mut h = library();
        h.app.ui.view = view;
        h.app.session.execute("library.select", &json!({"ids": [1, 2, 3], "active": 2})).unwrap();
        h.app.session.execute("photo.rate", &json!({"rating": 4})).unwrap();
        select_only_active_chord(&mut h);
        assert_eq!(h.app.session.selection.ids, vec![PhotoId(2)]);
        assert_eq!(h.app.session.active(), Some(PhotoId(2)));
        // Narrowing the selection does not replace the last photo-edit undo step.
        h.app.session.execute("edit.undo", &json!({})).unwrap();
        for id in 1..=3 {
            assert_eq!(h.app.session.catalog.photo(PhotoId(id)).unwrap().rating, 0);
        }
    }
}

#[test]
fn select_only_active_yields_to_a_focused_text_field() {
    use lightcraft_catalog::PhotoId;
    let mut h = library();
    h.app.session.execute("library.select", &json!({"ids": [1, 2], "active": 2})).unwrap();
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    select_only_active_chord(&mut h);
    assert_eq!(h.app.session.selection.ids, vec![PhotoId(1), PhotoId(2)]);
    assert_eq!(h.app.session.active(), Some(PhotoId(2)));
}

#[test]
fn select_only_active_follows_the_keymap() {
    use lightcraft_catalog::PhotoId;
    let mut h = library();
    let both = vec![PhotoId(1), PhotoId(2)];
    h.app.session.execute("library.select", &json!({"ids": [1, 2], "active": 2})).unwrap();
    assert_eq!(super::shortcut_of(&h.app.ui.settings.keymap, "library.selectOnlyActive"), Some("Cmd+Shift+D"));
    // unbound: the default chord does nothing
    super::assign(&mut h.app.ui.settings.keymap, "library.selectOnlyActive", None).unwrap();
    select_only_active_chord(&mut h);
    assert_eq!(h.app.session.selection.ids, both);
    // rebound: the new key narrows the selection and the old chord still does not
    super::assign(&mut h.app.ui.settings.keymap, "library.selectOnlyActive", Some("F9")).unwrap();
    select_only_active_chord(&mut h);
    assert_eq!(h.app.session.selection.ids, both);
    key(&mut h, "F9", false);
    assert_eq!(h.app.session.selection.ids, vec![PhotoId(2)]);
}

#[test]
fn select_only_active_without_active_photo_does_not_change_selection() {
    let mut h = library();
    // Deselect All keeps the active photo selected, so clear the whole selection state instead.
    h.app.session.selection = Default::default();
    assert!(!crate::menus::ui_enabled(&h.app, "library.selectOnlyActive"));
    assert!(h.app.run("library.selectOnlyActive", json!({})).is_err());
    select_only_active_chord(&mut h);
    assert!(h.app.session.selection.ids.is_empty());
}

/// Given two keys in one frame, the first of which (Shift+E) opens the Export dialog, when the
/// frame is handled, then the second (a rating) is not a command behind the dialog: no rating,
/// no toast.
#[test]
fn a_key_after_one_that_opens_a_dialog_in_the_same_frame_does_nothing() {
    use lightcraft_catalog::PhotoId;
    let mut h = library();
    h.app.ui.toast = None;
    let press = |key, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
    h.events.push(press(egui::Key::E, egui::Modifiers::SHIFT));
    h.events.push(press(egui::Key::Num3, egui::Modifiers::NONE));
    h.step();
    assert!(h.app.ui.dialog.is_some(), "Shift+E opens Export");
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().rating, 0, "the rating key was the dialog's");
    assert!(h.app.ui.toast.is_none());
}

/// The same for a second alias (Shift+Z flags a Pick) after Shift+E in one frame.
#[test]
fn an_alias_after_one_that_opens_a_dialog_in_the_same_frame_does_nothing() {
    use lightcraft_catalog::{Flag, PhotoId};
    let mut h = library();
    let press = |key, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
    h.events.push(press(egui::Key::E, egui::Modifiers::SHIFT));
    h.events.push(press(egui::Key::Z, egui::Modifiers::SHIFT));
    h.step();
    assert!(h.app.ui.dialog.is_some(), "Shift+E opens Export");
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::None, "the flag key was the dialog's");
}

#[test]
fn library_rating_labels_flags_and_undo() {
    use lightcraft_catalog::{ColorLabel, Flag, PhotoId};
    for view in [crate::state::ViewMode::PhotoGrid, crate::state::ViewMode::SquareGrid] {
        let mut h = library();
        h.app.ui.view = view;
        h.app.session.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
        for rating in [1, 2, 3, 4, 5, 0] {
            key(&mut h, &rating.to_string(), false);
            for id in [1, 2] {
                assert_eq!(h.app.session.catalog.photo(PhotoId(id)).unwrap().rating, rating);
            }
        }
        for (k, label) in [("6", ColorLabel::Red), ("7", ColorLabel::Yellow), ("8", ColorLabel::Green), ("9", ColorLabel::Blue)] {
            key(&mut h, k, false);
            assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().label, Some(label));
            assert_eq!(h.app.session.catalog.photo(PhotoId(2)).unwrap().label, Some(label));
        }
        for (k, flag) in [("P", Flag::Pick), ("X", Flag::Reject), ("U", Flag::None)] {
            key(&mut h, k, false);
            assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, flag);
            assert_eq!(h.app.session.catalog.photo(PhotoId(2)).unwrap().flag, flag);
        }
        h.app.session.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::Reject);
        assert_eq!(h.app.session.catalog.photo(PhotoId(2)).unwrap().flag, Flag::Reject);
        h.app.session.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::None);
        assert_eq!(h.app.session.active(), Some(PhotoId(1)));
    }
}

/// A saved keymap entry that gives a key to one command (kept from before another command
/// declared that key) wins: the press runs that command alone, and the other command's declared
/// key comes back once the entry is gone.
#[test]
fn a_saved_key_wins_over_another_commands_declared_key() {
    use lightcraft_catalog::{Flag, PhotoId};
    let mut h = library();
    h.app.ui.settings.keymap.insert("photo.increaseRating".into(), "P".into());
    assert_eq!(super::shortcut_of(&h.app.ui.settings.keymap, "photo.pick"), None);
    assert_eq!(super::conflicts(&h.app.ui.settings.keymap, "view.survey", "P"), vec!["photo.increaseRating"]);
    key(&mut h, "P", false);
    let photo = h.app.session.catalog.photo(PhotoId(1)).unwrap();
    assert_eq!(photo.rating, 1, "the saved key raised the rating");
    assert_eq!(photo.flag, Flag::None, "Flag as Pick's declared key yielded");
    // with the entry gone, P picks again
    h.app.ui.settings.keymap.remove("photo.increaseRating");
    assert_eq!(super::shortcut_of(&h.app.ui.settings.keymap, "photo.pick"), Some("P"));
    key(&mut h, "P", false);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::Pick);
    // a contextual partner's saved key does not silence the other side
    h.app.ui.settings.keymap.insert("crop.rotateAspect".into(), "X".into());
    assert_eq!(super::shortcut_of(&h.app.ui.settings.keymap, "photo.reject"), Some("X"));
    // nor does an entry for a command this build doesn't know
    h.app.ui.settings.keymap.insert("no.suchCommand".into(), "U".into());
    assert_eq!(super::shortcut_of(&h.app.ui.settings.keymap, "photo.unflag"), Some("U"));
}

/// Keymap entries for commands this build doesn't know take no key: an alias, a rating key and
/// a declared shortcut on the same keys keep working.
#[test]
fn junk_keymap_entries_leave_aliases_ratings_and_declared_keys() {
    use lightcraft_catalog::{Flag, PhotoId};
    let mut h = library();
    for (id, sc) in [("no.suchCommand", "Shift+X"), ("no.otherCommand", "5"), ("no.thirdCommand", "P")] {
        h.app.ui.settings.keymap.insert(id.into(), sc.into());
    }
    key(&mut h, "5", false);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().rating, 5, "5 still rates");
    key(&mut h, "P", false);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::Pick, "P still picks");
    key(&mut h, "X", true);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::Reject, "Shift+X still rejects");
}

#[test]
fn classic_f6_and_f7_toggle_the_filmstrip_and_left_panel() {
    let mut h = library();
    let (filmstrip, left) = (h.app.ui.filmstrip, h.app.ui.left_panel);
    key(&mut h, "F6", false);
    assert_eq!(h.app.ui.filmstrip, !filmstrip);
    assert_eq!(h.app.ui.left_panel, left);
    key(&mut h, "F7", false);
    assert_eq!(h.app.ui.left_panel, !left);
    key(&mut h, "F6", false);
    key(&mut h, "F7", false);
    assert_eq!((h.app.ui.filmstrip, h.app.ui.left_panel), (filmstrip, left));
}

/// Classic's F8 hides the right panel and shows the same one again; the other panels stay.
#[test]
fn classic_f8_hides_the_right_panel_and_brings_the_same_one_back() {
    use crate::state::RightPanel;
    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.ui.right = RightPanel::Keywords;
    h.settle(std::time::Duration::from_secs(10));
    let (filmstrip, left) = (h.app.ui.filmstrip, h.app.ui.left_panel);
    key(&mut h, "F8", false);
    assert_eq!(h.app.ui.right, RightPanel::None);
    assert_eq!((h.app.ui.filmstrip, h.app.ui.left_panel), (filmstrip, left));
    key(&mut h, "F8", false);
    assert_eq!(h.app.ui.right, RightPanel::Keywords, "the panel F8 hid comes back");
    // a tool ends when F8 hides it; with nothing hidden before, F8 opens Edit
    h.app.ui.right = RightPanel::None;
    h.app.ui.right_hidden = RightPanel::None;
    key(&mut h, "F8", false);
    assert_eq!(h.app.ui.right, RightPanel::Edit);
}

/// F8 on a minimized Tools window opens it again in the mode it had.
#[test]
fn classic_f8_shows_a_minimized_tools_window_and_keeps_its_mode() {
    use crate::{docking::Panel, state::RightPanel};
    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.ui.right = RightPanel::Edit;
    h.settle(std::time::Duration::from_secs(10));
    h.app.run("ui.dock", json!({"operation": "float", "panel": "tools", "rect": [400, 100, 320, 500]})).unwrap();
    h.app.run("ui.dock", json!({"action": {"SetMinimized": {"panel": "tools", "minimized": true}}})).unwrap();
    h.app.ui.right = RightPanel::Crop;
    h.step();
    assert!(!crate::docking::exposed(&h.app, Panel::Tools));
    key(&mut h, "F8", false);
    assert_eq!(h.app.ui.right, RightPanel::Crop);
    assert!(crate::docking::exposed(&h.app, Panel::Tools), "the window opens");
}

#[test]
fn shift_culling_keys_advance_exactly_once() {
    use lightcraft_catalog::{ColorLabel, Flag, PhotoId};
    for auto in [false, true] {
        for (k, rating, label, flag) in [
            ("0", 0, None, Flag::Pick),
            ("5", 5, None, Flag::Pick),
            ("6", 3, Some(ColorLabel::Red), Flag::Pick),
            ("7", 3, Some(ColorLabel::Yellow), Flag::Pick),
            ("8", 3, Some(ColorLabel::Green), Flag::Pick),
            ("9", 3, Some(ColorLabel::Blue), Flag::Pick),
            ("P", 3, None, Flag::Pick),
            ("X", 3, None, Flag::Reject),
            ("U", 3, None, Flag::None),
        ] {
            let mut h = library();
            h.app.ui.auto_advance = auto;
            h.app.session.execute("photo.rate", &json!({"rating": 3})).unwrap();
            h.app.session.execute("photo.pick", &json!({})).unwrap();
            key(&mut h, k, true);
            let p = h.app.session.catalog.photo(PhotoId(1)).unwrap();
            assert_eq!(p.rating, rating, "Shift+{k}");
            assert_eq!(p.label, label, "Shift+{k}");
            assert_eq!(p.flag, flag, "Shift+{k}");
            assert_eq!(h.app.session.active(), Some(PhotoId(2)), "Shift+{k}, auto={auto}");
        }
    }
    let mut h = library();
    h.app.session.execute("library.select", &json!({"ids": [4]})).unwrap();
    key(&mut h, "6", true);
    assert_eq!(h.app.session.active(), Some(PhotoId(4)), "last photo stays selected");
}

#[test]
fn shift_pick_preserves_presets_outside_the_library_grids() {
    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::SquareGrid;
    key(&mut h, "P", true);
    assert_eq!(h.app.session.active(), Some(lightcraft_catalog::PhotoId(2)));
    assert!(!h.app.ui.presets, "grid Shift+P must not open Presets");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::SquareGrid);
    h.app.ui.view = crate::state::ViewMode::Detail;
    key(&mut h, "P", true);
    assert!(h.app.ui.presets);
    assert_eq!(h.app.session.active(), Some(lightcraft_catalog::PhotoId(2)));
}

#[test]
fn shift_label_targets_only_candidate_in_compare() {
    use lightcraft_catalog::{ColorLabel, PhotoId};
    let mut h = library();
    h.app.session.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
    crate::panels::compare::enter_compare(&mut h.app).unwrap();
    key(&mut h, "6", true);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().label, None);
    assert_eq!(h.app.session.catalog.photo(PhotoId(2)).unwrap().label, Some(ColorLabel::Red));
    assert_eq!(h.app.session.active(), Some(PhotoId(3)));
}

#[test]
fn plain_culling_keys_auto_advance_once() {
    use lightcraft_catalog::PhotoId;
    for k in ["0", "5", "6", "9", "P", "X", "U"] {
        let mut h = library();
        h.app.ui.auto_advance = true;
        key(&mut h, k, false);
        assert_eq!(h.app.session.active(), Some(PhotoId(2)), "{k}");
    }
}

#[test]
fn culling_keys_go_on_from_a_photo_that_leaves_the_filter() {
    // #2312: the filter shows one-star photos; taking photo 2's star off makes photo 3 active, once, with or
    // without Shift and Auto Advance, and → goes on from there instead of from the first photo
    use lightcraft_catalog::PhotoId;
    let one_star = || {
        let mut h = library();
        h.app.session.execute("library.selectAll", &json!({})).unwrap();
        h.app.session.execute("photo.rate", &json!({"rating": 1})).unwrap();
        h.app.session.execute("library.filter", &json!({"rating": 1, "ratingOp": "exactly"})).unwrap();
        h.app.session.execute("library.select", &json!({"ids": [2]})).unwrap();
        h
    };
    for view in [crate::state::ViewMode::PhotoGrid, crate::state::ViewMode::Detail] {
        for (shift, auto) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut h = one_star();
            h.app.ui.view = view;
            h.app.ui.auto_advance = auto;
            key(&mut h, "0", shift);
            assert_eq!(h.app.session.catalog.photo(PhotoId(2)).unwrap().rating, 0);
            assert_eq!(h.app.session.active(), Some(PhotoId(3)), "{view:?} Shift={shift} Auto Advance={auto}");
            key(&mut h, "right", false);
            assert_eq!(h.app.session.active(), Some(PhotoId(4)), "{view:?} Shift={shift} Auto Advance={auto}");
        }
    }
    // the Photo menu with Auto Advance too
    let mut h = one_star();
    h.app.ui.auto_advance = true;
    crate::menubar::run_item(&mut h.app, "photo.rate", json!({"rating": 0})).unwrap();
    assert_eq!(h.app.session.active(), Some(PhotoId(3)));
}

#[test]
fn color_label_actions_show_feedback_only_after_success() {
    use lightcraft_catalog::PhotoId;
    let mut h = library();
    for shift in [false, true] {
        for (k, name) in [("6", "Red"), ("7", "Yellow"), ("8", "Green"), ("9", "Blue")] {
            h.app.session.execute("library.select", &json!({"ids": [1]})).unwrap();
            h.app.ui.toast = None;
            key(&mut h, k, shift);
            assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(format!("{name} Label").as_str()));
            assert_eq!(h.app.ui.toast.as_ref().and_then(|t| t.2), h.app.session.catalog.photo(PhotoId(1)).unwrap().label);
            assert_eq!(h.app.session.active(), Some(PhotoId(if shift { 2 } else { 1 })));
        }
    }
    // Menus and the Info-panel swatches dispatch the same command, including purple/clear.
    h.app.run("photo.label", json!({"label": "purple"})).unwrap();
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Purple Label"));
    h.app.run("photo.label", json!({"label": "none"})).unwrap();
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Color label cleared"));
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.2.is_none()), "clear uses neutral feedback");
    h.app.session.execute("label.setNames", &json!({"names": {"red": "Needs review"}})).unwrap();
    key(&mut h, "6", false);
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Needs review Label"));
    // Native menu callbacks run before logic() catches up to the current frame's clock.
    let now = h.view.ctx.input(|i| i.time);
    h.app.last_time = now - 10.0;
    h.app.run("photo.label", json!({"label": "blue"})).unwrap();
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.1 > now), "menu feedback must survive an idle gap");
    h.app.ui.toast = None;
    assert!(h.app.run("photo.label", json!({"label": "invalid"})).is_err());
    assert!(h.app.ui.toast.is_none(), "failed actions must not announce success");
}

/// A second press of a colour label key takes the label off, as in Lightroom and as the Info panel's
/// colour circles do (#3081), and so does Photo ▸ Set Color Label's item for the colour the photo has.
/// The active photo decides, and the selection follows it. Shift+6-9 (label and go on) still sets.
#[test]
fn a_second_press_of_a_label_key_takes_the_label_off() {
    use lightcraft_catalog::{ColorLabel, PhotoId};
    let label = |h: &crate::headless::Headless, id: u64| h.app.session.catalog.photo(PhotoId(id)).unwrap().label;
    let mut h = library();
    key(&mut h, "6", false);
    assert_eq!(label(&h, 1), Some(ColorLabel::Red));
    key(&mut h, "6", false);
    assert_eq!(label(&h, 1), None, "the second press takes it off");
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Color label cleared"));
    key(&mut h, "6", false);
    key(&mut h, "7", false);
    assert_eq!(label(&h, 1), Some(ColorLabel::Yellow), "another colour replaces it");

    // several photos: the active photo's label decides for all of them
    h.app.session.execute("photo.label", &json!({"ids": [1], "label": "red"})).unwrap();
    h.app.session.execute("photo.label", &json!({"ids": [2], "label": "blue"})).unwrap();
    h.app.session.execute("library.select", &json!({"ids": [1, 2], "active": 2})).unwrap();
    key(&mut h, "6", false);
    assert_eq!((label(&h, 1), label(&h, 2)), (Some(ColorLabel::Red), Some(ColorLabel::Red)), "the active photo wasn't red: both are");
    key(&mut h, "6", false);
    assert_eq!((label(&h, 1), label(&h, 2)), (None, None), "the active photo was red: both lose it");

    // the menu's Red item, as a click or (on macOS) the 6 key runs it
    h.app.session.execute("library.select", &json!({"ids": [1]})).unwrap();
    fn red(h: &crate::headless::Headless) -> serde_json::Value {
        let bar = crate::menubar::menu_bar(&h.app);
        let mut stack: Vec<crate::menubar::MenuNode> = bar.into_iter().flat_map(|(_, v)| v).collect();
        while let Some(n) = stack.pop() {
            match n {
                crate::menubar::MenuNode::Item { id, params, shortcut, .. } if id == "photo.label" && shortcut.as_deref() == Some("6") => {
                    return params;
                }
                crate::menubar::MenuNode::Submenu { children, .. } => stack.extend(children),
                _ => {}
            }
        }
        panic!("Photo ▸ Set Color Label ▸ Red")
    }
    let params = red(&h);
    crate::menubar::run_item(&mut h.app, "photo.label", params).unwrap();
    assert_eq!(label(&h, 1), Some(ColorLabel::Red));
    let params = red(&h);
    crate::menubar::run_item(&mut h.app, "photo.label", params).unwrap();
    assert_eq!(label(&h, 1), None, "the menu's Red takes red off");
    // the command itself still sets, whatever the photo has
    h.app.run("photo.label", json!({"label": "red"})).unwrap();
    h.app.run("photo.label", json!({"label": "red"})).unwrap();
    assert_eq!(label(&h, 1), Some(ColorLabel::Red));

    // Shift+6 labels and goes on, without taking the label off
    key(&mut h, "6", true);
    assert_eq!(label(&h, 1), Some(ColorLabel::Red));
    assert_eq!(h.app.session.active(), Some(PhotoId(2)));
}

#[test]
fn shifted_number_punctuation_rates_and_advances() {
    use lightcraft_catalog::PhotoId;
    let mut h = library();
    // A real winit event on a layout with Shift+1 = !, rather than ui.key's logical Num1.
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::Key {
            key: Key::Exclamationmark,
            physical_key: Some(Key::Num1),
            pressed,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        });
    }
    h.step();
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().rating, 1);
    assert_eq!(h.app.session.active(), Some(PhotoId(2)));
}

#[test]
fn library_keys_yield_to_search_and_crop_context() {
    use lightcraft_catalog::{Flag, PhotoId};
    let mut h = library();
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    for k in ["5", "6", "P", "X", "U"] {
        key(&mut h, k, false);
        key(&mut h, k, true);
    }
    let p = h.app.session.catalog.photo(PhotoId(1)).unwrap();
    assert_eq!(p.rating, 0);
    assert_eq!(p.label, None);
    assert_eq!(p.flag, Flag::None);
    assert_eq!(h.app.session.active(), Some(PhotoId(1)));

    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.ui.right = crate::state::RightPanel::Crop;
    key(&mut h, "X", false);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, Flag::None);
}

#[test]
fn delete_means_the_backspace_key() {
    assert_eq!(parse("Delete"), Some((Modifiers::NONE, Key::Backspace)));
    assert_eq!(parse("Cmd+Delete"), Some((Modifiers::COMMAND, Key::Backspace)));
}

/// A library of four photos with the first selected, shown in `view` with `right` as the saved right panel.
fn library_in(view: crate::state::ViewMode, right: crate::state::RightPanel) -> crate::headless::Headless {
    let mut h = library();
    h.app.ui.view = view;
    h.app.ui.right = right;
    h.step();
    h
}

fn press(h: &mut crate::headless::Headless, key: egui::Key) {
    h.app.synthetic.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    h.step();
}

/// `ui.right` is saved and stays after the view that showed it is left: with no tool on screen, Delete (and ⌫)
/// is still the photo's, in the grids, in a comparison and in the full-screen preview.
#[test]
fn delete_asks_to_delete_the_photo_when_no_tool_is_on_screen() {
    use crate::state::{Dialog, RightPanel as R, ViewMode as V};
    for view in [V::PhotoGrid, V::SquareGrid, V::Compare, V::Survey] {
        for right in [R::Edit, R::Masking, R::Remove, R::RedEye, R::Crop] {
            for key in [egui::Key::Delete, egui::Key::Backspace] {
                let mut h = library_in(view, right);
                press(&mut h, key);
                assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }), "{view:?} with {right:?}, {key:?}");
            }
        }
    }
    let mut h = library_in(V::Detail, R::Masking);
    h.app.ui.fullscreen = true;
    press(&mut h, egui::Key::Delete);
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }), "the full-screen preview shows no tool");
}

/// With the tool on screen Delete still belongs to it: no mask, spot or guide is selected, so nothing happens.
#[test]
fn delete_stays_with_the_tool_in_the_single_photo_view() {
    use crate::state::{RightPanel as R, ViewMode as V};
    for right in [R::Masking, R::Remove, R::RedEye] {
        let mut h = library_in(V::Detail, right);
        press(&mut h, egui::Key::Delete);
        assert_eq!(h.app.ui.dialog, None, "{right:?}");
        assert!(!h.app.session.catalog.photo(lightcraft_catalog::PhotoId(1)).unwrap().deleted, "{right:?}");
    }
}

#[test]
fn delete_deletes_at_once_when_the_question_is_off() {
    let mut h = library_in(crate::state::ViewMode::PhotoGrid, crate::state::RightPanel::Masking);
    h.app.ui.settings.confirm_delete = false;
    press(&mut h, egui::Key::Delete);
    assert_eq!(h.app.ui.dialog, None);
    assert!(h.app.session.catalog.photo(lightcraft_catalog::PhotoId(1)).unwrap().deleted);
}

/// X rejects in the grid even though the saved panel is Crop (where it swaps the crop's aspect).
#[test]
fn x_rejects_in_the_grid_whatever_the_saved_right_panel() {
    let mut h = library_in(crate::state::ViewMode::PhotoGrid, crate::state::RightPanel::Crop);
    press(&mut h, egui::Key::X);
    assert_eq!(h.app.session.catalog.photo(lightcraft_catalog::PhotoId(1)).unwrap().flag, lightcraft_catalog::Flag::Reject);
}

/// Minimizing the Tools panel or hiding its tab does not let Delete delete the photo while a canvas
/// tool is active: the tool on the canvas still owns the key.
#[test]
fn delete_stays_with_the_canvas_tool_even_when_tools_panel_is_not_exposed() {
    use crate::docking::Panel;
    use crate::state::{RightPanel as R, ViewMode as V};
    for right in [R::Masking, R::Remove, R::RedEye] {
        let mut h = library_in(V::Detail, right);
        h.app.run("ui.dock", json!({"operation": "float", "panel": "tools", "rect": [400, 100, 320, 500]})).unwrap();
        h.app.run("ui.dock", json!({"action": {"SetMinimized": {"panel": "tools", "minimized": true}}})).unwrap();
        h.step();
        assert!(!crate::docking::exposed(&h.app, Panel::Tools));
        press(&mut h, egui::Key::Delete);
        assert_eq!(h.app.ui.dialog, None, "{right:?}");
        assert!(!h.app.session.catalog.photo(lightcraft_catalog::PhotoId(1)).unwrap().deleted, "{right:?}");
    }
}

/// Outside the single-photo view no crop tool is on screen, so A is Visualize Spots whatever the saved
/// panel, and never toggles the hidden crop's aspect lock.
#[test]
fn a_is_visualize_spots_and_leaves_the_crop_lock_outside_single_photo_view() {
    use crate::state::{RightPanel as R, ViewMode as V};
    for view in [V::PhotoGrid, V::SquareGrid, V::Compare, V::Survey] {
        for right in [R::Crop, R::Edit, R::None, R::Masking] {
            let mut h = library_in(view, right);
            let aspect_before = h.app.crop_tool_aspect();
            press(&mut h, egui::Key::A);
            assert_eq!(h.app.ui.right, R::Remove, "view {view:?}, right {right:?}");
            assert!(h.app.ui.visualize_spots, "view {view:?}, right {right:?}");
            assert_eq!(h.app.crop_tool_aspect(), aspect_before, "view {view:?}, right {right:?}");
        }
    }
    let mut h = library_in(V::Detail, R::Crop);
    h.app.ui.fullscreen = true;
    let aspect_before = h.app.crop_tool_aspect();
    press(&mut h, egui::Key::A);
    assert_eq!(h.app.crop_tool_aspect(), aspect_before, "the full-screen preview shows no crop tool");
}

use super::*;

#[test]
fn parses_shortcuts() {
    let (m, k) = parse("Cmd+Shift+Z").unwrap();
    assert!(m.command && m.shift && !m.alt);
    assert_eq!(k, Key::Z);
    assert_eq!(parse("Right").unwrap().1, Key::ArrowRight);
    assert_eq!(parse("Page Up"), Some((Modifiers::NONE, Key::PageUp)));
    assert_eq!(parse("Page Down"), Some((Modifiers::NONE, Key::PageDown)));
    assert_eq!(parse("\\").unwrap().1, Key::Backslash);
    // every declared shortcut parses
    for (id, _, sc, _) in crate::menus::ui_commands() {
        if let Some(sc) = sc {
            assert!(parse(sc).is_some(), "{id}: {sc}");
        }
    }
    for c in lightcraft_engine::command_specs() {
        if let Some(sc) = c.shortcut {
            assert!(parse(sc).is_some(), "{}: {sc}", c.id);
        }
    }
}

#[test]
fn aliases_parse_and_target_existing_commands() {
    let ui: Vec<&str> = crate::menus::ui_commands().map(|c| c.0).collect();
    for (sc, id, params) in ALIASES {
        assert!(parse(sc).is_some(), "{id}: {sc}");
        assert!(ui.contains(id) || lightcraft_engine::find_command(id).is_some(), "alias {sc} → unknown command {id}");
        assert!(serde_json::from_str::<serde_json::Value>(params).is_ok(), "alias {sc}: bad params");
    }
}

#[test]
fn key_presses_format_to_shortcuts_that_parse_back() {
    for k in Key::ALL {
        for m in [Modifiers::NONE, Modifiers::SHIFT, Modifiers::COMMAND, Modifiers::ALT | Modifiers::SHIFT] {
            if let Some(sc) = format(m, *k) {
                let want = if *k == Key::Delete { Key::Backspace } else { *k };
                assert_eq!(parse(&sc).map(|p| p.1), Some(want), "{sc}");
            }
        }
    }
    assert_eq!(format(Modifiers::COMMAND | Modifiers::SHIFT, Key::K).as_deref(), Some("Cmd+Shift+K"));
    assert_eq!(format(Modifiers::NONE, Key::Slash).as_deref(), Some("/"));
    assert_eq!(format(Modifiers::NONE, Key::Backspace).as_deref(), Some("Delete"));
}

#[test]
fn assigning_a_key_moves_it_and_reset_restores_it() {
    let mut keymap = Keymap::new();
    assert_eq!(shortcut_of(&keymap, "view.survey"), Some("N"));
    // D belongs to Detail: Survey takes it, Detail loses it
    let lost = assign(&mut keymap, "view.survey", Some("D")).unwrap();
    assert_eq!(lost, vec!["view.detail"]);
    assert_eq!(shortcut_of(&keymap, "view.survey"), Some("D"));
    assert_eq!(shortcut_of(&keymap, "view.detail"), None);
    // restoring Detail takes D back
    let lost = reset(&mut keymap, "view.detail").unwrap();
    assert_eq!(lost, vec!["view.survey"]);
    assert_eq!(shortcut_of(&keymap, "view.detail"), Some("D"));
    reset(&mut keymap, "view.survey").unwrap();
    assert!(keymap.is_empty(), "declared shortcuts aren't stored: {keymap:?}");
    // a command without a declared shortcut can get one, and lose it again
    assign(&mut keymap, "view.photoGrid", Some("cmd+shift+1")).unwrap_err();
    assign(&mut keymap, "view.photoGrid", Some("Cmd+Shift+1")).unwrap();
    assert_eq!(shortcut_of(&keymap, "view.photoGrid"), Some("Cmd+Shift+1"));
    assign(&mut keymap, "view.photoGrid", None).unwrap();
    assert!(keymap.is_empty());
}

#[test]
fn bad_assignments_are_errors() {
    let mut keymap = Keymap::new();
    assert!(assign(&mut keymap, "no.suchCommand", Some("K")).is_err());
    assert!(assign(&mut keymap, "view.survey", Some("Cmd+Nonsense")).is_err());
    assert!(assign(&mut keymap, "view.survey", Some("Cmd+Q")).is_err());
    assert!(assign(&mut keymap, "view.survey", Some("Cmd+,")).is_err());
    assert!(keymap.is_empty());
}

/// Junk in a hand-edited `ui.json` keymap is ignored (the declared shortcut stays), never a panic.
#[test]
fn junk_keymap_entries_mean_no_shortcut() {
    let mut keymap = Keymap::new();
    keymap.insert("view.survey".into(), "Hyper+☃".into());
    keymap.insert("no.suchCommand".into(), "K".into());
    keymap.insert("view.detail".into(), "Cmd+SuperLeft".into());
    assert_eq!(shortcut_of(&keymap, "view.survey"), Some("N"));
    assert_eq!(shortcut_of(&keymap, "view.detail"), Some("D"));
    assert!(conflicts(&keymap, "view.compare", "N").contains(&"view.survey"));
    assert_eq!(parse("Hyper+K"), None);
}

/// Contextual partners keep sharing their key when one is reassigned.
#[test]
fn contextual_partners_are_not_conflicts() {
    let keymap = Keymap::new();
    assert!(conflicts(&keymap, "photo.reject", "X").is_empty());
}

/// Off macOS Control is Cmd, so a `Ctrl` shortcut and a `Cmd` one can be the same press: no press runs
/// two commands (Ctrl+Shift+H used to show the Histogram and start an HDR merge).
#[cfg(not(target_os = "macos"))]
#[test]
fn no_press_runs_two_commands_where_control_is_cmd() {
    let bound: Vec<_> = bindable().iter().filter_map(|b| Some((b.id, b.default.and_then(parse)?))).collect();
    for (i, (a, (m, k))) in bound.iter().enumerate() {
        let held = m.ctrl || m.command;
        let press = Modifiers { ctrl: held, command: held, ..*m };
        for (b, (m2, k2)) in &bound[i + 1..] {
            let contextual = CONTEXTUAL.iter().any(|(x, y)| (x == a && y == b) || (x == b && y == a));
            assert!(contextual || !key_matches(*k, None, press, *m2, *k2), "{a} and {b} run on the same press");
        }
    }
}

/// There, a key recorded for one command is also taken from the command that has it as `Ctrl`.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_recorded_key_is_taken_from_its_control_spelling() {
    let mut keymap = Keymap::new();
    assert_eq!(shortcut_of(&keymap, "dialog.mergeHdr"), Some("Ctrl+H"));
    assert_eq!(assign(&mut keymap, "view.photoGrid", Some("Cmd+H")).unwrap(), ["dialog.mergeHdr"]);
    assert_eq!(shortcut_of(&keymap, "dialog.mergeHdr"), None);
}

thread_local! {
    /// What a test says the host's OS is (`Some(true)` = a Mac), for this test's thread only: `None` = the build's own.
    pub(super) static MAC_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Run `f` as if on a Mac (or not), whatever the build target.
fn on_os<T>(mac: bool, f: impl FnOnce() -> T) -> T {
    MAC_OVERRIDE.with(|o| o.set(Some(mac)));
    let out = f();
    MAC_OVERRIDE.with(|o| o.set(None));
    out
}

/// A Mac browser runs the web build, where the build target says nothing: there Control and ⌘ are two keys, so
/// Cmd+H does not take the merge dialog's Ctrl+H, and Ctrl+Q is no Quit key.
#[test]
fn control_and_cmd_stay_apart_on_a_mac_whatever_the_build() {
    on_os(true, || {
        let mut keymap = Keymap::new();
        assert_eq!(assign(&mut keymap, "view.photoGrid", Some("Cmd+H")).unwrap(), Vec::<&str>::new());
        assert_eq!(shortcut_of(&keymap, "dialog.mergeHdr"), Some("Ctrl+H"));
        assert!(assign(&mut keymap, "view.survey", Some("Ctrl+Q")).is_ok());
        assert!(assign(&mut keymap, "view.survey", Some("Cmd+Q")).is_err());
        // a keymap saved with Cmd+H keeps the Ctrl+H default
        let saved: Keymap = [("view.photoGrid".to_string(), "Cmd+H".to_string())].into();
        assert_eq!(shortcut_of(&saved, "dialog.mergeHdr"), Some("Ctrl+H"));
    });
    on_os(false, || {
        let mut keymap = Keymap::new();
        assert_eq!(assign(&mut keymap, "view.photoGrid", Some("Cmd+H")).unwrap(), ["dialog.mergeHdr"]);
    });
}

/// Where Control is Cmd, Ctrl+Q and Ctrl+, are the reserved keys too: they can't take Quit's or Settings' key.
#[test]
fn control_spellings_of_the_reserved_keys_are_refused_where_control_is_cmd() {
    on_os(false, || {
        let mut keymap = Keymap::new();
        for sc in ["Ctrl+Q", "Ctrl+,", "Cmd+Q", "Cmd+,"] {
            assert!(assign(&mut keymap, "view.survey", Some(sc)).is_err(), "{sc}");
        }
        assert!(keymap.is_empty());
        assert_eq!(shortcut_of(&keymap, "app.quit"), Some("Cmd+Q"));
    });
}

/// A keymap saved before the reserved keys were refused (or edited by hand) can hold Ctrl+Q or Ctrl+, for another
/// command: where Control is Cmd it is ignored, so Quit and Settings keep their keys and the other command its own.
/// Where Control is its own key it is no reserved key and stays.
#[test]
fn saved_entries_on_the_reserved_keys_are_ignored_where_control_is_cmd() {
    on_os(false, || {
        for (id, key, owner) in
            [("view.survey", "Ctrl+Q", "app.quit"), ("view.survey", "Ctrl+,", "app.settings"), ("view.survey", "Cmd+Q", "app.quit")]
        {
            let keymap: Keymap = [(id.to_string(), key.to_string())].into();
            assert_eq!(shortcut_of(&keymap, owner), find_bindable(owner).unwrap().default, "{key}");
            assert_eq!(shortcut_of(&keymap, id), find_bindable(id).unwrap().default, "{key}");
            assert!(saved_keys(&keymap).next().is_none(), "{key}");
        }
        // the owner's own entry for its key stays
        let own: Keymap = [("app.quit".to_string(), "Ctrl+Q".to_string())].into();
        assert_eq!(shortcut_of(&own, "app.quit"), Some("Ctrl+Q"));
    });
    on_os(true, || {
        let keymap: Keymap = [("view.survey".to_string(), "Ctrl+Q".to_string())].into();
        assert_eq!(shortcut_of(&keymap, "view.survey"), Some("Ctrl+Q"));
        assert_eq!(shortcut_of(&keymap, "app.quit"), Some("Cmd+Q"));
    });
}

/// No key fires two different actions (a UI command may shadow the engine command it wraps).
#[test]
fn no_conflicting_bindings() {
    let mut ui: Vec<((Modifiers, Key), String)> = Vec::new();
    for (id, _, sc, _) in crate::menus::ui_commands() {
        if let Some(k) = sc.and_then(parse) {
            ui.push((k, id.to_string()));
        }
    }
    for (sc, id, _) in ALIASES {
        ui.push((parse(sc).unwrap(), format!("alias {id}")));
    }
    let mut engine: Vec<((Modifiers, Key), &str)> = Vec::new();
    for c in lightcraft_engine::command_specs() {
        if let Some(k) = c.shortcut.and_then(parse) {
            engine.push((k, c.id));
        }
    }
    for (sc, id, _) in ALIASES {
        let k = parse(sc).unwrap();
        assert!(!engine.iter().any(|(k2, _)| *k2 == k), "alias {sc} ({id}) shadows an engine shortcut");
    }
    for (i, (k, a)) in ui.iter().enumerate() {
        for (k2, b) in &ui[i + 1..] {
            let contextual = CONTEXTUAL.iter().any(|(x, y)| (x == a && y == b) || (x == b && y == a));
            assert!(k != k2 || contextual, "{a} and {b} share a key");
        }
    }
    for (i, (k, a)) in engine.iter().enumerate() {
        for (k2, b) in &engine[i + 1..] {
            let contextual = CONTEXTUAL.iter().any(|(x, y)| (x == a && y == b) || (x == b && y == a));
            assert!(k != k2 || contextual, "{a} and {b} share a key");
        }
    }
}
mod issue1771 {
    use super::*;
    use crate::state::{Dialog, ViewMode};
    use lightcraft_catalog::PhotoId;

    fn grid(view: ViewMode) -> crate::headless::Headless {
        let mut h = library();
        h.app.ui.view = view;
        h.app.session.execute("library.select", &json!({"ids": [1, 2, 3], "active": 2})).unwrap();
        for _ in 0..3 {
            h.step();
        }
        h
    }

    #[test]
    fn issue1771_photo_grid_enter_opens_active_preserving_multiselection() {
        opens(ViewMode::PhotoGrid);
    }

    #[test]
    fn issue1771_square_grid_enter_opens_active_preserving_multiselection() {
        opens(ViewMode::SquareGrid);
    }

    fn opens(view: ViewMode) {
        let mut h = grid(view);
        key(&mut h, "Enter", false);
        assert_eq!(h.app.ui.view, ViewMode::Detail, "Enter from {view:?}");
        assert_eq!(h.app.session.active(), Some(PhotoId(2)));
        assert_eq!(h.app.session.selection.ids, vec![PhotoId(1), PhotoId(2), PhotoId(3)]);
        key(&mut h, "Enter", false);
        assert_eq!(h.app.ui.view, ViewMode::Detail, "second Enter remains in Detail");
        assert_eq!(h.app.session.active(), Some(PhotoId(2)));
    }

    #[test]
    fn issue1771_no_selection_and_modifier_chords_do_not_open() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            for modifiers in [json!({"shift":true}), json!({"cmd":true}), json!({"alt":true}), json!({"ctrl":true})] {
                let mut args = modifiers;
                args["key"] = json!("Enter");
                assert_eq!(h.request("ui.key", args, std::time::Duration::from_secs(20))["ok"], true);
                assert_eq!(h.app.ui.view, view);
            }
            h.app.session.selection = Default::default();
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, view);
            assert!(h.app.session.selection.ids.is_empty());
            assert_eq!(h.app.session.active(), None);
        }
    }

    #[test]
    fn issue1771_search_dialog_and_shortcut_recording_keep_enter() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            assert_eq!(h.request("ui.clickWidget", json!({"id":"field:search"}), std::time::Duration::from_secs(20))["ok"], true);
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, view, "focused search");
            h.app.run("app.shortcuts", json!({})).unwrap();
            h.step();
            h.step();
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, view, "shortcut dialog");
            assert!(matches!(h.app.ui.dialog, Some(Dialog::Shortcuts)));
            h.app.recording_shortcut = Some("view.survey".into());
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, view, "recording owns Enter");
            assert_eq!(super::super::shortcut_of(&h.app.ui.settings.keymap, "view.survey"), Some("Enter"));
        }
    }

    #[test]
    fn issue1771_custom_binding_and_native_menu_keep_enter() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            h.app.run("app.setShortcut", json!({"id":"view.survey", "shortcut":"Enter"})).unwrap();
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, ViewMode::Survey, "custom binding wins");
            assert_eq!(h.app.session.active(), Some(PhotoId(2)));
            assert_eq!(h.app.session.selection.ids.len(), 3);
            let mut h = grid(view);
            h.app.native_shortcuts.insert("Enter".into());
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, view, "native menu owns Enter");
        }
    }

    #[test]
    fn issue1771_popup_keeps_enter() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| {
                    let ctx = ui.ctx();
                    egui::Popup::open_id(ctx, egui::Id::unique("issue1771-menu"));
                    assert!(egui::Popup::is_any_open(ctx));
                    super::super::handle(&mut h.app, ctx);
                },
            );
            output.textures_delta.clear();
            assert_eq!(h.app.ui.view, view);
        }
    }

    #[test]
    fn issue1771_detail_enter_keeps_active_and_multiselection() {
        let mut h = grid(ViewMode::Detail);
        key(&mut h, "Enter", false);
        assert_eq!(h.app.ui.view, ViewMode::Detail);
        assert_eq!(h.app.session.active(), Some(PhotoId(2)));
        assert_eq!(h.app.session.selection.ids, vec![PhotoId(1), PhotoId(2), PhotoId(3)]);
    }

    #[test]
    fn issue1771_open_file_menu_keeps_enter() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            assert_eq!(h.request("ui.clickWidget", json!({"id":"menu:File"}), std::time::Duration::from_secs(20))["ok"], true);
            h.step();
            assert!(craft::ui::menu::bar::is_open(&h.view.ctx), "File menu open before Enter");
            key(&mut h, "Enter", false);
            assert_eq!(h.app.ui.view, view);
            assert_eq!(h.app.session.active(), Some(PhotoId(2)));
            assert_eq!(h.app.session.selection.ids.len(), 3);
        }
    }

    #[test]
    fn issue1771_repeat_event_opens_once_and_detail_keeps_selection() {
        let mut h = grid(ViewMode::PhotoGrid);
        h.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: true, modifiers: egui::Modifiers::NONE });
        h.step();
        h.step();
        assert_eq!(h.app.ui.view, ViewMode::Detail);
        assert_eq!(h.app.session.active(), Some(PhotoId(2)));
        assert_eq!(h.app.session.selection.ids.len(), 3);
        h.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: true, modifiers: egui::Modifiers::NONE });
        h.step();
        h.step();
        assert_eq!(h.app.ui.view, ViewMode::Detail);
        assert_eq!(h.app.session.selection.ids.len(), 3);
    }
}

/// Detail with the Crop panel open (the only view that shows it as a tool: `tool_panel`) and Auto Advance on, photo 1
/// active and photo 2 selected too.
fn detail_with_crop_open() -> crate::headless::Headless {
    let mut h = library();
    h.app.session.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.ui.right = crate::state::RightPanel::Crop;
    h.app.ui.auto_advance = true;
    h
}

/// With the Crop panel open P and U are still the culling keys: they flag the active photo and Auto Advance moves on
/// once. (They skipped `cull`, so the plain command ran and the photo stayed.)
#[test]
fn pick_and_unflag_with_crop_open_auto_advance_once() {
    use lightcraft_catalog::{Flag, PhotoId};
    for (k, start, end) in [("P", "none", Flag::Pick), ("U", "pick", Flag::None)] {
        let mut h = detail_with_crop_open();
        h.app.session.execute("photo.flag", &json!({"flag": start})).unwrap();
        key(&mut h, k, false);
        assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, end, "{k}: the active photo");
        assert_eq!(h.app.session.active(), Some(PhotoId(2)), "{k}: Auto Advance moves on once");
        assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop, "{k}: Crop stays open");
    }
}

/// With Auto Advance off, P and U with the Crop panel open flag the active photo and stay on it.
#[test]
fn pick_and_unflag_with_crop_open_without_auto_advance_stay() {
    use lightcraft_catalog::{Flag, PhotoId};
    for (k, start, end) in [("P", "none", Flag::Pick), ("U", "pick", Flag::None)] {
        let mut h = detail_with_crop_open();
        h.app.ui.auto_advance = false;
        h.app.session.execute("photo.flag", &json!({"flag": start})).unwrap();
        key(&mut h, k, false);
        assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().flag, end, "{k}: the active photo");
        assert_eq!(h.app.session.active(), Some(PhotoId(1)), "{k}: no advance");
        assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop, "{k}: Crop stays open");
    }
}

/// X with the Crop panel open stays Swap Crop Aspect (#1866): it never rejects, and being no culling key it never
/// advances either.
#[test]
fn reject_key_with_crop_open_is_not_a_culling_key() {
    use lightcraft_catalog::{Flag, PhotoId};
    let mut h = detail_with_crop_open();
    let active = h.app.session.active();
    key(&mut h, "X", false);
    for id in [1, 2] {
        assert_eq!(h.app.session.catalog.photo(PhotoId(id)).unwrap().flag, Flag::None, "photo {id} stays unflagged");
    }
    assert_eq!(h.app.session.active(), active, "no Auto Advance");
}

/// Space in the library grid opens the active photo in Detail, as in Lightroom Classic (issue #4417).
mod issue4417 {
    use super::*;
    use crate::state::{ViewMode, Zoom};
    use lightcraft_catalog::PhotoId;

    fn grid(view: ViewMode) -> crate::headless::Headless {
        let mut h = library();
        h.app.ui.view = view;
        h.app.session.execute("library.select", &json!({"ids": [1, 2, 3], "active": 2})).unwrap();
        for _ in 0..3 {
            h.step();
        }
        h
    }

    /// Given a grid with a multi-selection and the zoom left at 200 %, when Space is pressed, then the active photo
    /// opens in Detail at Fit with the selection kept; a second Space there toggles the zoom, as before, and stays in
    /// Detail.
    #[test]
    fn space_in_the_grid_opens_the_active_photo_then_toggles_the_zoom() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            // left zoomed in from an earlier visit to Detail
            h.app.ui.zoom = Zoom::Percent(200.0);
            key(&mut h, "Space", false);
            assert_eq!(h.app.ui.view, ViewMode::Detail, "Space from {view:?}");
            assert_eq!(h.app.session.active(), Some(PhotoId(2)));
            assert_eq!(h.app.session.selection.ids, vec![PhotoId(1), PhotoId(2), PhotoId(3)]);
            assert_eq!(h.app.ui.zoom, Zoom::Fit, "opens fitted to the window");
            key(&mut h, "Space", false);
            assert_eq!(h.app.ui.view, ViewMode::Detail, "second Space stays in Detail");
            assert_ne!(h.app.ui.zoom, Zoom::Fit, "and toggles the zoom");
        }
    }

    /// Given a grid with nothing selected, when Space is pressed, then the grid stays and the zoom is unchanged.
    #[test]
    fn space_in_the_grid_without_a_photo_does_nothing() {
        for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
            let mut h = grid(view);
            h.app.session.selection = Default::default();
            let zoom = h.app.ui.zoom;
            key(&mut h, "Space", false);
            assert_eq!(h.app.ui.view, view);
            assert_eq!(h.app.ui.zoom, zoom, "the zoom a photo opens at later is left alone");
        }
    }
}

/// The keyword-set slots are bound to Alt+1..9, so off macOS the UI names Alt, never the Mac Option glyph.
#[test]
fn keyword_set_key_names_the_key_the_platform_uses() {
    let other = super::keyword_set_key(1, false);
    assert!(other.contains("Alt") && !other.contains('⌥'), "{other}");
    let mac = super::keyword_set_key(1, true);
    assert!(mac.contains('⌥') && !mac.contains("Alt"), "{mac}");
    assert_ne!(super::keyword_set_key(1, false), super::keyword_set_key(9, false));
}
