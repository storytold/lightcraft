//! SDK-only locator contract; portable physical-input tests stay in `tests.rs`.
use super::tests::{ask, fixture, visible};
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
    let mut h = fixture(1900.0);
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
