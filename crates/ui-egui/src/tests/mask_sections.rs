//! Headless tests of the Masking panel's section headers and their eyes (`mask.sectionEnabled`).

use std::time::Duration;

use lightcraft_develop::{LocalAdjustments, Mask};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::masking::{LOCAL, local_section};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// Detail view, Masking panel, a radial mask selected.
fn mask_panel() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 3600.0], 1.0);
    assert_eq!(h.request("ui.set", json!({"view": "detail"}), T)["ok"], true);
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    h.step();
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn widgets(h: &mut Headless) -> String {
    h.request("ui.widgets", json!({}), T).to_string()
}

fn mask(h: &Headless) -> Mask {
    let id = h.app.session.active().expect("active photo");
    let d = h.app.session.develop_of(id).unwrap_or_default();
    d.masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).cloned().expect("a selected mask")
}

/// The panel's foldable groups, with the engine section each one's eye switches.
const GROUPS: [(&str, &str); 7] = [
    ("maskLight", "tone"),
    ("maskColor", "color"),
    ("maskEffectsGroup", "effects"),
    ("maskDetail", "detail"),
    ("maskPointColor", "pointColor"),
    ("maskCurve", "curve"),
    ("maskGrading", "grading"),
];

/// Opens the groups of sliders, as a user does by clicking their headers (Light is open at first).
fn open_slider_groups(h: &mut Headless) {
    for (group, _) in &GROUPS[..4] {
        if !h.app.ui.mask_group_open(group) {
            h.app.ui.toggle_mask_group(group);
        }
    }
    h.step();
    h.step();
}

