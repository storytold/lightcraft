//! HDR display (LR-VIEW-HDR-DISPLAY): the loupe through an HDR presenter, its SDR fallback in
//! headless screenshots, the Linux opt-in default and the monitor profile on an HDR window.

use super::*;

/// HDR display: the window paints an HDR edit's loupe through the HDR presenter, but a headless
/// screenshot rasterizes on the CPU, which drops paint callbacks, so it draws the SDR rendition
/// (review on #1221: the photo was missing from `ui.screenshot {"headless": true}`).
#[test]
fn headless_screenshots_of_an_hdr_window_draw_the_sdr_photo() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Counting {
        paints: Arc<AtomicUsize>,
        accepts: Arc<AtomicBool>,
        headroom: Arc<AtomicUsize>,
    }
    impl crate::hdr_view::HdrPresenter for Counting {
        fn headroom(&self) -> Option<f32> {
            Some(self.headroom.load(Ordering::SeqCst) as f32)
        }
        fn paint(&self, _: &egui::Painter, _: egui::Rect, _: &Arc<crate::hdr_view::HdrPixels>) -> bool {
            self.paints.fetch_add(1, Ordering::SeqCst);
            self.accepts.load(Ordering::SeqCst)
        }
    }
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let paints = Arc::new(AtomicUsize::new(0));
    let headroom = Arc::new(AtomicUsize::new(4));
    let accepts = Arc::new(AtomicBool::new(true));
    h.app.hdr_presenter = Some(Box::new(Counting { accepts: accepts.clone(), paints: paints.clone(), headroom: headroom.clone() }));
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "develop.hdr", "params": {"enabled": true, "maxEv": 3}}), t);
    assert!(h.step_until(SETTLE, |h| h.app.renderer.textures.values().any(|x| x.hdr.is_some())), "no HDR rendition arrived");
    h.step();
    assert!(paints.load(Ordering::SeqCst) > 0, "the window paints the HDR rendition");
    // the HDR rendition the renderer keeps for the presenter counts in its memory figure
    let loupe_hdr = |h: &Headless| crate::control::inspect(&h.app, &h.view.ctx)["hdrDisplay"]["loupeHdr"] == true;
    assert!(loupe_hdr(&h));
    let mem = h.app.renderer.memory();
    assert!(mem["textures"]["hdrBytes"].as_u64().is_some_and(|b| b > 0), "{mem}");
    let before = paints.load(Ordering::SeqCst);
    let main = h.view.ctx.clone();
    let shot = h.app.headless_screenshot(&main, true).unwrap();
    assert_eq!(paints.load(Ordering::SeqCst), before, "the CPU screenshot must not paint through the HDR callback");
    assert!(!h.app.drawing_offscreen);
    assert!(loupe_hdr(&h), "the screenshot leaves the visible window diagnostic intact");
    // and the photo is in it: the middle of the frame is not one flat surround colour
    let [w, hgt] = shot.size;
    let mut colours = std::collections::HashSet::new();
    for y in (hgt * 2 / 5)..(hgt * 3 / 5) {
        for x in (w * 2 / 5)..(w * 3 / 5) {
            colours.insert(shot.pixels[y * w + x]);
        }
    }
    assert!(colours.len() > 50, "the photo is missing from the headless screenshot ({} colours)", colours.len());
    accepts.store(false, Ordering::SeqCst);
    h.step();
    assert!(!loupe_hdr(&h), "a rejected HDR texture reports SDR");
    let photo = h.app.renderer.textures[&crate::render::Slot::Main].id();
    let primitives = h.view.ctx.tessellate(h.view.shapes.clone(), h.view.ctx.pixels_per_point());
    assert!(primitives.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m) if m.texture_id == photo)), "the SDR photo is visible");
    accepts.store(true, Ordering::SeqCst);
    let before = paints.load(Ordering::SeqCst);
    let cached = h.app.renderer.textures[&crate::render::Slot::Main].hdr.clone().unwrap();
    h.app.ui.before_after = crate::state::BeforeAfter::Original;
    assert!(h.settle(SETTLE));
    assert!(h.app.renderer.textures[&crate::render::Slot::Main].hdr.as_ref().is_some_and(|hdr| Arc::ptr_eq(hdr, &cached)));
    assert!(!loupe_hdr(&h), "the Original view paints SDR while the HDR edit stays cached");
    assert_eq!(paints.load(Ordering::SeqCst), before);
    h.app.ui.before_after = crate::state::BeforeAfter::Off;
    headroom.store(1, Ordering::SeqCst);
    h.step();
    assert_eq!(paints.load(Ordering::SeqCst), before, "moving to SDR immediately stops HDR drawing");
    headroom.store(2, Ordering::SeqCst);
    assert!(h.step_until(SETTLE, |_| paints.load(Ordering::SeqCst) > before), "returning to HDR restores the same edit");
}

