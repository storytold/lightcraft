//! Every paste entry point reports refusal; a pending paste is not a completed paste.

use std::{sync::Arc, time::Duration};

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, SegMask};
use lightcraft_engine::Session;
use serde_json::{Value, json};

use crate::{LightcraftApp, Services, headless::Headless, state::Dialog};

const WAIT: Duration = Duration::from_secs(60);

struct Fixture {
    h: Headless,
    ids: [PhotoId; 2],
    before: [Arc<DevelopSettings>; 2],
    commits: u64,
}

impl Fixture {
    fn with_ai_source() -> (Session, [PhotoId; 2]) {
        Self::with_ai_source_in(Session::with_demo())
    }

    fn with_ai_source_in(mut s: Session) -> (Session, [PhotoId; 2]) {
        let ids = s.visible_cloned();
        let source = ids[0];
        let targets = [ids[1], ids[2]];
        s.execute("library.select", &json!({"ids": [source.0]})).unwrap();
        let mut d = DevelopSettings::default();
        d.light.exposure = 0.7;
        d.masks.push(Mask {
            name: "Cached source sky".into(),
            on_photo: true,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Prompt { text: "sky".into(), seg: Some(SegMask::from_logits(1, &[8.0])), detail: vec![], edge: 0.0 },
            }],
            ..Default::default()
        });
        s.set_develop(source, d, "Source").unwrap();
        (s, targets)
    }

    fn new() -> Self {
        let (mut s, targets) = Self::with_ai_source();
        s.execute("develop.copy", &json!({"groups": ["light", "masks"]})).unwrap();
        s.execute("library.select", &json!({"ids": [targets[0].0, targets[1].0], "active": targets[0].0})).unwrap();
        // No weights and no download: refusal must never install the cached source shape.
        s.segmenter.dir = None;
        assert!(s.segmenter.require_model().is_err());
        let before = targets.map(|id| s.develop_of(id).unwrap());
        let commits = s.commits();
        let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1800.0, 1200.0], 1.0);
        assert!(h.settle(WAIT));
        Self { h, ids: targets, before, commits }
    }

    fn unchanged(&self) {
        for (i, id) in self.ids.into_iter().enumerate() {
            assert_eq!(self.h.app.session.develop_of(id).unwrap(), self.before[i]);
        }
        assert_eq!(self.h.app.session.commits(), self.commits);
        assert!(self.h.app.session.activity.list().is_empty());
    }

    fn visible_error(&self) {
        let status = &self.h.app.ui.status;
        assert!(status.contains("SAM 3") || status.contains("AI masks"), "{status}");
        assert_eq!(self.h.app.ui.toast.as_ref().map(|t| &t.0), Some(status), "show the actual refusal, not success or an invisible status");
    }
}

fn request(h: &mut Headless, method: &str, params: Value) {
    let r = h.request(method, params, WAIT);
    assert_eq!(r["ok"], true, "{method}: {r}");
}

fn open_dialog(h: &mut Headless) {
    h.app.run("dialog.pasteSettings", json!({})).unwrap();
    assert!(h.settle(WAIT));
}

#[test]
fn bottom_bar_reports_refusal_without_announcing_success() {
    let mut f = Fixture::new();
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:copySettings"}));
    f.unchanged();
    f.visible_error();
}

#[test]
fn both_paste_commands_report_immediate_errors() {
    for command in ["develop.paste", "develop.pastePrevious"] {
        let mut f = Fixture::new();
        assert!(f.h.app.run(command, json!({})).is_err());
        f.unchanged();
        f.visible_error();
    }
}

fn quick_copy_without_sam() -> (Fixture, tempfile::TempDir) {
    let mut f = Fixture::new();
    let source = f.h.app.session.previous_active.unwrap();
    let dir = tempfile::tempdir().unwrap();
    f.h.app.session.segmenter.dir = Some(dir.path().to_owned());
    f.h.app.run("library.select", json!({"ids": [source.0]})).unwrap();
    f.h.app.run("develop.copy", json!({"groups": ["light"]})).unwrap();
    f.h.app.run("develop.copy", json!({"groups": "all"})).unwrap();
    f.h.app.run("library.select", json!({"ids": f.ids})).unwrap();
    (f, dir)
}

fn in_remote_test(test: &str) -> bool {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return false;
    }
    // Isolate the process-wide SAM setting. An invalid address cannot contact a worker.
    const REMOTE: &str = "LIGHTCRAFT_SAM3_REMOTE";
    if std::env::var(REMOTE).as_deref() != Ok("invalid-test-address") {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(REMOTE, "invalid-test-address")
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && out.contains("1 passed"), "{out}\n{}", String::from_utf8_lossy(&output.stderr));
        return false;
    }
    true
}

