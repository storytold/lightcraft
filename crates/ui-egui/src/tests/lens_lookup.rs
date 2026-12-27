//! Enable Lens Corrections looks up again only the photos it switched on (and selected photos that already had
//! corrections on): with Auto Sync off the other selected photos are left alone.

use lightcraft_engine::Session;
use serde_json::json;

#[test]
fn ticking_lens_corrections_looks_up_only_the_photos_it_changed() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    let active = s.selection.active.unwrap();
    assert!(s.selection.ids.len() > 2);
    let lp = |s: &Session| s.selection.ids.iter().filter(|id| s.catalog.photo(**id).unwrap().develop.optics.lens_profile).count();
    assert_eq!(lp(&s), 0);
    // Auto Sync off: only the active photo is changed, so only it is looked up
    s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": true}}})).unwrap();
    assert_eq!(crate::lens_db::to_look_up(&s, active), vec![active]);
    // Auto Sync on: every selected photo now has corrections on, and each is looked up once
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    let active = s.selection.active.unwrap();
    s.auto_sync = true;
    s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": true}}})).unwrap();
    assert_eq!(lp(&s), s.selection.ids.len());
    let ids = crate::lens_db::to_look_up(&s, active);
    assert_eq!(ids.len(), s.selection.ids.len());
    assert_eq!(ids.first(), Some(&active));
}

/// A lookup's results are dropped when the lens database was reloaded while the files were read (the probe may have
/// used the old one); the next frame looks the photos up again.
#[test]
fn a_database_reloaded_during_a_lookup_makes_its_results_stale() {
    let app = crate::LightcraftApp::new(Session::with_demo(), crate::Services { png: None, ..Default::default() });
    let key = crate::lens_db::lookup_key(&app);
    assert_eq!(crate::lens_db::lookup_key(&app), key);
    lightcraft_engine::lens_profiles::reload();
    assert_ne!(crate::lens_db::lookup_key(&app), key);
}

/// Photos that have a database profile (or named no lens) are read again only when the database's files were
/// replaced, never at every start, library switch or folder selection: a big library isn't read at each launch.
#[test]
fn photos_with_a_profile_are_read_again_only_when_the_database_was_replaced() {
    use crate::lens_db::look_up_again;
    assert!(!look_up_again(None, (1, 1, 0, 0), false), "a start with the database already there");
    assert!(!look_up_again(Some((1, 1, 0, 0)), (2, 2, 0, 0), false), "another library, or the folder selected again");
    assert!(look_up_again(Some((1, 1, 0, 0)), (1, 2, 1, 0), false), "a download replaced it");
    assert!(look_up_again(None, (1, 2, 1, 0), false), "replaced before the first lookup");
    assert!(look_up_again(Some((1, 1, 0, 0)), (1, 2, 0, 1), true), "a choice was remembered");
    // a Choose and a Forget while a lookup was running: nothing is left to replace a profile with
    assert!(!look_up_again(Some((1, 1, 0, 0)), (1, 3, 0, 1), false), "the choice was forgotten before the lookup could start");
}

fn in_lens_db_child(test: &str) -> bool {
    // The lens database is process-wide. Give the test its own database without changing
    // which database the other UI tests use.
    const CHILD: &str = "LIGHTCRAFT_TEST_LENS_LOOKUP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lenses.xml"),
            r#"<lensdatabase>
                <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
                <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
                    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
            </lensdatabase>"#,
        )
        .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(CHILD, "1")
            .env(lightcraft_engine::lens_profiles::ENV, dir.path())
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && out.contains("1 passed"), "{out}\n{}", String::from_utf8_lossy(&output.stderr));
        return false;
    }
    true
}

