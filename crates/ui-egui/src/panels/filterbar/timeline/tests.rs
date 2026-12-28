use crate::headless::Headless;
use crate::tests_fixtures::SyntheticLibrary;
use lightcraft_catalog::Op;
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn click(h: &mut Headless, widget: &str) {
    let response = h.request("ui.clickWidget", json!({"id":widget}), T);
    assert_eq!(response["ok"], true, "{response}");
    h.step();
    h.step();
}

#[test]
fn timeline_restarts_for_a_new_filter_or_folder_with_identical_photos() {
    let library = SyntheticLibrary::with_photos("timeline-source", 26);
    let mut app = library.app();
    let ids = app.session.visible_cloned();
    for (i, &id) in ids.iter().enumerate() {
        app.session.catalog.apply(Op::SetRating { id, rating: 3 }).unwrap();
        app.session.catalog.apply(Op::SetCaptured { id, captured: Some(format!("2024-01-{:02}T08:30:00", i + 1)) }).unwrap();
    }
    let folder = library.paths()[0].parent().unwrap();
    app.run("library.source", json!({"kind":"libraryFolder", "path":folder.parent().unwrap()})).unwrap();
    let mut h = Headless::new(app, [1500.0, 900.0], 1.0);
    h.app.run("view.timeline", json!({"by":"day"})).unwrap();
    h.step();
    h.step();
    let shown = |h: &Headless, name: &str| h.app.widgets.iter().any(|(id, _)| id == name);
    for (command, params) in
        [("library.source", json!({"kind":"libraryFolder","path":folder})), ("library.filter", json!({"rating":1,"ratingOp":"atLeast"}))]
    {
        let before = h.app.session.visible_cloned();
        assert_eq!(before.len(), ids.len());
        click(&mut h, "button:timelineNext");
        let bar = h.app.widgets.iter().find(|(id, _)| id.starts_with("timeline:")).unwrap().0.clone();
        let r = h.request("ui.clickWidget", json!({"id":bar,"shift":true}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        assert!(shown(&h, "button:timelineCancel"));
        h.app.run(command, params).unwrap();
        h.step();
        h.step();
        assert_eq!(h.app.session.visible(), before);
        assert!(!shown(&h, "button:timelineCancel"), "{command} must discard the old range start");
        assert!(shown(&h, "timeline:2024-01-01"), "{command} must return to the first page");
    }
}

#[test]
fn opening_the_timeline_from_full_screen_preview_reveals_the_chart() {
    let library = SyntheticLibrary::new("timeline-preview");
    let mut h = Headless::new(library.app(), [1200.0, 800.0], 1.0);
    h.app.run("view.fullScreenPreview", json!({})).unwrap();
    h.step();
    assert!(h.app.ui.fullscreen);
    h.app.run("view.timeline", json!({"on":true})).unwrap();
    h.step();
    h.step();
    assert!(h.app.widgets.iter().any(|(id, _)| id.starts_with("timeline:")));
}

#[test]
fn a_headless_snapshot_waits_for_the_visible_timeline_to_finish_counting() {
    use lightcraft_catalog::{Photo, Source};
    let library = SyntheticLibrary::new("timeline-settle");
    let mut app = library.app();
    let source = Source::File { path: library.paths()[0].to_string_lossy().into_owned() };
    // More slices than the harness's quiet frames, even with multiple layout passes.
    // All share one generated file.
    for _ in 0..super::SLICE * 45 {
        let id = app.session.catalog.alloc_photo_id();
        let mut photo = Photo::new(id, source.clone(), "a.png", "PNG", 64, 48, "");
        photo.captured = Some("2025-03-10".into());
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.settle(T));
    h.app.run("view.timeline", json!({"on":true})).unwrap();
    h.step();
    assert!(!h.app.widgets.iter().any(|(id, _)| id.starts_with("timeline:")));
    h.app.run("view.filterBar", json!({})).unwrap();
    assert!(h.settle(T), "a hidden chart should not hold the snapshot open");
    h.app.run("view.filterBar", json!({})).unwrap();
    assert!(h.settle(T));
    assert!(h.app.widgets.iter().any(|(id, _)| id == "timeline:2025"));
}

#[test]
fn timeline_keeps_the_start_of_a_range_when_paging_to_another_month() {
    let library = SyntheticLibrary::with_photos("timeline-pages", 26);
    let mut app = library.app();
    let ids = app.session.visible_cloned();
    for (i, &id) in ids.iter().enumerate() {
        let month = if i < ids.len() / 2 { "01" } else { "02" };
        let date = format!("2024-{month}-{:02}T00:00:00", i + 1);
        app.session.catalog.apply(Op::SetCaptured { id, captured: Some(date) }).unwrap();
    }
    let mut h = Headless::new(app, [1500.0, 900.0], 1.0);
    h.app.run("view.timeline", json!({"by":"day"})).unwrap();
    h.step();
    h.step();
    let last = "timeline:2024-02-26";
    let shown = |h: &Headless, name: &str| h.app.widgets.iter().any(|(id, _)| id == name);
    assert!(!shown(&h, last));
    let r = h.request("ui.clickWidget", json!({"id":"timeline:2024-01-02","shift":true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    for _ in 0..ids.len() {
        if shown(&h, last) {
            break;
        }
        click(&mut h, "button:timelineNext");
        assert!(shown(&h, "button:timelineCancel"));
    }
    click(&mut h, last);
    assert_eq!(h.app.session.filter.date_from.as_deref(), Some("2024-01-02"));
    assert_eq!(h.app.session.filter.date_to.as_deref(), Some("2024-02-26"));
    assert_eq!(h.app.session.visible().len(), ids.len() - 1);
}

#[test]
fn timeline_keeps_months_for_a_range_of_months_and_survives_an_edit_of_another_aspect() {
    let library = SyntheticLibrary::with_photos("timeline-range-level", 5);
    let mut app = library.app();
    let ids = app.session.visible_cloned();
    for (i, &id) in ids.iter().enumerate() {
        app.session.catalog.apply(Op::SetCaptured { id, captured: Some(format!("2024-{:02}-10T08:30:00", i + 1)) }).unwrap();
    }
    let mut h = Headless::new(app, [1500.0, 900.0], 1.0);
    h.app.run("view.timeline", json!({"on":true})).unwrap();
    h.step();
    h.step();
    let shown = |h: &Headless, name: &str| h.app.widgets.iter().any(|(id, _)| id == name);
    click(&mut h, "timeline:2024");
    assert!(shown(&h, "timeline:2024-02"));
    let r = h.request("ui.clickWidget", json!({"id":"timeline:2024-02","shift":true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.app.session.catalog.apply(Op::SetRating { id: ids[0], rating: 3 }).unwrap();
    h.step();
    h.step();
    assert!(shown(&h, "button:timelineCancel"), "a rating edit keeps the chosen start");
    click(&mut h, "timeline:2024-04");
    assert_eq!(h.app.session.filter.date_from.as_deref(), Some("2024-02"));
    assert_eq!(h.app.session.filter.date_to.as_deref(), Some("2024-04"));
    assert!(shown(&h, "timeline:2024-03"), "the months of the range stay on the chart");
    assert!(!shown(&h, "timeline:2024"), "the chart does not fall back to one year bar");
}

#[test]
fn timeline_shows_the_whole_range_chosen_from_a_later_page() {
    let library = SyntheticLibrary::with_photos("timeline-range-page", 26);
    let mut app = library.app();
    let ids = app.session.visible_cloned();
    for (i, &id) in ids.iter().enumerate() {
        app.session.catalog.apply(Op::SetCaptured { id, captured: Some(format!("2024-01-{:02}T08:30:00", i + 1)) }).unwrap();
    }
    let mut h = Headless::new(app, [1500.0, 900.0], 1.0);
    h.app.run("view.timeline", json!({"by":"day"})).unwrap();
    h.step();
    h.step();
    let bars = |h: &Headless| {
        let mut keys: Vec<String> = h.app.widgets.iter().filter_map(|(id, _)| id.strip_prefix("timeline:")).map(str::to_owned).collect();
        keys.sort();
        keys
    };
    assert!(bars(&h).len() < ids.len(), "the days do not fit one page");
    click(&mut h, "button:timelineNext");
    let page = bars(&h);
    assert!(page.len() >= 4, "{page:?}");
    let r = h.request("ui.clickWidget", json!({"id":format!("timeline:{}", page[1]),"shift":true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    click(&mut h, &format!("timeline:{}", page[3]));
    assert_eq!(h.app.session.filter.date_from.as_deref(), Some(page[1].as_str()));
    assert_eq!(bars(&h), page[1..=3], "every bar of the range shows, from the first page");
}

#[test]
fn timeline_filters_the_grid_by_range_then_drills_from_year_to_day() {
    let library = SyntheticLibrary::with_photos("timeline-grid", 5);
    let mut app = library.app();
    let ids = app.session.visible_cloned();
    for (id, day) in ids.into_iter().zip(["2022-05-01", "2023-08-03", "2024-02-29", "2024-03-01", "2025-01-01"]) {
        app.session.catalog.apply(Op::SetCaptured { id, captured: Some(format!("{day}T08:30:00")) }).unwrap();
    }
    let mut h = Headless::new(app, [1500.0, 900.0], 1.0);
    h.view.ctx.enable_accesskit();
    h.app.run("view.timeline", json!({"on":true})).unwrap();
    h.step();
    h.step();
    let tree = h.view.accesskit.as_ref().unwrap();
    assert!(tree.nodes.iter().any(|(_, node)| node.role() == egui::accesskit::Role::Button && node.label().is_some_and(|s| s.starts_with("2024,"))));
    let center = |key: &str| h.app.widgets.iter().find(|(id, _)| id == key).unwrap().1.center();
    let (a, b) = (center("timeline:2024"), center("timeline:2023"));
    let r = h.request("ui.drag", json!({"x":a.x,"y":a.y,"toX":b.x,"toY":b.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.session.visible().len(), 3, "a backwards drag includes both ends");
    click(&mut h, "timeline:2024");
    assert_eq!(h.app.session.visible().len(), 2);
    click(&mut h, "timeline:2024-02");
    click(&mut h, "timeline:2024-02-29");
    assert_eq!(h.app.session.filter.date.as_deref(), Some("2024-02-29"));
    assert_eq!(h.app.session.visible().len(), 1);
    click(&mut h, "button:timelineAll");
    assert_eq!(h.app.session.visible().len(), 5);
    // The same inclusive range is available without a pointer drag.
    use craft::ui::runtime::focus::{self, FocusTarget};
    let target = |h: &Headless, name: &str| h.app.widget_hits.iter().find(|(id, _)| id == name).unwrap().1.id;
    assert!(focus::request(&h.view.ctx, FocusTarget::Id(target(&h, "timeline:2022"))));
    h.step();
    let key = |h: &mut Headless, key: &str, shift: bool| {
        let r = h.request("ui.key", json!({"key":key,"shift":shift}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
    };
    key(&mut h, "Enter", true);
    assert!(h.app.widgets.iter().any(|(id, _)| id == "button:timelineCancel"), "the first activation chooses a start");
    key(&mut h, "Tab", false);
    assert_eq!(focus::focused_rec(&h.view.ctx).map(|f| f.stop.id), Some(target(&h, "timeline:2023")));
    key(&mut h, "Enter", false);
    assert_eq!(h.app.session.visible().len(), 2);
    assert_eq!(h.app.session.filter.date_from.as_deref(), Some("2022"));
    assert_eq!(h.app.session.filter.date_to.as_deref(), Some("2023"));
    click(&mut h, "filter:timeline");
    assert!(h.app.ui.timeline.is_none() && h.app.ui.filter_bar);
}