fn click_eye(h: &mut Headless, section: &str) {
    let (group, _) = GROUPS.iter().find(|(_, s)| *s == section).expect("a section with a header");
    assert_eq!(h.request("ui.hoverWidget", json!({"id": format!("section:{group}")}), T)["ok"], true, "{section}");
    let r = h.request("ui.clickWidget", json!({"id": format!("sectionEye:{group}")}), T);
    assert_eq!(r["ok"], true, "{section}: {r}");
    h.step();
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

fn key(h: &mut Headless, key: &str) {
    for action in ["down", "up"] {
        let r = h.request("ui.key", json!({"key": key, "action": action}), T);
        assert_eq!(r["ok"], true, "{key}: {r}");
    }
}

fn tab_to(h: &mut Headless, name: &str) -> egui::accesskit::NodeId {
    let id = crate::control::widget_hit(&h.app, name).unwrap_or_else(|| panic!("missing widget {name}")).id.accesskit_id();
    for _ in 0..96 {
        if h.view.accesskit.as_ref().is_some_and(|tree| tree.focus == id) {
            return id;
        }
        key(h, "Tab");
    }
    panic!("Tab did not reach {name}");
}

fn pointer(h: &mut Headless, pos: egui::Pos2, pressed: bool) {
    h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
    h.step();
}

/// Move the real track while keeping the pointer down so the test can examine its live settings.
fn drag_saturation(h: &mut Headless) -> egui::Pos2 {
    let track = crate::control::widget_rect(&h.app, "slider:maskMixer.sat").expect("mask mixer saturation track");
    let start = track.center();
    let end = start + egui::vec2(track.width() / 4.0, 0.0);
    h.events.push(egui::Event::PointerMoved(start));
    h.step();
    pointer(h, start, true);
    for fraction in [0.5, 1.0] {
        h.events.push(egui::Event::PointerMoved(start.lerp(end, fraction)));
        h.step();
    }
    end
}

#[test]
fn mask_mixer_keyboard_can_fold_bypass_and_edit_a_color_band() {
    use egui::accesskit::{Role, Toggled};

    let mut h = mask_panel();
    h.view.ctx.enable_accesskit();
    h.events.push(egui::Event::PointerGone);
    h.step();

    let disclosure = tab_to(&mut h, "section:maskMixer");
    key(&mut h, "Enter");
    let tree = h.view.accesskit.as_ref().unwrap();
    assert_eq!(tree.focus, disclosure);
    assert!(tree.nodes.iter().any(|(id, node)| *id == disclosure && node.role() == Role::DisclosureTriangle && node.is_expanded() == Some(true)));

    let eye = tab_to(&mut h, "sectionEye:maskMixer");
    key(&mut h, "Space");
    let tree = h.view.accesskit.as_ref().unwrap();
    assert_eq!(tree.focus, eye);
    assert!(tree.nodes.iter().any(|(id, node)| *id == eye && node.toggled() == Some(Toggled::False)));
    assert!(!mask(&h).section_enabled("mixer"));

    tab_to(&mut h, "maskMixerBand:red");
    key(&mut h, "ArrowRight");
    let orange = crate::control::widget_hit(&h.app, "maskMixerBand:orange").unwrap().id.accesskit_id();
    assert_eq!(h.view.accesskit.as_ref().unwrap().focus, orange);
    key(&mut h, "Space");
    assert!(
        h.view
            .accesskit
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .any(|(id, node)| { *id == orange && node.role() == Role::RadioButton && node.toggled() == Some(Toggled::True) })
    );

    tab_to(&mut h, "slider:maskMixer.hue");
    key(&mut h, "ArrowUp");
    let m = mask(&h);
    assert!(m.mixer.orange.hue > 0.0 && m.mixer.red == Default::default());
    assert!(m.effective().mixer.is_neutral(), "the eye bypasses the stored edit");
}

#[test]
fn mask_mixer_drag_edits_only_the_selected_band_and_preserves_undo() {
    use crate::panels::detail::overlay_shown;

    let mut h = mask_panel();
    let other = mask(&h);
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let selected = mask(&h);
    let photo = h.app.session.active().unwrap();
    let before = h.app.session.develop_of(photo).unwrap();
    assert!(overlay_shown(&h.app, &selected));
    click(&mut h, "section:maskMixer");
    click(&mut h, "maskMixerBand:blue");
    let undo = h.app.session.undo.len();
    let end = drag_saturation(&mut h);
    assert!(mask(&h).mixer.blue.sat > selected.mixer.blue.sat, "the renderer has the proposed mixer while the button is still down");
    assert!(h.app.session.interaction.is_some());
    assert_eq!(h.app.session.undo.len(), undo);
    pointer(&mut h, end, false);
    h.step();

    let edited = mask(&h);
    let after = h.app.session.develop_of(photo).unwrap();
    assert!(edited.mixer.blue.sat > selected.mixer.blue.sat);
    let mut expected = selected;
    expected.mixer.blue.sat = edited.mixer.blue.sat;
    assert_eq!(edited, expected);
    assert_eq!(after.mixer, before.mixer);
    assert_eq!(after.masks.iter().find(|m| m.id == other.id), Some(&other));
    assert!(!overlay_shown(&h.app, &edited), "a mixer-only adjustment is visible without the automatic overlay");
    assert!(h.app.session.interaction.is_none());
    assert_eq!(h.app.session.undo.len(), undo + 1);
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(h.app.session.develop_of(photo).unwrap().masks, before.masks);
    exec(&mut h, "edit.redo", json!({}));
    assert_eq!(h.app.session.develop_of(photo).unwrap().masks, after.masks);
}

#[test]
fn cancelling_or_switching_masks_discards_the_live_mixer_edit() {
    for switch in [false, true] {
        let mut h = mask_panel();
        let other = mask(&h).id;
        exec(&mut h, "mask.add", json!({"kind": "radial"}));
        let selected = mask(&h).id;
        let photo = h.app.session.active().unwrap();
        let before = h.app.session.develop_of(photo).unwrap();
        let undo = h.app.session.undo.len();
        click(&mut h, "section:maskMixer");
        let end = drag_saturation(&mut h);
        assert!(!mask(&h).mixer.is_neutral());

        if switch {
            exec(&mut h, "mask.select", json!({"id": other}));
            assert_eq!(h.app.session.active_mask, Some(other));
            // Even switching back before the old button comes up cannot revive its edit.
            exec(&mut h, "mask.select", json!({"id": selected}));
        } else {
            key(&mut h, "Escape");
        }
        assert!(h.app.session.interaction.is_none());
        assert!(h.app.ui.dragging_interaction.is_none());
        assert_eq!(h.app.session.develop_of(photo).unwrap().masks, before.masks);
        pointer(&mut h, end, false);
        assert_eq!(h.app.session.develop_of(photo).unwrap().masks, before.masks);
        assert_eq!(h.app.session.undo.len(), undo);
    }
}

#[test]
fn panel_switch_cancels_mixer_preview_before_it_can_commit() {
    let mut h = mask_panel();
    click(&mut h, "section:maskMixer");
    let undo = h.app.session.undo.len();
    let end = drag_saturation(&mut h);
    assert!(!mask(&h).mixer.is_neutral());
    exec(&mut h, "panel.crop", json!({}));
    pointer(&mut h, end, false);
    assert!(mask(&h).mixer.is_neutral());
    assert_eq!(h.app.session.undo.len(), undo);
}

#[test]
fn library_and_read_only_mask_changes_leave_a_mixer_preview_running() {
    let mut h = mask_panel();
    click(&mut h, "section:maskMixer");
    let photo = h.app.session.active().unwrap();
    let other = h.app.session.catalog.photos().find(|p| p.id != photo).unwrap().id;
    let end = drag_saturation(&mut h);
    let mixer = mask(&h).mixer;
    assert!(!mixer.is_neutral());
    let rev = h.app.session.catalog.revision;
    exec(&mut h, "develop.set", json!({"ids": [other.0], "control": "light.exposure", "value": 1}));
    assert_ne!(h.app.session.catalog.revision, rev);
    exec(&mut h, "develop.set", json!({"ids": [], "control": "light.exposure", "value": 1}));
    let invalid = h.request(
        "engine.execute",
        json!({"command": "develop.set", "params": {"ids": [photo.0, "bad target"], "control": "light.exposure", "value": 1}}),
        T,
    );
    assert_eq!(invalid["ok"], false);
    exec(&mut h, "mask.effects", json!({}));
    assert_eq!(mask(&h).mixer, mixer);
    assert!(h.app.session.interaction.is_some());
    let undo = h.app.session.undo.len();
    pointer(&mut h, end, false);
    assert_eq!(mask(&h).mixer, mixer);
    assert!(h.app.session.interaction.is_none());
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

#[test]
fn automation_develop_edit_survives_an_open_mask_mixer_drag() {
    let mut h = mask_panel();
    click(&mut h, "section:maskMixer");
    let photo = h.app.session.active().unwrap();
    let end = drag_saturation(&mut h);
    assert!(!mask(&h).mixer.is_neutral());
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1}}));
    pointer(&mut h, end, false);
    assert!(mask(&h).mixer.is_neutral());
    assert_eq!(h.app.session.develop_of(photo).unwrap().light.exposure, 1.0);
}

