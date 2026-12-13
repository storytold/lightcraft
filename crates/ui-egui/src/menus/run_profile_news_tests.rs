//! What the import toast says about imported profiles: built from the rows' fields with fixed
//! messages (the reason a parameter), never from a runtime sentence looked up as a message.

use serde_json::json;

use super::{ImportNews, profile_news};

fn said(rows: &[serde_json::Value]) -> String {
    let mut news = ImportNews { parts: Vec::new(), problems: Vec::new() };
    profile_news(rows, &mut news);
    news.parts.join(" | ")
}

#[test]
fn table_states_are_told_from_the_rows_fields() {
    // (no `note`: the words come from the state and the reason)
    let t = said(&[json!({"id": "lut:a", "colorTable": "unreadable", "tableError": "the volume is offline"})]);
    assert!(t.contains("its colour table can't be read now: the volume is offline"), "{t}");
    let t = said(&[json!({"id": "lut:a", "colorTable": "notSupported", "tableError": "its header is of a kind not known"})]);
    assert!(t.contains("its colour table can't be used: its header is of a kind not known"), "{t}");
    let t = said(&[json!({"id": "lut:a", "colorTable": "missing"})]);
    assert!(t.contains("its colour table is missing from its file"), "{t}");
    let t = said(&[json!({"id": "lut:a", "colorTable": "supported", "curveAssumed": true})]);
    assert!(t.contains("assumed tone curve"), "{t}");
    let t = said(&[json!({"id": "lut:a", "colorTable": "supported"})]);
    assert_eq!(t, "Imported 1 profile (Profile browser → their groups)", "nothing to say about a table that applies");
    let t = said(&[json!({"id": "lut:a", "cameraModel": "Test Cam X1"})]);
    assert!(t.contains("made for the Test Cam X1 only"), "{t}");
    // two profiles with the same reason: counted once
    let row = json!({"id": "lut:a", "colorTable": "missing"});
    let t = said(&[row.clone(), row]);
    assert!(t.contains("2 profiles: its colour table is missing from its file"), "{t}");
}
