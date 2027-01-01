//! View ▸ Slideshow ▸ Export Slideshow…: the dialog's choices go to `app.slideshowExport`, which asks where
//! to write (a PDF or video file, or the folder of a JPEG sequence) and starts the engine's
//! `slideshow.export` in the background. The export's row in the activity stack shows its
//! progress and ✕ (the engine owns the row); [`poll`] tells the user how it ended.

use craft::behavior::Proposal;
use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::text::NumberField;
use craft::ui::value_drag::Slider;
use serde_json::{Value, json};

use super::Tokens;
use super::frame::field;
use crate::LightcraftApp;
use crate::pick::{PickKind, PickRequest, Picked};

/// `app.slideshowExport {format, size?, quality?, fps?, container?, fullScreen?, speed?, path?}`:
/// without a path, a save dialog asks for one first.
pub fn start(app: &mut LightcraftApp, id: &str, p: &Value) -> Result<Value, String> {
    if app.session.slideshow_export.as_ref().is_some_and(|r| r.running()) {
        return Err("a slideshow export is already running".into());
    }
    let mut params = p.clone();
    if p.get("path").and_then(Value::as_str).is_none_or(|x| x.trim().is_empty()) {
        let req = match p.get("format").and_then(Value::as_str) {
            Some("jpeg") => PickRequest {
                kind: PickKind::Save,
                title: Some(crate::i18n::tr("Export Slideshow: folder for the JPEG files").to_string()),
                filter: None,
                file_name: Some("Slideshow".into()),
            },
            Some("video") if p.get("container").and_then(Value::as_str) == Some("webm") => {
                PickRequest::save(crate::i18n::tr("Export Slideshow"), "WebM", &["webm"], "Slideshow.webm")
            }
            Some("video") => PickRequest::save(crate::i18n::tr("Export Slideshow"), "MP4", &["mp4"], "Slideshow.mp4"),
            _ => PickRequest::save(crate::i18n::tr("Export Slideshow"), "PDF", &["pdf"], "Slideshow.pdf"),
        };
        let paths = match crate::pick::ask(app, id, p, "path", req, |_| None) {
            Picked::Now(paths) => paths,
            Picked::Later => return Ok(Value::Null),
            Picked::Unavailable | Picked::Failed(_) => return Err("no save dialog on this platform; supply path".into()),
        };
        let Some(path) = paths.into_iter().next() else { return Ok(Value::Null) };
        params["path"] = json!(path);
    }
    app.run("slideshow.export", params)
}

/// Each frame: when the export has ended, say how (once).
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    use lightcraft_engine::slideshow_export::{ExportNotice, Format};

    let now = app.tick_now();
    // Let each export's message finish before showing the next one.
    if app.ui.toast.as_ref().is_some_and(|(_, until, _)| now <= *until)
        || app.ui.slideshow_recovery_toast.as_ref().is_some_and(|(_, until)| now <= *until)
    {
        return;
    }
    // A successor can start between frames, including through the control protocol.
    let session = &mut app.session;
    let pending = session.pending_slideshow_notices.as_mut().and_then(|q| q.pop_front());
    let mut runs = session.recent_slideshow_exports.iter().rev().chain(&session.slideshow_export);
    let Some(notice) = pending.or_else(|| runs.find_map(|r| r.take_notice())) else { return };
    let recovery_until = now + 15.0;
    let msg = match notice {
        ExportNotice::Exported { format, count, skipped, warning } => {
            let what = match format {
                Format::Pdf => crate::i18n::tr_format!("{n} pages", n = count),
                Format::Jpeg => crate::i18n::tr_format!("{n} JPEG files", n = count),
                Format::Video => crate::i18n::tr_format!("{s} s of AV1 video", s = count),
            };
            let mut m = crate::i18n::tr_format!("Slideshow exported: {what}", what = what);
            if skipped > 0 {
                m += &crate::i18n::tr_format!(" · {n} skipped (could not be rendered)", n = skipped);
            }
            if format == Format::Jpeg
                && let Some((n, warning)) = warning
            {
                m += "\n";
                m += &if n == 1 {
                    crate::i18n::tr_format!("Warning: {warning}", warning = warning)
                } else {
                    crate::i18n::tr_format!("{n} warnings\n{warning}", n = n, warning = warning)
                };
                app.ui.slideshow_recovery_toast = Some((m, recovery_until));
                return;
            }
            m
        }
        ExportNotice::Failed(e) => {
            // A failed rollback lists the paths needed to recover previous slides.
            app.ui.slideshow_recovery_toast = Some((e, recovery_until));
            return;
        }
        ExportNotice::Stopped => crate::i18n::tr("Export stopped unexpectedly").to_string(),
    };
    app.toast(ctx, msg);
}