#[test]
fn remote_paste_limit_offers_only_saved_non_mask_groups() {
    if !in_remote_test("tests::paste_feedback::remote_paste_limit_offers_only_saved_non_mask_groups") {
        return;
    }
    let (mut s, targets) = Fixture::with_ai_source();
    // Two targets put this paste over the selection limit before any worker is contacted.
    let source = s.active().unwrap();
    let mut settings = (*s.develop_of(source).unwrap()).clone();
    settings.masks[0].components = vec![settings.masks[0].components[0].clone(); 5_001];
    s.set_develop(source, settings, "Source").unwrap();
    s.execute("develop.copy", &json!({"groups": ["light", "masks"]})).unwrap();
    s.execute("develop.copy", &json!({"groups": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": targets})).unwrap();
    let mut app = LightcraftApp::new(s, Services::default());
    let commits = app.session.commits();
    for params in [json!({"ids":targets}), json!({"groups":["light","masks"]}), json!({})] {
        let plain = params == json!({});
        assert_eq!(app.run_typed("develop.paste", params).unwrap_err().kind, lightcraft_engine::ErrorKind::AiPasteLimit);
        assert_eq!(app.ui.dialog.is_some(), plain, "only a plain paste may offer the selection");
        assert_eq!(app.session.commits(), commits);
        assert!(app.session.activity.list().is_empty());
    }
    assert!(matches!(&app.ui.dialog, Some(Dialog::PasteSettings { groups, .. }) if groups == &["light"]));
    let (req, _) = crate::ControlRequest::new("ui.dialog.confirm", json!({}));
    let crate::control::Outcome::Done(reply) = crate::control::handle(&mut app, &egui::Context::default(), &req) else { panic!("missing reply") };
    assert_eq!(reply["ok"], true, "{reply}");
    for target in targets {
        let after = app.session.develop_of(target).unwrap();
        assert_eq!(after.light.exposure, 0.7);
        assert!(after.masks.is_empty());
    }
    assert!(app.session.activity.list().is_empty());
}

#[test]
fn remote_ai_paste_requires_a_choice_before_queueing() {
    if !in_remote_test("tests::paste_feedback::remote_ai_paste_requires_a_choice_before_queueing") {
        return;
    }
    let (mut s, targets) = Fixture::with_ai_source();
    s.segmenter.background = true;
    s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();
    s.execute("develop.copy", &json!({"groups": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": targets})).unwrap();
    let mut app = LightcraftApp::new(s, Services::default());
    let commits = app.session.commits();
    for params in [json!({"groups": null}), json!({"interaction": null}), json!({"id": null, "ids": null})] {
        let err = app.run_typed("develop.paste", params).unwrap_err();
        assert_eq!(err.kind, lightcraft_engine::ErrorKind::RemoteAiPaste);
        assert!(matches!(app.ui.dialog.take(), Some(Dialog::PasteSettings { .. })));
    }
    // Naming photos does not choose Masking. A selection-wide dialog would retarget the request.
    let empty = app.run("develop.paste", json!({"ids": [], "groups": null})).unwrap();
    assert_eq!(empty["changed"], 0);
    assert!(app.ui.dialog.is_none());
    for params in [json!({"id": targets[0]}), json!({"ids": [targets[1]], "groups": null})] {
        let err = app.run_typed("develop.paste", params).unwrap_err();
        assert_eq!(err.kind, lightcraft_engine::ErrorKind::RemoteAiPaste);
        assert!(app.ui.dialog.is_none());
    }
    assert_eq!(app.session.commits(), commits);
    check_remote_paste_choices(&mut app, targets, |app| {
        assert!(app.run("develop.paste", json!({})).is_err());
    });
    // Even a local edit must protect the remote batch just submitted.
    app.run("develop.copy", json!({"groups": "all"})).unwrap();
    assert_eq!(app.run_typed("develop.paste", json!({})).unwrap_err().kind, lightcraft_engine::ErrorKind::AiPasteOverlap);
    assert!(matches!(app.ui.dialog.take(), Some(Dialog::PasteSettings { groups, .. }) if groups == ["light"]));
    // A saved mixed selection can also be narrowed, but still cannot displace the pending task.
    app.run("develop.copy", json!({"groups": ["light", "masks"]})).unwrap();
    app.run("develop.copy", json!({"groups": "all"})).unwrap();
    assert_eq!(app.run_typed("develop.paste", json!({})).unwrap_err().kind, lightcraft_engine::ErrorKind::AiPasteOverlap);
    let dialog = app.ui.dialog.take().unwrap();
    assert!(matches!(&dialog, Dialog::PasteSettings { groups, .. } if groups == &["light"]));
    assert!(crate::dialogs::confirm_dialog(&mut app, &dialog).is_err());
    assert!(app.session.activity.list().iter().any(|t| !t.cancelling));
    // Copying a photo without AI masks must still allow direct paste elsewhere.
    let other = app.session.visible_cloned().into_iter().find(|id| !targets.contains(id)).unwrap();
    app.run("library.select", json!({"ids": [other]})).unwrap();
    assert_eq!(app.run("develop.paste", json!({})).unwrap()["changed"], 1);
    assert!(app.ui.dialog.is_none());
}

fn check_remote_paste_choices(app: &mut LightcraftApp, targets: [PhotoId; 2], open: impl Fn(&mut LightcraftApp)) {
    let commits = app.session.commits();
    open(app);
    assert!(app.session.activity.list().is_empty());
    assert_eq!(app.session.commits(), commits);
    let dialog = app.ui.dialog.take().unwrap();
    assert!(matches!(&dialog, Dialog::PasteSettings { groups, .. } if !groups.iter().any(|g| g == "masks")));
    crate::dialogs::confirm_dialog(app, &dialog).unwrap();
    assert!(app.session.activity.list().is_empty());
    for id in targets {
        let after = app.session.develop_of(id).unwrap();
        assert_eq!(after.light.exposure, 0.7);
        assert!(after.masks.is_empty());
    }
    // Explicitly selecting Masking may submit the job without a second prompt.
    open(app);
    let mut review = app.ui.dialog.take().unwrap();
    if let Dialog::PasteSettings { groups, .. } = &mut review {
        groups.push("masks".into());
    }
    assert_eq!(crate::dialogs::confirm_dialog(app, &review).unwrap()["pending"], true);
}

#[test]
fn remote_paste_previous_requires_its_own_mask_choice() {
    if !in_remote_test("tests::paste_feedback::remote_paste_previous_requires_its_own_mask_choice") {
        return;
    }
    let (mut s, targets) = Fixture::with_ai_source();
    s.segmenter.background = true;
    s.execute("develop.copy", &json!({"groups":["light","masks"]})).unwrap();
    s.execute("library.select", &json!({"ids":targets})).unwrap();
    // The clipboard no longer has the previous photo's masks.
    s.clipboard = None;
    s.copy_groups.clear();
    let mut app = LightcraftApp::new(s, Services::default());
    for params in [json!({"ids":targets}), json!({})] {
        let e = app.run_typed("develop.pastePrevious", params.clone()).unwrap_err();
        assert_eq!(e.kind, lightcraft_engine::ErrorKind::RemoteAiPaste);
        assert_eq!(app.ui.dialog.is_some(), params == json!({}));
        assert!(app.session.activity.list().is_empty());
    }
    let dialog = app.ui.dialog.take().unwrap();
    assert!(matches!(&dialog,Dialog::PasteSettings {groups,..} if groups == &["light"]));
    assert_eq!(crate::dialogs::confirm_dialog(&mut app, &dialog).unwrap()["changed"], targets.len());
    assert!(app.session.activity.list().is_empty());
    for target in targets {
        assert_eq!(app.session.develop_of(target).unwrap().light.exposure, 0.7);
    }
}

#[test]
fn remote_manual_paste_requires_opt_in_even_after_copy_all() {
    if !in_remote_test("tests::paste_feedback::remote_manual_paste_requires_opt_in_even_after_copy_all") {
        return;
    }
    for copied in [json!("all"), json!(["light", "masks"])] {
        let (mut s, targets) = Fixture::with_ai_source();
        s.segmenter.background = true;
        s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();
        s.execute("develop.copy", &json!({"groups": copied})).unwrap();
        s.execute("library.select", &json!({"ids": targets})).unwrap();
        let mut app = LightcraftApp::new(s, Services::default());
        check_remote_paste_choices(&mut app, targets, |app| {
            app.run("dialog.pasteSettings", json!({})).unwrap();
        });
    }
}

#[test]
fn remote_paste_retry_refuses_a_relinked_destination() {
    if !in_remote_test("tests::paste_feedback::remote_paste_retry_refuses_a_relinked_destination") {
        return;
    }
    let files = super::fixtures::SyntheticLibrary::with_photos("paste-relink", 2);
    let (s, targets) = Fixture::with_ai_source();
    let mut s = s.with_fs();
    s.segmenter.background = true;
    s.execute("develop.copy", &json!({"groups": "all"})).unwrap();
    let imported = s.execute("library.import", &json!({"paths": [files.paths()[0]]})).unwrap();
    let id = PhotoId(imported["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [targets[0], id], "active": targets[0]})).unwrap();
    let mut app = LightcraftApp::new(s, Services::default());
    let selected = app.session.selected();
    let err = app.run_typed("develop.paste", json!({})).unwrap_err();
    assert_eq!(err.kind, lightcraft_engine::ErrorKind::RemoteAiPaste);
    let mut dialog = app.ui.dialog.take().unwrap();
    let Dialog::PasteSettings { groups, .. } = &mut dialog else { panic!("missing retry") };
    groups.push("masks".into());
    app.session.execute("photo.relink", &json!({"id": id, "path": files.paths()[1]})).unwrap();
    assert_eq!(app.session.selected(), selected);
    let commits = app.session.commits();
    assert!(crate::dialogs::confirm_dialog(&mut app, &dialog).is_err());
    assert!(app.session.activity.list().is_empty());
    assert_eq!(app.session.commits(), commits);
}

#[test]
fn remote_full_checklist_paste_is_independent_of_group_order() {
    if !in_remote_test("tests::paste_feedback::remote_full_checklist_paste_is_independent_of_group_order") {
        return;
    }
    use lightcraft_develop::SettingsGroup;
    let mut groups = SettingsGroup::ALL.to_vec();
    for reselect_masking in [false, true] {
        if reselect_masking {
            groups.retain(|g| *g != SettingsGroup::Masks);
            groups.push(SettingsGroup::Masks);
        }
        let (mut s, targets) = Fixture::with_ai_source();
        s.segmenter.background = true;
        s.execute("develop.copy", &json!({"groups": groups})).unwrap();
        s.execute("library.select", &json!({"ids": targets})).unwrap();
        let mut app = LightcraftApp::new(s, Services::default());
        let err = app.run_typed("develop.paste", json!({})).unwrap_err();
        assert_eq!(err.kind, lightcraft_engine::ErrorKind::RemoteAiPaste);
        assert!(app.session.activity.list().is_empty());
        assert!(matches!(app.ui.dialog.take(), Some(Dialog::PasteSettings { groups, .. }) if !groups.iter().any(|g| g == "masks")));
        let result = app.run("develop.paste", json!({"ids": [targets[0]], "groups": ["masks"]})).unwrap();
        assert_eq!(result["pending"], true);
        assert_eq!(result["targets"], 1);
    }
}

#[test]
fn quick_copy_without_sam_offers_the_saved_selection_before_applying_anything() {
    let (mut f, _dir) = quick_copy_without_sam();
    let result = f.h.app.run("develop.paste", json!({}));
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        // Builds without inference keep the copied mask shape.
        assert_eq!(result.unwrap()["changed"], f.ids.len());
        assert!(f.h.app.ui.dialog.is_none());
        return;
    }
    assert!(result.is_err());
    f.unchanged();
    assert!(matches!(&f.h.app.ui.dialog, Some(Dialog::PasteSettings { groups, .. }) if groups == &["light"]));
    assert!(f.h.app.ui.toast.as_ref().unwrap().0.contains("SAM 3"));
    request(&mut f.h, "ui.dialog.confirm", json!({}));
    for (id, before) in f.ids.into_iter().zip(&f.before) {
        let after = f.h.app.session.develop_of(id).unwrap();
        assert_eq!(after.light.exposure, 0.7);
        assert_eq!(after.masks, before.masks);
    }
    assert_eq!(f.h.app.session.commits(), f.commits + 1);
    f.h.app.session.undo_step().unwrap();
    for (id, before) in f.ids.into_iter().zip(&f.before) {
        assert_eq!(&f.h.app.session.develop_of(id).unwrap(), before);
    }
    // Neither an explicit target nor a request for masks should turn into a paste onto the selection.
    for params in [json!({"id": f.ids[0]}), json!({"groups": ["masks"]})] {
        assert!(f.h.app.run("develop.paste", params).is_err());
        assert!(matches!(f.h.app.ui.dialog, Some(Dialog::SamModel { .. })));
        request(&mut f.h, "ui.dialog.cancel", json!({}));
    }
    assert!(!f.h.app.session.segmenter.download_status().running);
}

fn quick_copy_with_pending_paste(targets: usize) -> (Fixture, tempfile::TempDir, u64) {
    let (mut f, dir) = quick_copy_without_sam();
    let first = start_pending_paste(&mut f.h.app, &dir, &f.ids[..targets]);
    (f, dir, first)
}

fn start_pending_paste(app: &mut LightcraftApp, dir: &tempfile::TempDir, targets: &[PhotoId]) -> u64 {
    // Empty files created here pass the installation check. No worker result is polled
    // between commands, so the first paste remains pending regardless of worker timing.
    for file in ["model.safetensors", "vocab.json", "merges.txt"] {
        std::fs::write(dir.path().join(file), []).unwrap();
    }
    app.session.segmenter.dir = Some(dir.path().to_owned());
    app.session.segmenter.set_run_on(lightcraft_engine::segment::RunOn::Cpu).unwrap();
    app.session.segmenter.background = true;
    let first = app.run("develop.paste", json!({"ids": targets})).unwrap();
    assert_eq!(first["pending"], true);
    first["task"].as_u64().unwrap()
}

// A normal frame polls the empty test model. Dispatch directly so the pending job
// cannot finish between the menu action, the first confirmation and cancellation.
fn dispatch(h: &mut Headless, method: &str, params: Value) -> Value {
    let (req, _) = crate::ControlRequest::new(method, params);
    let crate::control::Outcome::Done(reply) = crate::control::handle(&mut h.app, &h.view.ctx, &req) else { panic!("missing reply") };
    reply
}

#[test]
fn retry_previous_and_selected_settings_keep_their_own_source() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    for previous in [true, false] {
        let (mut f, _dir, task) = quick_copy_with_pending_paste(2);
        // Keep the copied light, then change the previous photo itself.
        let source = f.h.app.session.previous_active.unwrap();
        let mut d = (*f.h.app.session.develop_of(source).unwrap()).clone();
        d.light.exposure = -0.5;
        f.h.app.session.set_develop(source, d, "Previous").unwrap();
        f.h.app.run("library.select", json!({"ids":[f.ids[0]]})).unwrap();
        let command = if previous { "develop.pastePrevious" } else { "dialog.pasteSettings" };
        let r = dispatch(&mut f.h, "ui.menu.invoke", json!({"id":command}));
        assert_eq!(r["ok"], !previous, "{r}");
        let Some(Dialog::PasteSettings { groups, .. }) = &mut f.h.app.ui.dialog else { panic!("missing retry for {command}") };
        if !previous {
            *groups = vec!["light".to_string()];
        }
        let r = dispatch(&mut f.h, "ui.dialog.confirm", json!({}));
        assert_eq!(r["ok"], false, "{r}");
        assert!(matches!(&f.h.app.ui.dialog,Some(Dialog::PasteSettings{groups,..}) if groups == &["light"]));
        assert!(!f.h.app.session.activity.list()[0].cancelling);
        for (id, before) in f.ids.into_iter().zip(&f.before) {
            assert!(Arc::ptr_eq(&f.h.app.session.develop_of(id).unwrap(), before));
        }
        f.h.app.run("activity.cancel", json!({"id":task})).unwrap();
        let r = dispatch(&mut f.h, "ui.dialog.confirm", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(f.h.app.session.develop_of(f.ids[0]).unwrap().light.exposure, if previous { -0.5 } else { 0.7 });
        assert!(Arc::ptr_eq(&f.h.app.session.develop_of(f.ids[1]).unwrap(), &f.before[1]));
        assert!(f.h.app.ui.dialog.is_none());
    }
}

#[test]
fn manual_paste_refuses_a_new_target_after_overlap() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir, _) = quick_copy_with_pending_paste(1);
    f.h.app.run("dialog.pasteSettings", json!({})).unwrap();
    let Some(Dialog::PasteSettings { groups, .. }) = &mut f.h.app.ui.dialog else { panic!("missing checklist") };
    *groups = vec!["light".into()];
    assert_eq!(dispatch(&mut f.h, "ui.dialog.confirm", json!({}))["ok"], false);
    assert!(f.h.app.ui.dialog.is_some());
    f.h.app.run("library.select", json!({"ids":[f.ids[1]]})).unwrap();
    assert_eq!(dispatch(&mut f.h, "ui.dialog.confirm", json!({}))["ok"], false);
    assert!(f.h.app.ui.dialog.is_none());
    assert_eq!(f.h.app.session.commits(), f.commits);
}

#[test]
fn retry_previous_refuses_a_changed_source_even_with_the_same_selection() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir, task) = quick_copy_with_pending_paste(1);
    let app = &mut f.h.app;
    assert!(app.run("develop.pastePrevious", json!({})).is_err());
    assert!(app.ui.dialog.is_some());
    let source = app.session.previous_active.unwrap();
    app.session.set_develop(source, DevelopSettings::default(), "Replaced").unwrap();
    app.run("activity.cancel", json!({"id":task})).unwrap();
    let commits = app.session.commits();
    let r = dispatch(&mut f.h, "ui.dialog.confirm", json!({}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(f.h.app.ui.dialog.is_none());
    assert_eq!(f.h.app.session.commits(), commits);
}

fn cancel_pending(h: &mut Headless, task: u64) {
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::PasteSettings { .. })));
    assert!(h.app.session.activity.list().iter().any(|t| t.id == task && !t.cancelling));
    h.app.run("activity.cancel", json!({"id": task})).unwrap();
}

#[test]
fn confirmed_paste_save_error_stays_visible_after_the_next_frame() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (session, fail_writes) = super::quit_unsaved::demo_with_write_failure();
    let (mut s, targets) = Fixture::with_ai_source_in(session);
    s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();
    s.execute("develop.copy", &json!({"groups": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": targets})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1800.0, 1200.0], 1.0);
    assert!(h.settle(WAIT));
    let dir = tempfile::tempdir().unwrap();
    let task = start_pending_paste(&mut h.app, &dir, &targets);
    h.app.run("library.select", json!({"ids": [targets[0]]})).unwrap();
    assert_eq!(h.app.run_typed("develop.paste", json!({})).unwrap_err().kind, lightcraft_engine::ErrorKind::AiPasteOverlap);
    cancel_pending(&mut h, task);
    h.app.session.segment_poll();
    fail_writes(true);
    let (req, _) = crate::ControlRequest::new("ui.dialog.confirm", json!({}));
    let crate::control::Outcome::Done(reply) = crate::control::handle(&mut h.app, &h.view.ctx, &req) else { panic!("missing reply") };
    assert_eq!(reply["ok"], false, "{reply}");
    let error = reply["error"].as_str().unwrap();
    assert!(error.contains("drive unplugged") && error.contains("will retry") && !error.contains("discarded"), "{error}");
    assert!(h.app.ui.dialog.is_none(), "the paste has already been applied");
    h.step();
    let notice = &h.app.ui.toast.as_ref().unwrap().0;
    assert!(notice.contains("drive unplugged") && notice.contains("will retry"), "{notice}");
    assert_eq!(h.app.session.develop_of(targets[0]).unwrap().light.exposure, 0.7);
    assert!(h.app.session.develop_of(targets[1]).unwrap().masks.is_empty());
    fail_writes(false);
    h.app.session.persist().unwrap();
    let commits = h.app.session.commits();
    h.step();
    assert!(h.app.session.unsaved().is_none());
    assert_eq!(h.app.session.commits(), commits);
    assert_eq!(h.app.ui.toast.as_ref().unwrap().0, "Library saved");
}

#[test]
fn quick_copy_of_a_manual_mask_waits_for_the_ai_batch() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir, task) = quick_copy_with_pending_paste(2);
    let app = &mut f.h.app;
    let source = app.session.previous_active.unwrap();
    app.run("library.select", json!({"ids": [source]})).unwrap();
    let mut manual = DevelopSettings::default();
    manual.light.exposure = -0.5;
    app.session.set_develop(source, manual, "Source").unwrap();
    app.run("mask.add", json!({"kind": "radial"})).unwrap();
    // Dispatch the actual chords without a frame that could poll the test model.
    let ctx = egui::Context::default();
    let press = |app: &mut LightcraftApp, key| {
        let modifiers = egui::Modifiers::COMMAND;
        let event = egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers };
        let input = egui::RawInput { events: vec![egui::Event::ModifiersChanged(modifiers), event], ..Default::default() };
        ctx.run_ui(input, |ui| crate::shortcuts::handle(app, ui.ctx())).textures_delta.clear();
    };
    press(app, egui::Key::C);
    assert_eq!(app.session.clipboard.as_ref().unwrap()["masks"], json!(app.session.develop_of(source).unwrap().masks));
    app.run("library.select", json!({"ids": [f.ids[0]]})).unwrap();
    let commits = app.session.commits();
    for params in [json!({"id": f.ids[1]}), json!({"groups": ["light"]})] {
        assert_eq!(app.run_typed("develop.paste", params).unwrap_err().kind, lightcraft_engine::ErrorKind::AiPasteOverlap);
        assert!(app.ui.dialog.is_none());
    }
    press(app, egui::Key::V);
    assert_eq!(app.session.commits(), commits);
    for (id, before) in f.ids.into_iter().zip(&f.before) {
        assert!(Arc::ptr_eq(&app.session.develop_of(id).unwrap(), before));
    }
    assert_eq!(app.session.activity.list()[0].id, task);
    cancel_pending(&mut f.h, task);
    let app = &mut f.h.app;
    let (req, _) = crate::ControlRequest::new("ui.dialog.confirm", json!({}));
    let crate::control::Outcome::Done(reply) = crate::control::handle(app, &ctx, &req) else { panic!("missing reply") };
    assert_eq!(reply["ok"], true, "{reply}");
    let after = app.session.develop_of(f.ids[0]).unwrap();
    assert_eq!(after.light.exposure, -0.5);
    assert_eq!(after.masks, f.before[0].masks);
    assert!(Arc::ptr_eq(&app.session.develop_of(f.ids[1]).unwrap(), &f.before[1]));
}

#[test]
fn overlapping_ai_paste_offers_a_confirmed_retry_without_masking() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir, task) = quick_copy_with_pending_paste(1);
    let app = &mut f.h.app;
    // Explicit targets and groups must never be replaced by the saved selection.
    for params in [json!({"ids": [f.ids[0]]}), json!({"groups": ["masks"]})] {
        assert!(app.run("develop.paste", params).is_err());
        assert!(app.ui.dialog.is_none());
    }
    let refusal = app.run_typed("develop.paste", json!({})).unwrap_err();
    assert_eq!(refusal.kind, lightcraft_engine::ErrorKind::AiPasteOverlap);
    assert_eq!(app.session.commits(), f.commits);
    // A generic confirmation over the control channel must not risk the pending batch.
    let (req, _) = crate::ControlRequest::new("ui.dialog.confirm", json!({}));
    let crate::control::Outcome::Done(reply) = crate::control::handle(app, &egui::Context::default(), &req) else { panic!("missing reply") };
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(app.session.commits(), f.commits);
    assert!(matches!(&app.ui.dialog, Some(Dialog::PasteSettings { groups, .. }) if groups == &["light"]));
    cancel_pending(&mut f.h, task);
    let app = &mut f.h.app;
    let dialog = app.ui.dialog.take().unwrap();
    crate::dialogs::confirm_dialog(app, &dialog).unwrap();
    assert_eq!(app.session.commits(), f.commits + 1);
    for (id, before) in f.ids.into_iter().zip(&f.before) {
        let after = app.session.develop_of(id).unwrap();
        assert_eq!(after.light.exposure, 0.7);
        assert_eq!(after.masks, before.masks);
    }
    assert_eq!(app.session.activity.list().len(), 1);
    assert!(!app.session.segmenter.download_status().running);
}

