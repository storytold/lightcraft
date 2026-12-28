//! One edited photo goes to the desktop host as pixels. Keep the file export destination,
//! naming and previous settings out of both the request and its result.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft::host::target::Backend;
use lightcraft_engine::export::{self, ExportFormat, ExportOptions, MetadataPolicy, Resize};
use serde_json::{Value, json};

use crate::LightcraftApp;

const LABEL: &str = "Copying photo to clipboard";

pub(crate) fn can_copy_photo(app: &LightcraftApp) -> bool {
    !cfg!(target_arch = "wasm32") && app.window_backend != Backend::Wayland && app.session.active().is_some() && !is_copying(app)
}

/// Is a photo on its way to the clipboard? One copy runs at a time.
pub(crate) fn is_copying(app: &LightcraftApp) -> bool {
    app.tasks.is_running(LABEL)
}

/// The dialog and the command accept the same pixel options. `rights` is accepted
/// only for the creator and copyright a text watermark shows; the export validator
/// rejects any other rights field, as the clipboard never receives file metadata.
/// `allowPreviewOnly` is on when it is left out.
pub(crate) fn clipboard_option(key: &str) -> bool {
    matches!(
        key,
        "rights"
            | "resize"
            | "longEdge"
            | "shortEdge"
            | "width"
            | "height"
            | "fit"
            | "megapixels"
            | "percent"
            | "dontEnlarge"
            | "sharpen"
            | "sharpenAmount"
            | "watermark"
            | export::ALLOW_PREVIEW_ONLY
    )
}

fn options(p: &Value) -> Result<ExportOptions, String> {
    let mut params = if p.is_null() { json!({}) } else { p.clone() };
    let fields = params.as_object_mut().ok_or("app.copyPhoto params must be an object")?;
    // A null means "not given", as in the export validator.
    fields.retain(|_, v| !v.is_null());
    if let Some(key) = fields.keys().find(|key| !clipboard_option(key)) {
        return Err(format!("app.copyPhoto does not accept `{key}`"));
    }
    // the photo as it is on screen, also one shown from its embedded preview
    fields.entry(export::ALLOW_PREVIEW_ONLY).or_insert(json!(true));
    // Let the export parser apply dontEnlarge to the default too. An explicit
    // zero still requests full size.
    if !ExportOptions::has_size_param(&params) {
        params["resize"] = json!(Resize::default());
    }
    params["format"] = json!(ExportFormat::Png);
    params["metadata"] = json!(MetadataPolicy::None);
    params["removeLocation"] = json!(true);
    ExportOptions::validate("app.copyPhoto", &params).map_err(|e| e.to_string())?;
    Ok(ExportOptions::from_json(&params))
}