/// A labelled row (fixed label column).
/// View ▸ Slideshow ▸ Export Slideshow…: what to write (PDF, JPEG sequence, video) and how big; where comes
/// after (a save dialog).
pub(super) fn slideshow_export_body(app: &mut LightcraftApp, ui: &mut egui::Ui, settings: &mut lightcraft_engine::slideshow_export::ExportSettings) {
    use lightcraft_engine::slideshow_export::{ExportSettings, Format};
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(slideshow_summary(app)).color(t.text_dim));
    let before = settings.format;
    choices(ui, "Format", "slideshowExportFormat", &[(Format::Pdf, "PDF"), (Format::Jpeg, "JPEG"), (Format::Video, "Video")], &mut settings.format);
    if settings.format != before {
        *settings = ExportSettings { full_screen: settings.full_screen, ..ExportSettings::for_format(settings.format) };
    }
    slideshow_size_rows(ui, settings);
    quality_row(ui, &mut settings.quality);
    let note = match settings.format {
        Format::Pdf => {
            let shown = Checkbox::new(Bind::bound(&mut settings.full_screen))
                .id_salt("slideshowExportFullScreen")
                .label(crate::i18n::tr("Automatically show full screen").to_owned())
                .show(ui);
            register(ui, "check:slideshowExportFullScreen", &shown.response);
            "One page per slide (the long side in pixels = points), with the slide duration and fade for the viewer's presentation mode."
        }
        Format::Jpeg => "Numbered JPEG files (name-001.jpg…) in a new folder named in the next step.",
        Format::Video => "AV1 video, each slide held for its duration with its fades. No sound: music is not exported yet.",
    };
    ui.label(egui::RichText::new(crate::i18n::tr(note)).color(t.text_dim));
    ui.label(
        egui::RichText::new(crate::i18n::tr("Slides use the slideshow's layout, overlays and intro and ending screens, in view order."))
            .color(t.text_dim),
    );
}

/// How many photos are in view, how many slides they make with the intro and ending screens, and how long it plays.
fn slideshow_counts(app: &mut LightcraftApp) -> (usize, usize, f64) {
    let photos = app.session.visible().len();
    let slide = app.session.slideshow.slide_duration;
    let (intro, ending) = app.session.slide_titles.durations(slide);
    let titles = usize::from(intro.is_some()) + usize::from(ending.is_some());
    (photos, photos + titles, photos as f64 * slide + intro.unwrap_or(0.0) + ending.unwrap_or(0.0))
}

