//! Unit and headless UI tests of Settings ▸ Interface ▸ Logo (`TitleBarLogoMode` and `view.appLogo`).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::menubar::{MenuNode, menu_bar};
use crate::state::{AppSettings, TitleBarLogoMode};
use crate::theme::ThemeKind;
use crate::title_bar_logo::{
    ASTRONOMICAL_RED_MAX, mask_astronomical_red, mask_transparent, preview_astronomical_red_rgba, preview_full_color_rgba, preview_transparent_rgba,
    window_astronomical_red_rgba, window_full_color_rgba, window_transparent_rgba,
};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn headless() -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    Headless::new(app, [1200.0, 900.0], 1.0)
}

fn appearance_logo_modes(app: &LightcraftApp) -> Vec<String> {
    let bar = menu_bar(app);
    bar.iter()
        .find(|(label, _)| label == "View")
        .into_iter()
        .flat_map(|(_, items)| items)
        .find_map(|n| match n {
            MenuNode::Submenu { label, children, .. } if label == "Appearance" => Some(children),
            _ => None,
        })
        .into_iter()
        .flatten()
        .filter_map(|n| match n {
            MenuNode::Item { id, params, .. } if id == "view.appLogo" => params.get("mode").and_then(|v| v.as_str()).map(str::to_owned),
            _ => None,
        })
        .collect()
}