pub(crate) fn copy_photo(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if cfg!(target_arch = "wasm32") {
        return Err(crate::i18n::tr("Copying a photo to the clipboard needs the desktop app.").to_owned());
    }
    // On native Wayland, egui-winit rejects `CopyImage` unless the same input batch carries a
    // captured key or mouse press, and this command issues the copy on a later frame after the
    // worker finishes rendering (and automation never has one). Refuse before rendering instead
    // of reporting `sent` and toasting success when nothing reaches the clipboard.
    if app.window_backend == Backend::Wayland {
        return Err(
            crate::i18n::tr("Copying a photo to the clipboard is not available on Wayland. Use Export instead, or run LightCraft on X11.").to_owned()
        );
    }
    if app.tasks.is_running(LABEL) {
        return Err(crate::i18n::tr("A photo is already being copied.").to_owned());
    }
    let opts = options(p)?;
    let id = app.session.active().ok_or_else(|| crate::i18n::tr("Select a photo to copy."))?;
    let photo = app.session.catalog.photo(id).ok_or("no such photo")?;
    let (width, height) = export::output_size(photo, &opts);
    // The desktop host bounds clipboard image dimensions and pixel count on Wayland.
    // Refuse an oversized request before allocating a render or changing the clipboard.
    if width.max(height) > 8192 || width.saturating_mul(height) > 8_000_000 {
        return Err(crate::i18n::tr("Choose a smaller clipboard size in Export (up to 8 megapixels and 8192 pixels per side).").to_owned());
    }
    let item = export::prepare_export(&mut app.session, id, &opts, 1)?;
    let library = app.session.library_generation();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let row = json!({"status": "pending", "id": id.0, "width": width, "height": height});
    let mut result = row.clone();
    crate::tasks::spawn_tracked(
        app,
        LABEL,
        "export",
        cancel.clone(),
        move |_| {
            // None: cancelled; a render already under way is left to finish and dropped.
            item.clipboard_image(stop).transpose().map(|image| {
                image.map(|img| {
                    let pixels = img.data.into_iter().map(|[r, g, b, a]| egui::Color32::from_rgba_unmultiplied(r, g, b, a)).collect();
                    egui::ColorImage::new([img.width, img.height], pixels)
                })
            })
        },
        move |app, ctx, image| {
            let cancelled = cancel.load(Ordering::Relaxed);
            let current = library == app.session.library_generation() && !cancelled;
            match image {
                Some(Ok(image)) if current => {
                    // The host accepts a copy request without reporting whether the OS received it.
                    ctx.copy_image(image);
                    result["status"] = json!("sent");
                    app.toast(ctx, crate::i18n::tr("Photo sent to the clipboard"));
                }
                // A render error is reported even when the library changed meanwhile.
                Some(Err(error)) if !cancelled => {
                    result["status"] = json!("failed");
                    result["error"] = json!(error);
                    app.toast_error(ctx, crate::i18n::tr_format!("Could not copy photo: {error}", error = error));
                }
                _ => {
                    result["status"] = json!("cancelled");
                    app.toast(ctx, crate::i18n::tr("Copy cancelled"));
                }
            }
            app.clipboard_photo = Some(result);
        },
    )?;
    app.clipboard_photo = Some(row.clone());
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Services, headless::Headless, state::Dialog, tests_fixtures::SyntheticLibrary};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(30);

    fn setup() -> Headless {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        Headless::new(app, [1300.0, 900.0], 1.0)
    }

    fn finish_copy(h: &mut Headless) -> egui::ColorImage {
        assert!(h.step_until(WAIT, |h| !is_copying(&h.app)), "clipboard render did not finish");
        let status = h.request("ui.inspect", json!({}), WAIT);
        let copy = &status["result"]["clipboardPhoto"];
        assert_eq!(copy["status"], "sent", "{status}");
        h.view.clipboard_image.take().expect("the host received the copied image")
    }

    #[test]
    fn clipboard_photo_fits_the_requested_edges_in_either_orientation() {
        let size = |fit: &str| {
            let opts = options(&json!({"width":300,"height":450,"fit":fit})).unwrap();
            let resize = opts.resize.unwrap();
            resize.scale(1200.0, 800.0)
        };
        assert!(size("widthHeight") < size("dimensions"));
        assert!(options(&json!({"width":300,"height":450,"fit":"stretch"})).is_err());
    }

    #[test]
    fn clipboard_photo_can_enlarge_a_small_original_to_the_default_size() {
        let original = options(&json!({})).unwrap().resize.unwrap();
        let enlarged = options(&json!({"dontEnlarge":false})).unwrap().resize.unwrap();
        assert!(enlarged.scale(600.0, 400.0) > original.scale(600.0, 400.0));
    }

    #[test]
    fn clipboard_photo_uses_the_default_size_for_null_but_keeps_explicit_full_size() {
        let usual = options(&json!({})).unwrap().resize;
        for field in ["resize", "longEdge", "shortEdge", "width", "height", "percent", "megapixels"] {
            assert_eq!(options(&json!({(field):null})).unwrap().resize, usual, "{field}");
        }
        assert!(options(&json!({"resize":null,"longEdge":0})).unwrap().resize.is_none());
    }

    #[test]
    fn clipboard_photo_keeps_the_watermark_rights_override_but_refuses_file_only_rights() {
        let wm = json!({"text": "{creator}", "photoTags": true});
        let kept = options(&json!({"watermark": wm, "rights": {"creator": "Studio"}})).unwrap();
        assert_eq!(kept.rights.as_ref().and_then(|r| r.creator.as_deref()), Some("Studio"));
        assert!(options(&json!({"watermark": wm, "rights": {"usageTerms": "Editorial"}})).is_err());
    }

    #[test]
    fn clipboard_photo_gets_active_edits_and_dialog_watermark_without_changing_file_export() {
        // Small gradient originals keep the render independent of the shared procedural demo scene cache.
        let library = SyntheticLibrary::with_dimensions("clipboard-photo", 2, [480, 320]);
        let mut h = Headless::new(library.app(), [1300.0, 900.0], 1.0);
        h.view.ctx.enable_accesskit();
        let ids = h.app.session.visible_cloned();
        h.app.run("library.select", json!({"ids": [ids[0].0, ids[1].0], "active": ids[1].0})).unwrap();
        let previous = h.app.session.last_export.clone();
        let copy = |h: &mut Headless| {
            let r = h.request("engine.execute", json!({"command": "app.copyPhoto", "params": {"longEdge": 400}}), WAIT);
            assert_eq!(r["result"]["id"], ids[1].0, "{r}");
            finish_copy(h)
        };
        let before = copy(&mut h);
        assert_eq!(*before.size.iter().max().unwrap(), 400);
        h.app.run("develop.set", json!({"values": {"light.exposure": 2.0}})).unwrap();
        let edited = copy(&mut h);
        assert!(before.pixels != edited.pixels, "the current edits go to the clipboard");

        h.app.run("dialog.export", json!({})).unwrap();
        let Some(Dialog::Export { opts, full_size, resize, .. }) = &mut h.app.ui.dialog else { panic!("no export dialog") };
        *full_size = false;
        *resize = Resize { value: 400.0, ..Default::default() };
        opts.watermark = Some(export::Watermark { text: "Proof".into(), ..Default::default() });
        // The asynchronous preview changes the height of the export form.
        assert!(h.step_until(WAIT, |h| crate::control::widget_rect(&h.app, "image:exportWatermarkPreview").is_some()));
        assert!(h.settle(WAIT), "the export dialog did not settle");
        assert!(h.view.accesskit.as_ref().unwrap().nodes.iter().any(|(_, n)| n.label() == Some("Copy Active Photo")));
        // The footer is outside the scrolling form. Check the actual button hit before clicking it.
        let id = "button:exportClipboard";
        let rect = crate::control::widget_rect(&h.app, id).expect("the export dialog has a copy button");
        let hit = crate::control::widget_hit(&h.app, id).expect("the copy button owns a hit area");
        assert!(hit.enabled && crate::control::widget_target_visible(&h.view.ctx, Some(hit), rect.center()), "the copy button is clickable");
        h.app.clipboard_photo = None;
        let reply = h.request("ui.clickWidget", json!({"id": id}), WAIT);
        assert_eq!(reply["ok"], true, "{reply}");
        assert!(h.app.clipboard_photo.is_some(), "the footer click did not start a copy: {:?}", h.app.ui.toast);
        let marked = finish_copy(&mut h);
        assert_eq!(marked.size, edited.size);
        assert!(marked.pixels != edited.pixels, "the file dialog's watermark is applied");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::Export { .. })));
        assert_eq!(h.app.session.last_export, previous);
    }

    #[test]
    fn cancelled_or_invalid_clipboard_export_leaves_the_host_clipboard_intact() {
        let mut h = setup();
        h.view.clipboard = "earlier text".into();
        for bad in [json!({"longEdge": 20000, "dontEnlarge": false}), json!({"format": "dng"}), json!({"width": "large"})] {
            assert!(h.app.run("app.copyPhoto", bad).is_err());
        }
        let queued = h.app.run("app.copyPhoto", json!({})).unwrap();
        assert_eq!(queued["status"], "pending");
        assert!(h.app.run("app.copyPhoto", json!({})).is_err(), "a second copy cannot overtake the first");
        let task = h.app.session.activity.list().into_iter().find(|t| t.kind == "export").unwrap();
        h.app.session.activity.cancel(task.id).unwrap();
        h.settle(WAIT);
        assert_eq!(h.app.clipboard_photo.as_ref().unwrap()["status"], "cancelled");
        assert_eq!(h.view.clipboard, "earlier text");
        assert!(h.view.clipboard_image.is_none());
    }

    #[test]
    fn wayland_refuses_clipboard_photo_without_reporting_sent_or_touching_clipboard() {
        let mut h = setup();
        h.app.window_backend = Backend::Wayland;
        h.view.clipboard = "earlier text".into();
        assert!(!can_copy_photo(&h.app));
        assert!(!crate::menus::ui_enabled(&h.app, "app.copyPhoto"));
        let reply = h.request("engine.execute", json!({"command": "app.copyPhoto", "params": {"longEdge": 400}}), WAIT);
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(reply["error"].as_str().is_some_and(|e| e.contains("Wayland")), "{reply}");
        h.settle(WAIT);
        assert!(!is_copying(&h.app));
        assert!(h.app.clipboard_photo.is_none());
        assert_eq!(h.view.clipboard, "earlier text");
        assert!(h.view.clipboard_image.is_none());
    }
}
