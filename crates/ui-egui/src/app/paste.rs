//! Shared feedback for every paste entry point, including commands invoked without a UI context.

use super::{AiModel, CommandError, ErrorKind, LightcraftApp, TOAST_SECONDS, Value, i18n, kept_own_profile_count, state};

impl LightcraftApp {
    pub(super) fn paste_feedback(&mut self, result: &Result<Value, CommandError>) {
        // A missing SAM 3 model is answered with the download offer, as for every other AI mask entry
        // point. It takes the place of Paste Selected Settings, which has nothing to retry before the
        // model is installed; the toast still says why the paste was refused.
        if let Err(e) = result
            && lightcraft_engine::segment::Segmenter::AVAILABLE
            && let ErrorKind::ModelMissing(model @ (AiModel::Sam3 | AiModel::Sam3Objects)) = e.kind
            && matches!(self.ui.dialog, None | Some(state::Dialog::PasteSettings { .. }))
        {
            self.ui.dialog = None;
            self.offer_sam_download(None, model == AiModel::Sam3Objects);
        }
        let (text, seconds) = match result {
            Err(e) => (e.message.clone(), 6.0),
            // Queuing is not completion: background progress belongs only in Activity.
            Ok(v) if v.get("pending").and_then(Value::as_bool) == Some(true) => return,
            // (a paste that left frames unmeasured has said so already: its toast stays)
            Ok(v) if v.get("notMeasured").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) => return,
            // (nor one some photos of which kept their own profile, the copied one being made for another camera: that
            // is a partial paste, and its notice must not give way to plain success)
            Ok(v) if kept_own_profile_count(v) > 0 => return,
            Ok(v) if v.get("changed").and_then(Value::as_u64).is_some_and(|n| n > 0) => (i18n::tr("Settings pasted").to_string(), TOAST_SECONDS),
            Ok(_) => return,
        };
        self.ui.toast = Some((text, self.tick_now() + seconds, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::Mask;
    use lightcraft_engine::segment::Polled;
    use serde_json::json;

    fn app() -> LightcraftApp {
        LightcraftApp::new(crate::Session::new(), crate::Services::default())
    }

    #[test]
    fn pending_batches_never_announce_completion() {
        for changed in [0, 2] {
            let mut app = app();
            app.paste_feedback(&Ok(json!({"pending": true, "changed": changed, "targets": 2})));
            assert!(app.ui.toast.is_none(), "progress belongs in Activity, not a success toast");
        }
    }

    #[test]
    fn queued_paste_completion_forgets_only_removed_mask_overlays() {
        let mut s = crate::Session::with_demo();
        let photo = s.active().unwrap();
        let mut settings = (*s.develop_of(photo).unwrap()).clone();
        settings.masks = vec![Mask { id: 7, ..Default::default() }, Mask { id: 8, ..Default::default() }];
        s.set_develop(photo, settings.clone(), "Old masks").unwrap();
        let mut app = LightcraftApp::new(s, crate::Services::default());
        app.ui.mask_overlay_hidden = vec![(photo, 7), (photo, 8)];
        let ctx = egui::Context::default();
        app.apply_ai_mask_results(&ctx, 0.0, Polled::default());
        assert_eq!(app.ui.mask_overlay_hidden, [(photo, 7), (photo, 8)]);

        // The engine's async paste applies its settings before it reports the result to the UI.
        settings.masks.retain(|mask| mask.id == 8);
        app.session.set_develop(photo, settings, "Paste Settings").unwrap();
        app.apply_ai_mask_results(&ctx, 1.0, Polled { changed: true, ..Default::default() });
        assert_eq!(app.ui.mask_overlay_hidden, [(photo, 8)]);
    }

    /// A finished paste reports `changed` alone: the panel marks its masks, no notice pops up later.
    #[test]
    fn only_a_found_describe_mask_past_the_limit_is_announced() {
        let mut app = LightcraftApp::new(crate::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        app.apply_ai_mask_results(&ctx, 0.0, Polled { changed: true, ..Default::default() });
        assert!(app.ui.toast.is_none());
        app.apply_ai_mask_results(&ctx, 0.0, Polled { changed: true, past_limit: true, ..Default::default() });
        let max = app.session.max_masks(app.session.active().unwrap()).unwrap();
        assert_eq!(app.ui.toast.as_ref().map(|t| t.0.clone()), Some(crate::panels::masking::mask_limit_text(max)));
    }

    #[test]
    fn empty_pastes_do_not_announce_changes() {
        let mut app = app();
        app.paste_feedback(&Ok(json!({"changed": 0})));
        assert!(app.ui.toast.is_none());
    }

    #[test]
    fn completed_batches_announce_success() {
        let mut app = app();
        app.paste_feedback(&Ok(json!({"changed": 2})));
        assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Settings pasted"));
    }

    #[test]
    fn a_missing_model_refusal_offers_the_download() {
        for (open_paste_dialog, model) in [(false, AiModel::Sam3), (true, AiModel::Sam3), (true, AiModel::Sam3Objects)] {
            let mut app = app();
            if open_paste_dialog {
                app.ui.dialog = Some(state::Dialog::PasteSettings { groups: vec!["masks".into()] });
            }
            let missing = CommandError { message: "The SAM 3 model is not installed".into(), kind: ErrorKind::ModelMissing(model) };
            app.paste_feedback(&Err(missing));
            assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("The SAM 3 model is not installed"));
            if lightcraft_engine::segment::Segmenter::AVAILABLE {
                assert_eq!(app.ui.dialog, Some(state::Dialog::SamModel { then: None, objects: model == AiModel::Sam3Objects, error: None }));
            } else {
                assert_eq!(app.ui.dialog.is_some(), open_paste_dialog, "no offer without AI masks in this build");
            }
        }
    }

    #[test]
    fn refusals_show_the_actionable_error() {
        let mut app = app();
        app.paste_feedback(&Err(CommandError::from("Finish or cancel the edit and try again.")));
        let (text, until, _) = app.ui.toast.as_ref().unwrap();
        assert_eq!(text, "Finish or cancel the edit and try again.");
        assert!(*until > app.tick_now() + 5.0, "errors stay readable for six seconds");
    }
}