#[test]
fn title_bar_logo_mode_serializes_deserializes_migrates_legacy_booleans_and_resets_to_full_color() {
    assert_eq!(AppSettings::default().title_bar_logo_mode, TitleBarLogoMode::FullColor);

    // Round-trip every enum variant with explicit snake_case strings.
    for (mode, wire) in [
        (TitleBarLogoMode::FullColor, "full_color"),
        (TitleBarLogoMode::AstronomicalRed, "astronomical_red"),
        (TitleBarLogoMode::Transparent, "transparent"),
    ] {
        let settings = AppSettings { title_bar_logo_mode: mode, ..Default::default() };
        let serialized = serde_json::to_value(&settings).expect("serialize AppSettings");
        assert_eq!(serialized["titleBarLogoMode"], wire);
        assert!(serialized.get("showAppLogo").is_none(), "saves new enum key, not legacy boolean key");
        let loaded: AppSettings = serde_json::from_value(serialized).expect("deserialize AppSettings");
        assert_eq!(loaded.title_bar_logo_mode, mode);
    }

    // Empty settings object defaults to FullColor.
    let empty: AppSettings = serde_json::from_str("{}").expect("empty settings JSON");
    assert_eq!(empty.title_bar_logo_mode, TitleBarLogoMode::FullColor);

    // Legacy boolean and legacy "hidden" entries migrate cleanly to Transparent.
    let legacy_true: AppSettings = serde_json::from_str(r#"{"showAppLogo": true}"#).expect("legacy showAppLogo: true");
    assert_eq!(legacy_true.title_bar_logo_mode, TitleBarLogoMode::FullColor);

    let legacy_false: AppSettings = serde_json::from_str(r#"{"showAppLogo": false}"#).expect("legacy showAppLogo: false");
    assert_eq!(legacy_false.title_bar_logo_mode, TitleBarLogoMode::Transparent);
    // Re-serializing persists the new enum string representation.
    let migrated = serde_json::to_value(&legacy_false).expect("serialize migrated settings");
    assert_eq!(migrated["titleBarLogoMode"], "transparent");

    let legacy_hidden: AppSettings = serde_json::from_str(r#"{"titleBarLogoMode": "hidden"}"#).expect("legacy hidden string");
    assert_eq!(legacy_hidden.title_bar_logo_mode, TitleBarLogoMode::Transparent);

    let bool_on_new_key: AppSettings = serde_json::from_str(r#"{"titleBarLogoMode": false}"#).expect("boolean on titleBarLogoMode");
    assert_eq!(bool_on_new_key.title_bar_logo_mode, TitleBarLogoMode::Transparent);

    // Unknown or invalid values read leniently as FullColor without losing other settings.
    for bad in [json!("ultraviolet"), json!(42), serde_json::Value::Null] {
        let loaded: AppSettings = serde_json::from_value(json!({"filmNames": true, "titleBarLogoMode": bad})).expect("lenient settings load");
        assert_eq!(loaded.title_bar_logo_mode, TitleBarLogoMode::FullColor, "{bad}");
        assert!(loaded.film_names, "other settings survive unknown titleBarLogoMode {bad}");
    }

    // A mixed-version ui.json containing both titleBarLogoMode and legacy showAppLogo prefers
    // titleBarLogoMode without rejecting the rest of UiState.
    let mixed: crate::UiState = serde_json::from_value(json!({
        "settings": {"filmNames": true, "showAppLogo": false, "titleBarLogoMode": "astronomical_red"}
    }))
    .expect("mixed legacy and canonical logo keys in UiState");
    assert_eq!(mixed.settings.title_bar_logo_mode, TitleBarLogoMode::AstronomicalRed);
    assert!(mixed.settings.film_names);

    // Resetting Settings to defaults restores FullColor.
    let mut customized = AppSettings { title_bar_logo_mode: TitleBarLogoMode::AstronomicalRed, ..Default::default() };
    assert_eq!(customized.title_bar_logo_mode, TitleBarLogoMode::AstronomicalRed);
    customized = AppSettings::default();
    assert_eq!(customized.title_bar_logo_mode, TitleBarLogoMode::FullColor);
}

#[test]
fn astronomical_red_recolors_yellow_background_and_preserves_white_cat() {
    // Neutral grayscale ramp (including white/cream/black lynx fur) must stay untouched.
    let mut neutral = Vec::with_capacity(256 * 4);
    for v in 0u8..=255 {
        let a = v.wrapping_mul(37);
        neutral.extend_from_slice(&[v, v, v, a]);
    }
    let masked_neutral = mask_astronomical_red(&neutral);
    assert_eq!(masked_neutral, neutral, "neutral grayscale/white cat pixels must remain unchanged");

    // Warm cream fur pixels from the lynx icon stay verbatim.
    for cream in [[239u8, 233, 220, 255], [196, 191, 181, 255]] {
        assert_eq!(mask_astronomical_red(&cream), cream);
    }

    // Warm yellow/amber background pixels become pure astronomical red (G == 0, B == 0, R <= 153).
    let amber_bg = [242u8, 165, 22, 255];
    let masked_bg = mask_astronomical_red(&amber_bg);
    assert_eq!(masked_bg, [ASTRONOMICAL_RED_MAX, 0, 0, 255]);

    // Full-chroma amber shades preserve alpha, zero G/B, cap red, and order luminance monotonically.
    let warm_ramp = [220u8, 130, 5, 100, 235, 150, 15, 180, 242, 165, 22, 255];
    let masked_warm = mask_astronomical_red(&warm_ramp);
    let mut prev_red = 0u8;
    for (i, (&[_, _, _, src_a], &[r, g, b, dst_a])) in warm_ramp.as_chunks::<4>().0.iter().zip(masked_warm.as_chunks::<4>().0.iter()).enumerate() {
        assert_eq!(g, 0, "warm background pixel {i} must have G == 0");
        assert_eq!(b, 0, "warm background pixel {i} must have B == 0");
        assert_eq!(dst_a, src_a, "warm background pixel {i} must preserve alpha pixel-for-pixel");
        assert!(r <= ASTRONOMICAL_RED_MAX, "pixel {i} red {r} must not exceed {ASTRONOMICAL_RED_MAX}");
        assert!(r >= prev_red, "monotonic luminance ordering failed at {i}: {r} < {prev_red}");
        prev_red = r;
    }

    // Verify invariants across every pixel of both embedded application icons and caching.
    for (src, dst) in [(window_full_color_rgba(), window_astronomical_red_rgba()), (preview_full_color_rgba(), preview_astronomical_red_rgba())] {
        assert!(src.width > 0 && src.height > 0, "embedded PNG must decode cleanly");
        assert_eq!((dst.width, dst.height), (src.width, src.height));
        assert_eq!(dst.rgba.len(), src.rgba.len());
        let mut preserved_white = false;
        let mut recolored_bg = false;
        for (&[sr, sg, sb, src_a], &[dr, dg, db, dst_a]) in src.rgba.as_chunks::<4>().0.iter().zip(dst.rgba.as_chunks::<4>().0.iter()) {
            assert_eq!(dst_a, src_a, "alpha must be preserved pixel-for-pixel");
            if src_a > 0 {
                assert!(
                    !(dr > 160 && dg > 100 && db < 40),
                    "yellow halo pixel leaked: src={:?} -> dst={:?}",
                    [sr, sg, sb, src_a],
                    [dr, dg, db, dst_a]
                );
            }
            if src_a == 255 && [sr, sg, sb] == [239, 233, 220] {
                assert_eq!([dr, dg, db], [sr, sg, sb], "warm cream cat fur must stay verbatim");
                preserved_white = true;
            }
            if src_a == 255 && sr > 230 && sg > 150 && sb < 35 {
                assert_eq!([dr, dg, db], [ASTRONOMICAL_RED_MAX, 0, 0], "amber background must become astronomical red");
                recolored_bg = true;
            }
        }
        assert!(preserved_white, "embedded icon must preserve cream/white lynx pixels");
        assert!(recolored_bg, "embedded icon must recolor yellow/amber background to astronomical red");
    }
    assert!(std::ptr::eq(window_astronomical_red_rgba(), window_astronomical_red_rgba()), "masked buffer is cached");
    assert!(std::ptr::eq(preview_astronomical_red_rgba(), preview_astronomical_red_rgba()), "preview buffer is cached");
}

#[test]
fn transparent_removes_yellow_background_and_preserves_original_cat_colors() {
    // Neutral and warm-cream cat pixels keep their exact original RGB and alpha.
    for kept in [[245u8, 242, 236, 255], [239, 233, 220, 255], [24, 24, 24, 255]] {
        assert_eq!(mask_transparent(&kept), kept);
    }

    // Warm yellow/amber background becomes fully transparent.
    let amber_bg = [242u8, 165, 22, 255];
    assert_eq!(mask_transparent(&amber_bg), [0, 0, 0, 0]);

    // Anti-aliased dark-fur-over-amber edge pixels must stay neutral/warm (R >= G >= B) with no cyan/teal fringe.
    for edge in [[197u8, 153, 71, 255], [96, 83, 58, 255]] {
        let out = mask_transparent(&edge);
        assert!(out[3] > 0 && out[3] < 255, "anti-aliased edge {edge:?} stays partially opaque: {out:?}");
        assert!(out[0] >= out[1] && out[1] >= out[2], "anti-aliased edge {edge:?} must not produce cool/cyan fringe: {out:?}");
    }

    // Low-alpha near-background pixels whose output alpha rounds to 0 must zero RGB to prevent linear-filter bleed.
    let low_alpha_edge = [240u8, 180, 61, 1];
    assert_eq!(mask_transparent(&low_alpha_edge), [0, 0, 0, 0]);

    for (src, dst) in [(window_full_color_rgba(), window_transparent_rgba()), (preview_full_color_rgba(), preview_transparent_rgba())] {
        assert_eq!((dst.width, dst.height), (src.width, src.height));
        assert_eq!(dst.rgba.len(), src.rgba.len());
        let mut preserved_cat = false;
        let mut cleared_bg = false;
        for (&[sr, sg, sb, src_a], &[dr, dg, db, dst_a]) in src.rgba.as_chunks::<4>().0.iter().zip(dst.rgba.as_chunks::<4>().0.iter()) {
            if src_a > 0 && dst_a == 0 {
                assert_eq!([dr, dg, db], [0, 0, 0], "fully transparent output pixel must zero RGB");
            }
            if dst_a > 0 {
                assert!(
                    dg.max(db).saturating_sub(dr) < 5,
                    "cool/teal fringe pixel detected: src={:?} -> dst={:?}",
                    [sr, sg, sb, src_a],
                    [dr, dg, db, dst_a]
                );
                assert!(
                    !(dr >= dg && dg > db && dr - db >= 30),
                    "yellow halo pixel detected: src={:?} -> dst={:?}",
                    [sr, sg, sb, src_a],
                    [dr, dg, db, dst_a]
                );
            }
            if src_a == 255 && [sr, sg, sb] == [239, 233, 220] {
                assert_eq!([dr, dg, db, dst_a], [sr, sg, sb, src_a], "warm cream cat fur pixels must stay verbatim");
                preserved_cat = true;
            }
            if src_a == 255 && sr > 230 && sg > 150 && sb < 35 {
                assert_eq!([dr, dg, db, dst_a], [0, 0, 0, 0], "amber background must become transparent");
                cleared_bg = true;
            }
        }
        assert!(preserved_cat, "embedded icon must preserve original lynx colors");
        assert!(cleared_bg, "embedded icon must make yellow/amber background transparent");
    }
    assert!(std::ptr::eq(window_transparent_rgba(), window_transparent_rgba()), "transparent buffer is cached");
    assert!(std::ptr::eq(preview_transparent_rgba(), preview_transparent_rgba()), "transparent preview buffer is cached");
    assert!(
        std::sync::Arc::ptr_eq(&crate::title_bar_logo::full_color_viewport_icon(), &crate::title_bar_logo::full_color_viewport_icon()),
        "viewport icon returns one cached Arc so egui ViewportBuilder::patch does not re-emit Icon every frame"
    );
}

#[test]
fn view_app_logo_command_switches_cycles_accepts_legacy_bool_and_rejects_invalid_params() {
    let mut h = headless();
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::FullColor);
    // Multi-mode view.appLogo carries per-mode radio checkmarks in View > Appearance, not a boolean checked() flag.
    assert_eq!(crate::menubar::checked(&h.app, "view.appLogo"), None);

    // Cycle with empty params: FullColor -> AstronomicalRed -> Transparent -> FullColor.
    for expected in ["astronomical_red", "transparent", "full_color"] {
        let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["mode"], expected);
        assert_eq!(crate::menubar::checked(&h.app, "view.appLogo"), None);
    }

    // Explicit mode selection.
    let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {"mode": "astronomical_red"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::AstronomicalRed);

    let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {"mode": "transparent"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::Transparent);

    // Legacy "hidden" mode maps cleanly to Transparent.
    let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {"mode": "hidden"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::Transparent);
    assert_eq!(r["result"]["mode"], "transparent");

    let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {"mode": "full_color"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::FullColor);

    // Legacy boolean parameter support.
    let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {"on": false}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::Transparent);

    let r = h.request("engine.execute", json!({"command": "view.appLogo", "params": {"on": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::FullColor);

    // Invalid parameters are refused.
    for bad in [json!({"mode": "ultraviolet"}), json!({"mode": 42}), json!({"on": "yes"})] {
        let refused = h.request("engine.execute", json!({"command": "view.appLogo", "params": bad}), T);
        assert_eq!(refused["ok"], false, "invalid param {bad} must be refused: {refused}");
    }
}

#[test]
fn ui_set_accepts_legacy_logo_keys_and_prefers_canonical_title_bar_logo_mode() {
    let mut h = headless();
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::FullColor);

    let r = h.request("ui.set", json!({"settings": {"showAppLogo": false}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::Transparent);

    let r = h.request("ui.set", json!({"settings": {"title_bar_logo_mode": "astronomical_red"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::AstronomicalRed);

    // When both canonical and legacy keys appear in one patch, canonical `titleBarLogoMode` wins.
    let r = h.request("ui.set", json!({"settings": {"showAppLogo": false, "titleBarLogoMode": "full_color"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::FullColor);
}

#[test]
fn settings_logo_section_is_cross_platform_positioned_between_appearance_and_filmstrip_and_selectable() {
    let mut h = headless();
    assert_eq!(appearance_logo_modes(&h.app), vec!["full_color", "astronomical_red", "transparent"]);

    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "interface"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();

    // Legacy checkbox is removed.
    assert!(!h.app.widgets.iter().any(|(id, _)| id == "check:settings.showAppLogo"), "legacy check:settings.showAppLogo checkbox must be removed");

    // Heading order: Appearance -> Reduce motion -> Logo -> Filmstrip.
    let rect_of = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("missing widget {id}"));
    let appearance_r = rect_of("heading:Appearance");
    let reduce_r = rect_of("check:settings.reduceMotion");
    let logo_r = rect_of("heading:Logo");
    let filmstrip_r = rect_of("heading:Filmstrip");
    assert!(appearance_r.top() < reduce_r.top(), "Reduce motion sits under Appearance");
    assert!(reduce_r.bottom() <= logo_r.top(), "Logo heading sits below Reduce motion");
    assert!(logo_r.bottom() < filmstrip_r.top(), "Logo heading sits above Filmstrip");

    // Three horizontal visual cards registered and laid out left-to-right.
    let full_r = rect_of("radio:settings.logo-full_color");
    let red_r = rect_of("radio:settings.logo-astronomical_red");
    let transparent_r = rect_of("radio:settings.logo-transparent");
    assert!(full_r.right() <= red_r.left() && red_r.right() <= transparent_r.left(), "three cards laid out horizontally");
    assert!(logo_r.bottom() <= full_r.top() && full_r.bottom() <= filmstrip_r.top(), "cards sit inside Logo section");

    // Clicking Astronomical red and Transparent cards selects each mode.
    let click = |h: &mut Headless, target: &str| {
        let r = h.app.widgets.iter().find(|(w, _)| w == target).map(|(_, r)| *r).unwrap_or_else(|| panic!("missing {target}"));
        let c = r.center();
        let resp = h.request("ui.click", json!({"x": c.x, "y": c.y}), T);
        assert_eq!(resp["ok"], true, "click {target}: {resp}");
        h.step();
    };
    click(&mut h, "radio:settings.logo-astronomical_red");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::AstronomicalRed);

    click(&mut h, "radio:settings.logo-transparent");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::Transparent);

    click(&mut h, "radio:settings.logo-full_color");
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::FullColor);

    // Keyboard roving navigation in the Logo RadioGroup: ArrowRight moves focus to Astronomical red, Space selects it.
    let r = h.request("ui.key", json!({"key": "ArrowRight"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.key", json!({"key": "Space"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.settings.title_bar_logo_mode, TitleBarLogoMode::AstronomicalRed);

    // Renders cleanly across all four themes (Charcoal, Midnight, Silver, Paper).
    for kind in ThemeKind::ALL {
        h.app.ui.settings.select_theme(kind);
        h.step();
        assert!(h.app.widgets.iter().any(|(id, _)| id == "radio:settings.logo-transparent"));
    }
}

#[test]
fn settings_filter_matches_logo_heading_options_and_keywords() {
    for query in ["logo", "full color", "astronomical red", "transparent", "title bar", "taskbar"] {
        let mut h = headless();
        let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "general"}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();

        let filter_rect =
            h.app.widgets.iter().find(|(id, _)| id == "field:settingsFilter").map(|(_, r)| *r).expect("settings filter field must be registered");
        let c = filter_rect.center();
        let r = h.request("ui.click", json!({"x": c.x, "y": c.y}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let r = h.request("ui.text", json!({"text": query}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();

        assert!(
            h.app.widgets.iter().any(|(id, _)| id == "settingsFound:interface:Logo"),
            "Filter settings query {query:?} must match Interface > Logo; widgets: {:?}",
            h.app.widgets.iter().map(|(id, _)| id.as_str()).filter(|id| id.starts_with("settingsFound:")).collect::<Vec<_>>()
        );
    }
}
