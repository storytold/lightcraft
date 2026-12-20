use super::{LightcraftApp, Photo, PhotoId, info_data};
use lightcraft_catalog::{Op, Source};
use lightcraft_engine::{Selection, Session};
use std::sync::Arc;

#[test]
fn info_reuses_data_until_the_catalog_selection_active_photo_or_mode_changes() {
    let mut session = Session::new();
    let [a, b, c] = ["A", "B", "C"].map(|title| {
        let id = session.catalog.alloc_photo_id();
        let mut photo = Photo::new(id, Source::Demo { scene: 0 }, "info-cache", "DEMO", 8, 8, "2026-01-01");
        photo.meta.title = title.into();
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        id
    });
    let missing = session.catalog.alloc_photo_id();
    session.selection = Selection { ids: vec![a, missing, b], active: Some(a) };
    let mut app = LightcraftApp::new(session, crate::Services::default());
    app.ui.settings.info_selected_photos = true;

    let selected = info_data(&mut app, Some(a));
    assert!(Arc::ptr_eq(&selected, &info_data(&mut app, Some(a))));
    assert_eq!(selected.targets.as_ref(), &[a, b]);
    assert!(selected.mixed.contains(&"title"));
    assert!(!selected.any_gps);

    let mut meta = app.session.catalog.photo(b).unwrap().meta.clone();
    meta.title = "A".into();
    meta.gps = Some((48.0, 2.0));
    app.session.catalog.apply(Op::SetMeta { id: b, meta: Box::new(meta) }).unwrap();
    let edited = info_data(&mut app, Some(a));
    assert!(!edited.mixed.contains(&"title"));
    assert!(edited.mixed.contains(&"gps"));
    assert!(edited.any_gps && edited.active_gps.is_none() && edited.shown_gps.is_none());

    app.session.selection.active = Some(b);
    let active = info_data(&mut app, Some(b));
    assert_eq!(active.active_gps, Some((48.0, 2.0)));
    assert_eq!(active.shown.as_ref().and_then(|m| m.gps), Some((48.0, 2.0)));

    app.ui.settings.info_selected_photos = false;
    let target = info_data(&mut app, Some(b));
    assert!(target.several);
    assert_eq!(target.targets.as_ref(), &[b]);
    assert!(target.mixed.is_empty() && target.shown_gps.is_some());

    app.session.selection.ids = vec![c, missing];
    let reselection = info_data(&mut app, Some(b));
    assert_eq!(reselection.targets.as_ref(), &[c]);
    assert!(!reselection.any_gps);

    app.session.selection = Selection { ids: Vec::new(), active: Some(b) };
    assert_eq!(info_data(&mut app, Some(b)).targets.as_ref(), &[b]);
    app.session.catalog.apply(Op::RemovePhoto { id: b }).unwrap();
    let removed = info_data(&mut app, None);
    assert!(removed.targets.is_empty() && !removed.any_gps);
    assert!(Arc::ptr_eq(&removed, &info_data(&mut app, None)));
}

#[test]
fn info_invalidates_for_a_new_library_even_with_matching_photo_ids_and_revisions() {
    fn library(title: &str) -> (Session, PhotoId) {
        let mut session = Session::new();
        let id = session.catalog.alloc_photo_id();
        let mut photo = Photo::new(id, Source::Demo { scene: 0 }, "info-cache", "DEMO", 8, 8, "2026-01-01");
        photo.meta.title = title.into();
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.selection = Selection::single(id);
        (session, id)
    }

    let (first, a) = library("First library");
    let (second, b) = library("Second library");
    assert_eq!(a, b);
    assert_eq!(first.catalog.revision, second.catalog.revision);
    let mut app = LightcraftApp::new(first, crate::Services::default());
    let before = info_data(&mut app, Some(a));
    app.session = second;
    let after = info_data(&mut app, Some(b));
    assert_ne!(before.shown.as_ref().unwrap().title, after.shown.as_ref().unwrap().title);
}
