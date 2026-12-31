//! Headless tests of the Export dialog's dropdowns: Format, Amount and Metadata are a borderless
//! dropdown, Color space, Sharpen and Resize to a boxed one, instead of rows of buttons.

use std::time::Duration;

use egui::accesskit::{Action, ActionRequest, Role, TreeId};
use lightcraft_catalog::{MediaKind, Op, PhotoId};
use lightcraft_engine::Selection;
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};
use lightcraft_engine::export::{
    ExportFormat as F, ExportOptions, MetadataPolicy as M, OutputSpace as C, ResizeMode as R, SharpenAmount as A, SharpenFor as S,
};

const T: Duration = Duration::from_secs(20);

/// The demo library with the Export dialog open.
fn export_dialog() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1600.0, 1200.0], 1.0);
    h.settle(T);
    let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let Some(Dialog::Export { full_size, .. }) = &mut h.app.ui.dialog else { panic!("the Export dialog is open") };
    *full_size = false;
    h.settle(T);
    h
}

fn opts(h: &Headless) -> &ExportOptions {
    match &h.app.ui.dialog {
        Some(Dialog::Export { opts, .. }) => opts,
        _ => panic!("the Export dialog is open"),
    }
}

fn mark_active_raw(h: &mut Headless) -> PhotoId {
    let session = &mut h.app.session;
    let id = session.selection.active.expect("a demo photo is active");
    let photo = session.catalog.photo(id).unwrap();
    let op = Op::Relink { id, file_name: photo.file_name.clone(), source: photo.source.clone(), format: None, kind: Some(MediaKind::Raw) };
    session.catalog.apply(op).unwrap();
    id
}

fn has_widget(h: &Headless, prefix: &str) -> bool {
    h.app.widgets.iter().any(|(id, _)| id.starts_with(prefix))
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

/// Open the dropdown `opener` (`dropdown:{id}` or `combo:{id}`) and choose its item `key`.
fn choose(h: &mut Headless, opener: &str, id: &str, key: &str) {
    click(h, &format!("{opener}:{id}"));
    h.step();
    let item = format!("{id}:{key}");
    assert!(crate::control::widget_hit(&h.app, &item).is_some(), "{item}: the live menu row owns a real hit");
    click(h, &item);
    h.step();
    assert!(!has_widget(h, &format!("{id}:")), "{id}: the closed menu publishes no item hits");
}

/// Each row is a dropdown, with no row of buttons left, and choosing an item sets the option the
/// button did; Amount shows only while Sharpen is on, as before.
#[test]
fn export_choices_are_dropdowns() {
    let mut h = export_dialog();
    for (opener, id) in [
        ("dropdown", "exportFormat"),
        ("combo", "exportColorSpace"),
        ("combo", "exportResizeMode"),
        ("combo", "exportSharpen"),
        ("dropdown", "exportMetadata"),
    ] {
        assert!(has_widget(&h, &format!("{opener}:{id}")), "{opener}:{id}");
        assert!(!has_widget(&h, &format!("button:{id}-")), "no row of {id} buttons");
    }
    choose(&mut h, "dropdown", "exportFormat", "tiff");
    assert_eq!(opts(&h).format, F::Tiff);
    choose(&mut h, "combo", "exportColorSpace", "adobeRgb");
    assert_eq!(opts(&h).color_space, C::AdobeRgb);
    choose(&mut h, "combo", "exportSharpen", "none");
    assert_eq!(opts(&h).sharpen, S::None);
    assert!(!has_widget(&h, "dropdown:exportSharpenAmount"), "no Amount without sharpening");
    choose(&mut h, "combo", "exportSharpen", "matte");
    assert_eq!(opts(&h).sharpen, S::Matte);
    choose(&mut h, "dropdown", "exportSharpenAmount", "high");
    assert_eq!(opts(&h).sharpen_amount, A::High);
    assert!(has_widget(&h, "check:exportRemoveLocation"), "metadata can contain location information");
    choose(&mut h, "dropdown", "exportMetadata", "copyright");
    assert_eq!(opts(&h).metadata, M::Copyright);
    assert!(!has_widget(&h, "check:exportRemoveLocation"), "copyright-only metadata has no location to remove");
    choose(&mut h, "dropdown", "exportFormat", "original");
    assert_eq!(opts(&h).format, F::Original);
    assert!(!has_widget(&h, "combo:exportSharpen"), "original files have no output options");
}

/// Film camera and lens in Exif changes the file only where the format keeps the replaced device in XMP, so AVIF, which has
/// none, does not offer it.
#[test]
fn export_film_camera_as_exif_is_offered_only_where_it_applies() {
    let mut h = export_dialog();
    choose(&mut h, "dropdown", "exportFormat", "jpeg");
    assert!(has_widget(&h, "check:exportFilmCameraAsExif"), "JPEG carries XMP");
    choose(&mut h, "dropdown", "exportFormat", "avif");
    assert!(!has_widget(&h, "check:exportFilmCameraAsExif"), "AVIF has no XMP");
}

/// Rendered DNG is a DNG option, so the Format dropdown says DNG for it, and choosing DNG again
/// keeps the rendered kind.
#[test]
fn rendered_dng_shows_as_dng() {
    let mut h = export_dialog();
    mark_active_raw(&mut h);
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::Dng);
    click(&mut h, "button:exportDngKind-1");
    h.step();
    assert_eq!(opts(&h).format, F::RenderedDng);
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::RenderedDng, "DNG again keeps Rendered photo");
}

