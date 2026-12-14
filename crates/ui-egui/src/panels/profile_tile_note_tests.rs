//! What a profile tile says about an imported profile: the note is part of the tile's accessible description (not only
//! its hover text), and the warning mark is shown only for a profile that loses something.
use serde_json::json;

use super::*;

#[test]
fn only_a_profile_that_loses_something_is_marked() {
    for state in ["notSupported", "missing", "unreadable"] {
        let n = profile_tile_note(&json!({"id": "lut:a", "colorTable": state, "tableError": "why"})).unwrap();
        assert!(n.warns, "{state} loses its table: marked");
    }
    let assumed = profile_tile_note(&json!({"id": "lut:a", "colorTable": "supported", "curveAssumed": true})).unwrap();
    assert!(!assumed.warns, "a table applied with an assumed curve is noted, not marked");
    let camera = profile_tile_note(&json!({"id": "lut:a", "cameraModel": "Test Cam X1"})).unwrap();
    assert!(!camera.warns, "a profile made for one camera is noted, not marked");
    assert!(profile_tile_note(&json!({"id": "lut:a", "colorTable": "supported"})).is_none());
}

#[test]
fn the_note_is_in_the_tiles_accessible_description() {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    ctx.enable_accesskit();
    let note = profile_tile_note(&json!({"id": "lut:a", "colorTable": "supported", "curveAssumed": true})).unwrap();
    let mut said = Vec::new();
    for _ in 0..2 {
        let raw = crate::headless::HeadlessView::raw_input(vec2(300.0, 200.0), 1.0, 0.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            let cell = Rect::from_min_size(pos2(10.0, 10.0), vec2(160.0, 144.0));
            let star = Rect::from_center_size(pos2(157.0, 23.0), vec2(20.0, 20.0));
            let c = profile_cell_controls(ui, "", "lut:a", "A", cell, star, false, false, Some(&note.text));
            said = vec![ui.ctx().accesskit_node_builder(c.tile.id, |n| n.description().map(str::to_owned)).flatten()];
        });
        out.textures_delta.clear();
    }
    let description = said.into_iter().next().flatten().unwrap_or_default();
    assert!(description.contains(&note.text), "{description:?} should carry {:?}", note.text);
}
