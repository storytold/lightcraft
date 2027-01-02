//! The Settings dialog keeps its size while its filter is typed in (#7444): the shell gives the dialog
//! an explicit size on a resizable fit, so the measured content no longer sizes it and what the filter
//! finds — a different width and height every keystroke — cannot resize it. The body is sized to the room
//! the dialog actually has, so once the filter is cleared the filter field and the tab bar still lay out
//! inside the window, not at the width a long match once needed.
use egui::vec2;
use egui_kittest::{Harness, kittest::Queryable};
use lightcraft_ui_egui::{LightcraftApp, Services};

fn harness() -> Harness<'static, LightcraftApp> {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.headless_host = true;
    // The framework runtime is installed before the first pass, as the app's host does.
    let mut builder = Harness::builder()
        .with_size(vec2(1500.0, 950.0))
        .with_context_setup(|ctx| LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()).install_framework(ctx));
    if lightcraft_engine::CRAFT_FONTS.is_empty() {
        builder = builder.allow_missing_glyphs();
    }
    let mut h = builder.build_ui_state(
        |ui, app: &mut LightcraftApp| {
            app.logic(&ui.ctx().clone());
            app.ui(ui);
        },
        app,
    );
    h.run_steps(10);
    h
}

/// The rect the open dialog registered as its window in the last completed frame.
fn dialog_window(h: &Harness<'_, LightcraftApp>) -> egui::Rect {
    h.state().widgets.iter().find(|(id, _)| id == "dialog:window").map(|(_, rect)| *rect).expect("the open dialog registers its window")
}

/// The dialog's size before and after typing in the filter, which must not change it.
fn assert_same_size(before: egui::Rect, after: egui::Rect, what: &str) {
    assert!((after.size() - before.size()).length() <= 0.5, "{what} resized the dialog from {:?} to {:?}", before.size(), after.size());
}

/// The filter field and the tab buttons — drawn above the page's own scroll, so always visible — stay
/// inside the dialog's window: what the filter finds may clip at the window's edge, the controls may not
/// (#7444: a long match must not leave the body laid out at the width it needed once the filter is cleared).
fn assert_controls_inside(h: &Harness<'_, LightcraftApp>, what: &str) {
    let window = dialog_window(h);
    let mut checked = 0;
    for (id, rect) in &h.state().widgets {
        if id == "field:settingsFilter" || id.starts_with("button:settingsTab-") {
            checked += 1;
            assert!(
                rect.min.x >= window.min.x - 0.5
                    && rect.max.x <= window.max.x + 0.5
                    && rect.min.y >= window.min.y - 0.5
                    && rect.max.y <= window.max.y + 0.5,
                "{what}: {id} at {rect:?} escapes the dialog window {window:?}"
            );
        }
    }
    assert!(checked > 0, "{what}: no filter field or tab button is registered");
}

#[test]
fn typing_in_the_filter_does_not_resize_the_dialog() {
    let mut h = harness();
    h.state_mut().run("app.settings", serde_json::json!({ "tab": "general" })).expect("Settings opens");
    h.run_steps(8);
    let before = dialog_window(&h);
    // "portable" is found in one section of one tab only, and the text that matches it is a long sentence
    // the result row draws on one line: content-driven sizing would widen the dialog to it (#7444).
    h.get_by_label("Filter settings").click();
    h.run_steps(2);
    h.get_by_label("Filter settings").type_text("portable");
    h.run_steps(8);
    assert!(h.state().widgets.iter().any(|(id, _)| id.starts_with("settingsFound:")), "the filter lists what it found");
    assert_same_size(before, dialog_window(&h), "typing in the filter");
    // While the long match is listed, only it may clip: the filter field and the tab bar keep their layout.
    assert_controls_inside(&h, "the long match listed");
    // A filter that finds nothing changes the content just as much, and the size no more.
    h.get_by_label("Filter settings").type_text("zqx");
    h.run_steps(8);
    assert_same_size(before, dialog_window(&h), "a filter that finds nothing");
    // Escape empties the filter (the Settings window takes the key, so the dialog stays open). Clearing it
    // must not leave the body laid out at the width the long match needed: the controls stay inside.
    h.key_press(egui::Key::Escape);
    h.run_steps(8);
    assert!(!h.state().widgets.iter().any(|(id, _)| id.starts_with("settingsFound:")), "Escape empties the filter, so nothing is listed");
    // (the page is registered only where a tab's own content is drawn, not where what the filter found is)
    assert!(h.state().widgets.iter().any(|(id, _)| id == "settings:page"), "Escape restores the tab's page");
    assert_controls_inside(&h, "the filter cleared");
}

/// A size the user dragged to is kept, and fitted to the window while it is smaller than that: the controls
/// stay inside a shrunk app window, and the dragged size comes back when the room does.
#[test]
fn a_dragged_size_is_fitted_to_a_smaller_window_and_restored() {
    let mut h = harness();
    h.state_mut().run("app.settings", serde_json::json!({ "tab": "general" })).expect("Settings opens");
    h.run_steps(8);
    let opened = dialog_window(&h);
    // Drag the bottom right corner outwards, as the user does.
    let grip = opened.max - vec2(2.0, 2.0);
    let to = grip + vec2(120.0, 60.0);
    h.event(egui::Event::PointerMoved(grip));
    h.run_steps(2);
    h.event(egui::Event::PointerButton { pos: grip, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    h.event(egui::Event::PointerMoved(to));
    h.run_steps(2);
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(8);
    let dragged = dialog_window(&h);
    assert!(
        dragged.width() > opened.width() + 50.0 && dragged.height() > opened.height() + 20.0,
        "the drag resized Settings from {opened:?} to {dragged:?}"
    );
    // The same session: the app window shrinks below the dragged size.
    let small = vec2(dragged.width() - 150.0, dragged.height() - 100.0);
    h.set_size(small);
    h.run_steps(10);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, small);
    let fitted = dialog_window(&h);
    assert!(screen.contains_rect(fitted), "Settings {fitted:?} runs off the shrunk window {screen:?}");
    assert_controls_inside(&h, "the window shrunk");
    // And when the room returns, so does the size the user dragged to.
    h.set_size(vec2(1500.0, 950.0));
    h.run_steps(10);
    assert_same_size(dragged, dialog_window(&h), "the room returning");
    assert_controls_inside(&h, "the room returned");
}
