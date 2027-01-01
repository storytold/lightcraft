//! The Edit panel at its narrowest with a long profile applied: the profile row fits (#1759). The camera's line
//! above the Edit header.

use egui::{Rect, vec2};
use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::{LightcraftApp, Services, headless::HeadlessView};

const LONG_ID: &str = "lut:kodak-portra-400-plus-one-stop-overexposed";
const LONG_NAME: &str = "Kodak Portra 400 Plus One Stop Overexposed";

fn text_shapes(shape: &egui::Shape, out: &mut Vec<egui::epaint::TextShape>) {
    match shape {
        egui::Shape::Text(text) => out.push(text.clone()),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| text_shapes(s, out)),
        _ => {}
    }
}

fn panel(width: f32) -> (Vec<egui::epaint::TextShape>, Vec<(String, Rect)>) {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
        id: LONG_ID.into(),
        name: LONG_NAME.into(),
        group: "Film Stocks".into(),
        file: String::new(),
        look: None,
        imported_as: None,
    });
    // its LUT, loaded in the session's catalogue (`develop.profile` refuses an imported LUT it couldn't load): an
    // identity table
    let identity = lightcraft_pipeline::lut::Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let p = app.session.lut_profiles.last().cloned().unwrap();
    p.publish(&mut app.session.media.imported_profiles, Some(identity), None);
    app.run("develop.profile", json!({"id": LONG_ID})).unwrap();
    let photo = app.session.active().unwrap();
    let drawn = draw(&mut app, photo, width);
    (drawn.texts, drawn.widgets)
}

/// What the Edit panel drew in its last pass: its text, its widgets, and its labels' text as a screen reader gets it.
struct Drawn {
    texts: Vec<egui::epaint::TextShape>,
    /// What each of `texts` is clipped to.
    clips: Vec<Rect>,
    widgets: Vec<(String, Rect)>,
    labels: Vec<String>,
}

impl Drawn {
    fn rect(&self, id: &str) -> Rect {
        self.widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{id} not drawn")).1
    }

    fn text(&self, text: &str) -> &egui::epaint::TextShape {
        self.texts.iter().find(|t| t.galley.job.text == text).unwrap_or_else(|| panic!("{text:?} not drawn"))
    }

    fn clip(&self, text: &str) -> Rect {
        let mut clipped = self.texts.iter().zip(&self.clips);
        *clipped.find(|(t, _)| t.galley.job.text == text).unwrap_or_else(|| panic!("{text:?} not drawn")).1
    }
}

/// The Edit panel of `photo`, `width` points wide, drawn three times.
fn draw(app: &mut LightcraftApp, photo: PhotoId, width: f32) -> Drawn {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    ctx.enable_accesskit();
    let mut drawn = Drawn { texts: Vec::new(), clips: Vec::new(), widgets: Vec::new(), labels: Vec::new() };
    for frame in 0..3 {
        let raw = HeadlessView::raw_input(vec2(width, 4000.0), 1.0, frame as f64 / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                crate::panels::edit::show(app, ui, photo);
            });
        });
        out.textures_delta.clear();
        drawn.texts.clear();
        drawn.clips.clear();
        for shape in &out.shapes {
            text_shapes(&shape.shape, &mut drawn.texts);
            drawn.clips.resize(drawn.texts.len(), shape.clip_rect);
        }
        drawn.widgets = crate::widgets::take_registry(&ctx);
        if let Some(update) = out.platform_output.accesskit_update.take() {
            let labels = update.nodes.iter().filter(|(_, n)| format!("{:?}", n.role()) == "Label");
            drawn.labels = labels.filter_map(|(_, n)| n.value().map(str::to_string)).collect();
        }
    }
    drawn
}

#[test]
fn a_long_profile_name_leaves_the_edit_panel_its_width() {
    let width = crate::state::RIGHT_WIDTH.min;
    let (texts, widgets) = panel(width);
    let rect = |id: &str| widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{id} not drawn")).1;
    let dropdown = rect("dropdown:profile");
    let browse = rect("icon:profileBrowser");
    assert!(dropdown.right() <= browse.left(), "the profile menu {dropdown:?} runs into Browse Profiles {browse:?}");
    let name = texts.iter().find(|t| t.galley.job.text == LONG_NAME).unwrap();
    assert!(name.galley.elided, "a name wider than the row is cut short");
    assert!(name.visual_bounding_rect().right() <= dropdown.right(), "the name leaves its menu");
    // every slider drawn, from the profile's Amount down
    rect("sliderValue:profile.amount");
    rect("sliderValue:light.exposure");
    for (id, r) in widgets.iter().filter(|(id, _)| id.starts_with("slider")) {
        assert!(r.right() <= width, "{id} {r:?} is cut off by the {width} pt panel");
    }
}