#[test]
fn explicit_local_lookups_survive_only_same_library_database_changes() {
    use std::sync::Arc;
    use std::time::Duration;

    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use lightcraft_engine::{lens_profiles, media::ProbeInfo};

    use crate::lens_db::{LABEL, tick};

    if !in_lens_db_child("tests::lens_lookup::explicit_local_lookups_survive_only_same_library_database_changes") {
        return;
    }

    let library = || {
        let mut session = Session::new();
        for n in 1..=4 {
            let name = format!("{n}.cr3");
            let mut photo = Photo::new(PhotoId(n), Source::File { path: format!("/photos/{name}") }, &name, "CR3", 600, 400, "");
            photo.kind = MediaKind::Raw;
            photo.local = n != 4;
            photo.meta.camera = "Testcam TC-1".into();
            photo.meta.lens = "50mm F1.8".into();
            session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        session.media.file_probe = Some(Arc::new(|_| Ok(ProbeInfo::default())));
        session
    };
    let mut app = crate::LightcraftApp::new(library(), Default::default());
    let ctx = egui::Context::default();
    let finish_batch = |app: &mut crate::LightcraftApp| {
        assert!(app.tasks.is_running(LABEL));
        assert!(crate::tasks::wait_for(app, &ctx, LABEL, Duration::from_secs(10)));
    };
    let checked = |app: &crate::LightcraftApp, n| !app.session.catalog.photo(PhotoId(n)).unwrap().lens_checked.is_empty();
    let queue = |app: &mut crate::LightcraftApp, n| app.ui.lens_lookup_queue(app.session.library_generation()).push(PhotoId(n));

    tick(&mut app);
    finish_batch(&mut app);
    tick(&mut app);
    assert!(checked(&app, 4));
    assert!(!checked(&app, 1));
    assert!(!checked(&app, 2));

    queue(&mut app, 1);
    tick(&mut app);
    queue(&mut app, 2);
    lens_profiles::replaced();
    tick(&mut app);
    finish_batch(&mut app);
    tick(&mut app);
    finish_batch(&mut app); // replacement sweep leaves Local files for the explicit lookup
    assert!(!checked(&app, 1));
    assert!(!checked(&app, 2));
    tick(&mut app);
    finish_batch(&mut app);
    tick(&mut app);
    assert!(checked(&app, 1));
    assert!(checked(&app, 2));

    queue(&mut app, 3);
    tick(&mut app);
    let row = app.session.activity.list().into_iter().find(|row| row.kind == "lensLookup").unwrap();
    app.session.activity.cancel(row.id).unwrap();
    lens_profiles::reload();
    finish_batch(&mut app);
    tick(&mut app);
    assert!(app.tasks.is_empty(), "a cancelled explicit lookup must not restart");
    assert!(!checked(&app, 3));

    queue(&mut app, 3);
    tick(&mut app);
    queue(&mut app, 1);
    app.session = library();
    queue(&mut app, 2); // the new library queues a photo before the first tick after the switch
    tick(&mut app);
    finish_batch(&mut app);
    tick(&mut app);
    finish_batch(&mut app);
    tick(&mut app);
    finish_batch(&mut app);
    tick(&mut app);
    assert!(!checked(&app, 1), "the queued ID belonged to the old library");
    assert!(checked(&app, 2), "the new library's request survived the switch");
    assert!(!checked(&app, 3), "the in-flight ID belonged to the old library");
}

#[test]
fn replacing_the_database_updates_local_profiles_committed_by_an_unfinished_lookup() {
    use std::sync::Arc;
    use std::time::Duration;

    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use lightcraft_engine::{import, lens_profiles, media::ProbeInfo};
    use lightcraft_geom::Orientation;
    use lightcraft_meta::Metadata;

    use crate::lens_db::{LABEL, tick};

    if !in_lens_db_child("tests::lens_lookup::replacing_the_database_updates_local_profiles_committed_by_an_unfinished_lookup") {
        return;
    }

    let profile = || {
        let db = lens_profiles::database().unwrap();
        let meta = Metadata {
            make: Some("Testcam".into()),
            model: Some("TC-1".into()),
            lens_model: Some("Testcam 50mm f/1.8".into()),
            focal_length: Some(50.0),
            ..Default::default()
        };
        lens_profiles::lookup(&db, &meta, 600.0, 400.0, Orientation::Normal).unwrap()
    };
    let add_raw = |session: &mut Session, n, local, lens| {
        let name = format!("{n}.cr3");
        let mut photo = Photo::new(PhotoId(n), Source::File { path: format!("/photos/{name}") }, &name, "CR3", 600, 400, "");
        photo.kind = MediaKind::Raw;
        photo.local = local;
        photo.meta.camera = "Testcam TC-1".into();
        photo.meta.lens = "50mm F1.8".into();
        photo.embedded_lens = lens;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    };
    let ctx = egui::Context::default();
    let finish_batch = |app: &mut crate::LightcraftApp| {
        assert!(app.tasks.is_running(LABEL));
        assert!(crate::tasks::wait_for(app, &ctx, LABEL, Duration::from_secs(10)));
    };
    let installed = |app: &crate::LightcraftApp, n| app.session.catalog.photo(PhotoId(n)).unwrap().embedded_lens.as_deref().copied();
    let xml = lens_profiles::dir().unwrap().join("lenses.xml");
    let original_xml = std::fs::read_to_string(&xml).unwrap();
    let replacement_xml = original_xml.replace("-0.01", "-0.05");
    let replace = || {
        std::fs::write(&xml, &replacement_xml).unwrap();
        lens_profiles::replaced();
    };

    #[derive(Debug)]
    enum Replacement {
        BeforeReload,
        WhileDraining,
        DuringSweep,
        AfterResume,
    }
    use Replacement::*;
    for when in [BeforeReload, WhileDraining, DuringSweep, AfterResume] {
        std::fs::write(&xml, &original_xml).unwrap();
        lens_profiles::reload();
        let old = profile();
        let requested = import::batch_size() as u64 + 1;
        let unrelated = requested + 1;
        let mut session = Session::new();
        for n in 1..=unrelated {
            add_raw(&mut session, n, true, (n == unrelated).then(|| Box::new(old)));
        }
        session.media.file_probe = Some(Arc::new(move |_| Ok(ProbeInfo { embedded_lens: Some(profile()), ..Default::default() })));
        let mut app = crate::LightcraftApp::new(session, Default::default());
        app.ui.lens_lookup_queue(app.session.library_generation()).extend((1..=requested).map(PhotoId));
        tick(&mut app);
        finish_batch(&mut app);
        let committed = (1..=requested).filter(|&n| installed(&app, n) == Some(old)).count();
        assert!(committed > 0 && committed < requested as usize);

        match when {
            BeforeReload => {
                replace();
                tick(&mut app); // Start replacing profiles before the reload.
            }
            WhileDraining => tick(&mut app), // Leave the old lookup's next batch in flight.
            DuringSweep => add_raw(&mut app.session, unrelated + 1, false, None),
            AfterResume => {}
        }
        lens_profiles::reload();
        tick(&mut app);
        if !matches!(when, BeforeReload) {
            assert!(app.ui.lens_replacement_ids.is_empty());
            replace();
            tick(&mut app);
        }
        let replacement = profile();
        assert_ne!(old, replacement);
        finish_batch(&mut app); // Discard the invalidated batch.

        for batch in 0..3 {
            tick(&mut app);
            if batch == 0 && matches!(when, DuringSweep) {
                assert!(app.tasks.is_running(LABEL), "the sweep is already planned");
                let promoted = (1..=requested).find(|&n| installed(&app, n) == Some(old)).unwrap();
                assert_eq!(app.session.execute("photo.addToLibrary", &json!({"ids": [promoted]})).unwrap()["added"], 1);
            }
            if !app.tasks.is_running(LABEL) {
                break;
            }
            finish_batch(&mut app);
        }
        tick(&mut app);
        for n in 1..=requested {
            assert_eq!(installed(&app, n), Some(replacement), "{when:?}, explicit photo {n}");
        }
        assert_eq!(installed(&app, unrelated), Some(old), "{when:?}, unrelated Local photo");
        assert!(app.tasks.is_empty());
    }
}

#[test]
fn failed_explicit_local_lookups_can_be_retried_with_reload_from_disk() {
    use std::sync::Arc;
    use std::time::Duration;

    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use lightcraft_develop::{EmbeddedLens, EmbeddedWarp, LensSource};
    use lightcraft_engine::media::ProbeInfo;

    use crate::lens_db::{LABEL, tests::exhaust_start_retry, tick};

    if !in_lens_db_child("tests::lens_lookup::failed_explicit_local_lookups_can_be_retried_with_reload_from_disk") {
        return;
    }

    let id = PhotoId(1);
    let profile =
        |radius| EmbeddedLens { warp: Some(EmbeddedWarp { radius, ..Default::default() }), source: LensSource::Database, ..Default::default() };
    let (old, new) = (profile(0.6), profile(0.5));
    for (old_profile, start_fails) in [(Some(old), true), (Some(old), false), (None, false)] {
        let mut session = Session::new();
        let mut photo = Photo::new(id, Source::File { path: "/photos/1.cr3".into() }, "1.cr3", "CR3", 600, 400, "");
        photo.kind = MediaKind::Raw;
        photo.local = true;
        photo.meta.camera = "Testcam TC-1".into();
        photo.meta.lens = "50mm F1.8".into();
        photo.embedded_lens = old_profile.map(Box::new);
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.media.file_probe = Some(Arc::new(|_| Err("offline".into())));
        let mut app = crate::LightcraftApp::new(session, Default::default());
        let ctx = egui::Context::default();
        let queue = app.ui.lens_lookup_queue(app.session.library_generation());
        if old_profile.is_some() {
            app.ui.lens_replacement_ids.push(id);
        } else {
            queue.push(id);
        }

        let failure = if start_fails {
            exhaust_start_retry(&mut app);
            "Could not finish looking up lens profiles"
        } else {
            tick(&mut app);
            assert!(crate::tasks::wait_for(&mut app, &ctx, LABEL, Duration::from_secs(10)));
            tick(&mut app);
            "Could not read every file"
        };
        let toast = &app.ui.toast.as_ref().unwrap().0;
        assert!(toast.contains(failure) && toast.contains("Photo → Reload from Disk"), "{toast}");
        assert_eq!(app.session.catalog.photo(id).unwrap().embedded_lens.as_deref(), old_profile.as_ref());

        app.session.media.file_probe =
            Some(Arc::new(move |_| Ok(ProbeInfo { width: 600, height: 400, embedded_lens: Some(new), ..Default::default() })));
        assert_eq!(app.run("photo.reload", json!({"ids": [id.0]})).unwrap()["background"], true);
        assert!(crate::tasks::wait_for(&mut app, &ctx, crate::reload::LABEL, Duration::from_secs(10)));
        let photo = app.session.catalog.photo(id).unwrap();
        assert!(photo.local);
        assert_eq!(photo.embedded_lens.as_deref(), Some(&new));
    }
}

#[test]
fn cancelling_a_lookup_keeps_the_saved_batch_and_retries_only_unfinished_reads_on_reopen() {
    use std::sync::Arc;
    use std::time::Duration;

    use lightcraft_catalog::{Journal, MediaKind, MemStore, Op, Photo, PhotoId, Source};
    use lightcraft_engine::library::LibraryStores;
    use lightcraft_engine::media::ProbeInfo;
    use lightcraft_engine::{cmd::lens_refresh, lens_profiles};

    if !in_lens_db_child("tests::lens_lookup::cancelling_a_lookup_keeps_the_saved_batch_and_retries_only_unfinished_reads_on_reopen") {
        return;
    }

    let store = MemStore::new();
    let (mut journal, mut catalog, _) = Journal::open(Box::new(store.clone())).unwrap();
    for n in 1..=40 {
        let name = format!("{n}.cr3");
        let mut photo = Photo::new(PhotoId(n), Source::File { path: format!("/photos/{name}") }, &name, "CR3", 600, 400, "");
        photo.kind = MediaKind::Raw;
        photo.meta.camera = "Testcam TC-1".into();
        photo.meta.lens = "50mm F1.8".into();
        catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    journal.snapshot(&catalog).unwrap();
    let open = || {
        let mut session = Session::new();
        let stores = LibraryStores { dir: "lens-lookup".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
        session.open_library_in(stores, false).unwrap();
        session
    };
    let mut app = crate::LightcraftApp::new(open(), Default::default());
    app.session.media.file_probe = Some(Arc::new(|path| match path {
        "/photos/1.cr3" => Err("offline".into()),
        "/photos/2.cr3" => Ok(ProbeInfo { embedded_lens: Some(Default::default()), ..Default::default() }),
        _ => Ok(ProbeInfo::default()),
    }));

    let ctx = egui::Context::default();
    crate::lens_db::tick(&mut app);
    let row = app.session.activity.list().into_iter().find(|row| row.kind == "lensLookup").unwrap();
    assert!(row.cancellable);
    assert_eq!(row.total as usize, catalog.len());
    assert!(crate::tasks::wait_for(&mut app, &ctx, crate::lens_db::LABEL, Duration::from_secs(10)));
    app.session.persist_if_dirty();
    app.session.flush_log().unwrap();

    let saved = open();
    let db = lens_profiles::database().unwrap();
    let remaining = lens_refresh::missing(&saved.catalog, &db, None, false);
    assert!(remaining.len() < catalog.len(), "a batch reached the journal while the lookup was still active");
    assert!(remaining.len() > 1, "some photos haven't been read yet");
    assert!(remaining.iter().any(|item| item.id == PhotoId(1)), "a failed read stays eligible");
    assert!(saved.catalog.photo(PhotoId(40)).unwrap().lens_checked.is_empty(), "an unread file stays eligible");
    let progress = app.session.activity.list().into_iter().find(|t| t.id == row.id).unwrap();
    assert_eq!(progress.done as usize, catalog.len() - remaining.len() + 1, "count the failed attempt too");
    assert!(app.session.undo.is_empty());

    crate::lens_db::tests::retry_a_failed_spawn(&mut app);
    assert!(crate::tasks::wait_for(&mut app, &ctx, crate::lens_db::LABEL, Duration::from_secs(10)));
    let after_retry = lens_refresh::missing(&app.session.catalog, &db, None, false);
    assert!(after_retry.len() < remaining.len(), "the batch that failed to start was read on retry");

    assert_eq!(app.run("activity.cancel", json!({"id": row.id})).unwrap()["cancelled"], 1);
    crate::lens_db::tick(&mut app);
    crate::lens_db::tick(&mut app);
    assert!(app.session.activity.list().is_empty(), "the cancellation ends the lookup without restarting it");
    assert!(app.tasks.is_empty());
    assert_eq!(lens_refresh::missing(&app.session.catalog, &db, None, false), after_retry);
}
