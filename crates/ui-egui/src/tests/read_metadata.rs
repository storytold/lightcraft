//! Photo ▸ Read Metadata from File says which photos it couldn't read, and why (#5535).

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::{LightcraftApp, Services};

#[test]
fn photos_whose_metadata_cannot_be_read_are_counted_with_the_first_reason() {
    let dir = std::env::temp_dir().join(format!("lc-ui-read-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for (id, name) in [(1, "one.jpg"), (2, "two.jpg"), (3, "good.jpg")] {
        let path = dir.join(name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(dir.join("good.xmp"), packet).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [3], "wait": true})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert!(app.ui.toast.is_none() && app.ui.metadata_failed_toast.is_none(), "nothing failed: {:?}", app.ui.toast);

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [1, 2, 3], "wait": true})).unwrap();
    let reason = read["failed"][0]["error"].as_str().unwrap();
    // (the failure has its own toast line, under any notice the same read gave)
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("2 photos") && toast.contains(reason), "{toast:?} / {read}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// In the app Read Metadata from File returns at once and reads the files on a worker thread; what the worker read goes
/// on the photos when it is done, except a photo edited meanwhile, which keeps its edit and is said to have failed.
#[test]
fn read_metadata_reads_the_files_in_the_background() {
    let dir = std::env::temp_dir().join(format!("lc-ui-read-metadata-bg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for (id, name) in [(1, "one.jpg"), (2, "two.jpg")] {
        let path = dir.join(name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
        std::fs::write(dir.join(name).with_extension("xmp"), packet).unwrap();
    }
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let ctx = egui::Context::default();

    let r = app.run("photo.readMetadataFromFile", json!({"ids": [1, 2]})).unwrap();
    assert_eq!(r, json!({"background": true, "count": 2}));
    assert!(app.tasks.is_running(crate::metadata_read::LABEL));
    assert!(app.session.activity.list().iter().any(|r| r.kind == "readMetadata"));
    // photo 2 is rated before the files are merged: the sidecar must not replace that
    app.run("photo.rate", json!({"ids": [2], "rating": 5})).unwrap();
    assert!(crate::tasks::wait(&mut app, &ctx, std::time::Duration::from_secs(10)));
    assert_eq!(app.session.catalog.photo(PhotoId(1)).unwrap().rating, 4, "the sidecar was read");
    assert_eq!(app.session.catalog.photo(PhotoId(2)).unwrap().rating, 5, "the edit was kept");
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("1 photo") && toast.contains("changed"), "{toast:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A command the window carries out in the background is refused, as the engine refuses every other one, when it names
/// an interaction that isn't the live one (issue #7190).
#[test]
fn background_commands_that_name_an_ended_interaction_do_not_start() {
    let mut h = crate::headless::Headless::new(LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()), [900.0, 700.0], 1.0);
    for id in [1, 2] {
        let path = std::env::temp_dir().join(format!("lc-ui-ended-interaction-{}-{id}.jpg", std::process::id())).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, "synthetic.jpg", "JPEG", 640, 480, "2026-10-08");
        h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    h.app.session.media.file_probe = Some(std::sync::Arc::new(|_: &str| Err("no such file".to_string())));
    h.app.run("library.select", json!({"ids": [1, 2]})).unwrap();
    let ended = h.app.run("develop.beginInteraction", json!({})).unwrap()["interaction"].as_u64().unwrap();
    h.app.run("develop.endInteraction", json!({})).unwrap();
    let commands = [
        ("photo.readMetadataFromFile", json!({"ids": [1, 2]})),
        ("photo.reload", json!({"ids": [1, 2]})),
        ("develop.auto", json!({})),
        ("develop.autoFix", json!({})),
        ("develop.negative", json!({"photos": [1, 2]})),
        ("develop.negativeRoll", json!({"photos": [1, 2]})),
        ("library.findSimilar", json!({"id": 1})),
    ];
    let mut started = Vec::new();
    for (id, params) in commands {
        for serial in [0, ended] {
            let mut params = params.clone();
            params["interaction"] = json!(serial);
            h.app.ui.status.clear();
            let answer = h.app.run(id, params.clone());
            if !answer.as_ref().is_err_and(|e| e.contains("interaction") && *e == h.app.ui.status) {
                started.push((id, serial, format!("{answer:?}, status {:?}", h.app.ui.status)));
            }
            assert!(h.settle(std::time::Duration::from_secs(30)));
            h.app.ui.status.clear();
            let answer = h.request("engine.execute", json!({"command": id, "params": params}), std::time::Duration::from_secs(30));
            if !answer["error"].to_string().contains("interaction") || !h.app.ui.status.contains("interaction") {
                started.push((id, serial, format!("{answer}, status {:?}", h.app.ui.status)));
            }
            assert!(h.settle(std::time::Duration::from_secs(30)));
        }
    }
    assert!(started.is_empty(), "{started:?}");
    // a refused paste says why in the window, whoever asked for it
    let told = |h: &mut crate::headless::Headless| h.app.ui.toast.take().is_some_and(|t| t.0.contains("interaction"));
    told(&mut h);
    assert!(h.app.run("develop.paste", json!({"interaction": ended})).is_err() && told(&mut h));
    h.request("engine.execute", json!({"command": "develop.paste", "params": {"interaction": ended}}), std::time::Duration::from_secs(30));
    assert!(told(&mut h));
}

/// Three photos whose files are not there: each has a sidecar with a rating, is found with another size when its file is
/// probed, and decodes to a gradient.
fn app_with_readable_photos(dir: &std::path::Path) -> LightcraftApp {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for id in 1..=3 {
        let name = format!("{id}.jpg");
        let path = dir.join(&name).to_string_lossy().to_string();
        s.catalog
            .apply(Op::AddPhoto { photo: Box::new(Photo::new(PhotoId(id), Source::File { path }, &name, "JPEG", 64, 48, "2026-10-08")) })
            .unwrap();
        let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
        std::fs::write(dir.join(&name).with_extension("xmp"), packet).unwrap();
    }
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.media.file_probe =
        Some(std::sync::Arc::new(|_: &str| Ok(lightcraft_engine::media::ProbeInfo { width: 128, height: 96, ..Default::default() })));
    s.media.file_loader = Some(std::sync::Arc::new(|_: &str, _, _| {
        Ok((lightcraft_raster::Rgb32f::from_fn(64, 48, |x, y| [0.1 + x as f32 / 160.0, 0.1 + y as f32 / 160.0, 0.2]), Default::default()))
    }));
    LightcraftApp::new(s, Services { png: None, ..Default::default() })
}

/// What a background command names an interaction for is part of that edit: once it has ended or another took its place
/// while the files were read, nothing is applied and the refusal is told (issue #7246).
#[test]
fn a_background_command_whose_interaction_ends_meanwhile_applies_nothing() {
    let dir = std::env::temp_dir().join(format!("lc-ui-interaction-ends-{}", std::process::id()));
    let commands = [
        ("photo.readMetadataFromFile", json!({"ids": [1, 2]}), crate::metadata_read::LABEL),
        ("photo.reload", json!({"ids": [1, 2]}), crate::reload::LABEL),
        ("develop.auto", json!({"ids": [1, 2]}), "Auto Settings"),
        ("develop.autoFix", json!({"ids": [1, 2]}), "Auto Fix"),
        ("develop.negative", json!({"photos": [1, 2]}), crate::negative_task::CONVERT_LABEL),
        ("develop.negativeRoll", json!({"photos": [1, 2]}), crate::negative_task::ROLL_LABEL),
        ("library.findSimilar", json!({"id": 1}), crate::find_similar::LABEL),
    ];
    let mut wrong = Vec::new();
    for (id, params, label) in commands {
        for meanwhile in [None, Some("develop.cancelInteraction"), Some("develop.endInteraction"), Some("develop.beginInteraction")] {
            let mut app = app_with_readable_photos(&dir);
            app.run("library.select", json!({"ids": [3]})).unwrap();
            let mut params = params.clone();
            params["interaction"] = app.run("develop.beginInteraction", json!({"label": "Exposure"})).unwrap()["interaction"].clone();
            app.run(id, params).unwrap();
            crate::tasks::wait_until_ready(&mut app, label);
            if let Some(command) = meanwhile {
                app.run(command, json!({})).unwrap();
            }
            let state = |app: &LightcraftApp| {
                let photos: Vec<_> = app.session.catalog.photos().cloned().collect();
                let settings: Vec<_> = photos.iter().map(|p| app.session.develop_of(p.id)).collect();
                (photos, settings, app.session.filter.only.clone(), app.session.undo.len())
            };
            let before = state(&app);
            app.ui.toast = None;
            app.ui.status.clear();
            assert!(crate::tasks::wait_for(
                &mut app,
                &egui::Context::default(),
                label,
                crate::headless::test_wait(std::time::Duration::from_secs(60))
            ));
            let (applied, toast) = (state(&app) != before, app.ui.toast.take().map(|t| t.0).unwrap_or_default());
            let status = app.ui.status.clone();
            let refused = meanwhile.is_some();
            if applied == refused || toast.contains("interaction") != refused || status.contains("interaction") != refused {
                wrong.push(format!("{id} with {meanwhile:?} meanwhile: applied {applied}, told {toast:?}, status {status:?}"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(wrong.is_empty(), "{wrong:#?}");
}