// Draw the installed dialog without the main loop polling the synthetic SAM job.
fn toggle_paste_light(h: &mut Headless) {
    let mut frame = |events| {
        let raw = crate::headless::HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, events);
        h.time += 1.0 / 60.0;
        crate::widgets::take_registries(&h.view.ctx);
        h.view.run(raw, |ui| crate::dialogs::show(&mut h.app, ui.ctx(), false));
        crate::widgets::take_registries(&h.view.ctx).0
    };
    for _ in 0..3 {
        frame(vec![]);
    }
    let pos = frame(vec![]).into_iter().find(|(name, _)| name == "pasteGroup:light").unwrap().1.center();
    frame(vec![egui::Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        frame(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
    }
}

#[test]
fn profile_paste_retry_only_waits_for_work_on_edited_photos() {
    use lightcraft_engine::cmd::lut_profiles::{LookInfo, LutProfile};

    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    for also_pending in [false, true] {
        let (mut f, _dir, protected) = quick_copy_with_pending_paste(1);
        let app = &mut f.h.app;
        let kept = f.ids[0];
        let camera = &app.session.catalog.photo(kept).unwrap().meta.camera;
        let other = app.session.catalog.photos().find(|p| &p.meta.camera != camera && !p.meta.camera.is_empty()).unwrap();
        let (fits, camera_model) = (other.id, other.meta.camera.clone());
        if also_pending {
            assert_eq!(app.run("develop.paste", json!({"id": fits, "groups": ["masks"]})).unwrap()["queued"], true);
        }
        app.session.lut_profiles.push(LutProfile {
            id: "lut:restricted".into(),
            name: "Restricted".into(),
            imported_as: None,
            file: String::new(),
            group: String::new(),
            look: Some(LookInfo { camera_model, ..Default::default() }),
        });
        app.run("library.select", json!({"ids": [fits]})).unwrap();
        app.run("develop.profile", json!({"id": "lut:restricted"})).unwrap();
        app.run("develop.set", json!({"control": "light.exposure", "value": 1.0})).unwrap();
        app.run("develop.copy", json!({"groups": ["profile"]})).unwrap();
        app.run("develop.copy", json!({"groups": "all"})).unwrap();
        app.session.undo_step().unwrap();
        app.session.undo_step().unwrap();
        app.run("library.select", json!({"ids": [kept, fits]})).unwrap();
        assert_eq!(app.run_typed("develop.paste", json!({})).unwrap_err().kind, lightcraft_engine::ErrorKind::AiPasteOverlap);
        // Adding Light now edits the protected photo too. Check the real command,
        // even when a profile alone would leave that photo unchanged.
        toggle_paste_light(&mut f.h);
        let commits = f.h.app.session.commits();
        assert_eq!(dispatch(&mut f.h, "ui.dialog.confirm", json!({}))["ok"], false);
        assert_eq!(f.h.app.session.commits(), commits);
        toggle_paste_light(&mut f.h);
        if also_pending {
            assert_eq!(dispatch(&mut f.h, "ui.dialog.confirm", json!({}))["ok"], false);
            let task = f.h.app.session.activity.list().into_iter().find(|t| t.id != protected).unwrap().id;
            cancel_pending(&mut f.h, task);
        }
        let app = &mut f.h.app;
        let dialog = app.ui.dialog.take().unwrap();
        let result = crate::dialogs::confirm_dialog(app, &dialog).unwrap();
        assert_eq!(result["changed"], 1);
        assert_eq!(result["keptOwnProfile"], 1);
        assert_eq!(app.session.develop_of(fits).unwrap().profile.id, "lut:restricted");
        assert!(Arc::ptr_eq(&app.session.develop_of(kept).unwrap(), &f.before[0]));
        assert!(app.session.activity.list().iter().any(|t| t.id == protected && !t.cancelling));
    }
}

#[test]
fn paste_retry_refuses_a_replacement_ai_batch_on_the_same_photo() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir, first) = quick_copy_with_pending_paste(1);
    assert!(f.h.app.run("develop.paste", json!({})).is_err());
    let app = &mut f.h.app;
    let other = app.session.visible_cloned()[3];
    let before = app.session.develop_of(other).unwrap();
    app.session.activity.cancel(first).unwrap();
    let replacement = app.session.execute("develop.pastePrevious", &json!({"ids": [f.ids[0], other], "groups": ["masks"]})).unwrap();
    assert_eq!(replacement["pending"], true);
    assert_eq!(replacement["targets"], 2);
    let dialog = app.ui.dialog.take().unwrap();
    assert!(crate::dialogs::confirm_dialog(app, &dialog).is_err());
    assert_eq!(app.session.commits(), f.commits);
    assert_eq!(app.session.develop_of(other).unwrap(), before);
    for (id, before) in f.ids.into_iter().zip(&f.before) {
        assert_eq!(&app.session.develop_of(id).unwrap(), before);
    }
    assert_eq!(app.session.activity.list()[0].id, replacement["task"]);
}

