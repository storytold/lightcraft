//! The Info panel's field drafts belong to the passes that draw them: a draft left behind by a panel
//! that stopped drawing is given up rather than shown again on another photo (CodeRabbit #4750, t11).
use super::{FieldEdit, PhotoId, current, edit_field, take_draft};
use crate::text_field::{Ending, TextFieldResponse};
use std::sync::Arc;

/// A draft as `edit_field` keeps it while a field is edited, last under way in pass `seen`.
fn edit(seen: u64) -> FieldEdit {
    FieldEdit { text: "A's title".into(), start: String::new(), targets: Arc::from([PhotoId(7)]), mixed: false, typed: true, seen }
}

/// A draft kept in pass N is the field's in passes N and N+1 (egui may run a pass again) and in no
/// later one, so a field the panel stopped drawing never shows its edit on another photo.
#[test]
fn a_draft_is_the_fields_in_its_own_pass_and_the_next_only() {
    let ctx = egui::Context::default();
    let id = egui::Id::unique(("info-field", "title"));
    let mut seen: Option<u64> = None;
    let mut observed: Vec<(u64, bool)> = Vec::new();
    for _ in 0..4 {
        let frame = ctx.run_pass(egui::RawInput::default(), |ctx| {
            let pass = ctx.cumulative_pass_nr();
            if seen.is_none() {
                // The pass the field was last edited in.
                seen = Some(pass);
                ctx.data_mut(|d| d.insert_temp(id, Some(edit(pass))));
            }
            let draft = take_draft(ctx, id);
            observed.push((pass, draft.is_some()));
            if let Some(draft) = draft {
                ctx.data_mut(|d| d.insert_temp(id, Some(draft)));
            }
        });
        // A pass hands out a font-atlas delta, and a dropped FullOutput panics on unapplied deltas:
        // the app's harness applies or clears them, so the test does too.
        frame.drop_without_applying_deltas();
    }
    let seen = seen.unwrap();
    assert!(observed.len() > 2, "the passes this test needs: {observed:?}");
    for (pass, kept) in &observed {
        assert_eq!(*kept, current(seen, *pass), "draft last seen in pass {seen}, asked in pass {pass}");
    }
    assert!(observed.iter().any(|(pass, kept)| *pass == seen + 1 && *kept), "a field that keeps drawing keeps its draft");
    assert!(observed.iter().any(|(pass, kept)| *pass > seen + 1 && !*kept), "a field that stopped drawing gives its draft up: {observed:?}");
}

#[test]
fn a_draft_reuses_its_text_and_keeps_its_original_targets_on_commit() {
    let ctx = egui::Context::default();
    let id = egui::Id::unique(("info-field", "title"));
    let original = Arc::from([PhotoId(7), PhotoId(11)]);
    let next = Arc::from([PhotoId(20)]);
    let mut buffer = None;
    ctx.run_ui(egui::RawInput::default(), |ui| {
        let response = edit_field(ui, id, "", true, &original, |ui, text, _| {
            text.push_str("Shared title");
            buffer = Some(text.as_ptr());
            TextFieldResponse { response: ui.label("Title"), ending: None, editing: true, left_by_tab: false, save: None }
        });
        assert!(response.save.is_none());
    })
    .drop_without_applying_deltas();
    ctx.run_ui(egui::RawInput::default(), |ui| {
        let response = edit_field(ui, id, "Next title", false, &next, |ui, text, edit| {
            assert_eq!(Some(text.as_ptr()), buffer);
            assert!(Arc::ptr_eq(&edit.targets, &original));
            TextFieldResponse {
                response: ui.label("Title"),
                ending: Some(Ending::Return),
                editing: false,
                left_by_tab: false,
                save: edit.save("title", text),
            }
        });
        let save = response.save.unwrap();
        assert_eq!(save.params["title"], "Shared title");
        assert_eq!(save.params["ids"], serde_json::json!([7, 11]));
    })
    .drop_without_applying_deltas();
}