#[test]
fn raw_dng_is_disabled_for_a_mixed_selection() {
    let mut h = export_dialog();
    let raw = mark_active_raw(&mut h);
    let jpeg = h.app.session.catalog.photos().find(|photo| photo.id != raw).unwrap().id;
    h.app.session.selection = Selection { ids: vec![raw, jpeg], active: Some(raw) };
    h.view.ctx.enable_accesskit();
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::RenderedDng);

    let node = |name| crate::control::widget_hit(&h.app, name).unwrap().id.accesskit_id();
    let (raw_radio, rendered_radio) = (node("button:exportDngKind-0"), node("button:exportDngKind-1"));
    let tree = h.view.accesskit.as_ref().unwrap();
    let (_, raw_node) = tree.nodes.iter().find(|(id, _)| *id == raw_radio).expect("the Raw data radio");
    assert_eq!(raw_node.role(), Role::RadioButton);
    assert_eq!(raw_node.label(), Some("Raw data"));
    assert!(raw_node.is_disabled());
    let reason = raw_node.description().expect("the radio explains why it is disabled");
    assert!(reason.contains("Rendered photo"));
    assert!(h.painted_text().iter().any(|text| text == reason), "the explanation is visible without hovering");
    assert!(
        tree.nodes.iter().any(|(_, node)| node.role() == Role::Label
            && node.live() == Some(egui::accesskit::Live::Polite)
            && node.label().or(node.value()) == Some(reason)),
        "the explanation is announced without focusing Raw data"
    );

    click(&mut h, "button:exportDngKind-0");
    assert_eq!(opts(&h).format, F::RenderedDng);
    assert_eq!(h.request("ui.key", json!({"key": "Tab"}), T)["ok"], true);
    h.step();
    assert_eq!(h.view.accesskit.as_ref().unwrap().focus, rendered_radio, "Tab reaches Rendered photo");
    assert_eq!(h.request("ui.key", json!({"key": "ArrowLeft"}), T)["ok"], true);
    h.step();
    assert_eq!(h.view.accesskit.as_ref().unwrap().focus, rendered_radio, "arrows skip Raw data");
}