#[test]
fn paste_retry_ignores_ai_work_queued_for_unrelated_photos() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir, task) = quick_copy_with_pending_paste(1);
    assert!(f.h.app.run("develop.paste", json!({})).is_err());
    let app = &mut f.h.app;
    let other = app.session.visible_cloned()[3];
    let unrelated = app.session.execute("develop.pastePrevious", &json!({"ids": [other], "groups": ["masks"]})).unwrap();
    assert_eq!(unrelated["queued"], true);
    app.run("activity.cancel", json!({"id":task})).unwrap();
    let dialog = app.ui.dialog.take().unwrap();
    let result = crate::dialogs::confirm_dialog(app, &dialog).unwrap();
    assert_eq!(result["changed"], f.ids.len());
}

#[test]
fn paste_retry_refuses_a_different_selection_even_when_the_count_is_unchanged() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir) = quick_copy_without_sam();
    assert!(f.h.app.run("develop.paste", json!({})).is_err());
    let other = f.h.app.session.visible_cloned()[3];
    let before = f.h.app.session.develop_of(other).unwrap();
    request(&mut f.h, "engine.execute", json!({"command": "library.select", "params": {"ids": [f.ids[0], other]}}));
    let r = f.h.request("ui.dialog.confirm", json!({}), WAIT);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(f.h.app.ui.toast.as_ref().unwrap().0, r["error"]);
    assert!(f.h.app.ui.dialog.is_none());
    assert_eq!(f.h.app.session.develop_of(other).unwrap(), before);
    f.unchanged();
}

