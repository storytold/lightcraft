//! Undo with the button still down ends a drag on the photo (issue #7153): the rest of it edits nothing.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn run(h: &mut Headless, req: &str, params: Value) {
    let r = h.request(req, params, T);
    assert_eq!(r["ok"], true, "{req}: {r}");
    h.step();
}

fn engine(h: &mut Headless, command: &str, params: Value) {
    run(h, "engine.execute", json!({"command": command, "params": params}));
}

fn pointer(h: &mut Headless, kind: &str, y: f64) {
    run(h, "ui.pointer", json!({"events": [{"kind": kind, "x": 0.5, "y": y}]}));
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    (*h.app.session.develop_of(h.app.session.active().expect("active photo")).expect("develop")).clone()
}

#[test]
fn undo_during_a_drag_on_the_photo_ends_the_drag() {
    let cases: [(&str, &[(&str, Value)], &str); 3] = [
        ("mask handle", &[("mask.add", json!({"kind": "linear", "start": [0.5, 0.3], "end": [0.5, 0.7]})), ("panel.masking", json!({}))], ""),
        (
            "lens blur area",
            &[("develop.merge", json!({"settings": {"lens_blur": {"enabled": true, "shape": "round"}}})), ("panel.edit", json!({}))],
            "lensBlurShape",
        ),
        ("targeted adjustment", &[("panel.edit", json!({}))], "tat:curve"),
    ];
    for (name, setup, tool) in cases {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        run(&mut h, "ui.set", json!({"view": "detail"}));
        for (command, params) in setup {
            engine(&mut h, command, params.clone());
        }
        if tool == "lensBlurShape" {
            run(&mut h, "ui.set", json!({"right": "edit", "openSections": ["lensBlur"]}));
        }
        if !tool.is_empty() {
            h.app.ui.tool = tool.into();
        }
        for _ in 0..3 {
            h.step();
        }
        assert_eq!(h.app.ui.tool, tool, "{name}: the tool stays on");
        // Undo is only offered once there is a step
        engine(&mut h, "develop.merge", json!({"settings": {"light": {"exposure": 0.1}}}));
        let before = develop(&h);
        pointer(&mut h, "down", 0.5);
        pointer(&mut h, "drag", 0.45);
        pointer(&mut h, "drag", 0.4);
        assert_ne!(develop(&h), before, "{name}: the drag edits");
        engine(&mut h, "edit.undo", json!({}));
        assert_eq!(develop(&h), before, "{name}: undone");
        let steps = h.app.session.undo.len();
        pointer(&mut h, "drag", 0.35);
        pointer(&mut h, "drag", 0.3);
        pointer(&mut h, "up", 0.3);
        assert_eq!(develop(&h), before, "{name}: the rest of the drag edits nothing");
        assert_eq!(h.app.session.undo.len(), steps, "{name}: no new steps");
    }
}
