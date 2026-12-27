// Feature: the History panel greys out the steps after the cursor
#[test]
fn history_rows_after_the_cursor_are_greyed() {
    use super::{HistoryRow, history_row};
    let rows: Vec<_> = (0..4).map(|i| history_row(i, Some(1))).collect();
    assert_eq!(rows, [HistoryRow::Done, HistoryRow::Current, HistoryRow::Undone, HistoryRow::Undone]);
    assert_eq!(history_row(3, Some(3)), HistoryRow::Current, "at the latest step nothing is greyed");
    assert_eq!(history_row(0, None), HistoryRow::Done);
}

// Feature: the aspect button tells what is locked
#[test]
fn aspect_label_names_presets_in_either_orientation() {
    assert_eq!(super::aspect_label(None, Some(1.5), &[]), "Free");
    assert_eq!(super::aspect_label(Some((1600, 900)), None, &[]), "16 × 9");
    assert_eq!(super::aspect_label(Some((900, 1600)), None, &[]), "16 × 9", "portrait 16:9");
    assert_eq!(super::aspect_label(Some((400, 500)), None, &[]), "4 × 5 / 8 × 10");
}

#[test]
fn aspect_label_prefers_original_over_a_coinciding_preset_and_never_shows_pixel_sizes() {
    assert_eq!(super::aspect_label(Some((300, 200)), Some(1.5), &[]), "Original");
    assert_eq!(super::aspect_label(Some((600_000, 400_000)), Some(1.5), &[]), "Original");
    assert_eq!(super::aspect_label(Some((137, 100)), Some(1.5), &[]), "1.37 : 1");
    assert_eq!(super::aspect_label(Some((0, 5)), None, &[]), "Free");
}

#[test]
fn short_times() {
    assert_eq!(super::short_time("2026-09-30T12:00:05"), "Sep 30, 2026, 12:00 PM");
    assert_eq!(super::short_time("2026-01-02"), "Jan 2, 2026");
}

// Feature: the Keywords panel keeps its scroll position when a photo is selected (CodeRabbit on #3031: the
// no-selection list scrolled under another id)
#[test]
fn the_keywords_panel_scrolls_under_one_id_with_or_without_a_selection() {
    use crate::state::RightPanel;
    // (`show` names the no-selection list's scroll area by `scroll_salt(RightPanel::Keywords)`, as it names the
    // panel's with a selection by `scroll_salt(app.ui.right)`)
    assert_eq!(super::scroll_salt(RightPanel::Keywords), ("right-scroll", RightPanel::Keywords));
    assert_ne!(super::scroll_salt(RightPanel::Keywords), super::scroll_salt(RightPanel::Edit), "each panel keeps its own");
}