#[test]
fn targeted_writes_and_nudges_survive_an_open_mask_mixer_drag() {
    let mut h = mask_panel();
    click(&mut h, "section:maskMixer");
    let photo = h.app.session.active().unwrap();
    let other = h.app.session.catalog.photos().find(|p| p.id != photo).unwrap().id;
    let before = h.app.session.develop_of(photo).unwrap();
    let exposure = before.light.exposure + 1.0;
    let undo = h.app.session.undo.len();
    for (command, params) in [
        ("develop.set", json!({"ids": null, "values": {"light.exposure": exposure}})),
        ("develop.set", json!({"ids": [photo.0], "control": "light.exposure", "value": exposure})),
        ("develop.set", json!({"ids": [other.0, photo.0], "control": "light.exposure", "value": exposure})),
        ("develop.adjust", json!({"control": "light.exposure", "delta": 1})),
        ("develop.quickAdjust", json!({"ids": [photo.0], "control": "light.exposure", "delta": 1})),
    ] {
        let end = drag_saturation(&mut h);
        assert!(!mask(&h).mixer.is_neutral());
        exec(&mut h, command, params);
        pointer(&mut h, end, false);
        assert!(mask(&h).mixer.is_neutral(), "{command} kept the preview");
        assert_eq!(h.app.session.develop_of(photo).unwrap().light.exposure, exposure, "{command} lost its edit");
        assert_eq!(h.app.session.undo.len(), undo + 1);
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(h.app.session.develop_of(photo).unwrap().light.exposure, before.light.exposure);
    }
}