#[test]
fn raw_dng_uses_the_active_photo_fallback_and_respects_held_photos() {
    let mut h = export_dialog();
    let raw = mark_active_raw(&mut h);
    let jpeg = h.app.session.catalog.photos().find(|photo| photo.id != raw).unwrap().id;
    h.app.session.selection.ids.clear();
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::Dng, "the active RAW is the export target");

    let library = h.app.session.library_generation();
    let Some(Dialog::Export { photos, .. }) = &mut h.app.ui.dialog else { panic!("the Export dialog is open") };
    *photos = Some((library, vec![jpeg]));
    h.step();
    assert_eq!(opts(&h).format, F::RenderedDng, "the held JPEG takes precedence over the active RAW");
}

#[test]
fn raw_dng_is_disabled_for_a_preview_only_raw() {
    let mut h = export_dialog();
    let id = mark_active_raw(&mut h);
    let catalog = &mut h.app.session.catalog;
    let photo = catalog.photo(id).unwrap();
    let preview_only = Some("Unsupported RAW variant".into());
    let op = Op::SetContent {
        id,
        width: photo.width,
        height: photo.height,
        file_size: photo.file_size,
        content_hash: photo.content_hash.clone(),
        preview_checked: lightcraft_catalog::preview_stamp_for(&photo.format, &preview_only),
        preview_only,
        duration: None,
    };
    catalog.apply(op).unwrap();
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::RenderedDng);
    click(&mut h, "button:exportDngKind-0");
    assert_eq!(opts(&h).format, F::RenderedDng);
}

#[test]
fn raw_dng_requires_a_catalog_photo_and_skips_missing_targets() {
    let mut h = export_dialog();
    let raw = mark_active_raw(&mut h);
    let catalog = &mut h.app.session.catalog;
    let missing = catalog.photos().find(|photo| photo.id != raw).unwrap().id;
    catalog.apply(Op::RemovePhoto { id: missing }).unwrap();
    h.app.session.selection = Selection { ids: vec![missing, raw], active: Some(raw) };
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::Dng, "a missing selected photo does not disqualify the RAW");

    let library = h.app.session.library_generation();
    for (ids, expected) in [(vec![raw, missing], F::Dng), (vec![missing], F::RenderedDng), (vec![], F::RenderedDng)] {
        let Some(Dialog::Export { opts: draft, photos, .. }) = &mut h.app.ui.dialog else { panic!("the Export dialog is open") };
        *photos = Some((library, ids));
        draft.format = F::Dng;
        h.step();
        assert_eq!(opts(&h).format, expected);
    }
}

#[test]
fn raw_dng_preset_uses_rendered_dng_for_a_jpeg() {
    let mut h = export_dialog();
    h.view.ctx.enable_accesskit();
    click(&mut h, "combo:exportPreset");
    h.step();
    let tree = h.view.accesskit.as_ref().unwrap();
    let (target_node, _) = tree.nodes.iter().find(|(_, node)| node.label() == Some("DNG")).expect("the DNG preset");
    h.events.push(egui::Event::AccessKitActionRequest(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: *target_node,
        data: None,
    }));
    h.step();
    assert_eq!(opts(&h).format, F::RenderedDng);
}

/// Resize to, now built on the shared boxed dropdown, still gives a new unit a sensible value.
#[test]
fn resize_mode_still_resets_the_value_for_a_new_unit() {
    let mut h = export_dialog();
    choose(&mut h, "combo", "exportResizeMode", "percent");
    let Some(Dialog::Export { resize, .. }) = &h.app.ui.dialog else { panic!("dialog") };
    assert_eq!(resize.mode, R::Percent);
    assert!(resize.value <= 100.0, "a percentage, not a pixel count: {}", resize.value);
    choose(&mut h, "combo", "exportResizeMode", "longEdge");
    let Some(Dialog::Export { resize, .. }) = &h.app.ui.dialog else { panic!("dialog") };
    assert_eq!(resize.mode, R::LongEdge);
    assert!(resize.value > 100.0, "back to pixels: {}", resize.value);
}
