//! What a screen reader (and Voice Control) is told about the photo grid's date headers: the name
//! holds the text the header shows, so "click Sunday" finds it and VoiceOver reads what a sighted
//! person reads.
use egui::accesskit::Role;
use egui::vec2;
use egui_kittest::{Harness, kittest::NodeT};
use lightcraft_catalog::GroupBy;
use lightcraft_ui_egui::{
    LightcraftApp, Services,
    state::{RightPanel, ViewMode},
};

fn grid(group: GroupBy) -> Harness<'static, LightcraftApp> {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.session.sort.group = group;
    app.ui.left_panel = false;
    app.ui.view = ViewMode::PhotoGrid;
    app.ui.right = RightPanel::None;
    let mut h = Harness::builder().with_size(vec2(1500.0, 950.0)).build_ui_state(
        |ui, app: &mut LightcraftApp| {
            app.logic(&ui.ctx().clone());
            app.ui(ui);
        },
        app,
    );
    h.run_steps(10);
    h
}

#[test]
fn a_date_header_is_named_with_the_text_it_shows() {
    // the demo library's newest day, and its newest month (its days hold one photo each, so Automatic
    // folds them): as the header paints it, its date, then its count
    for (group, key, count) in [(GroupBy::Day, "2026-09-20", "1 photo"), (GroupBy::Auto, "2026-09", "3 photos")] {
        let h = grid(group);
        let buttons: Vec<String> =
            h.root().children_recursive().filter(|n| n.accesskit_node().role() == Role::Button).filter_map(|n| n.accesskit_node().label()).collect();
        let shown = lightcraft_ui_egui::i18n::date_group_label(key, false);
        let header = buttons.iter().find(|name| name.contains(&shown));
        let header = header.unwrap_or_else(|| panic!("a header named with {shown:?}: {buttons:?}"));
        assert!(header.contains(count), "and its count: {header:?}");
        assert!(!buttons.iter().any(|name| name == key), "the bare key is not a name: {buttons:?}");
    }
}

/// Grouped by folder, a header is named with the folder's own name and its count.
#[test]
fn a_folder_header_is_named_with_its_folder() {
    let mut h = grid(GroupBy::Day);
    let ids = h.state_mut().session.visible_cloned();
    for (id, folder) in [(ids[0], "2026/Fair"), (ids[1], "2026/Picnic"), (ids[2], "2026/Fair")] {
        let path = format!("/photos/{folder}/{}.jpg", id.0);
        let relink = lightcraft_catalog::Op::Relink {
            id,
            file_name: format!("{}.jpg", id.0),
            source: lightcraft_catalog::Source::File { path },
            format: None,
            kind: None,
        };
        h.state_mut().session.catalog.apply(relink).unwrap();
    }
    h.state_mut().session.sort.group = GroupBy::Folder;
    h.run_steps(10);
    let buttons: Vec<String> =
        h.root().children_recursive().filter(|n| n.accesskit_node().role() == Role::Button).filter_map(|n| n.accesskit_node().label()).collect();
    for (folder, count) in [("Fair", "2 photos"), ("Picnic", "1 photo")] {
        assert!(buttons.iter().any(|b| b.contains(folder) && b.contains(count)), "{folder}, {count}: {buttons:?}");
    }
}