#[test]
fn switching_masks_preserves_independent_batch_edits_and_exposure_nudges() {
    let mut h = mask_panel();
    let first = mask(&h).id;
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let second = mask(&h).id;
    let photo = h.app.session.active().unwrap();
    let other = h.app.session.catalog.photos().find(|p| p.id != photo).unwrap().id;
    click(&mut h, "section:maskMixer");
    let before = h.app.session.develop_of(photo).unwrap();
    let undo = h.app.session.undo.len();
    let other_exposure = h.app.session.develop_of(other).unwrap().light.exposure;
    for (command, target, params) in [
        ("develop.set", photo, json!({"ids": [photo.0], "control": "light.exposure", "value": before.light.exposure + 1.0})),
        ("develop.adjust", photo, json!({"control": "light.exposure", "delta": 1})),
        ("develop.set", other, json!({"ids": [other.0], "control": "light.exposure", "value": other_exposure + 1.0})),
    ] {
        let original = h.app.session.develop_of(target).unwrap();
        let end = drag_saturation(&mut h);
        let serial = h.app.session.interaction_serial();
        assert!(serial.is_some() && !mask(&h).mixer.is_neutral());
        exec(&mut h, command, params);
        assert_eq!(h.app.session.interaction_serial(), serial.filter(|_| target == other));
        exec(&mut h, "mask.select", json!({"id": first}));
        pointer(&mut h, end, false);
        assert!(h.app.session.interaction.is_none());
        assert_eq!(h.app.session.develop_of(photo).unwrap().masks, before.masks);
        assert!(h.app.session.develop_of(target).unwrap().light.exposure > original.light.exposure);
        assert_eq!(h.app.session.undo.len(), undo + 1);
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(h.app.session.develop_of(target).unwrap(), original);
        exec(&mut h, "mask.select", json!({"id": second}));
    }
}

#[test]
fn reset_edits_during_a_mixer_drag_leaves_the_next_edit_independent() {
    for via_app in [true, false] {
        let mut h = mask_panel();
        click(&mut h, "section:maskMixer");
        let photo = h.app.session.active().unwrap();
        let before = h.app.session.develop_of(photo).unwrap();
        let undo = h.app.session.undo.len();
        let end = drag_saturation(&mut h);
        assert!(!mask(&h).mixer.is_neutral());
        if via_app {
            exec(&mut h, "develop.reset", json!({"ids": [photo.0]}));
        } else {
            // Simulate a reset applied before the frame sees that the selected mask is gone.
            h.app.session.execute("develop.reset", &json!({"ids": [photo.0]})).unwrap();
            assert!(h.app.session.interaction.is_some());
            assert!(h.app.session.active_mask.is_some());
            h.step();
        }
        assert!(h.app.session.interaction.is_none());
        pointer(&mut h, end, false);
        let reset = h.app.session.develop_of(photo).unwrap();
        assert!(reset.masks.is_empty());
        assert_eq!(h.app.session.undo.len(), undo + 1);
        exec(&mut h, "develop.adjust", json!({"control": "light.exposure", "delta": 1}));
        assert!(h.app.session.develop_of(photo).unwrap().light.exposure > reset.light.exposure);
        assert_eq!(h.app.session.undo.len(), undo + 2);
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(h.app.session.develop_of(photo).unwrap(), reset);
        if via_app {
            exec(&mut h, "edit.undo", json!({}));
            assert_eq!(h.app.session.develop_of(photo).unwrap(), before);
        }
    }
}

#[test]
fn crop_to_film_frame_refuses_while_the_mixer_drag_is_live() {
    let mut h = mask_panel();
    click(&mut h, "section:maskMixer");
    let undo = h.app.session.undo.len();
    let end = drag_saturation(&mut h);
    let serial = h.app.session.interaction_serial();
    let preview = mask(&h).mixer;
    assert!(serial.is_some() && !preview.is_neutral());
    let error = h.app.run("crop.toFilmFrame", json!({})).unwrap_err();
    assert!(error.contains("slider drag in progress"), "{error}");
    assert_eq!(h.app.session.interaction_serial(), serial);
    assert_eq!(mask(&h).mixer, preview);
    assert_eq!(h.app.session.undo.len(), undo);
    pointer(&mut h, end, false);
    assert!(h.app.session.interaction.is_none());
    assert_eq!(mask(&h).mixer, preview);
    assert_eq!(h.app.session.undo.len(), undo + 1);
}

