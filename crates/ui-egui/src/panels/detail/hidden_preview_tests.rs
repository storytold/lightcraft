use std::time::{Duration, Instant};

use super::{LightcraftApp, Slot, show};
use crate::{headless::HeadlessView, tests_fixtures::SyntheticLibrary};

#[test]
fn hidden_loupe_paints_the_current_photo_without_preparing_neighbours() {
    let library = SyntheticLibrary::with_photos("hidden-loupe", 2);
    let mut app = library.app();
    app.ui.filmstrip = false;
    let active = app.session.active().unwrap();
    let mut view = HeadlessView::new();
    let mut paint = |app: &mut LightcraftApp, minimized| {
        let mut raw = HeadlessView::raw_input(egui::vec2(640.0, 480.0), 1.0, 0.0, vec![]);
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = minimized;
        view.run(raw, |ui| {
            app.renderer.poll(ui.ctx(), &mut app.session);
            show(app, ui);
        });
    };

    paint(&mut app, Some(true));
    assert!(app.renderer.wanted(Slot::Main).is_some(), "the hidden pass asks for the current photo");
    assert!(app.renderer.quick_asked(Slot::Preview), "the current photo gets a stand-in while it renders");
    assert!(!app.renderer.quick_asked(Slot::QuickAhead(0)), "the hidden pass skips neighbour stand-ins");

    let deadline = Instant::now() + Duration::from_secs(30);
    while app.renderer.is_pending(Slot::Main) {
        assert!(Instant::now() < deadline, "the current photo did not finish rendering");
        app.renderer.wait_for_worker(deadline.saturating_duration_since(Instant::now()));
        paint(&mut app, Some(true));
    }
    assert_eq!(app.renderer.textures.get(&Slot::Main).map(|texture| texture.photo), Some(active));
    assert_eq!(app.renderer.prefetch_slots_asked(), 0, "the hidden pass skips prefetch even after the photo is drawn");

    paint(&mut app, None);
    assert!(app.renderer.quick_asked(Slot::QuickAhead(0)), "unknown visibility allows neighbour stand-ins");
    assert!(app.renderer.prefetch_slots_asked() > 0, "unknown visibility allows prefetch");
}

#[test]
fn shadow_loupe_capture_uses_the_desktop_windows_visibility() {
    let library = SyntheticLibrary::with_photos("shadow-hidden-loupe", 2);
    let mut main = HeadlessView::new();
    let mut raw = HeadlessView::raw_input(egui::vec2(640.0, 480.0), 1.0, 0.0, vec![]);
    main.run(raw.clone(), |_| {});

    for (case, minimized, occluded, headless_host, prepare_neighbours) in [
        ("minimized", Some(true), None, false, false),
        ("occluded", None, Some(true), false, false),
        ("unknown visibility", None, None, false, true),
        ("headless host", Some(true), None, true, true),
    ] {
        let mut app = library.app();
        app.ui.fullscreen = true;
        app.ui.filmstrip = false;
        app.headless_host = headless_host;
        let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.minimized = minimized;
        viewport.occluded = occluded;
        let _ = main.ctx.run_logic(&raw, |ctx| {
            assert!(app.headless_screenshot(ctx, true).is_some(), "{case}: the capture renders");
        });

        assert!(app.renderer.wanted(Slot::Main).is_some(), "{case}: the capture asks for the current photo");
        assert_eq!(app.renderer.quick_asked(Slot::QuickAhead(0)), prepare_neighbours, "{case}: neighbour stand-in request");
    }
}
