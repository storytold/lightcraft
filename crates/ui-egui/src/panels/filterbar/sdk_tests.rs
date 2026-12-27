//! SDK-only locator contract; portable physical-input tests stay in `tests.rs`.
use super::tests::{ask, fixture, fixture_in, visible};
use serde_json::json;

#[test]
fn filter_kind_sdk_row_locator_is_unique_and_clicks_real_raw_row() {
    let mut h = fixture(1900.0);
    ask(&mut h, "ui.clickWidget", json!({"id": "dropdown:filter-kind"}));
    for value in ["all", "image", "raw", "video", "hdr", "panorama", "hdrPanorama"] {
        let id = format!("filter:kind-{value}");
        assert_eq!(h.app.widgets.iter().filter(|(name, _)| name == &id).count(), 1, "one real-pass locator for {id}");
        assert_eq!(h.app.widget_hits.iter().filter(|(name, _)| name == &id).count(), 1, "one actual input owner for {id}");
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "filter:kind-raw"}));
    assert_eq!(visible(&mut h), vec![102]);
    assert_eq!(h.app.session.filter.kind, Some(lightcraft_catalog::MediaKind::Raw));
}

/// The painted text of an open menu's row, clicked as a person would.
fn click_painted(h: &mut crate::headless::Headless, text: &str) {
    let pos = h
        .view
        .painted_shapes()
        .iter()
        .rev()
        .find_map(|shape| match shape {
            egui::Shape::Text(shape) if shape.galley.job.text == text => Some(shape.pos + shape.galley.rect.center().to_vec2()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("visible row {text:?} not painted"));
    ask(h, "ui.click", json!({"x": pos.x, "y": pos.y}));
}

/// The film stock picker appears once a photo holds a film stock, lists it, and filters the grid to the photos with it.
#[test]
fn the_film_stock_picker_lists_the_library_s_stocks_and_filters() {
    let mut h = fixture(1900.0);
    assert!(!h.app.widgets.iter().any(|(name, _)| name == "dropdown:filter-filmStock"), "no film stock in the library yet");
    ask(&mut h, "engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [102], "filmStock": "Portra 400"}}));
    ask(&mut h, "ui.clickWidget", json!({"id": "dropdown:filter-filmStock"}));
    click_painted(&mut h, "Portra 400");
    assert_eq!(visible(&mut h), vec![102]);
    assert_eq!(h.app.session.filter.film_stock.as_deref(), Some("Portra 400"));
}

/// The Info panel's film menus offer the stocks the library holds and set the chosen one on the photo shown.
#[test]
fn the_info_panel_offers_a_library_film_stock() {
    // tall enough for the Film group, which follows the location fields
    let mut h = fixture_in([1900.0, 1800.0]);
    ask(&mut h, "engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [102], "filmStock": "Portra 400"}}));
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [101]}}));
    ask(&mut h, "ui.set", json!({"view": "detail", "right": "info"}));
    h.settle(std::time::Duration::from_secs(5));
    ask(&mut h, "ui.clickWidget", json!({"id": "dropdown:info-filmStock"}));
    click_painted(&mut h, "Portra 400");
    h.settle(std::time::Duration::from_secs(5));
    let film = |id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.film_stock.clone();
    assert_eq!((film(101), film(103)), ("Portra 400".to_string(), String::new()), "only the photo shown");
    // the change is away from the focus: it is announced through the toast's polite live region
    let ctx = h.view.ctx.clone();
    ctx.enable_accesskit();
    h.step();
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    assert!(
        tree.nodes.iter().any(|(_, n)| n.value() == Some("Film stock set to Portra 400") && n.live() == Some(egui::accesskit::Live::Polite)),
        "announced"
    );
}

/// With selected photos whose film stocks differ, the field says Mixed, so the library menu marks no row as the shown
/// value, and a row picked goes to every selected photo.
#[test]
fn the_info_panel_library_menu_marks_no_stock_while_the_selection_differs() {
    // tall enough for the Film group, which follows the location fields
    let mut h = fixture_in([1900.0, 1800.0]);
    ask(&mut h, "engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [101], "filmStock": "Kodak Gold 200"}}));
    ask(&mut h, "engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [102], "filmStock": "Portra 400"}}));
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [101, 102]}}));
    h.app.ui.settings.info_selected_photos = true;
    ask(&mut h, "ui.set", json!({"view": "detail", "right": "info"}));
    h.settle(std::time::Duration::from_secs(5));
    ask(&mut h, "ui.clickWidget", json!({"id": "dropdown:info-filmStock"}));
    h.step();
    let ctx = h.view.ctx.clone();
    ctx.enable_accesskit();
    h.step();
    let checked = |h: &crate::headless::Headless| {
        let tree = h.view.accesskit.as_ref().expect("accessibility tree");
        let rows: Vec<_> = tree.nodes.iter().filter(|(_, n)| matches!(n.label(), Some("Kodak Gold 200" | "Portra 400"))).collect();
        assert_eq!(rows.len(), 2, "both stocks are rows");
        rows.iter().filter(|(_, n)| n.toggled() == Some(egui::accesskit::Toggled::True)).count()
    };
    assert_eq!(checked(&h), 0, "the active photo's stock is not the selection's");
    click_painted(&mut h, "Portra 400");
    h.settle(std::time::Duration::from_secs(5));
    let film = |id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.film_stock.clone();
    assert_eq!((film(101), film(102)), ("Portra 400".to_string(), "Portra 400".to_string()));
}

/// The bar's buttons end inside it with the film pickers shown, also in the narrowest window that takes the one-row layout.
#[test]
fn film_pickers_leave_the_save_clear_and_presets_buttons_inside_the_bar() {
    let bar_width = |h: &crate::headless::Headless| h.app.widgets.iter().find(|(name, _)| name == "filterbar").map(|(_, r)| r.width());
    let beside = 1900.0 - bar_width(&fixture(1900.0)).expect("the bar");
    for width in [1300.0, 1500.0, 1600.0, 1700.0, 1800.0, 1900.0, 2000.0, 2200.0, super::WIDE + beside + 1.0] {
        let mut h = fixture(width);
        for (field, value) in [("filmStock", "Portra 400"), ("filmCamera", "Nikon F3"), ("filmLens", "Nikkor 50mm f/1.4")] {
            ask(&mut h, "engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [102], field: value}}));
        }
        h.step();
        let rect = |h: &crate::headless::Headless, id: &str| h.app.widgets.iter().find(|(name, _)| name == id).map(|(_, r)| *r);
        let bar = rect(&h, "filterbar").expect("the bar");
        for id in ["button:filterSave", "button:filterClear", "button:filterPresets"] {
            let button = rect(&h, id).unwrap_or_else(|| panic!("{id} is drawn at {width}"));
            assert!(button.right() <= bar.right(), "{id} ends at {} inside the bar ({}) in a {width}-point window", button.right(), bar.right());
        }
    }
}