#[test]
fn automation_develop_merge_survives_switching_masks_during_a_mixer_drag() {
    let mut h = mask_panel();
    let other = mask(&h).id;
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let photo = h.app.session.active().unwrap();
    let before = h.app.session.develop_of(photo).unwrap();
    let undo = h.app.session.undo.len();
    click(&mut h, "section:maskMixer");
    let end = drag_saturation(&mut h);
    assert!(!mask(&h).mixer.is_neutral());

    let exposure = before.light.exposure + 1.0;
    exec(&mut h, "develop.merge", json!({"settings": {"light": {"exposure": exposure}}, "label": "Exposure"}));
    exec(&mut h, "mask.select", json!({"id": other}));
    pointer(&mut h, end, false);

    let after = h.app.session.develop_of(photo).unwrap();
    assert_eq!(after.light.exposure, exposure);
    assert_eq!(after.masks, before.masks);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(h.app.session.develop_of(photo).unwrap().light.exposure, before.light.exposure);
}

#[test]
fn corrections_and_saved_versions_are_independent_of_the_mixer_preview() {
    let mut h = mask_panel();
    click(&mut h, "section:maskMixer");
    let photo = h.app.session.active().unwrap();
    let before = h.app.session.develop_of(photo).unwrap();
    let undo = h.app.session.undo.len();
    let commands = [
        ("spot.add", json!({"id": photo.0, "points": [[0.4, 0.4]], "source": [0.0, 0.2]})),
        ("redeye.add", json!({"center": [0.4, 0.4]})),
        ("version.create", json!({"name": "Saved correction"})),
    ];
    for (command, params) in commands {
        let end = drag_saturation(&mut h);
        assert!(!mask(&h).mixer.is_neutral());
        exec(&mut h, command, params);
        pointer(&mut h, end, false);
        assert!(mask(&h).mixer.is_neutral(), "{command} kept the preview");
        assert!(h.app.session.interaction.is_none());
    }
    let after = h.app.session.catalog.photo(photo).unwrap();
    assert_eq!(after.develop.spots.len(), before.spots.len() + 1);
    assert_eq!(after.develop.red_eye.len(), before.red_eye.len() + 1);
    assert_eq!(after.versions.last().unwrap().settings, after.develop);
    assert_eq!(h.app.session.undo.len(), undo + 3);
}

