//! Headless tests of Settings ▸ Interface ▸ Show application logo in title bar (`view.appLogo`).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::menubar::{MenuNode, menu_bar};
use crate::state::AppSettings;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn headless(hideable: bool) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.title_bar_icon_hideable = hideable;
    Headless::new(app, [1000.0, 700.0], 1.0)
}

fn appearance_has_app_logo(app: &LightcraftApp) -> bool {
    let bar = menu_bar(app);
    bar.iter()
        .find(|(label, _)| label == "View")
        .into_iter()
        .flat_map(|(_, items)| items)
        .find_map(|n| match n {
            MenuNode::Submenu { label, children } if label == "Appearance" => Some(children),
            _ => None,
        })
        .is_some_and(|children| children.iter().any(|n| matches!(n, MenuNode::Item { id, .. } if id == "view.appLogo")))
}

#[test]
fn settings_default_and_legacy_json_keep_app_logo_visible_and_round_trip_hidden() {
    assert!(AppSettings::default().show_app_logo);
    let legacy: AppSettings = serde_json::from_str("{}").expect("legacy ui.json without showAppLogo");
    assert!(legacy.show_app_logo);

    let hidden = AppSettings { show_app_logo: false, ..Default::default() };
    let json = serde_json::to_string(&hidden).expect("serialize settings");
    let loaded: AppSettings = serde_json::from_str(&json).expect("deserialize settings");
    assert!(!loaded.show_app_logo);
}

#[test]
fn command_toggles_and_sets_when_supported_and_refuses_when_unsupported() {
    let mut supported = headless(true);
    assert!(supported.app.ui.settings.show_app_logo);

    let r = supported.request("engine.execute", json!({"command": "view.appLogo", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["on"], false);
    assert!(!supported.app.ui.settings.show_app_logo);

    let r = supported.request("engine.execute", json!({"command": "view.appLogo", "params": {"on": false}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["on"], false);

    let r = supported.request("engine.execute", json!({"command": "view.appLogo", "params": {"on": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["on"], true);
    assert!(supported.app.ui.settings.show_app_logo);

    let bad = supported.request("engine.execute", json!({"command": "view.appLogo", "params": {"on": "yes"}}), T);
    assert_eq!(bad["ok"], false, "non-boolean parameter must be refused: {bad}");

    let mut unsupported = headless(false);
    let refused = unsupported.request("engine.execute", json!({"command": "view.appLogo", "params": {"on": false}}), T);
    assert_eq!(refused["ok"], false, "unsupported platform must refuse: {refused}");
    assert!(unsupported.app.ui.settings.show_app_logo);
}

#[test]
fn menu_and_settings_dialog_expose_toggle_only_when_supported() {
    let mut supported = headless(true);
    assert!(appearance_has_app_logo(&supported.app));
    let r = supported.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "interface"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    supported.step();
    supported.step();
    assert!(
        supported.app.widgets.iter().any(|(id, _)| id == "check:settings.showAppLogo"),
        "Settings -> Interface should register check:settings.showAppLogo when supported"
    );

    let mut unsupported = headless(false);
    assert!(!appearance_has_app_logo(&unsupported.app));
    let r = unsupported.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "interface"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    unsupported.step();
    unsupported.step();
    assert!(
        !unsupported.app.widgets.iter().any(|(id, _)| id == "check:settings.showAppLogo"),
        "Settings -> Interface should omit check:settings.showAppLogo when unsupported"
    );
}
