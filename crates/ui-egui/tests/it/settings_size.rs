//! The Settings dialog keeps its size while its filter is typed in (#7444): the shell gives the dialog
//! an explicit size on a resizable fit, so the measured content no longer sizes it and what the filter
//! finds — a different width and height every keystroke — cannot resize it.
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
    // A filter that finds nothing changes the content just as much, and the size no more.
    h.get_by_label("Filter settings").type_text("zqx");
    h.run_steps(8);
    assert_same_size(before, dialog_window(&h), "a filter that finds nothing");
}