#[test]
fn photo_corrections_only_interrupt_the_mixer_on_their_target() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};

    let mut h = mask_panel();
    let photo = PhotoId(101);
    let other = PhotoId(102);
    for id in [photo, other] {
        // These commands only need the catalog's raw metadata. The test neither decodes the files nor queues inference.
        let name = format!("mixer-target-{}.dng", id.0);
        let mut raw = Photo::new(id, Source::File { path: name.clone() }, &name, "DNG", 128, 128, "2026-12-31T12:00:00Z");
        raw.kind = MediaKind::Raw;
        std::sync::Arc::make_mut(&mut raw.develop).optics.ai_defringe_on = Some(true);
        h.app.session.commit("Add raw photo", Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    }
    exec(&mut h, "library.select", json!({"ids": [photo.0]}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    click(&mut h, "section:maskMixer");
    for (id, same_photo) in [(other, false), (photo, true)] {
        let commands = [
            ("denoise.toggle", json!({"id": id.0, "enabled": false})),
            ("denoise.photo.model", json!({"id": id.0, "model": "builtin"})),
            ("aiDefringe.toggle", json!({"id": id.0, "enabled": false})),
        ];
        for (command, params) in commands {
            let undo = h.app.session.undo.len();
            let end = drag_saturation(&mut h);
            let serial = h.app.session.interaction_serial();
            assert!(serial.is_some());
            assert!(!mask(&h).mixer.is_neutral());
            exec(&mut h, command, params);
            assert_eq!(h.app.session.interaction_serial(), if same_photo { None } else { serial }, "{command}");
            let after = h.app.session.develop_of(id).unwrap();
            match command {
                "denoise.toggle" => assert_eq!(after.enhance.denoise_on, Some(false)),
                "denoise.photo.model" => assert_eq!(after.enhance.denoise_model.as_ref().map(|model| model.id.as_str()), Some("builtin")),
                _ => assert_eq!(after.optics.ai_defringe_on, Some(false)),
            }
            if !same_photo {
                key(&mut h, "Escape");
            }
            pointer(&mut h, end, false);
            assert!(mask(&h).mixer.is_neutral(), "{command} committed the preview");
            assert_eq!(h.app.session.undo.len(), undo + 1);
        }
    }
}

#[test]
fn black_and_white_disables_the_mask_mixer_and_preserves_its_values() {
    let mut h = mask_panel();
    let id = mask(&h).id;
    let mut mixer = lightcraft_develop::Mixer::default();
    mixer.red.sat = 25.0;
    exec(&mut h, "mask.setColorSection", json!({"id": id, "section": "mixer", "value": mixer}));
    click(&mut h, "section:maskMixer");
    for (command, values) in [("develop.treatment", json!({"bw": true})), ("develop.profile", json!({"id": "lc.mono"}))] {
        exec(&mut h, command, values);
        assert!(crate::panels::detail::overlay_shown(&h.app, &mask(&h)));
        let undo = h.app.session.undo.len();
        let end = drag_saturation(&mut h);
        pointer(&mut h, end, false);
        assert_eq!(mask(&h).mixer, mixer);
        assert_eq!(h.app.session.undo.len(), undo);
        exec(&mut h, "edit.undo", json!({}));
    }
    assert!(!crate::panels::detail::overlay_shown(&h.app, &mask(&h)));
    assert_eq!(mask(&h).mixer, mixer);
}

#[test]
fn switching_masks_retires_the_mask_mixer_number_draft() {
    let mut h = mask_panel();
    let other = mask(&h).id;
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let selected = mask(&h).id;
    let photo = h.app.session.active().unwrap();
    let before = h.app.session.develop_of(photo).unwrap();

    click(&mut h, "section:maskMixer");
    click(&mut h, "maskMixerBand:green");
    click(&mut h, "sliderValue:maskMixer.lum");
    assert_eq!(h.request("ui.key", json!({"key": "A", "cmd": true}), T)["ok"], true);
    assert_eq!(h.request("ui.text", json!({"text": "45"}), T)["ok"], true);
    assert!(crate::control::widget_hit(&h.app, "sliderField:maskMixer.lum").is_some());
    exec(&mut h, "mask.select", json!({"id": other}));
    key(&mut h, "Enter");
    exec(&mut h, "mask.select", json!({"id": selected}));
    key(&mut h, "Enter");
    assert_eq!(h.app.session.develop_of(photo).unwrap().masks, before.masks);
}

#[test]
fn every_local_slider_sits_under_the_header_of_its_engine_section() {
    for s in LOCAL {
        if s.id == "lens_blur" {
            // Lens Blur has its own block and eye (`lens_blur_off`): no engine section switches it
            assert_eq!(local_section(s.id), None);
            let adjust: LocalAdjustments = serde_json::from_value(json!({ "lens_blur": 10.0 })).unwrap();
            for other in Mask::SECTIONS {
                let mut m = Mask { adjust, ..Mask::default() };
                m.set_section_enabled(other, false);
                assert_eq!(m.effective().adjust.lens_blur, 10.0, "section {other} off must leave Lens Blur to its own eye");
            }
            continue;
        }
        let section = local_section(s.id).unwrap_or_else(|| panic!("slider {} is under no section header", s.id));
        assert!(Mask::SECTIONS.contains(&section), "{}: {section} is not an engine section", s.id);
        // the engine agrees: switching that section off neutralises the slider, switching any other leaves it alone
        let adjust: LocalAdjustments = serde_json::from_value(json!({ s.id: 10.0 })).unwrap();
        for other in Mask::SECTIONS {
            let mut m = Mask { adjust, ..Mask::default() };
            m.set_section_enabled(other, false);
            let kept = crate::panels::masking::local_get(&m.effective().adjust, s.id);
            assert_eq!(kept == 0.0, other == section, "{}: section {other} off leaves {kept} (belongs to {section})", s.id);
        }
    }
}

#[test]
fn the_selected_mask_shows_a_header_with_an_eye_per_section() {
    let mut h = mask_panel();
    open_slider_groups(&mut h);
    let all = widgets(&mut h);
    for (id, _) in GROUPS {
        assert!(all.contains(&format!("section:{id}")), "header {id}: {all}");
    }
    // every slider stays shown with the section on
    for s in LOCAL {
        assert!(all.contains(&format!("slider:{}", s.id)), "slider {}: {all}", s.id);
    }
}

/// A mask's own Point Color is a setting, as its sliders are: with a sample the mask shows its effect, not its
/// overlay, and so it does while its section eye is switched (`panels::detail::overlay_mask` has the rule).
#[test]
fn a_mask_with_only_a_point_color_sample_shows_its_effect_not_its_overlay() {
    use crate::panels::detail::{overlay_mask, view_overlay};
    use lightcraft_pipeline::Overlay;
    let mut h = mask_panel();
    let d = |h: &Headless| (*h.app.session.develop_of(h.app.session.active().unwrap()).unwrap()).clone();
    assert!(overlay_mask(&h.app, &d(&h)).is_some(), "a mask without settings shows what it selects");
    exec(&mut h, "mask.pointColor.pick", json!({"x": 0.5, "y": 0.5}));
    assert_eq!(mask(&h).point_colors.len(), 1);
    (h.app.ui.mask_hover, h.app.ui.mask_hover_prev) = (None, None);
    assert_eq!(view_overlay(&h.app, &d(&h)), Overlay::None);
    for _ in 0..2 {
        click_eye(&mut h, "pointColor");
        (h.app.ui.mask_hover, h.app.ui.mask_hover_prev) = (None, None);
        assert_eq!(view_overlay(&h.app, &d(&h)), Overlay::None);
    }
}

#[test]
fn a_header_eye_toggles_that_masks_section_in_one_undo_step() {
    let mut h = mask_panel();
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    h.step();
    for section in ["tone", "curve", "color", "effects", "detail", "pointColor", "grading"] {
        let before = h.app.session.undo.len();
        click_eye(&mut h, section);
        assert!(!mask(&h).section_enabled(section), "{section} is off");
        assert_eq!(mask(&h).disabled_sections, vec![section.to_string()], "only that section");
        assert_eq!(h.app.session.undo.len(), before + 1, "{section}: one undo step");
        click_eye(&mut h, section);
        assert!(mask(&h).section_enabled(section), "{section} is on again");
        assert_eq!(h.app.session.undo.len(), before + 2);
    }
    // an off section keeps its sliders, editable, and its values
    click_eye(&mut h, "tone");
    h.step();
    assert!(widgets(&mut h).contains("slider:exposure"), "the slider stays");
    assert_eq!(mask(&h).adjust.exposure, 1.0, "its value is kept");
    let r = h.request("ui.clickWidget", json!({"id": "slider:exposure", "fx": 0.8}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(mask(&h).adjust.exposure > 1.0, "still editable: {}", mask(&h).adjust.exposure);
}

#[test]
fn a_keyboard_user_can_bypass_mask_grading_without_hovering() {
    use egui::accesskit::Toggled;

    let mut h = mask_panel();
    h.view.ctx.enable_accesskit();
    exec(&mut h, "mask.grading.set", json!({"values": {"grading.midtones.hue": 30, "grading.midtones.sat": 50}}));
    let grade = mask(&h).grading;
    h.events.push(egui::Event::PointerGone);
    h.step();
    let eye = h.app.widget_hits.iter().find(|(name, _)| *name == "sectionEye:maskGrading").map(|(_, hit)| hit.id).expect("grading bypass");
    let key = |h: &mut Headless, key| {
        assert_eq!(h.request("ui.key", json!({"key": key}), T)["ok"], true);
        h.step();
    };
    let focused = |h: &Headless| craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id);
    for _ in 0..200 {
        if focused(&h) == Some(eye) {
            break;
        }
        key(&mut h, "Tab");
    }
    assert_eq!(focused(&h), Some(eye));
    let toggled = |h: &Headless| {
        let tree = h.view.accesskit.as_ref().expect("accessibility tree");
        let (_, node) = tree.nodes.iter().find(|(id, _)| *id == eye.accesskit_id()).expect("grading bypass node");
        assert!(node.label().is_some_and(|label| label.starts_with(crate::i18n::tr("Color Grading"))));
        node.toggled()
    };
    assert_eq!(toggled(&h), Some(Toggled::True));
    let undo = h.app.session.undo.len();
    key(&mut h, "Space");
    assert!(!mask(&h).section_enabled("grading"));
    assert_eq!(mask(&h).grading, grade);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert_eq!(toggled(&h), Some(Toggled::False));
    assert!(!h.app.ui.mask_group_open("maskGrading"));
    exec(&mut h, "edit.undo", json!({}));
    h.step();
    assert!(mask(&h).section_enabled("grading"));
    assert_eq!(mask(&h).grading, grade);
    assert_eq!(toggled(&h), Some(Toggled::True));
}

#[test]
fn a_focused_mask_wheel_edits_its_grade_and_announces_its_value() {
    let mut h = mask_panel();
    h.view.ctx.enable_accesskit();
    h.app.ui.toggle_mask_group("maskGrading");
    exec(&mut h, "mask.grading.set", json!({"values": {"grading.midtones.hue": 30, "grading.midtones.sat": 50}}));
    h.step();
    h.step();
    let wheel = h.app.widget_hits.iter().find(|(name, _)| *name == "maskGradingWheel").map(|(_, hit)| hit.id).expect("mask wheel");
    let focused = |h: &Headless| craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id);
    let key = |h: &mut Headless, key| {
        assert_eq!(h.request("ui.key", json!({"key": key}), T)["ok"], true);
        h.step();
    };
    for _ in 0..200 {
        if focused(&h) == Some(wheel) {
            break;
        }
        key(&mut h, "Tab");
    }
    assert_eq!(focused(&h), Some(wheel));
    let before = h.app.session.undo.len();
    key(&mut h, "ArrowRight");
    assert_eq!(focused(&h), Some(wheel));
    assert_eq!(mask(&h).grading.midtones.hue, 31.0);
    assert_eq!(h.app.session.undo.len(), before + 1);
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    let (_, node) = tree.nodes.iter().find(|(id, _)| *id == wheel.accesskit_id()).expect("mask wheel's node");
    assert!(node.value().is_some_and(|value| value.contains("31") && value.contains("50")));
    let all = widgets(&mut h);
    for id in ["grading.midtones.hue", "grading.midtones.sat", "grading.midtones.lum", "grading.blending", "grading.balance"] {
        assert!(all.contains(&format!("sliderField:maskLocal:{id}")), "typed value for {id}");
    }
}

#[test]
fn escaping_a_mask_wheel_drag_restores_the_grade_without_an_undo_step() {
    let mut h = mask_panel();
    h.app.ui.toggle_mask_group("maskGrading");
    h.step();
    h.step();
    let before = mask(&h).grading;
    let undo = h.app.session.undo.len();
    let wheel = crate::control::widget_rect(&h.app, "maskGradingWheel").expect("mask wheel");
    let start = wheel.center();
    h.events.push(egui::Event::PointerMoved(start));
    h.step();
    h.events.push(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for fraction in [0.125, 0.25] {
        h.events.push(egui::Event::PointerMoved(start + egui::vec2(wheel.width() * fraction, 0.0)));
        h.step();
    }
    assert_ne!(mask(&h).grading, before);
    assert!(h.app.session.interaction.is_some());
    assert_eq!(h.request("ui.key", json!({"key": "Escape"}), T)["ok"], true);
    h.step();
    assert!(h.app.session.interaction.is_none());
    assert_eq!(mask(&h).grading, before);
    assert_eq!(h.app.session.undo.len(), undo);
}