#[test]
fn paste_retry_refuses_replaced_clipboard_with_the_same_groups() {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut f, _dir) = quick_copy_without_sam();
    assert!(f.h.app.run("develop.paste", json!({})).is_err());
    assert!(f.h.settle(WAIT));
    // Copy the active destination without moving the selection.
    request(&mut f.h, "engine.execute", json!({"command": "develop.copy", "params": {"groups": "all"}}));
    let copy_notice = f.h.app.ui.toast.as_ref().map(|t| t.0.clone());
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    f.unchanged();
    assert!(f.h.app.ui.dialog.is_none());
    assert_ne!(Some(&f.h.app.ui.toast.as_ref().unwrap().0), copy_notice.as_ref());
}

#[test]
fn selected_settings_refusal_keeps_choices_and_allows_retry_without_masks() {
    let mut f = Fixture::new();
    open_dialog(&mut f.h);
    request(&mut f.h, "ui.clickWidget", json!({"id": "pasteGroup:light"}));
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    f.unchanged();
    f.visible_error();
    assert!(matches!(&f.h.app.ui.dialog, Some(Dialog::PasteSettings { groups, .. }) if groups == &["masks"]));
    // The user can correct the existing choices without opening a new dialog or copying again.
    request(&mut f.h, "ui.clickWidget", json!({"id": "pasteGroup:masks"}));
    request(&mut f.h, "ui.clickWidget", json!({"id": "pasteGroup:light"}));
    request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    assert!(f.h.app.ui.dialog.is_none());
    assert_eq!(f.h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Settings pasted"));
    for id in f.ids {
        assert_eq!(f.h.app.session.develop_of(id).unwrap().light.exposure, 0.7);
    }
    assert_eq!(f.h.app.session.commits(), f.commits + 1);
    f.h.app.session.undo_step().unwrap();
    for (i, id) in f.ids.into_iter().enumerate() {
        assert_eq!(f.h.app.session.develop_of(id).unwrap(), f.before[i]);
    }
}

#[test]
fn control_confirmation_keeps_refused_paste_choices_too() {
    let mut f = Fixture::new();
    open_dialog(&mut f.h);
    let r = f.h.request("ui.dialog.confirm", json!({}), WAIT);
    assert_eq!(r["ok"], false, "{r}");
    f.unchanged();
    f.visible_error();
    assert!(matches!(&f.h.app.ui.dialog, Some(Dialog::PasteSettings { groups, .. }) if groups == &["light", "masks"]));
}

#[test]
fn successful_synchronous_batch_pastes_announce_completion_from_both_commands() {
    for command in ["develop.paste", "develop.pastePrevious"] {
        let mut f = Fixture::new();
        let r = f.h.app.run(command, json!({"groups": ["light"]})).unwrap();
        assert_eq!(r["changed"], 2);
        assert_eq!(f.h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Settings pasted"));
        assert!(f.h.app.session.activity.list().is_empty());
    }
}

fn click_painted(h: &mut Headless, label: &str) {
    let p = h
        .view
        .painted_shapes()
        .into_iter()
        .find_map(|shape| match shape {
            egui::epaint::Shape::Text(text) if text.galley.job.text == label && text.pos.y < h.size.y - 80.0 => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("{label} not painted: {:?}", h.painted_text()));
    request(h, "ui.click", json!({"x": p.x, "y": p.y}));
}

#[test]
fn both_context_menu_paste_actions_report_refusal_for_the_whole_selection() {
    for selected_settings in [false, true] {
        let mut f = Fixture::new();
        f.h.app.ui.view = crate::state::ViewMode::PhotoGrid;
        assert!(f.h.settle(WAIT));
        request(&mut f.h, "ui.clickWidget", json!({"id": format!("thumb:{}", f.ids[0].0), "button": "right"}));
        f.h.step();
        if selected_settings {
            click_painted(&mut f.h, "Paste Selected Settings…");
            assert!(f.h.settle(WAIT));
            request(&mut f.h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
            assert!(matches!(f.h.app.ui.dialog, Some(Dialog::PasteSettings { .. })));
        } else {
            click_painted(&mut f.h, "Paste Edit Settings");
        }
        f.unchanged();
        f.visible_error();
        assert_eq!(f.h.app.session.selection.ids, f.ids);
    }
}