/// A settings file from before the HDR option uses the platform default.
#[test]
fn saved_settings_without_hdr_display_use_the_platform_default() {
    let saved: crate::state::AppSettings = serde_json::from_value(json!({"gpu": true})).unwrap();
    assert_eq!(saved.hdr_display, !cfg!(all(unix, not(target_os = "macos"))));
}

/// An HDR window (scRGB) is colour-managed by the system: its pixels are sRGB primaries, so a
/// monitor profile would convert them twice. The profile is set aside (kept as the setting)
/// while the window is HDR (review on #1221).
#[test]
fn an_hdr_window_sets_the_monitor_profile_aside() {
    use std::cell::Cell;
    use std::rc::Rc;
    struct Window(Rc<Cell<bool>>);
    impl crate::hdr_view::HdrPresenter for Window {
        fn has_hdr_surface(&self) -> bool {
            self.0.get()
        }
        fn headroom(&self) -> Option<f32> {
            None
        }
        fn paint(&self, _: &egui::Painter, _: egui::Rect, _: &std::sync::Arc<crate::hdr_view::HdrPixels>) -> bool {
            true
        }
    }
    let dir = std::env::temp_dir().join(format!("lc-ui-hdr-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p3 = dir.join("p3.icc");
    std::fs::write(&p3, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::DisplayP3)).unwrap();
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": p3.to_string_lossy()}}), t);
    assert_eq!(r["ok"], true, "{r}");
    let selected = r["result"].clone();
    assert_eq!(selected["path"], p3.to_string_lossy().as_ref());
    let p3_id = h.app.renderer.display_id();
    assert!(p3_id.is_some());
    let hdr = Rc::new(Cell::new(true));
    h.app.hdr_presenter = Some(Box::new(Window(hdr.clone())));
    h.step();
    assert!(h.app.renderer.scrgb_window());
    assert_eq!(h.app.renderer.display_id(), None, "an HDR window shows sRGB primaries, not the monitor's");
    assert!(!h.app.ui.settings.display_profile.is_empty(), "the setting is kept");
    // choosing a profile meanwhile is kept for later, not applied
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": p3.to_string_lossy()}}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.renderer.display_id(), None);
    let mut set_aside = selected.clone();
    set_aside["setAside"] = json!(true);
    assert_eq!(r["result"], set_aside);
    let query = json!({"command": "app.displayProfile", "params": {}});
    assert_eq!(h.request("engine.execute", query.clone(), t)["result"], set_aside);
    // The native second window is SDR. Its photo must use the same profile as before the root became HDR.
    use crate::render::Slot;
    let id = h.app.session.active().unwrap();
    let job = h.app.session.loupe_job(id, 320, 240, true).unwrap();
    let render_slots = [(Slot::Second, Slot::SecondPreview), (Slot::SecondTile(0), Slot::SecondTilePreview(0))];
    let ctx = h.view.ctx.clone();
    assert_eq!(h.app.renderer.assign_second_tiles(&[id]), vec![0]);
    assert!(h.app.renderer.second_needs_own_preview());
    for (slot, preview_slot) in render_slots {
        let native = h.app.renderer.job_for(slot, job.clone());
        assert_eq!(native.display.as_ref().map(|d| d.id()), p3_id);
        assert_ne!(native.key, h.app.renderer.job_for(Slot::Main, job.clone()).key);
        h.app.renderer.request(slot, job.clone(), 95);
        let preview = h.app.session.second_preview_job(id, 320).unwrap();
        h.app.renderer.request_quick(preview_slot, preview, 96);
        while h.app.renderer.wait_for_worker(t) {
            h.app.renderer.poll(&ctx, &mut h.app.session);
        }
        assert_eq!(h.app.renderer.textures[&slot].key, native.key);
        assert!(h.app.renderer.textures.contains_key(&preview_slot));
    }
    // Changing the profile while the main window stays HDR invalidates its second-window renders and stand-ins.
    // Run it before the next frame can independently release slots of the closed second window.
    let cleared = h.app.run("app.displayProfile", json!({"path": ""})).unwrap();
    assert_eq!(cleared.get("path"), Some(&Value::Null));
    assert!(h.app.renderer.scrgb_window());
    assert!(!h.app.renderer.second_needs_own_preview());
    for (slot, preview) in render_slots {
        assert!(!h.app.renderer.textures.contains_key(&slot));
        assert!(!h.app.renderer.textures.contains_key(&preview));
    }
    assert_eq!(h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": p3.to_string_lossy()}}), t)["ok"], true);
    // an SDR window again: the profile is back
    hdr.set(false);
    h.step();
    assert_eq!(h.app.renderer.display_id(), p3_id);
    assert_eq!(h.request("engine.execute", query, t)["result"], selected);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With no profile chosen, the screen's profile is the automatic one. An HDR main window is
/// colour-managed by the system and sets it aside, but the native second window is an untagged
/// SDR surface and keeps it.
#[test]
fn the_second_window_keeps_the_automatic_screen_profile_while_the_main_window_is_hdr() {
    use crate::render::Slot;
    use lightcraft_codecs::{NamedSpace, icc::write_named};
    use std::sync::Arc;
    struct Window;
    impl crate::hdr_view::HdrPresenter for Window {
        fn headroom(&self) -> Option<f32> {
            None
        }
        fn paint(&self, _: &egui::Painter, _: egui::Rect, _: &Arc<crate::hdr_view::HdrPixels>) -> bool {
            true
        }
    }
    let p3 = write_named(NamedSpace::DisplayP3);
    let p3_id = lightcraft_engine::display::Display::from_bytes("", &p3).unwrap().id();
    let mut h = demo([1000.0, 700.0]);
    h.app.services.screen_profile = Some(crate::ScreenProfile::Poll(Box::new(move || Some(Arc::new(p3.clone())))));
    h.step();
    assert!(h.app.ui.settings.display_profile.is_empty(), "no profile chosen: the screen's is automatic");
    assert_eq!(h.app.renderer.display_id(), Some(p3_id));
    h.app.hdr_presenter = Some(Box::new(Window));
    h.step();
    assert!(h.app.renderer.scrgb_window());
    assert_eq!(h.app.renderer.display_id(), None, "the system manages the HDR window");
    let id = h.app.session.active().unwrap();
    let job = h.app.session.loupe_job(id, 320, 240, true).unwrap();
    assert!(h.app.renderer.second_needs_own_preview());
    // (the stand-in slots follow the same rule, through `second_needs_own_preview`)
    for slot in [Slot::Second, Slot::SecondTile(0)] {
        let native = h.app.renderer.job_for(slot, job.clone());
        assert_eq!(native.display.as_ref().map(|d| d.id()), Some(p3_id), "{slot:?}");
    }
    assert!(h.app.renderer.job_for(Slot::Main, job).display.is_none());
}

#[test]
fn a_second_window_render_queued_during_layout_wakes_the_root() {
    use crate::render::Slot;
    let mut h = demo([1000.0, 700.0]);
    h.app.ui.second_window = true;
    assert!(h.settle(SETTLE));
    let open = std::rc::Rc::new(std::cell::Cell::new(false));
    h.app.renderer.set_offload(Box::new(crate::headless::RenderGate::holding(open, |slot| slot == Slot::Second)));
    let next_poll = |h: &mut Headless| {
        let raw = HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, vec![]);
        let mut out = h.view.ctx.run_ui(raw, |ui| {
            h.app.logic(ui.ctx());
            h.app.ui(ui);
        });
        out.textures_delta.clear();
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    };
    let idle = next_poll(&mut h);
    h.app.renderer.forget(Slot::Second);
    let pending = next_poll(&mut h);
    assert!(h.app.renderer.is_pending(Slot::Second));
    assert!(pending < idle, "the first new job must wake the root before its idle timer: {pending:?} vs {idle:?}");
}
