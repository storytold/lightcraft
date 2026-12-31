//! Review of #7465: in a browser the render workers draw, and *Use the GPU for rendering* is theirs.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use lightcraft_engine::media::{RenderJob, RenderResult};
use serde_json::json;

use crate::headless::Headless;
use crate::render::{OffloadGpu, RenderOffload, Slot};
use crate::{LightcraftApp, Services, UiState};

const T: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Worker(Rc<Cell<bool>>, Vec<(Slot, RenderResult, f64)>);

impl RenderOffload for Worker {
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        self.1.push((slot, job.run(), 1.0));
        None
    }
    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        std::mem::take(&mut self.1)
    }
    fn set_gpu(&mut self, on: bool) {
        self.0.set(on);
    }
    fn gpu(&self) -> Option<OffloadGpu> {
        Some(if self.0.get() { OffloadGpu::On("WebGPU".into()) } else { OffloadGpu::Off })
    }
}

/// Browsers saved `gpu` as on before it did anything there: that is nobody's choice, so the workers wait for a tick.
#[test]
fn render_workers_use_the_gpu_only_once_it_is_ticked() {
    let on = Rc::new(Cell::new(false));
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui = serde_json::from_value::<UiState>(json!({"settings": {"gpu": true}})).unwrap().sanitized();
    app.renderer.set_offload(Box::new(Worker(on.clone(), Vec::new())));
    let mut h = Headless::new(app, [1300.0, 820.0], 1.0);
    h.settle(T);
    assert!(!on.get(), "a saved `gpu` is not a choice made for the workers");
    h.request("ui.key", json!({"key": ",", "cmd": true}), T);
    h.request("ui.clickWidget", json!({"id": "button:settingsTab-performance"}), T);
    for ticked in [true, false] {
        let r = h.request("ui.clickWidget", json!({"id": "check:settings.gpu"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        assert_eq!(on.get(), ticked);
        let rows = crate::bug_report::system_rows(&mut h.app);
        assert_eq!(rows.iter().any(|(k, v)| k == "GPU" && v == "WebGPU"), ticked, "bug reports name the GPU that draws: {rows:?}");
        assert!(h.app.ui.settings.gpu, "the desktop's choice is left alone");
    }
}

/// `app.gpu` used to answer for the page's own GPU, which draws nothing, while the workers kept using theirs.
#[test]
fn app_gpu_switches_the_render_workers() {
    let on = Rc::new(Cell::new(false));
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.renderer.set_offload(Box::new(Worker(on.clone(), Vec::new())));
    let mut h = Headless::new(app, [1300.0, 820.0], 1.0);
    for enabled in [true, false] {
        let set = h.app.run("app.gpu", json!({"enabled": enabled})).unwrap();
        h.settle(T);
        assert_eq!(on.get(), enabled, "the choice outlasts the next frame");
        let read = h.app.run("app.gpu", json!({})).unwrap();
        assert_eq!(set, read);
        assert_eq!((&read["enabled"], &read["available"]), (&json!(enabled), &json!(enabled)), "{read}");
        assert_eq!(read["adapter"] == "WebGPU", enabled, "{read}");
        assert_eq!(read["reason"].is_null(), enabled, "{read}");
    }
}

/// With `?workers=0` there is no worker to ask, and the tick used to change the desktop's choice instead.
#[test]
fn without_workers_a_browser_still_saves_its_own_gpu_choice() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.in_browser = true;
    app.ui = serde_json::from_value::<UiState>(json!({"settings": {"gpu": true, "webGpu": true}})).unwrap().sanitized();
    let mut h = Headless::new(app, [1300.0, 820.0], 1.0);
    let gpu = h.app.run("app.gpu", json!({})).unwrap();
    assert_eq!((&gpu["enabled"], &gpu["available"]), (&json!(true), &json!(false)), "the CPU draws: {gpu}");
    h.request("ui.key", json!({"key": ",", "cmd": true}), T);
    h.request("ui.clickWidget", json!({"id": "button:settingsTab-performance"}), T);
    let r = h.request("ui.clickWidget", json!({"id": "check:settings.gpu"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let saved = serde_json::to_value(&h.app.ui).unwrap();
    let next = serde_json::from_value::<UiState>(saved).unwrap().sanitized();
    assert!(!next.settings.web_gpu, "the next session starts with it off");
    assert!(next.settings.gpu, "the desktop's choice is left alone");
}