// The Keywords panel scrolled with no photo selected is the same scroll area as with one: the offset it was left at
// is there when a photo is selected (CodeRabbit on #3031)
#[test]
fn the_keywords_panel_keeps_its_offset_from_no_selection_to_a_selection() {
    use crate::headless::Headless;
    use serde_json::json;
    use std::time::Duration;
    const T: Duration = Duration::from_secs(20);
    let services = crate::Services { png: None, ..Default::default() };
    let mut h = Headless::new(crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1200.0, 420.0], 1.0);
    // a Keyword List longer than the panel
    for i in 0..80 {
        h.app.session.execute("keyword.create", &json!({"name": format!("keyword {i:02}")})).unwrap();
    }
    let r = h.request("ui.set", json!({"view": "detail", "right": "keywords"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    // with a selection: the panel's scroll area (as the panel records it)
    let area = h.view.ctx.data(|d| d.get_temp::<egui::Id>(egui::Id::unique(super::AREA))).expect("the panel's scroll area");
    let offset = |h: &Headless| egui::scroll_area::State::load(&h.view.ctx, area).map_or(0.0, |s| s.clamped_offset().y);
    assert_eq!(offset(&h), 0.0);
    // no selection: the list scrolled down
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": []}}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    assert!(h.app.session.active().is_none());
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:right_panel").map(|(_, r)| *r).expect("the right panel");
    h.request("ui.move", json!({"x": panel.center().x, "y": panel.center().y}), T);
    let r = h.request("ui.scroll", json!({"dy": -300.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..60 {
        h.step();
    }
    let scrolled = offset(&h);
    assert!(scrolled > 50.0, "the no-selection list scrolls the panel's own area: {scrolled}");
    // a photo selected: the area keeps the offset (moved down only by the Keywords box put above the list)
    let id = h.app.session.visible_cloned()[0];
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..10 {
        h.step();
    }
    assert!(offset(&h) >= scrolled - 0.5, "the offset is kept: {} after {scrolled}", offset(&h));
}

#[test]
fn exposure_wheel_edits_or_scrolls_the_edit_panel() {
    slider_wheel_audit(
        "slider:light.exposure",
        || wheel_audit_app("edit"),
        |h| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().light.exposure,
        right_scroll_offset,
    );
}

fn wheel_audit_app(panel: &str) -> crate::headless::Headless {
    use serde_json::json;
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let id = app.session.visible_cloned()[0];
    app.run("library.select", json!({"ids": [id.0]})).unwrap();
    let mut h = crate::headless::Headless::new(app, [1400.0, 760.0], 1.0);
    let result = h.request("ui.set", json!({"view": "detail", "right": panel}), std::time::Duration::from_secs(20));
    assert_eq!(result["ok"], true, "{result}");
    h
}

fn wheel_audit_rect(h: &crate::headless::Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(name, _)| name == id).unwrap_or_else(|| panic!("missing {id}")).1
}

fn slider_wheel_audit(
    widget: &str,
    make: impl Fn() -> crate::headless::Headless,
    value: impl Fn(&crate::headless::Headless) -> f64,
    scroll: impl Fn(&crate::headless::Headless) -> f32,
) {
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, TouchPhase, vec2};

    for selected in [false, true] {
        let mut h = make();
        h.settle(std::time::Duration::from_secs(120));
        let track = wheel_audit_rect(&h, widget);
        let pos = track.left_center() + vec2(track.width() * 0.55, 0.0);
        h.events.push(Event::PointerMoved(pos));
        h.step();
        if selected {
            for pressed in [true, false] {
                h.events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
            h.step();
        }
        let before = (value(&h), scroll(&h));
        h.events.push(Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, -1.0),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        });
        let frames: Vec<_> = (0..40)
            .map(|_| {
                h.step();
                (value(&h), scroll(&h) - before.1)
            })
            .collect();
        eprintln!(
            "{widget} selected={selected}: value before={}, (value, scroll movement) first={:?}, second={:?}, tenth={:?}, last={:?}",
            before.0, frames[0], frames[1], frames[9], frames[39]
        );
        if selected {
            assert!(frames[39].0 < before.0, "{widget}: the selected wheel lowers the value");
            assert!(frames.iter().all(|&(_, moved)| moved.abs() < 0.5), "{widget}: a nudge keeps the scroll area in place");
        } else {
            assert!(frames.iter().all(|&(value, _)| value == before.0), "{widget}: hovering leaves the value alone");
            assert!(frames[39].1 > 0.5, "{widget}: the unselected wheel scrolls the area");
        }
    }
}

/// A focused number field takes the wheel from anywhere; off its panel, egui's copy still reaches the photo's zoom.
#[test]
fn a_focused_mask_field_leaves_the_wheel_to_the_photo() {
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, TouchPhase, vec2};

    let mut h = wheel_audit_mask("luminanceRange");
    h.settle(std::time::Duration::from_secs(120));
    let field = wheel_audit_rect(&h, "sliderValue:smoothness").center();
    h.events.push(Event::PointerMoved(field));
    h.step();
    for pressed in [true, false] {
        h.events.push(Event::PointerButton { pos: field, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.step();
    let photo = wheel_audit_rect(&h, "panel:photoView").center();
    let smoothness = |h: &crate::headless::Headless| {
        let develop = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
        format!("{:?}", develop.masks[0].components[0].shape)
    };
    let before = (smoothness(&h), h.app.ui.zoom);
    h.events.push(Event::PointerMoved(photo));
    h.step();
    h.events.push(Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, 1.0),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    for _ in 0..40 {
        h.step();
    }
    assert_ne!(smoothness(&h), before.0, "the focused field still takes the wheel");
    assert_ne!(h.app.ui.zoom, before.1, "the photo under the pointer zooms");
}

fn right_scroll_offset(h: &crate::headless::Headless) -> f32 {
    let area = h.view.ctx.data(|d| d.get_temp::<egui::Id>(egui::Id::unique(super::AREA))).expect("the right scroll area");
    egui::scroll_area::State::load(&h.view.ctx, area).unwrap().clamped_offset().y
}

#[test]
fn slider_wheel_audit_crop_straighten() {
    slider_wheel_audit(
        "slider:crop.angle",
        || {
            let mut h = wheel_audit_app("crop");
            h.app.ui.crop_manual_open = true;
            h
        },
        |h| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().crop.geometry.angle,
        right_scroll_offset,
    );
}

fn wheel_audit_mask(kind: &str) -> crate::headless::Headless {
    let mut h = wheel_audit_app("masking");
    h.app.run("mask.add", serde_json::json!({"kind":kind})).unwrap();
    crate::panels::masking::open_all_mask_groups(&mut h.app);
    h
}

#[test]
fn slider_wheel_audit_mask_adjustment() {
    slider_wheel_audit(
        "slider:maskLocal:exposure",
        || wheel_audit_mask("linear"),
        |h| {
            let develop = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
            crate::panels::masking::local_get(&develop.masks[0].adjust, "exposure")
        },
        right_scroll_offset,
    );
}

#[test]
fn slider_wheel_audit_mask_brush() {
    slider_wheel_audit(
        "slider:ui.brushSize",
        || {
            let mut h = wheel_audit_mask("brush");
            h.app.ui.tool = "brush".into();
            h
        },
        |h| f64::from(h.app.ui.brush_size),
        right_scroll_offset,
    );
}

#[test]
fn slider_wheel_audit_settings_margins() {
    let widget = "slider:slideshowMargins";
    slider_wheel_audit(
        widget,
        || {
            let mut h = wheel_audit_app("edit");
            h.app.run("view.slideshowOptions", serde_json::json!({})).unwrap();
            h.settle(std::time::Duration::from_secs(120));
            for _ in 0..6 {
                let room = wheel_audit_rect(&h, "settings:pageRoom");
                let at = wheel_audit_rect(&h, widget).center();
                if room.shrink(2.0).contains(at) {
                    return h;
                }
                h.events.push(egui::Event::PointerMoved(room.center()));
                h.step();
                h.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, room.center().y - at.y),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                });
                for _ in 0..40 {
                    h.step();
                }
            }
            panic!("margins slider never came into view");
        },
        |h| h.app.session.slide_layout.margin_left,
        |h| {
            // The settings page moves behind its pinned preview. Measure the actual track's displacement.
            -wheel_audit_rect(h, widget).center().y
        },
    );
}