/// A running time as `m:ss`, rounded once to whole seconds: seconds rounded on their own can read ":60".
fn m_ss(seconds: f64) -> String {
    let total = seconds.round() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// "N photos in view · M slides · m:ss".
fn slideshow_summary(app: &mut LightcraftApp) -> String {
    let (photos, slides, seconds) = slideshow_counts(app);
    let time = m_ss(seconds);
    crate::i18n::tr_format!(
        "{n} photo{} in view · {slides} slide{} · {time}",
        crate::i18n::plural_s(photos),
        crate::i18n::plural_s(slides),
        n = photos,
        slides = slides,
        time = time
    )
}

/// The size choices of the chosen format, and a video's frame rate and container.
fn slideshow_size_rows(ui: &mut egui::Ui, settings: &mut lightcraft_engine::slideshow_export::ExportSettings) {
    use lightcraft_engine::slideshow_export::Format;
    match settings.format {
        Format::Video => {
            choices(ui, "Size", "slideshowExportSize", &[(720, "720p"), (1080, "1080p")], &mut settings.size);
            choices(ui, "Frame rate", "slideshowExportFps", &[(24, "24 fps"), (30, "30 fps")], &mut settings.fps);
            let mut webm = settings.container == "webm";
            choices(ui, "Container", "slideshowExportContainer", &[(false, "MP4"), (true, "WebM")], &mut webm);
            settings.container = if webm { "webm".into() } else { "mp4".into() };
        }
        _ => {
            choices(ui, "Size", "slideshowExportSize", &[(1024, "1024 px"), (1920, "1920 px"), (3840, "3840 px")], &mut settings.size);
        }
    }
}

/// Both native sizing and SDK measurement are speculative: neither publishes hits or edits.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// Register the real control's response only after committed layout, without widening its hit.
fn register(ui: &egui::Ui, id: impl Into<String>, response: &egui::Response) {
    if !measuring(ui) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

/// Mutually exclusive options use the SDK's radio group (including roving keyboard focus).
/// Keep the existing automation ids while mounting in the native labelled row's remainder.
fn choices<V: PartialEq + Copy + Send + Sync + 'static>(ui: &mut egui::Ui, label: &str, id: &str, options: &[(V, &str)], value: &mut V) {
    let body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        ui.horizontal_wrapped(|ui| {
            for (i, (value, label)) in options.iter().enumerate() {
                let shown = Radio::new(*value).id_salt((id, i)).label(crate::i18n::tr(label).to_owned()).show(ui);
                register(ui, format!("button:{id}-{i}"), &shown);
            }
        });
    };
    field(ui, label, |ui| {
        let width = ui.available_width().max(1.0);
        let mut measuring = *value;
        let child = ui.new_child(
            egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, f32::INFINITY))).sizing_pass().invisible(),
        );
        let size =
            RadioGroup::new(crate::i18n::tr(label).to_owned(), Bind::bound(&mut measuring)).id_salt(id).measure_in(&child, Proposal::Ideal, body);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, size.y.max(24.0)), egui::Sense::hover());
        RadioGroup::new(crate::i18n::tr(label).to_owned(), Bind::bound(value)).id_salt(id).show_at(ui, rect, body);
    });
}

/// Preserve the integer 1–100 slider and exact numeric entry of the native quality control.
fn quality_row(ui: &mut egui::Ui, value: &mut u8) {
    let mut quality = f64::from(*value);
    field(ui, "Quality", |ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(140.0, 24.0), egui::Sense::hover());
        let shown = Slider::new(Bind::bound(&mut quality), 1.0..=100.0)
            .id_salt("slideshowExportQuality")
            .label(crate::i18n::tr("Quality"))
            .step(1.0)
            .show_at(ui, rect);
        register(ui, "slider:slideshowExportQuality", &shown.response);
        let mut typed = Some(quality);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 24.0), egui::Sense::hover());
        let shown = NumberField::new(crate::i18n::tr("Quality"), Bind::bound(&mut typed))
            .id_salt("slideshowExportQualityValue")
            .range(1.0..=100.0)
            .step(1.0)
            .snap_typed(true)
            .commit_decimals(0)
            .fixed_decimals(0)
            .show_at(ui, rect);
        register(ui, "sliderValue:slideshowExportQuality", &shown.response);
        if let Some(number) = typed.filter(|number| number.is_finite()) {
            quality = number;
        }
    });
    if !measuring(ui) {
        *value = quality.round().clamp(1.0, 100.0) as u8;
    }
}

