//! Issue #3689: the update prompt's What's New link opens through the framework's request queue, and
//! its Download button through `egui::Context::open_url`, which the desktop build's eframe can't act
//! on (no egui link opener compiled in). The app hands both to the host's `open_url`, as it does its own.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const SETTLE: Duration = Duration::from_secs(60);
const RELEASE: &str = "https://github.com/storytold/lightcraft/releases/tag/v99.0.0";

fn text_rect(h: &Headless, text: &str) -> Option<egui::Rect> {
    h.view.painted_shapes().into_iter().find_map(|s| match s {
        egui::epaint::Shape::Text(t) if t.galley.job.text == text => Some(t.visual_bounding_rect()),
        _ => None,
    })
}

/// A headless app whose host `open_url` records each URL and answers with `answer`, showing the
/// update prompt for [`RELEASE`]; then a click on the prompt's `target` text (the What's New link,
/// or the Download button of a copy that can't install the update itself, as a test build is).
fn click_in_prompt(target: &str, answer: Result<(), String>) -> (Headless, Arc<Mutex<Vec<String>>>) {
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = opened.clone();
    let services = Services {
        png: None,
        open_url: Some(Box::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            answer.clone()
        })),
        ..Default::default()
    };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::new(), services), [1200.0, 800.0], 1.0);
    h.settle(SETTLE);
    h.app.updates_rt.offer(craft_update::Release {
        tag: "v99.0.0".into(),
        version: craft_update::parse_version("99.0.0"),
        name: "LightCraft 99.0.0".into(),
        html_url: RELEASE.into(),
        ..Default::default()
    });
    // the prompt shows once the updater's own thread has looked at how this copy is installed (on Windows that reads
    // the installer's registry entries, which takes a while on a busy runner)
    assert!(h.step_until(SETTLE, |h| text_rect(h, target).is_some()), "the update prompt shows {target:?}");
    let at = text_rect(&h, target).expect("the update prompt shows the target").center();
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
    }
    for _ in 0..3 {
        h.step();
    }
    (h, opened)
}

#[test]
fn the_update_prompts_whats_new_opens_through_the_host() {
    let (_h, opened) = click_in_prompt("What's New", Ok(()));
    assert_eq!(*opened.lock().unwrap(), vec![RELEASE.to_string()], "the link went to the host's open_url, once");
}

/// Download (offered where the update can't install itself) leaves the prompt as an action the
/// app opens, a path of its own beside the link's.
#[test]
fn the_update_prompts_download_opens_through_the_host() {
    let (_h, opened) = click_in_prompt("Download", Ok(()));
    assert_eq!(*opened.lock().unwrap(), vec![RELEASE.to_string()], "Download went to the host's open_url, once");
}

/// A link the host couldn't open says so, with the link and the host's reason.
#[test]
fn a_link_the_host_cant_open_shows_an_error() {
    let (h, opened) = click_in_prompt("What's New", Err("no browser".into()));
    assert_eq!(opened.lock().unwrap().len(), 1);
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains(RELEASE) && toast.contains("no browser"), "{toast:?}");
}
