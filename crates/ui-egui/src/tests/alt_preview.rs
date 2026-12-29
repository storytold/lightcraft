//! Headless test of the Alt-drag previews (issue #937) through real input: a slider drag, Alt
//! (Option) pressed and released during it, and the loupe's pixels at each step.

use std::time::Duration;

use egui::{Event, Modifiers, PointerButton};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn detail() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    if !h.app.ui.section_open("light") {
        h.app.ui.toggle_section("light");
    }
    h.app.renderer.keep_pixels = true;
    h.settle(SETTLE);
    h
}

/// Share of the loupe render's pixels whose channels are all 0 or 255 (a clipping view).
fn binary_share(h: &Headless) -> f64 {
    let t = h.app.renderer.textures.get(&crate::render::Slot::Main).expect("loupe render");
    let px = &t.cpu_image().expect("pixels kept").pixels;
    let binary = px.iter().filter(|c| [c.r(), c.g(), c.b()].iter().all(|v| *v == 0 || *v == 255)).count();
    binary as f64 / px.len().max(1) as f64
}

#[test]
fn alt_during_a_blacks_drag_shows_shadow_clipping_until_released() {
    let mut h = detail();
    assert!(binary_share(&h) < 0.5, "the photo itself is no clipping view");
    let track = h.app.widgets.iter().find(|(w, _)| w == "slider:light.blacks").map(|(_, r)| *r).expect("Blacks slider on screen");
    let from = track.center();
    let before = h.app.session.develop_of(h.app.session.active().expect("photo")).expect("develop").light.blacks;
    // a plain drag to the left, button held: the photo as usual
    h.app.synthetic.push(Event::PointerMoved(from));
    h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    for i in 1..=8 {
        h.app.synthetic.push(Event::PointerMoved(from - egui::vec2(6.0 * i as f32, 0.0)));
    }
    h.settle(SETTLE);
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("light.blacks"));
    assert!(binary_share(&h) < 0.5, "no preview without Alt");
    // Alt pressed mid-drag: the shadow clipping view
    h.app.synthetic.push(Event::ModifiersChanged(Modifiers::ALT));
    h.settle(SETTLE);
    assert!(binary_share(&h) > 0.99, "the clipping view: {}", binary_share(&h));
    // Alt released: the photo again, the drag still on
    h.app.synthetic.push(Event::ModifiersChanged(Modifiers::NONE));
    h.settle(SETTLE);
    assert!(binary_share(&h) < 0.5, "the photo is back");
    h.app.synthetic.push(Event::PointerButton {
        pos: from - egui::vec2(48.0, 0.0),
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.settle(SETTLE);
    assert_eq!(h.app.ui.dragging_control, None);
    let after = h.app.session.develop_of(h.app.session.active().expect("photo")).expect("develop").light.blacks;
    assert!(after < before, "the drag itself still moved Blacks: {before} → {after}");
}

/// Share of the loupe render's pixels painted exactly `c`.
fn share_of(h: &Headless, c: [u8; 3]) -> f64 {
    let t = h.app.renderer.textures.get(&crate::render::Slot::Main).expect("loupe render");
    let px = &t.cpu_image().expect("pixels kept").pixels;
    let n = px.iter().filter(|p| [p.r(), p.g(), p.b()] == c).count();
    n as f64 / px.len().max(1) as f64
}

/// Issue #3620: J (clipping warnings) paints the clipped pixels themselves, red where a channel
/// is blown to white and blue where one is crushed to black, not just a frame around the photo.
#[test]
fn j_paints_clipped_highlights_red_and_clipped_shadows_blue() {
    let mut h = detail();
    let set = |h: &mut Headless, ev: f64| {
        let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": ev}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    };
    set(&mut h, 5.0);
    let (red, blue) = ([255, 0, 0], [0, 0, 255]);
    assert!(share_of(&h, red) < 0.1, "without J the blown photo is not painted red: {}", share_of(&h, red));
    let r = h.request("ui.key", json!({"key": "J"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.show_clipping.any());
    assert!(share_of(&h, red) > 0.5, "blown highlights shown in red: {}", share_of(&h, red));
    set(&mut h, -5.0);
    // the demo photo's shadows don't reach black on Exposure alone: Blacks crushes them
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.blacks", "value": -100.0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(share_of(&h, blue) > 0.01, "crushed shadows shown in blue: {}", share_of(&h, blue));
    assert!(share_of(&h, red) < 0.01, "nothing blown at -5 EV: {}", share_of(&h, red));
    // the shadows' own button takes only their warnings away (issue #6890)
    let r = h.request("ui.clickWidget", json!({"id": "histogram:shadows"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(share_of(&h, blue) < 0.01, "no shadow warnings: {}", share_of(&h, blue));
    set(&mut h, 5.0);
    assert!(share_of(&h, red) > 0.5, "the highlight warnings are still on: {}", share_of(&h, red));
}

/// Generate a temporary test photo from two solid colours supplied by the test.
fn two_patch_photo(dir: &std::path::Path, left: [u8; 4], right: [u8; 4]) -> lightcraft_engine::Session {
    let (w, h) = (64usize, 32usize);
    let data = (0..w * h).map(|i| if i % w < w / 2 { left } else { right }).collect();
    let png = lightcraft_codecs::encode_png(
        &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: w, height: h, data }),
        &Default::default(),
    )
    .unwrap();
    let path = dir.join("two-patches.png");
    std::fs::write(&path, png).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let id = session.catalog.alloc_photo_id();
    let source = lightcraft_catalog::Source::File { path: path.to_string_lossy().into_owned() };
    let photo = lightcraft_catalog::Photo::new(id, source, "two-patches.png", "PNG", w as u32, h as u32, "2026-01-01T10:00:00");
    session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    session.selection = lightcraft_engine::Selection::single(id);
    session
}

/// The loupe render's colour a quarter in from the left edge and from the right edge, halfway down.
fn left_and_right(h: &Headless) -> ([u8; 3], [u8; 3]) {
    let t = h.app.renderer.textures.get(&crate::render::Slot::Main).expect("loupe render");
    let img = t.cpu_image().expect("pixels kept");
    let at = |fx: f32| {
        let (x, y) = ((img.size[0] as f32 * fx) as usize, img.size[1] / 2);
        let c = img.pixels[y * img.size[0] + x];
        [c.r(), c.g(), c.b()]
    };
    (at(0.25), at(0.75))
}

fn is_grey(c: [u8; 3]) -> bool {
    c[0].abs_diff(c[2]) <= 3 && c[0].abs_diff(c[1]) <= 3
}

/// Issue #3397: Alt (Option) held while a Colour Mixer Hue, Saturation or Luminance slider is dragged
/// shows the colours that band covers and greys everything else. The photo is drawn without the band's
/// own edit, so the range stays put while the slider moves.
#[test]
fn alt_during_a_colour_mixer_drag_greys_everything_outside_that_colours_band() {
    for (group, band) in [("hue", "orange"), ("sat", "orange"), ("lum", "orange"), ("hue", "blue")] {
        let control = format!("mixer.{band}.{group}");
        let dir = tempfile::tempdir().unwrap();
        // Near the current Orange and Blue band centres (OkLCh hues 52° and 251°).
        let session = two_patch_photo(dir.path(), [255, 128, 0, 255], [0, 147, 255, 255]);
        let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1300.0, 2600.0], 1.0);
        let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
        assert_eq!(r["ok"], true, "{r}");
        let r = h.request("engine.execute", json!({"command": "view.colorMixer", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.app.renderer.keep_pixels = true;
        assert!(h.settle(SETTLE), "{control}: initial render did not settle");
        if group != "hue" {
            let r = h.request("ui.clickWidget", json!({"id": format!("button:mixerGroup-{group}")}), T);
            assert_eq!(r["ok"], true, "{r}");
            assert!(h.settle(SETTLE), "{control}: group switch did not settle");
        }
        let track = h.app.widgets.iter().find(|(w, _)| *w == format!("slider:{control}")).map(|(_, r)| *r).expect("the band's slider on screen");
        let (l, r) = left_and_right(&h);
        assert!(l[0] > 200 && l[2] < 60 && r[2] > 200 && r[0] < 60, "the photo's two colours: {l:?} {r:?}");
        let photo = [l, r];
        let (keep, away) = if band == "orange" { (0, 1) } else { (1, 0) };
        let pick = |h: &Headless, side: usize| {
            let (l, r) = left_and_right(h);
            [l, r][side]
        };
        // a plain drag, button held: the photo as usual (the other colour is untouched by this band's edit)
        let from = track.center();
        let drag_step = egui::vec2(-6.0, 0.0);
        h.app.synthetic.push(Event::PointerMoved(from));
        h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        for i in 1..=8 {
            h.app.synthetic.push(Event::PointerMoved(from + drag_step * i as f32));
        }
        assert!(h.settle(SETTLE), "{control}: drag render did not settle");
        assert_eq!(h.app.ui.dragging_control.as_deref(), Some(control.as_str()), "{control}: the drag is on");
        let edited = pick(&h, keep);
        assert!((0..3).any(|c| edited[c].abs_diff(photo[keep][c]) > 4), "{control}: the drag changes the patch: {edited:?} vs {:?}", photo[keep]);
        assert!(!is_grey(pick(&h, away)), "{control}: no preview without Alt: {:?}", pick(&h, away));
        // Alt pressed mid-drag: the band's own colour stays, the other colour goes grey
        h.app.synthetic.push(Event::ModifiersChanged(Modifiers::ALT));
        assert!(h.settle(SETTLE), "{control}: Alt preview did not settle");
        let (kept, dropped) = (pick(&h, keep), pick(&h, away));
        assert!(!is_grey(kept), "{control}: the band's colour stays in colour: {kept:?}");
        assert!(is_grey(dropped), "{control}: the other colour turns grey: {dropped:?}");
        // the band's colour is the photo's own, not the colour the drag has moved it to
        assert!((0..3).all(|c| kept[c].abs_diff(photo[keep][c]) <= 4), "{control}: unmoved by its own edit: {kept:?} vs {:?}", photo[keep]);
        // Alt released: the photo again, the drag still on
        h.app.synthetic.push(Event::ModifiersChanged(Modifiers::NONE));
        assert!(h.settle(SETTLE), "{control}: Alt release did not settle");
        assert_eq!(h.app.ui.dragging_control.as_deref(), Some(control.as_str()), "{control}: the drag is still on after Alt release");
        assert_eq!(pick(&h, keep), edited, "{control}: the edited patch is back");
        assert!(!is_grey(pick(&h, away)), "{control}: the photo is back: {:?}", pick(&h, away));
        h.app.synthetic.push(Event::PointerButton {
            pos: from + drag_step * 8.0,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        assert!(h.settle(SETTLE), "{control}: mouse release did not settle");
        assert_eq!(h.app.ui.dragging_control, None);
        let id = h.app.session.active().expect("photo");
        let d = h.app.session.develop_of(id).expect("develop");
        let moved = lightcraft_develop::controls::get(&d, &control).expect("control");
        assert!(moved != 0.0, "{control}: the drag itself still moved the slider: {moved}");
    }
}

#[test]
fn releasing_alt_restores_the_grading_preview_during_the_same_blending_drag() {
    let dir = tempfile::tempdir().unwrap();
    let session = two_patch_photo(dir.path(), [80, 80, 80, 255], [172, 172, 172, 255]);
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 2600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    if !h.app.ui.section_open("color") {
        h.app.ui.toggle_section("color");
    }
    if !h.app.ui.flyout_open("grading") {
        h.app.ui.toggle_flyout("grading");
    }
    h.app
        .session
        .execute(
            "develop.set",
            &json!({"values": {"grading.shadows.hue": 220, "grading.shadows.sat": 10, "grading.highlights.hue": 35, "grading.highlights.sat": 12}}),
        )
        .unwrap();
    h.app.renderer.keep_pixels = true;
    assert!(h.settle(SETTLE));

    let id = h.app.session.active().unwrap();
    let grading = |h: &Headless| h.app.session.develop_of(id).unwrap().grading;
    let before = grading(&h);
    let undo = h.app.session.undo.len();
    let track = h.app.widgets.iter().find(|(w, _)| w == "slider:grading.blending").map(|(_, r)| *r).expect("Blending slider");
    let from = track.center();
    let to = from - egui::vec2(24.0, 0.0);
    h.app.synthetic.push(Event::PointerMoved(from));
    h.app.synthetic.push(Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.app.synthetic.push(Event::PointerMoved(to));
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("grading.blending"));
    let serial = h.app.session.interaction_serial().expect("the Blending drag");
    let during = grading(&h);
    assert_ne!(during.blending, before.blending);
    let normal = left_and_right(&h);

    h.app.synthetic.push(Event::ModifiersChanged(Modifiers::ALT));
    assert!(h.settle(SETTLE));
    let (shadow, highlight) = left_and_right(&h);
    let chroma = |[r, g, b]: [u8; 3]| r.max(g).max(b) - r.min(g).min(b);
    assert!(chroma(shadow) > chroma(normal.0) && chroma(highlight) > chroma(normal.1), "preview {shadow:?}, {highlight:?} vs {normal:?}");
    assert_eq!(grading(&h), during);
    assert_eq!(h.app.session.undo.len(), undo);

    h.app.synthetic.push(Event::ModifiersChanged(Modifiers::NONE));
    assert!(h.settle(SETTLE));
    assert_eq!(left_and_right(&h), normal, "releasing just Alt restores the real colours");
    assert_eq!(h.app.session.interaction_serial(), Some(serial));
    assert_eq!(grading(&h), during);

    h.app.synthetic.push(Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    assert!(h.settle(SETTLE));
    assert!(h.app.session.interaction.is_none());
    assert_eq!(grading(&h), during);
    assert_eq!(h.app.session.undo.len(), undo + 1, "only the Blending edit is undoable");
    h.app.session.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(grading(&h), before);
}