#[cfg(test)]
#[path = "slideshow_export_wave110_tests.rs"]
mod wave110_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Dialog;
    use crate::tests_fixtures::SyntheticLibrary;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// The app, with two real file-backed photos and a picker that answers `answer` and remembers
    /// what it was asked. Keep the returned fixture alive until the app is dropped.
    fn app_answering(tag: &str, answer: String) -> (SyntheticLibrary, LightcraftApp, Arc<Mutex<Vec<PickRequest>>>) {
        let files = SyntheticLibrary::with_photos(tag, 2);
        let asked = Arc::new(Mutex::new(Vec::<PickRequest>::new()));
        let requests = asked.clone();
        let services = crate::Services {
            picker: Some(Box::new(move |req| {
                requests.lock().unwrap().push(req);
                let (tx, rx) = std::sync::mpsc::channel();
                tx.send(Ok(vec![answer.clone()])).unwrap();
                Ok(rx)
            })),
            ..Default::default()
        };
        let mut app = files.app();
        app.services = services;
        app.session.execute("slideshow.playback", &json!({"slideDuration": 1, "fadeDuration": 0.5})).unwrap();
        (files, app, asked)
    }

    /// 17 photos at 3.5 s play for 59.5 s, which is a minute, not "0:60".
    #[test]
    fn a_running_time_just_under_a_minute_rounds_to_the_next() {
        assert_eq!([59.4, 59.5, 119.6].map(m_ss), ["0:59", "1:00", "2:00"]);
    }

    #[test]
    fn a_background_export_started_outside_the_dialog_reports_its_error_once() {
        use lightcraft_engine::slideshow_export::ExportRun;
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let error = "Could not undo slide.jpg\nprevious file: .lc-slides-1-0/001.prev";
        app.session.slideshow_export =
            Some(Arc::new(ExportRun { finished: true.into(), result: Mutex::new(Some(Err(error.into()))), ..Default::default() }));
        poll(&mut app, &ctx);
        assert_eq!(app.ui.slideshow_recovery_toast.take().expect("background error notification").0, error);
        poll(&mut app, &ctx);
        assert!(crate::panels::shown_toast(&app.ui, app.tick_now()).is_none());
    }

    #[test]
    fn recovery_notices_outlive_the_task_history_and_keep_their_order() {
        use lightcraft_engine::slideshow_export::ExportRun;
        let files = SyntheticLibrary::new("slideshow-notices");
        let mut app = files.app();
        let ctx = egui::Context::default();
        app.set_simulated_clock(Some(0.0));
        app.toast_for(&ctx, "earlier warning", 15.0);
        // Two failures and a successful export with two leftover backups, all later evicted.
        for id in [901, 902] {
            let run = Arc::new(ExportRun {
                task_id: id,
                finished: true.into(),
                result: Mutex::new(Some(Err(format!("previous file: {id}.prev")))),
                ..Default::default()
            });
            if let Some(old) = app.session.slideshow_export.replace(run) {
                app.session.recent_slideshow_exports.push_front(old);
            }
        }
        let paths = [".lc-slides-1-0/001.prev", ".lc-slides-1-0/002.prev"];
        let warnings = paths.map(|p| format!("Could not remove slideshow backup: {p}"));
        let run = Arc::new(ExportRun {
            task_id: 903,
            finished: true.into(),
            result: Mutex::new(Some(Ok(json!({"format":"jpeg", "slides":2, "warnings":warnings})))),
            ..Default::default()
        });
        let old = app.session.slideshow_export.replace(run).unwrap();
        app.session.recent_slideshow_exports.push_front(old);
        let request = json!({"format": "pdf", "path": files.paths()[0].with_extension("pdf"), "size": 64, "wait": true});
        for _ in 0..8 {
            app.session.execute("slideshow.export", &request).unwrap();
            poll(&mut app, &ctx);
        }
        assert_eq!(app.ui.toast.take().unwrap().0, "earlier warning");
        for id in [901, 902] {
            assert!(app.session.execute("slideshow.exportStatus", &json!({"taskId":id})).is_err());
            poll(&mut app, &ctx);
            let (message, _) = app.ui.slideshow_recovery_toast.take().expect("pending recovery notification");
            assert_eq!(message, format!("previous file: {id}.prev"));
        }
        assert!(app.session.execute("slideshow.exportStatus", &json!({"taskId":903})).is_err());
        poll(&mut app, &ctx);
        let message = app.ui.slideshow_recovery_toast.take().unwrap().0;
        assert!(message.contains("2 warnings") && paths.iter().all(|p| message.contains(p)), "{message}");
        poll(&mut app, &ctx);
        assert!(crate::panels::shown_toast(&app.ui, app.tick_now()).is_none(), "no repeats or notices for synchronous exports");
    }

    #[test]
    fn fullscreen_preview_announces_background_recovery_paths() {
        use egui::accesskit::Live;
        use lightcraft_engine::slideshow_export::ExportRun;
        let files = SyntheticLibrary::new("slideshow-fullscreen");
        let mut h = crate::headless::Headless::new(files.app(), [660.0, 520.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.app.ui.fullscreen = true;
        h.step();
        let error = "Could not undo Reise-0001.jpg\nprevious file: .lc-slides-1-0/001.prev";
        h.app.session.slideshow_export =
            Some(Arc::new(ExportRun { finished: true.into(), result: Mutex::new(Some(Err(error.into()))), ..Default::default() }));
        h.step();
        h.step();
        assert!(h.app.ui.fullscreen);
        let tree = h.view.accesskit.as_ref().unwrap();
        assert!(tree.nodes.iter().any(|(_, node)| node.live() == Some(Live::Polite) && node.value() == Some(error)));
    }

    #[test]
    fn an_evicted_recovery_notice_survives_another_toast() {
        use egui::accesskit::Live;
        use lightcraft_engine::slideshow_export::ExportRun;

        let files = SyntheticLibrary::new("slideshow-toast-overwrite");
        let mut h = crate::headless::Headless::new(files.app(), [660.0, 520.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.step();
        let path = "/exports/Familienfeier/Überarbeitete Auswahl/Diashow/Primeira sessão/.lc-slides-1-0/001.prev";
        let error = format!("Could not undo slide.jpg\nprevious file: {path}");
        let task_id = 901;
        h.app.session.slideshow_export =
            Some(Arc::new(ExportRun { task_id, finished: true.into(), result: Mutex::new(Some(Err(error.clone()))), ..Default::default() }));
        let request = json!({"format": "pdf", "path": files.paths()[0].with_extension("pdf"), "size": 64, "wait": true});
        for _ in 0..8 {
            h.app.session.execute("slideshow.export", &request).unwrap();
        }
        assert!(h.app.session.execute("slideshow.exportStatus", &json!({"taskId":task_id})).is_err());

        h.step();
        let (shown, until) = crate::panels::shown_toast(&h.app.ui, h.app.tick_now()).expect("the evicted export's notice is shown");
        assert_eq!(shown, error);

        let later = "Another operation completed";
        h.app.toast(&h.view.ctx, later);
        h.step();
        assert!(h.app.tick_now() < until);
        let (shown, _) = crate::panels::shown_toast(&h.app.ui, h.app.tick_now()).expect("both messages are shown");
        assert!(shown.contains(later) && shown.contains(&error), "{shown}");
        let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
        assert!(tree.nodes.iter().any(|(_, node)| node.live() == Some(Live::Polite) && node.value() == Some(shown.as_str())));

        let reply = h.request("ui.set", json!({"leftPanel": true}), Duration::from_secs(10));
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(crate::panels::shown_toast(&h.app.ui, h.app.tick_now()), Some((shown, until)));
        h.settle(Duration::from_secs(10));
        let toast = crate::control::widget_rect(&h.app, "toast").expect("visible message");
        let at = toast.center();
        let reply = h.request("ui.click", json!({"x": at.x, "y": at.y}), Duration::from_secs(10));
        assert_eq!(reply["ok"], true, "{reply}");
        let after = crate::panels::shown_toast(&h.app.ui, h.app.tick_now());
        assert!(after.is_none(), "{toast:?} on {:?}: {after:?}", h.app.canvas_rect);
    }

    #[test]
    fn jpeg_export_announces_a_backup_warning_with_the_file_count() {
        use egui::accesskit::Live;
        use lightcraft_engine::slideshow_export::ExportRun;
        use std::sync::atomic::{AtomicBool, AtomicU64};

        let path = "/exports/Familienfeier/Überarbeitete Auswahl/Diashow/Primeira sessão/.LightCraft backup for Primeira sessão-001.jpg";
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [660.0, 520.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.step();
        h.app.session.slideshow_export = Some(Arc::new(ExportRun {
            task_id: 1,
            format: "jpeg".into(),
            path: "/exports".into(),
            total: AtomicU64::new(3),
            done: AtomicU64::new(3),
            cancel: Arc::new(AtomicBool::new(false)),
            finished: AtomicBool::new(true),
            reported: AtomicBool::new(false),
            result: Mutex::new(Some(Ok(json!({
                "format": "jpeg", "slides": 2, "skipped": 1,
                "warnings": [format!("could not remove backup {path}"), "another backup: Reise-002.prev", "one slide could not be rendered"],
            })))),
        }));
        h.step();
        h.step();

        let (message, until) = h.app.ui.slideshow_recovery_toast.as_ref().expect("the finished export shows a toast");
        assert!(message.contains("2 JPEG files") && message.contains("3 warnings") && message.contains(path), "{message}");
        assert!(message.contains("Reise-002.prev"), "{message}");
        assert!(*until > h.app.tick_now() + crate::TOAST_SECONDS, "the warning stays longer than a success alone");
        let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
        assert!(tree.nodes.iter().any(|(_, node)| node.live() == Some(Live::Polite) && node.value() == Some(message.as_str())));

        h.app.ui.slideshow_recovery_toast = None; // dismiss the earlier warning
        let error = format!("Could not undo slide.jpg\nprevious file: {path}");
        let run = h.app.session.slideshow_export.as_ref().unwrap();
        *run.result.lock().unwrap() = Some(Err(error.clone()));
        run.reported.store(false, std::sync::atomic::Ordering::Relaxed);
        let earlier = h.app.session.slideshow_export.replace(Arc::new(ExportRun { task_id: 2, ..Default::default() })).unwrap();
        h.app.session.recent_slideshow_exports.push_front(earlier);
        h.step();
        let (message, until) = h.app.ui.slideshow_recovery_toast.as_ref().unwrap();
        assert_eq!(message, &error);
        assert!(*until > h.app.tick_now() + crate::ERROR_TOAST_SECONDS);

        let until = *until;
        let next = h.app.session.slideshow_export.clone().unwrap();
        *next.result.lock().unwrap() = Some(Ok(json!({"format": "pdf", "pages": 2})));
        next.finished.store(true, std::sync::atomic::Ordering::Relaxed);
        h.step();
        assert_eq!(h.app.ui.slideshow_recovery_toast.as_ref().unwrap().0, error);
        assert!(!next.reported.load(std::sync::atomic::Ordering::Relaxed));
        h.app.set_simulated_clock(Some(until + 0.1));
        poll(&mut h.app, &h.view.ctx);
        let (shown, _) = crate::panels::shown_toast(&h.app.ui, h.app.tick_now()).expect("the next export shows a toast");
        assert!(shown.contains("2 pages") && !shown.contains(path), "{shown}");
        h.app.ui.toast = None;
        poll(&mut h.app, &h.view.ctx);
        assert!(crate::panels::shown_toast(&h.app.ui, h.app.tick_now()).is_none());
    }

    fn run_dialog(h: &mut crate::headless::Headless) -> Value {
        let dialog = h.app.ui.dialog.take().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut h.app, &dialog).unwrap();
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut seen_row = false;
        loop {
            h.step();
            seen_row |= h.app.session.activity.list().iter().any(|t| t.kind == "export" && t.label == "Exporting slideshow");
            if h.app.session.slideshow_export.as_ref().is_some_and(|r| r.reported.load(std::sync::atomic::Ordering::Relaxed)) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "export did not finish: {}",
                h.app.session.slideshow_export.as_ref().map_or_else(|| "no export run".into(), |r| r.json().to_string())
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let run = h.app.session.slideshow_export.clone().unwrap();
        let mut r = run.result().unwrap().unwrap();
        r["sawRow"] = json!(seen_row);
        r["toast"] = json!(h.app.ui.toast.as_ref().map(|t| t.0.clone()));
        r
    }

    #[test]
    fn menu_dialog_picker_and_background_pdf_export() {
        let dir = std::env::temp_dir().join(format!("lc-ui-ssexp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("Show.pdf").to_string_lossy().to_string();
        let (_files, mut app, asked) = app_answering("ssexp", path.clone());
        assert!(crate::menus::ui_enabled(&app, "dialog.slideshowExport"));
        app.run("dialog.slideshowExport", json!({"format": "pdf"})).unwrap();
        let Some(Dialog::SlideshowExport { settings }) = app.ui.dialog.as_mut() else { panic!("no slideshow export dialog") };
        assert_eq!((settings.size, settings.quality, settings.full_screen), (1920, 90, true));
        settings.size = 96;
        let mut h = crate::headless::Headless::new(app, [1000.0, 800.0], 1.0);
        let r = run_dialog(&mut h);
        let req = asked.lock().unwrap();
        assert_eq!(req[0].kind, PickKind::Save);
        assert_eq!(req[0].filter.as_ref().unwrap().1, &["pdf"]);
        assert_eq!(r["width"], 96);
        assert!(r["pages"].as_u64().unwrap() > 1);
        assert!(std::fs::read(&path).unwrap().starts_with(b"%PDF-1.4"));
        assert!(r["toast"].as_str().unwrap().contains("Slideshow exported"), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn video_dialog_asks_for_an_mp4_and_jpeg_for_a_folder_name() {
        let dir = std::env::temp_dir().join(format!("lc-ui-ssexp-v-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("Show.mp4").to_string_lossy().to_string();
        let (_files, mut app, asked) = app_answering("ssexp-v", path.clone());
        app.run("dialog.slideshowExport", json!({"format": "video"})).unwrap();
        let Some(Dialog::SlideshowExport { settings }) = app.ui.dialog.as_mut() else { panic!("no dialog") };
        assert_eq!((settings.size, settings.fps, settings.container.as_str()), (720, 30, "mp4"));
        settings.size = 64;
        settings.fps = 24;
        let mut h = crate::headless::Headless::new(app, [1000.0, 800.0], 1.0);
        let r = run_dialog(&mut h);
        assert_eq!(asked.lock().unwrap()[0].filter.as_ref().unwrap().1, &["mp4"]);
        assert_eq!((r["codec"].as_str(), r["height"].as_u64()), (Some("av1"), Some(64)));
        assert!(r["sawRow"].as_bool().unwrap(), "the export showed in the activity stack");
        assert!(std::path::Path::new(&path).is_file());
        // JPEG: a save dialog names the folder (no file type)
        let (_files_jpeg, mut app, asked) = app_answering("ssexp-jpeg", dir.join("Frames").to_string_lossy().to_string());
        app.run("app.slideshowExport", json!({"format": "jpeg", "size": 64})).unwrap();
        assert!(asked.lock().unwrap()[0].filter.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
