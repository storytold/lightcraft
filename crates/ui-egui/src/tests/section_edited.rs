//! Headless test of the dot after the title of an Edit section that holds changes (issue #5674).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
}

fn shown(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn a_section_with_changes_shows_a_dot_until_they_are_reset() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    // folded sections show it too
    h.app.ui.open_sections.clear();
    exec(&mut h, "develop.resetSection", json!({"section": "light"}));
    assert!(shown(&h, "section:light"), "the header is there");
    assert!(!shown(&h, "sectionEdited:light"), "nothing is changed yet");

    exec(&mut h, "develop.merge", json!({"settings": {"light": {"exposure": 0.5}}, "label": "Exposure"}));
    assert!(shown(&h, "sectionEdited:light"), "an exposure change marks Light");
    assert!(!shown(&h, "sectionEdited:detail"), "and only Light");

    exec(&mut h, "develop.resetSection", json!({"section": "light"}));
    assert!(!shown(&h, "sectionEdited:light"), "the mark goes with the last change");
}