#[test]
fn the_camera_is_named_above_the_edit_header_and_a_photo_without_one_keeps_the_header_in_place() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let photo = app.session.active().unwrap();
    let camera = app.session.catalog.photo(photo).and_then(|p| p.meta.camera_name()).expect("the demo photo names its camera");
    let width = crate::state::RIGHT_WIDTH.min;
    let with = draw(&mut app, photo, width);
    let line = with.rect("edit:camera");
    let edit = with.text("Edit");
    assert!(line.bottom() <= edit.visual_bounding_rect().top(), "the camera {line:?} sits above Edit {:?}", edit.visual_bounding_rect());
    assert!(line.right() <= width);
    assert!(with.labels.contains(&camera), "a screen reader reads {camera:?}: {:?}", with.labels);
    // a photo that names no camera (a scan): no line, and the header where it was
    let id = PhotoId(app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
    let scan = Photo::new(id, Source::Demo { scene: 1 }, "scan.png", "PNG", 3000, 2000, "2026-11-01T00:00:00");
    app.session.commit("test", Op::AddPhoto { photo: Box::new(scan) }).unwrap();
    let without = draw(&mut app, id, width);
    assert!(without.widgets.iter().all(|(w, _)| w != "edit:camera"));
    assert_eq!(without.text("Edit").pos, edit.pos, "the header stays in place");
}

#[test]
fn the_auto_sync_line_stays_clear_of_its_button_in_every_language() {
    use crate::i18n::Locale;

    let original = crate::i18n::language();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.run("library.selectAll", json!({})).unwrap();
    app.run("develop.autoSync", json!({"on": true})).unwrap();
    let (photo, n) = (app.session.active().unwrap(), app.session.selection.ids.len());
    for &locale in Locale::ALL {
        crate::i18n::set_language(locale);
        let line = crate::i18n::tr_format!("Auto Sync: edits apply to {n} photos", n = n);
        for width in [crate::state::RIGHT_WIDTH.min, crate::state::RIGHT_WIDTH.default] {
            let drawn = draw(&mut app, photo, width);
            assert!(!drawn.text(&line).galley.elided, "{locale:?} {width}: the line can be read in full");
            let (text, button) = (drawn.text(&line).visual_bounding_rect(), drawn.rect("button:autoSyncOff"));
            assert!(!text.intersects(button), "{locale:?} {width}: {text:?} runs into {button:?}");
            let seen = drawn.clip(&line).x_range().intersection(egui::Rangef::new(0.0, width));
            for (what, rect) in [("line", text), ("button", button)] {
                assert!(rect.left() >= seen.min && rect.right() <= seen.max, "{locale:?} {width}: the {what} {rect:?} leaves {seen:?}");
            }
        }
    }
    crate::i18n::set_language(original);
}

/// A single over-wide row grows the scroll area and pushes even the following section off screen.
#[test]
fn white_balance_and_color_mixer_fit_the_edit_panel_in_every_language() {
    use crate::i18n::Locale;
    use lightcraft_develop::{MIXER_BANDS, WbMode};

    let original = crate::i18n::language();
    for &locale in Locale::ALL {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        app.ui.right = crate::state::RightPanel::Edit;
        app.ui.toggle_section("color");
        app.ui.toggle_flyout("mixer");
        crate::i18n::set_language(locale);
        for width in [crate::state::RIGHT_WIDTH.min, crate::state::RIGHT_WIDTH.default] {
            let mut view = HeadlessView::new();
            app.ui.mixer_adjust = "hsl".into();
            let raw = HeadlessView::raw_input(vec2(width, 1700.0), 1.0, 0.0, vec![]);
            view.run(raw, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::right::show(&mut app, ui));
            });
            let widgets = crate::widgets::take_registry(&view.ctx);
            for key in ["hue", "sat", "lum", "all"] {
                let id = format!("button:mixerGroup-{key}");
                let (_, rect) = widgets.iter().find(|(w, _)| w == &id).unwrap_or_else(|| panic!("{locale:?} {width}: {id} not drawn"));
                assert!(rect.right() <= width + 0.5, "{locale:?} {width}: {id} runs past the panel: {rect:?}");
            }
            app.ui.mixer_adjust = "color".into();
            for mode in WbMode::ALL {
                app.run("develop.wb", json!({"mode": mode})).unwrap();
                // Include the panel border and scroll area in the available width.
                let raw = HeadlessView::raw_input(vec2(width, 1700.0), 1.0, 0.0, vec![]);
                view.run(raw, |ui| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::right::show(&mut app, ui));
                });
                let widgets = crate::widgets::take_registry(&view.ctx);
                let at = format!("{locale:?} {width} {mode:?}");
                let rect = |id: &str| widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{at}: {id} not drawn")).1;
                let menu = rect("dropdown:wbMode");
                let picker = rect("icon:wbPicker");
                assert!(picker.right() <= menu.left() && picker.y_range().contains(menu.center().y), "{at}: {picker:?} and {menu:?}");
                for id in ["dropdown:wbMode", "icon:tatMixer-hue", "icon:tatMixer-sat", "icon:tatMixer-lum", "section:effects"] {
                    assert!(rect(id).right() <= width + 0.5, "{at}: {id} runs past the panel: {:?}", rect(id));
                }
                let targets = rect("icon:tatMixer-hue").y_range();
                for id in ["icon:tatMixer-sat", "icon:tatMixer-lum"] {
                    assert!(targets.contains(rect(id).center().y), "{at}: {id} wrapped");
                }
                let swatches = rect(&format!("mixerBand:{}", MIXER_BANDS[0])).y_range();
                for band in MIXER_BANDS {
                    let swatch = rect(&format!("mixerBand:{band}"));
                    assert!(swatches.contains(swatch.center().y), "{at}: {band} wrapped");
                    assert!(swatch.right() <= width + 0.5, "{at}: {band} runs past the panel: {swatch:?}");
                }
            }
        }
    }
    crate::i18n::set_language(original);
}
