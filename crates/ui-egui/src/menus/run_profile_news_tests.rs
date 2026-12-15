//! What the import toast says about imported profiles: built from the rows' fields with fixed
//! messages (the reason and the camera parameters), never from a runtime sentence looked up as a
//! message, and each note told with the profiles it is about (new or already imported).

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

fn parts(rows: &[serde_json::Value]) -> Vec<String> {
    let mut news = ImportNews { parts: Vec::new(), problems: Vec::new() };
    profile_news(rows, &mut news);
    news.parts
}

#[test]
fn notes_come_from_the_rows_fields_not_their_sentence() {
    // the row's `note` is the control channel's English sentence: the toast never repeats it as a message
    let told = parts(&[json!({"id": "lut:a", "cameraModel": "Test Cam X1", "note": "CHANNEL-SENTENCE"})]).join(" | ");
    assert!(told.contains("Test Cam X1"), "{told}");
    assert!(!told.contains("CHANNEL-SENTENCE"), "{told}");
    let missing = parts(&[json!({"id": "lut:a", "colorTable": "missing"})]).join(" | ");
    let unsupported = parts(&[json!({"id": "lut:a", "colorTable": "notSupported"})]).join(" | ");
    let plain = parts(&[json!({"id": "lut:a"})]).join(" | ");
    assert!(
        missing.starts_with(&plain) && unsupported.starts_with(&plain) && missing != unsupported && missing != plain,
        "{missing} / {unsupported}"
    );
}

#[test]
fn each_note_stays_with_its_category() {
    // a new profile missing its table, one already imported with nothing to say: the note is the new one's
    let told = parts(&[json!({"id": "lut:a", "colorTable": "missing"}), json!({"id": "lut:b", "existing": true})]);
    assert_eq!(told.len(), 2, "{told:?}");
    let alone = parts(&[json!({"id": "lut:b", "existing": true})]);
    assert_eq!(told[1], alone[0], "the already-imported clause says nothing of the new profile: {told:?}");
    assert!(told[0].len() > parts(&[json!({"id": "lut:a"})])[0].len(), "the new one's clause has the note: {told:?}");
    // and the other way round, with the settings not carried over
    let told = parts(&[json!({"id": "lut:a", "unmapped": ["Point colors"]}), json!({"id": "lut:b", "existing": true, "cameraModel": "Test Cam X1"})]);
    assert!(told[0].contains("Point colors") && !told[0].contains("Test Cam X1"), "{told:?}");
    assert!(told[1].contains("Test Cam X1") && !told[1].contains("Point colors"), "{told:?}");
}

/// A profile imported again from a new version of its file (`updated`) is said as updated, never as "already
/// imported" (which is for the same file again); each clause counts its own profiles.
#[test]
fn an_updated_profile_is_not_already_imported() {
    let told = parts(&[json!({"id": "lut:a", "existing": true, "updated": true}), json!({"id": "lut:b", "existing": true})]);
    assert_eq!(told.len(), 2, "{told:?}");
    let same = parts(&[json!({"id": "lut:b", "existing": true})]);
    assert_eq!(told[1], same[0], "the same file again: {told:?}");
    assert_ne!(told[0], same[0], "a new version is said apart: {told:?}");
    assert!(told[0].contains("Updated 1 profile"), "{told:?}");
}
