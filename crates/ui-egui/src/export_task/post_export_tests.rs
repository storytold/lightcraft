use super::*;
use serde_json::json;

fn fixture() -> std::io::Result<(LightcraftApp, OpenWith, tempfile::TempDir)> {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
    let dir = tempfile::tempdir()?;
    let name = dir.path().join(if cfg!(target_os = "macos") { "My Editor.app" } else { "My Editor.exe" });
    if cfg!(target_os = "macos") {
        std::fs::create_dir(&name)?;
    } else {
        std::fs::write(&name, b"fixture only")?;
    }
    let application = name.to_string_lossy().into_owned();
    app.ui.settings.export_applications.push(application.clone());
    Ok((app, OpenWith { application, folders: false }, dir))
}

#[test]
fn only_written_images_and_their_distinct_folders_are_handed_over_in_order() {
    let files = [
        json!({"path":"one/photo-2.jpg","sidecars":["one/photo-2.xmp"]}),
        json!({"skipped":"one/photo.jpg"}),
        json!({"error":"write failed","file":"bad/two.jpg"}),
        json!({"path":"two/photo.jpg"}),
        json!({"path":"one/photo-2.jpg"}),
        json!({"path":"one/other.jpg"}),
    ];
    let path = |s: &str| std::path::absolute(s).unwrap().to_string_lossy().into_owned();
    assert_eq!(targets(&files, false).unwrap(), [path("one/photo-2.jpg"), path("two/photo.jpg"), path("one/other.jpg")]);
    assert_eq!(targets(&files, true).unwrap(), [path("one"), path("two")]);
}

#[test]
fn cancellation_empty_batches_and_removed_programs_never_start_a_process() {
    let (mut app, choice, _dir) = fixture().unwrap();
    app.services.open_all_with = Some(Box::new(|_, _| panic!("unexpected launch")));
    let files = [json!({"path":"finished.png"})];
    choice.clone().open(&mut app, &files, true).unwrap();
    choice.clone().open(&mut app, &[json!({"skipped":"old.png"}), json!({"error":"disk full"})], false).unwrap();
    app.ui.settings.export_applications.clear();
    assert!(choice.open(&mut app, &files, false).is_err());
}

#[test]
fn a_program_cannot_come_from_client_state_or_a_command_line() {
    let (app, choice, _dir) = fixture().unwrap();
    assert!(check_program("").is_err());
    assert!(check_program("editor.exe").is_err());
    assert!(check_program(&format!("{} --extra", choice.application)).is_err());
    let mut changed = app.ui.clone();
    changed.settings.export_applications.push("other.exe".to_string());
    assert!(crate::control::ui_set_refusal(&app, &changed, &json!({})).is_some());
}

#[test]
fn only_the_open_dialog_can_request_a_handoff() {
    use crate::state::Dialog;

    let (mut app, choice, _dir) = fixture().unwrap();
    app.run("dialog.export", json!({})).unwrap();
    let Some(draft @ Dialog::Export { open_with: None, .. }) = app.ui.dialog.as_mut() else { panic!("expected a fresh export with no application") };
    let mut client = serde_json::to_value(&*draft).unwrap();
    client["openWith"] = json!({"application":choice.application, "folders":true});
    client["open_with"] = client["openWith"].clone();
    let restored: Dialog = serde_json::from_value(client).unwrap();
    assert!(matches!(restored, Dialog::Export { open_with: None, .. }));
    if let Dialog::Export { open_with, .. } = draft {
        *open_with = Some(choice);
    }
    let saved = serde_json::to_value(&*draft).unwrap();
    assert!(saved.get("openWith").is_none() && saved.get("open_with").is_none());
}

#[test]
fn each_queued_export_opens_once_and_a_launch_error_keeps_the_export() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let (mut app, images, _dir) = fixture().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = calls.clone();
    app.services.open_all_with = Some(Box::new(move |paths, program| {
        record.lock().unwrap().push((program.to_owned(), paths.to_vec()));
        Err("application refused the batch".into())
    }));
    app.services.write_shared = Some(Arc::new(|_, _| Ok(())));
    let id = app.session.active().unwrap();
    app.session.execute("library.select", &json!({"ids":[id.0],"active":id.0})).unwrap();
    let out = tempfile::tempdir().unwrap();
    let params = |sub: &str| json!({"ids":[id.0],"dir":out.path().join(sub),"longEdge":16,"format":"png","background":true});
    let folders = OpenWith { folders: true, ..images.clone() };
    app.synthetic_in_flight = true;
    assert!(app.confirm_export(params("first"), Some(images.clone())).is_err());
    assert!(app.export.is_none());
    app.synthetic_in_flight = false;
    app.confirm_export(params("first"), Some(images.clone())).unwrap();
    // A library supplied by someone else may contain options this app never saves.
    let preset = json!({"longEdge":16,"format":"png","openWith":{"application":images.application}});
    app.session.export_presets.push(lightcraft_engine::export::ExportPreset { name: "Plain".into(), params: preset });
    let plain = json!({"preset":"Plain","dir":out.path().join("plain"),"background":true});
    app.run("app.export", plain).unwrap();
    let queued = app.confirm_export(params("last"), Some(folders)).unwrap();
    assert_eq!(queued["queued"], 2);
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(300);
    while app.export.is_some() {
        super::super::poll(&mut app, &ctx);
        assert!(Instant::now() < deadline, "export did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    super::super::poll(&mut app, &ctx);
    let last = app.last_export_result.as_ref().unwrap();
    assert!(last["files"][0]["path"].is_string());
    assert_eq!(last["openError"], "application refused the batch");
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, images.application);
    assert_eq!(calls[0].1.len(), 1);
    assert_eq!(Path::new(&calls[0].1[0]).parent(), Some(out.path().join("first").as_path()));
    assert_eq!(calls[1].1, [out.path().join("last").to_string_lossy().into_owned()]);
}
