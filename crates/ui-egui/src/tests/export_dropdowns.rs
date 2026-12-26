//! Headless tests of the Export dialog's dropdowns: Format, Amount and Metadata are a borderless
//! dropdown, Color space, Sharpen and Resize to a boxed one, instead of rows of buttons.

use std::time::Duration;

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
    export_dialog_in(lightcraft_engine::Session::with_demo())
}

fn export_dialog_in(session: lightcraft_engine::Session) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(session, services);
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
    choose(&mut h, "dropdown", "exportFormat", "dng");
    click(&mut h, "button:exportDngKind-1");
    h.step();
    assert_eq!(opts(&h).format, F::RenderedDng);
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).format, F::RenderedDng, "DNG again keeps Rendered photo");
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

/// Review of #1704: Original and DNG exports follow the metadata setting (#1505), so the choice is in view for them
/// too, and what is sent is what the dialog shows.
#[test]
fn the_metadata_choice_is_in_view_for_originals_and_dngs() {
    let mut h = export_dialog();
    for (format, key) in [(F::Original, "original"), (F::Dng, "dng")] {
        choose(&mut h, "dropdown", "exportFormat", key);
        assert_eq!(opts(&h).format, format);
        assert!(has_widget(&h, "dropdown:exportMetadata"), "{key}: the setting that applies is shown");
        choose(&mut h, "dropdown", "exportMetadata", "none");
        assert_eq!(opts(&h).metadata, M::None, "{key}");
        choose(&mut h, "dropdown", "exportMetadata", "all");
        assert_eq!(opts(&h).metadata, M::All, "{key}");
        assert!(has_widget(&h, "check:exportRemoveLocation"), "{key}");
    }
}

/// Review of #1704: a Metadata choice made for originals doesn't replace the one for rendered files, or the other way
/// round. A kind of format without a choice of its own starts with the one in view.
#[test]
fn originals_and_rendered_files_keep_their_own_metadata_choice() {
    let mut h = export_dialog();
    choose(&mut h, "dropdown", "exportMetadata", "copyright");
    choose(&mut h, "dropdown", "exportFormat", "original");
    assert_eq!(opts(&h).metadata, M::Copyright, "nothing chosen for originals yet");
    choose(&mut h, "dropdown", "exportMetadata", "all");
    choose(&mut h, "dropdown", "exportFormat", "png");
    assert_eq!(opts(&h).metadata, M::Copyright, "the choice for rendered files");
    choose(&mut h, "dropdown", "exportFormat", "tiff");
    assert_eq!(opts(&h).metadata, M::Copyright, "one for all rendered formats");
    choose(&mut h, "dropdown", "exportFormat", "dng");
    assert_eq!(opts(&h).metadata, M::All, "the choice for originals and DNGs");
}

/// Both choices outlast the export: the dialog opens with the last one, and has the other when the format changes.
#[test]
fn an_export_of_originals_keeps_the_choice_for_rendered_files() {
    let dir = tempfile::tempdir().unwrap();
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&[96; 12]));
    let file = dir.path().join("Scan.png");
    std::fs::write(&file, lightcraft_codecs::encode_png(&image, &Default::default()).unwrap()).unwrap();
    let mut h = export_dialog_in(lightcraft_engine::Session::with_demo().with_fs());
    h.app.ui.dialog = None;
    h.app.services.write_shared = Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(())));
    let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        r
    };
    run(&mut h, "library.import", json!({"paths": [file.to_string_lossy()]}));
    let id = h.app.session.catalog.photos().find(|p| p.file_name == "Scan.png").expect("imported").id;
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    for (format, metadata) in [("jpeg", "copyright"), ("original", "all"), ("original", "all")] {
        run(&mut h, "dialog.export", json!({}));
        h.settle(T);
        choose(&mut h, "dropdown", "exportFormat", format);
        choose(&mut h, "dropdown", "exportMetadata", metadata);
        let Some(Dialog::Export { dir, .. }) = &mut h.app.ui.dialog else { panic!("the Export dialog is open") };
        *dir = "/lc-metadata-choice".into();
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], true, "{format}: {r}");
        assert!(h.step_until(T, |h| h.app.export.is_none()), "{format} export finishes");
    }
    run(&mut h, "dialog.export", json!({}));
    h.settle(T);
    assert_eq!((opts(&h).format, opts(&h).metadata), (F::Original, M::All), "the last export");
    choose(&mut h, "dropdown", "exportFormat", "jpeg");
    assert_eq!(opts(&h).metadata, M::Copyright, "not what the originals went out with");

    // the choice for the kind that isn't exported was changed in the same dialog
    choose(&mut h, "dropdown", "exportFormat", "original");
    choose(&mut h, "dropdown", "exportMetadata", "none");
    choose(&mut h, "dropdown", "exportFormat", "jpeg");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.export.is_none()), "the export finishes");
    run(&mut h, "dialog.export", json!({}));
    h.settle(T);
    assert_eq!((opts(&h).format, opts(&h).metadata), (F::Jpeg, M::Copyright), "the last export");
    choose(&mut h, "dropdown", "exportFormat", "original");
    assert_eq!(opts(&h).metadata, M::None, "chosen before the JPEG went out");
    h.app.ui.dialog = None;

    // an export whose format only its path names: the choice belongs to that format
    run(&mut h, "app.export", json!({"path": "/lc-metadata-choice/Scan.tif", "metadata": "allExceptCamera", "background": true}));
    assert!(h.step_until(T, |h| h.app.export.is_none()), "the export finishes");
    run(&mut h, "dialog.export", json!({}));
    h.settle(T);
    assert_eq!((opts(&h).format, opts(&h).metadata), (F::Tiff, M::AllExceptCamera), "the format the path named");
    h.app.ui.dialog = None;
}

/// Review of #1704: the Metadata choice a preset states is shown and used for its format, originals included, and
/// leaves the one for the other kind of format alone.
#[test]
fn a_presets_metadata_choice_is_kept() {
    let mut h = export_dialog();
    choose(&mut h, "dropdown", "exportMetadata", "copyright");
    let preset = json!({"name": "Handoff", "params": {"format": "original", "metadata": "none"}});
    let r = h.request("engine.execute", json!({"command": "export.savePreset", "params": preset}), T);
    assert_eq!(r["ok"], true, "{r}");
    // a saved preset is the last row of the menu
    click(&mut h, "combo:exportPreset");
    for key in ["End", "Enter"] {
        let r = h.request("ui.key", json!({"key": key}), T);
        assert_eq!(r["ok"], true, "{key}: {r}");
        h.step();
    }
    h.settle(T);
    assert_eq!((opts(&h).format, opts(&h).metadata), (F::Original, M::None), "as the preset says");
    choose(&mut h, "dropdown", "exportFormat", "jpeg");
    assert_eq!(opts(&h).metadata, M::Copyright, "the choice made before it was loaded");
    choose(&mut h, "dropdown", "exportFormat", "original");
    assert_eq!(opts(&h).metadata, M::None);
}
