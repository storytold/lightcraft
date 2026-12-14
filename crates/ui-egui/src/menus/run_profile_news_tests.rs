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
    let plain = said(&[json!({"id": "lut:a"})]);
    // each state that loses something or assumes something says so: more than the plain row, and in words of its own
    let states = [
        json!({"id": "lut:a", "colorTable": "unreadable", "tableError": "VOLUME-OFFLINE"}),
        json!({"id": "lut:a", "colorTable": "notSupported", "tableError": "HEADER-UNKNOWN"}),
        json!({"id": "lut:a", "colorTable": "missing"}),
        json!({"id": "lut:a", "colorTable": "supported", "curveAssumed": true}),
        json!({"id": "lut:a", "cameraModel": "Test Cam X1"}),
    ];
    let told: Vec<String> = states.iter().map(|r| said(std::slice::from_ref(r))).collect();
    for (t, r) in told.iter().zip(&states) {
        assert!(t.starts_with(&plain) && t.len() > plain.len(), "{r} adds a note: {t}");
    }
    for (i, a) in told.iter().enumerate() {
        assert!(told.iter().skip(i + 1).all(|b| b != a), "each state reads differently: {a}");
    }
    // the reason and the camera are the messages' parameters: they appear as given
    assert!(told[0].contains("VOLUME-OFFLINE") && told[1].contains("HEADER-UNKNOWN"), "{told:?}");
    assert!(told[4].contains("Test Cam X1"), "{}", told[4]);
    // unreadable now and not supported are told apart even for the same reason
    let same = |state: &str| said(&[json!({"id": "lut:a", "colorTable": state, "tableError": "SAME"})]);
    assert_ne!(same("unreadable"), same("notSupported"));
    // a table that applies as it is meant to: nothing to say about it
    assert_eq!(said(&[json!({"id": "lut:a", "colorTable": "supported"})]), plain);
    // two profiles with the same reason: one note for both, with their count
    let row = json!({"id": "lut:a", "colorTable": "notSupported", "tableError": "SHARED-REASON"});
    let two = said(&[row.clone(), row]);
    assert_eq!(two.matches("SHARED-REASON").count(), 1, "{two}");
    assert!(two.contains('2'), "{two}");
}
