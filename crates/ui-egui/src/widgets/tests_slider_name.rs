//! [`super::slider_short`]'s short label is only the caption: the row's interactive parts (the slider and its
//! value field) are named by the control's own label, so the Channel Mixer's nine short-named rows ("Red" under
//! each output) stay apart for a screen reader.
use super::slider_short;
use egui::{Pos2, Rect, vec2};
use lightcraft_develop::controls;

/// One mixer row drawn for a few frames: the painted texts and the AccessKit nodes' roles and names.
fn mixer_row(id: &str, short: &str) -> (Vec<String>, Vec<(egui::accesskit::Role, String)>) {
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    ctx.enable_accesskit();
    let spec = controls::find(id).unwrap();
    let (mut painted, mut names) = (vec![], vec![]);
    for _ in 0..3 {
        let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(330.0, 100.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = slider_short(ui, spec, 0.0, true, short, egui::Id::NULL);
        });
        out.textures_delta.clear();
        let _ = super::take_registry(&ctx);
        // (a settled row is replayed: its shapes come in a PaintChunk)
        fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, out)),
                egui::Shape::PaintChunk(chunk) => chunk.iter().for_each(|clipped| texts(&clipped.shape, out)),
                _ => {}
            }
        }
        painted.clear();
        out.shapes.iter().for_each(|s| texts(&s.shape, &mut painted));
        if let Some(update) = out.platform_output.accesskit_update.take() {
            names = update.nodes.iter().filter_map(|(_, n)| n.label().map(|l| (n.role(), l.to_string()))).collect();
        }
    }
    (painted, names)
}

#[test]
fn a_mixer_rows_short_name_is_painted_and_its_full_name_is_heard() {
    let (painted, names) = mixer_row("channelMixer.blue.red", "Red");
    assert!(painted.iter().any(|t| t == "Red"), "the row paints its short name: {painted:?}");
    assert!(!painted.iter().any(|t| t == "Blue from Red"), "the full name isn't painted: {painted:?}");
    use egui::accesskit::Role;
    for (role, want) in [(Role::Slider, "Blue from Red"), (Role::SpinButton, "Blue from Red value")] {
        assert!(names.iter().any(|(r, n)| *r == role && n == want), "a screen reader hears the {role:?} as {want:?}: {names:?}");
    }
    // the caption is static text; nothing that takes the keyboard or a value is called only "Red"
    assert!(
        !names.iter().any(|(r, n)| matches!(r, Role::Slider | Role::SpinButton) && n == "Red"),
        "no slider or value field is named only \"Red\": {names:?}"
    );
}

#[test]
fn the_nine_mixer_rows_have_nine_names() {
    let mut heard = std::collections::BTreeSet::new();
    for k in ["red", "green", "blue"] {
        for (short, src) in [("Red", "red"), ("Green", "green"), ("Blue", "blue")] {
            let (_, names) = mixer_row(&format!("channelMixer.{k}.{src}"), short);
            let slider = controls::find(&format!("channelMixer.{k}.{src}")).unwrap().label;
            assert!(names.iter().any(|(r, n)| *r == egui::accesskit::Role::Slider && n == slider), "{slider}: {names:?}");
            heard.insert(slider);
        }
    }
    assert_eq!(heard.len(), 9, "{heard:?}");
}
