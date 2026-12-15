//! What the import toast says about imported profiles: built from the rows' fields with fixed
//! messages (the camera a parameter), never from a runtime sentence looked up as a message, and
//! each note told with the profiles it is about (new or already imported).

use serde_json::json;

use super::{ImportNews, profile_news};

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
