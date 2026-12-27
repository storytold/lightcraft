use super::widgets::{check, choices, heading, hint, row};
#[cfg(not(target_arch = "wasm32"))]
use super::widgets::{label_width, path_label};
use super::{
    CACHE_SIZES, HOT_PIXEL_LIMIT_DEFAULT, HOT_PIXEL_LIMITS, LABEL_W, LightcraftApp, PREVIEW_LIMITS, RichText, Tokens, Value, json, register,
};
use craft::theme::TypeRole;

// --------------------------------------------------------------------------------- Performance

pub(super) fn performance_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use lightcraft_engine::gpu;
    heading(ui, t, "Rendering");
    #[cfg(target_os = "windows")]
    check(ui, "settings.composeWindow", &mut app.ui.settings.compose_window, "Prevent G-SYNC/FreeSync flicker (applies at next launch)");
    check(ui, "settings.gpu", &mut app.ui.settings.gpu, "Use the GPU for rendering");
    // `available` would wait for a device still being created (issue #136)
    let status = if gpu::enabled() && !gpu::ready() {
        // the device is created on another thread, which doesn't wake the UI when it's done;
        // make sure that thread runs (cheap and idempotent: a start lost to an off/on switch
        // can't leave "starting" for good)
        gpu::warm_up();
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        "GPU: starting…".to_string()
    } else if !gpu::available() {
        match gpu::unavailable_reason() {
            Some(why) => crate::i18n::tr_format!("Rendering on the CPU: {why}", why = why),
            None => "No usable GPU found: rendering on the CPU".to_string(),
        }
    } else {
        format!("GPU: {}", gpu::adapter_name().unwrap_or_else(|| "starting…".into()))
    };
    // One line, the whole text on hover: the reason can be a long driver message (no adapter
    // among the backends …), and the GPU state is process-wide, so it may change between frames;
    // a hint that wrapped would move every control below it under the pointer.
    ui.add(egui::Label::new(RichText::new(crate::i18n::tr(&status)).font(Tokens::role(ui, TypeRole::Caption)).color(t.text_dim)).truncate())
        .on_hover_text(&status);
    row(ui, t, crate::i18n::tr("Preview size"), |ui| {
        let opts: Vec<(u32, String)> =
            PREVIEW_LIMITS.iter().map(|e| (*e, if *e == 0 { crate::i18n::tr("Automatic").to_string() } else { format!("{e} px") })).collect();
        let opts: Vec<(u32, &str)> = opts.iter().map(|(e, l)| (*e, l.as_str())).collect();
        choices(ui, "settingsPreview", &opts, &mut app.ui.settings.preview_limit);
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Automatic renders the Detail view at the size it is shown, up to the photo's own pixels. Choose a size to cap it: smaller is faster.",
        ),
    );
    row(ui, t, crate::i18n::tr("Memory for caches"), |ui| {
        let auto = crate::i18n::tr_format!("Automatic ({} MB)", lightcraft_engine::memory::default_budget() >> 20);
        let opts = [(0u32, auto.as_str()), (512, "512 MB"), (1024, "1 GB"), (2048, "2 GB"), (4096, "4 GB")];
        choices(ui, "settingsMemory", &opts, &mut app.ui.settings.memory_mb);
    });
    row(ui, t, crate::i18n::tr("Hot pixel limit"), |ui| {
        let opts: Vec<(f32, String)> = HOT_PIXEL_LIMITS
            .iter()
            .map(|p| (*p, if *p == HOT_PIXEL_LIMIT_DEFAULT { format!("{p} % ({})", crate::i18n::tr("default")) } else { format!("{p} %") }))
            .collect();
        let opts: Vec<(f32, &str)> = opts.iter().map(|(p, l)| (*p, l.as_str())).collect();
        choices(ui, "settingsHotPixels", &opts, &mut app.ui.settings.hot_pixel_limit);
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Remove Hot Pixels (Detail) leaves a raw unchanged when more than this share of its photosites would be replaced: such a photo doesn't look like hot pixels on a sensor.",
        ),
    );
    preview_cache_section(app, ui, t);
    background_prep(app, ui, t);
    heading(ui, t, "Local folders");
    row(ui, t, crate::i18n::tr("Forget unchanged photos"), |ui| {
        let opts = [(0u32, "Never"), (7, "After 7 days"), (30, "After 30 days"), (90, "After 90 days"), (365, "After a year")];
        let mut v = app.session.forget_local_days;
        if choices(ui, "settingsForgetLocal", &opts, &mut v) {
            let _ = app.run("library.preferences", json!({"forgetLocalDays": v}));
        }
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Photos seen in Local but never added or changed leave the catalog when their folder hasn't been browsed for this long (checked when the library opens). Files stay on disk; browsing the folder shows them again.",
        ),
    );
    #[cfg(not(target_arch = "wasm32"))]
    smart_previews(app, ui, t);
    ai_masks(app, ui, t);
}

/// Where AI masks (SAM 3) run: the choice (`segment.settings {runOn}`), what they run on, why not on
/// the GPU, and how long the last photo took (`segment.model.status` → `backend`), as Settings ▸
/// Faces shows its models' processor. The same lines whatever the state, so nothing moves when the
/// model loads.
fn ai_masks(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    heading(ui, t, "AI masks");
    let current = app.session.segmenter.run_on().name();
    let mut run_on = current;
    if row(ui, t, "Run on", |ui| choices(ui, "settingsAiMasksRunOn", &[("auto", "Automatic (GPU when available)"), ("cpu", "CPU")], &mut run_on))
        && let Err(e) = app.run("segment.settings", json!({"runOn": run_on}))
    {
        app.toast(ui.ctx(), e);
    }
    let g = &app.session.segmenter;
    let b = g.backend();
    let device = if g.remote_endpoint().is_some() {
        crate::i18n::tr("Remote worker").to_string()
    } else {
        b["device"].as_str().map_or_else(|| crate::i18n::tr("Not loaded yet").to_string(), str::to_string)
    };
    let text = match b["fallback"].as_str() {
        Some(why) if g.remote_endpoint().is_none() => format!("{device} ({why})"),
        _ => device,
    };
    row(ui, t, "Device", |ui| {
        let r = ui.add(egui::Label::new(RichText::new(text.clone()).color(t.text)).truncate()).on_hover_text(text);
        register(ui, "settings:aiMasksDevice", r.rect);
    });
    let took = match (b["analyzeMs"].as_u64().or(b["encodeMs"].as_u64()), b["encodeMs"].as_u64()) {
        (Some(all), Some(encoder)) => {
            crate::i18n::tr_format!("{all:.1} s, image encoder {encoder:.1} s", all = all as f64 / 1000.0, encoder = encoder as f64 / 1000.0)
        }
        _ => "—".to_string(),
    };
    row(ui, t, "Last photo", |ui| {
        let r = ui.label(RichText::new(took).color(t.text));
        register(ui, "settings:aiMasksTime", r.rect);
    });
    hint(
        ui,
        t,
        crate::i18n::tr(if cfg!(target_os = "macos") {
            "Automatic runs the model on the Mac's graphics card. Choose CPU if AI masks fail there; on the processor they take much longer."
        } else {
            "Object and Describe masks analyze each photo once, on the graphics card unless CPU is chosen or “Use the GPU for rendering” is off. On the processor that takes much longer."
        }),
    );
}

/// Settings ▸ Performance ▸ Prepare photos in the background (notes 47 and 48): per mode, what
/// is made ready before the user gets to it (`prefs.backgroundPrep`), app-wide or for this library.
fn background_prep(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use lightcraft_engine::prep::{Mode, Scope};
    heading(ui, t, "Prepare photos in the background");
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Photos ahead sets a maximum. The loupe prepares fewer photos when memory is tight. Choose Off to prepare only the current photo. When the computer is idle, LightCraft builds previews for the selected scope. Interrupted builds can resume once the view settles, even in the grid after reopening the library. Stop a build in the activity list to prevent it from resuming.",
        ),
    );
    hint(ui, t, crate::i18n::tr("While faces are being found, the previews of every photo in view wait, and are built once that is done."));
    let own = app.session.prep.library.is_some();
    let lib_open = app.session.library.is_some();
    if lib_open {
        let mut v = own;
        if check(ui, "settings.prepOwn", &mut v, "Use different settings for this library") {
            let r = if v {
                let cur = app.session.prep_settings();
                app.run("prefs.setBackgroundPrep", json!({"library": true, "settings": cur}))
            } else {
                app.run("prefs.setBackgroundPrep", json!({"reset": true}))
            };
            if let Err(e) = r {
                log::warn!("background preparation: {e}");
            }
        }
        hint(ui, t, crate::i18n::tr("For example, a timelapse library can prepare nothing while a wedding library prepares everything."));
    }
    let cur = app.session.prep_settings();
    let mut patch: Option<Value> = None;
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let scopes = [(Scope::All, "Every photo"), (Scope::Marked, "Picks, rated and labelled"), (Scope::OnScreen, "Only the photo on screen")];
    for (mode, key, title) in [(Mode::Culling, "culling", "Culling (a folder before import)"), (Mode::Library, "library", "Library")] {
        let m = cur.mode(mode);
        ui.add_space(gap.row);
        ui.label(RichText::new(crate::i18n::tr(title)).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text));
        let mut previews = m.previews;
        row(ui, t, crate::i18n::tr("Previews"), |ui| {
            if check(ui, &format!("settings.prep.{key}.previews"), &mut previews, "Build previews for every photo in view") {
                patch = Some(json!({key: {"previews": previews}}));
            }
        });
        hint(ui, t, crate::i18n::tr("Starts once you step through a few photos. Larger loupe previews use more disk space."));
        let mut ahead = m.ahead;
        row(ui, t, crate::i18n::tr("Photos ahead"), |ui| {
            let opts = [(0u8, "Off"), (3, "3"), (5, "5"), (10, "10"), (20, "20")];
            if choices(ui, &format!("settingsPrepAhead-{key}"), &opts, &mut ahead) {
                patch = Some(json!({key: {"ahead": ahead}}));
            }
        });
        let mut scope = m.scope;
        row(ui, t, crate::i18n::tr("Which photos"), |ui| {
            if choices(ui, &format!("settingsPrepScope-{key}"), &scopes, &mut scope) {
                patch = Some(json!({key: {"scope": scope}}));
            }
        });
    }
    ui.add_space(gap.row);
    ui.label(RichText::new(crate::i18n::tr("Editing")).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text));
    let mut ahead = cur.develop.ahead;
    row(ui, t, crate::i18n::tr("Photos ahead"), |ui| {
        let opts = [(0u8, "Off"), (1, "1"), (2, "2"), (3, "3"), (5, "5")];
        if choices(ui, "settingsPrepAhead-develop", &opts, &mut ahead) {
            patch = Some(json!({"develop": {"ahead": ahead}}));
        }
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "The next photos are opened and kept ready to edit, so the first slider move on them is quick. Uses memory: a few hundred MB a photo.",
        ),
    );
    let mut scope = cur.develop.scope;
    row(ui, t, crate::i18n::tr("Which photos"), |ui| {
        if choices(ui, "settingsPrepScope-develop", &scopes, &mut scope) {
            patch = Some(json!({"develop": {"scope": scope}}));
        }
    });
    if let Some(patch) = patch
        && let Err(e) = app.run("prefs.setBackgroundPrep", json!({"library": own, "settings": patch}))
    {
        log::warn!("background preparation: {e}");
    }
}

/// Where this library keeps its smart previews (the offline-editing proxies, which can be large):
/// the effective folder, what is in it, and choosing another one.
#[cfg(not(target_arch = "wasm32"))]
fn smart_previews(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    // listing a big folder every frame would be slow: refresh every 2 s and after a change
    let cache = egui::Id::unique("smart-location");
    let now = ui.input(|i| i.time);
    let loc: Value = match ui.data(|d| d.get_temp::<(f64, Value)>(cache)) {
        Some((at, v)) if now - at < 2.0 => v,
        _ => {
            let v = app.run("library.smartPreviewsLocation", json!({})).unwrap_or(Value::Null);
            ui.data_mut(|d| d.insert_temp(cache, (now, v.clone())));
            v
        }
    };
    if loc.is_null() {
        return;
    }
    heading(ui, t, "Smart previews");
    let path = loc["path"].as_str().unwrap_or_default().to_string();
    let available = loc["available"].as_bool().unwrap_or(true);
    let custom = loc["custom"].as_bool().unwrap_or(false);
    row(ui, t, crate::i18n::tr("Folder"), |ui| {
        path_label(
            ui,
            "settingsSmartFolder",
            &path,
            egui::TextStyle::Body.resolve(ui.style()),
            if available { t.text } else { t.error },
            if custom { 0.0 } else { label_width(ui, crate::i18n::tr("(library default)"), egui::TextStyle::Body) },
        );
        if !custom {
            let r = ui.label(RichText::new(crate::i18n::tr("(library default)")).color(t.text));
            register(ui, "text:settingsSmartDefault", r.rect);
        }
    });
    let (count, bytes) = (loc["count"].as_u64().unwrap_or(0), loc["bytes"].as_u64().unwrap_or(0));
    if available {
        hint(
            ui,
            t,
            &crate::i18n::tr_format!(
                "{count} smart preview{} · {:.1} MB",
                if count == 1 { "" } else { "s" },
                bytes as f64 / 1048576.0,
                count = count
            ),
        );
    } else {
        hint(
            ui,
            t,
            crate::i18n::tr(
                "This folder is not available (drive disconnected?). Smart previews are not built or used until it is back or you choose another folder.",
            ),
        );
    }
    // what happens to the previews already built when the folder changes
    let mode_id = egui::Id::unique("smart-existing");
    let mut mode: u8 = ui.data(|d| d.get_temp(mode_id)).unwrap_or(0);
    if count > 0 {
        row(ui, t, crate::i18n::tr("Existing previews"), |ui| {
            if choices(ui, "settingsSmartExisting", &[(0u8, "Move them"), (1, "Leave them"), (2, "Delete them")], &mut mode) {
                ui.data_mut(|d| d.insert_temp(mode_id, mode));
            }
        });
    }
    let existing = ["move", "leave", "discard"][mode.min(2) as usize];
    let mut result = None;
    ui.horizontal(|ui| {
        ui.add_space(LABEL_W);
        if app.services.pick_folder.is_some()
            && super::controls::button(ui, "settingsSmartChoose", "Choose Folder…", true)
            && let Some(dir) = app.services.pick_folder.as_mut().and_then(|f| f())
        {
            result = Some(app.run("library.smartPreviewsLocation", json!({"path": dir, "existing": existing})));
        }
        if super::controls::button(ui, "settingsSmartReset", "Use Library Folder", custom) {
            result = Some(app.run("library.smartPreviewsLocation", json!({"reset": true, "existing": existing})));
        }
    });
    if let Some(r) = result {
        ui.data_mut(|d| d.remove::<(f64, Value)>(cache));
        match r {
            Ok(v) => {
                let failed = v["failed"].as_array().map_or(0, Vec::len);
                let msg = smart_previews_moved(existing, v["handled"].as_u64().unwrap_or(0));
                app.toast(ui.ctx(), if failed > 0 { crate::i18n::tr_format!("{msg} ({failed} failed)", failed = failed, msg = msg) } else { msg });
            }
            Err(e) => app.toast(ui.ctx(), e),
        }
    }
    hint(ui, t, crate::i18n::tr("Keep it on a drive with room: smart previews are about 1 MB per photo."));
}

/// The toast after the smart previews folder changed, in the UI language: how many previews were
/// moved or deleted (`existing` is the choice Existing previews made).
fn smart_previews_moved(existing: &str, handled: u64) -> String {
    match (existing, handled) {
        ("move", n) if n > 0 => crate::i18n::tr_format!("Smart previews folder changed; moved {n}", n = n),
        ("discard", n) if n > 0 => crate::i18n::tr_format!("Smart previews folder changed; deleted {n}", n = n),
        _ => crate::i18n::tr("Smart previews folder changed").to_string(),
    }
}

/// The cache size limit saved in the settings, as an option of its own when the list doesn't offer
/// it (set through `library.preferences`, or by an older version): its value and label.
fn custom_cache_option(cur: u32) -> Option<(u32, String)> {
    if cur == 0 || CACHE_SIZES.contains(&cur) {
        return None;
    }
    let label = if cur.is_multiple_of(1024) { format!("{} GB", cur / 1024) } else { format!("{cur} MB") };
    Some((cur, label))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_saved_cache_size_the_list_does_not_offer_is_an_option() {
        assert_eq!(super::custom_cache_option(0), None, "Automatic");
        assert_eq!(super::custom_cache_option(51_200), None, "offered");
        assert_eq!(super::custom_cache_option(10_240), Some((10_240, "10 GB".to_string())));
        assert_eq!(super::custom_cache_option(3000), Some((3000, "3000 MB".to_string())));
    }

    /// The thumbnail folder probe never holds the frame (issue #903): a probe that hangs (a sleeping
    /// network share) is not waited for, and no second one starts while it runs; its answer is
    /// shown once it lands.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_hanging_thumbnail_folder_probe_does_not_hold_the_frame() {
        let ctx = egui::Context::default();
        let state = super::ThumbsProbe::default();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let probe = move || {
            let _ = hold.recv();
            serde_json::json!({"available": false, "thumbnails": false})
        };
        assert_eq!(super::refresh_thumbs_probe(&state, "a", 0.0, &ctx, probe), None, "answered without waiting");
        let second = || -> serde_json::Value { panic!("a second probe started while the first runs") };
        assert_eq!(super::refresh_thumbs_probe(&state, "a", 5.0, &ctx, second), None);
        drop(release);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while state.lock().unwrap().get("a").is_some_and(|p| p.running) {
            assert!(std::time::Instant::now() < until, "the probe never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let found = super::refresh_thumbs_probe(&state, "a", 5.5, &ctx, || serde_json::Value::Null);
        assert_eq!(found.and_then(|f| f["available"].as_bool()), Some(false));
    }

    /// An answer of the thumbnail folder probe is shown only for the folder it looked at (issue
    /// #903): after another folder is chosen while the old one's probe hangs, the new folder is
    /// probed at once, and the old answer, when it lands, is never shown for the new folder.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_thumbnail_folder_probe_answers_only_for_its_folder() {
        let ctx = egui::Context::default();
        let state = super::ThumbsProbe::default();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let share = move || {
            let _ = hold.recv();
            serde_json::json!({"available": false, "thumbnails": false})
        };
        assert_eq!(super::refresh_thumbs_probe(&state, "share", 0.0, &ctx, share), None);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let local = move || {
            let _ = tx.send(());
            serde_json::json!({"available": true, "thumbnails": true})
        };
        assert_eq!(super::refresh_thumbs_probe(&state, "local", 0.5, &ctx, local), None, "the old folder's answer is not shown");
        rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the new folder is probed while the old probe hangs");
        drop(release);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let found = super::refresh_thumbs_probe(&state, "local", 1.0, &ctx, || serde_json::Value::Null);
            if found.is_some() && !state.lock().unwrap().get("share").is_some_and(|p| p.running) {
                assert_eq!(found.and_then(|f| f["available"].as_bool()), Some(true));
                break;
            }
            assert!(std::time::Instant::now() < until, "the probes never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            super::refresh_thumbs_probe(&state, "local", 1.5, &ctx, || serde_json::Value::Null).and_then(|f| f["available"].as_bool()),
            Some(true)
        );
    }

    /// A thumbnail folder probe slower than 2 s is not started again on the frame its answer lands:
    /// the 2 s between two probes count from the answer, so a slow share is not probed back to back.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_slow_thumbnail_folder_probe_is_not_asked_again_at_once() {
        let ctx = egui::Context::default();
        let state = super::ThumbsProbe::default();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let slow = move || {
            let _ = hold.recv();
            serde_json::json!({"available": true, "thumbnails": false})
        };
        assert_eq!(super::refresh_thumbs_probe(&state, "share", 0.0, &ctx, slow), None);
        drop(release);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while state.lock().unwrap().get("share").is_some_and(|p| p.running) {
            assert!(std::time::Instant::now() < until, "the probe never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // it answered 5 s after it was asked
        // (a probe started again would still run here: it waits until `_keep` goes)
        let (_keep, block) = std::sync::mpsc::channel::<()>();
        let again = move || {
            let _ = block.recv();
            serde_json::Value::Null
        };
        let found = super::refresh_thumbs_probe(&state, "share", 5.0, &ctx, again);
        assert_eq!(found.and_then(|f| f["available"].as_bool()), Some(true));
        assert!(!state.lock().unwrap().get("share").is_some_and(|p| p.running), "probed again on the frame the answer landed");
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let later = move || {
            let _ = tx.send(());
            serde_json::Value::Null
        };
        super::refresh_thumbs_probe(&state, "share", 7.5, &ctx, later);
        rx.recv_timeout(std::time::Duration::from_secs(20)).expect("probed again 2 s after the answer");
    }
}

/// Only the Clear Cache action: the surrounding usage label/settings retain their owners.
fn clear_preview_cache_button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use craft::ui::contract::{Props as _, Show as _};
    let label = crate::i18n::tr("Clear Cache");
    let (response, clicked) = {
        let out = craft::ui::buttons::Button::new(label).id_salt("settingsClearCache").show(ui);
        let clicked = out.clicked();
        (out.response, clicked)
    };
    let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
    if !measuring {
        crate::widgets::register_response("button:settingsClearCache", response.rect, &response);
    }
    if !measuring && ui.is_enabled() && clicked {
        let _ = app.run("library.clearPreviews", json!({}));
    }
}

#[cfg(test)]
#[path = "clear_preview_cache_port_tests.rs"]
mod clear_preview_cache_port_tests;

/// The Preview cache subsection. Showing it alone does not probe GPU availability or local folders.
fn preview_cache_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, "Preview cache");
    let cur = app.session.cache_mb;
    row(ui, t, crate::i18n::tr("Size limit"), |ui| {
        let gb = app.session.automatic_cache_bytes().div_ceil(1 << 30);
        let auto = format!("{} ({gb} GB)", crate::i18n::tr("Automatic"));
        let custom = custom_cache_option(cur);
        let mut opts =
            vec![(512u32, "512 MB"), (1024, "1 GB"), (2048, "2 GB"), (4096, "4 GB"), (8192, "8 GB"), (51_200, "50 GB"), (204_800, "200 GB")];
        opts.extend(custom.as_ref().map(|(mb, l)| (*mb, l.as_str())));
        opts.push((0, auto.as_str()));
        // (a saved size the list doesn't offer shows as its own option, not as Automatic: picking
        // Automatic then changes it; CodeRabbit on #3583)
        let mut v = if CACHE_SIZES.contains(&cur) || custom.is_some() { cur } else { 0 };
        if choices(ui, "settingsCache", &opts, &mut v) && ui.is_enabled() && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
            let _ = app.run("library.preferences", json!({"cacheMb": v}));
        }
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Grid thumbnails and loupe previews stay on disk so photos open faster next time. Automatic estimates the space needed from the number of photos in this library and the size of the previews.",
        ),
    );
    // (natively the folder is counted on the worker of the thumbnail folder's probe, never by the
    // frame: it may be on a sleeping share, and after a move it is counted again)
    #[cfg(not(target_arch = "wasm32"))]
    let location = thumbs_location(app, ui);
    #[cfg(not(target_arch = "wasm32"))]
    let used = app.session.media.rendered.disk().map(lightcraft_preview::DiskCache::known_size);
    #[cfg(target_arch = "wasm32")]
    let used = app.session.media.rendered.disk().map(|d| Some(d.size()));
    // a folder that is not there is never counted: said, rather than "Counting…" until it is back
    #[cfg(not(target_arch = "wasm32"))]
    let away = location.as_ref().is_some_and(|(loc, _)| loc["available"].as_bool() == Some(false));
    #[cfg(target_arch = "wasm32")]
    let away = false;
    // (a count that could not list every folder of the cache: what it found, said to be a floor)
    let partly = app.session.media.rendered.disk().and_then(lightcraft_preview::DiskCache::partly_counted);
    let used = match used {
        None => crate::i18n::tr("memory only").to_string(),
        Some(_) if away => crate::i18n::tr("folder not available").to_string(),
        Some(None) if let Some(b) = partly => {
            format!("{} {:.1} MB ({})", crate::i18n::tr("at least"), b as f64 / 1048576.0, crate::i18n::tr("some of its folders could not be read"))
        }
        Some(None) => crate::i18n::tr("Counting…").to_string(),
        Some(Some(b)) => format!("{:.1} MB", b as f64 / 1048576.0),
    };
    row(ui, t, crate::i18n::tr("In use"), |ui| {
        ui.label(RichText::new(used).color(t.text));
        clear_preview_cache_button(app, ui);
    });
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((loc, probed)) = location {
        thumb_cache_folder(app, ui, t, loc, probed);
    }
}

/// The status of this library's thumbnail cache folder, with the last answer of the probe that
/// looks at it on a worker (started here, at most every 2 s), and the probe's state; `None` when
/// the library keeps no thumbnail cache on disk.
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_location(app: &mut LightcraftApp, ui: &mut egui::Ui) -> Option<(Value, ThumbsProbe)> {
    let library = app.session.library_generation();
    app.session.thumb_cache_dir()?;
    // the status without file system work; whether the folder is there and holds thumbnails is
    // looked at on a worker (a sleeping network share must not hold the frame), at most every 2 s
    let (mut loc, probe) = lightcraft_engine::cmd::previews::thumbs_status_job(&app.session);
    // the probe also counts the cache in use when it has not yet (once: it keeps count), for "In use"
    let cache = app.session.media.rendered.clone();
    let probe = move || {
        let found = probe();
        if found["available"].as_bool() == Some(true)
            && let Some(d) = cache.disk()
        {
            d.size();
        }
        found
    };
    let probe_id = egui::Id::unique(("thumbs-probe", library));
    let probed: ThumbsProbe = ui.data_mut(|d| d.get_temp_mut_or_default::<ThumbsProbe>(probe_id).clone());
    let now = ui.input(|i| i.time);
    // (an answer is the folder's it looked at: one for the folder used before is never shown)
    let key = format!("{}|{}", loc["custom"], loc["path"]);
    if let Some(found) = refresh_thumbs_probe(&probed, &key, now, ui.ctx(), probe) {
        lightcraft_engine::cmd::previews::with_thumbs_probe(&mut loc, &found);
    }
    Some((loc, probed))
}

/// Where this library keeps its thumbnail cache (issue #903): the folder in use, and choosing
/// another one, as for smart previews.
#[cfg(not(target_arch = "wasm32"))]
fn thumb_cache_folder(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, loc: Value, probed: ThumbsProbe) {
    // (both remembered per library: another library's folder state, or its Move/Leave/Delete
    // choice, never applies to this one)
    let library = app.session.library_generation();
    let path = loc["path"].as_str().unwrap_or_default().to_string();
    let available = loc["available"].as_bool().unwrap_or(true);
    let custom = loc["custom"].as_bool().unwrap_or(false);
    row(ui, t, crate::i18n::tr("Folder"), |ui| {
        path_label(
            ui,
            "settingsThumbsFolder",
            &path,
            egui::TextStyle::Body.resolve(ui.style()),
            if available { t.text } else { t.error },
            if custom { 0.0 } else { label_width(ui, crate::i18n::tr("(library default)"), egui::TextStyle::Body) },
        );
        if !custom {
            let r = ui.label(RichText::new(crate::i18n::tr("(library default)")).color(t.text));
            register(ui, "text:settingsThumbsDefault", r.rect);
        }
    });
    if !available {
        hint(
            ui,
            t,
            crate::i18n::tr(
                "This folder is not available (drive disconnected?). Thumbnails are kept in memory only until it is back or you choose another folder.",
            ),
        );
    }
    let job = &loc["job"];
    // (a change being checked counts as busy: the folders are looked at on a worker)
    let checking = crate::thumbs_folder::checking(app);
    let busy = job["running"].as_bool().unwrap_or(false) || checking;
    if !busy && (job["failedCount"].as_u64().is_some_and(|n| n > 0) || job["kept"].as_u64().is_some_and(|n| n > 0) || job["stopped"].is_string()) {
        let folder = job["from"].as_str().unwrap_or_default();
        // (stopped before the old folder was listed: nothing was counted, and every thumbnail is
        // left; a folder in it that could not be listed: how many it holds is not known)
        let total = job["total"].as_u64().unwrap_or(0);
        let unlisted = job["unlistedCount"].as_u64().is_some_and(|n| n > 0);
        let text = match total.saturating_sub(job["handled"].as_u64().unwrap_or(0)) {
            _ if total == 0 => crate::i18n::tr_format!("The thumbnails were left in {folder}.", folder = folder),
            _ if unlisted => crate::i18n::tr_format!("Some thumbnails were left in {folder}.", folder = folder),
            0 => crate::i18n::tr_format!("Some thumbnails were left in {folder}.", folder = folder),
            left => crate::i18n::tr_format!("{left} thumbnail(s) were left in {folder}.", left = left, folder = folder),
        };
        hint(ui, t, &text);
    }
    // what happens to the thumbnails already cached when the folder changes: asked only while
    // there are some (and only then sent)
    let mode_id = egui::Id::unique(("thumbs-existing", library));
    let mut mode: u8 = ui.data(|d| d.get_temp(mode_id)).unwrap_or(0);
    // (asked also while the folder's answer has not landed: a change then is never refused for want of it)
    let held = loc["thumbnails"].as_bool() != Some(false);
    if held {
        row(ui, t, crate::i18n::tr("Existing thumbnails"), |ui| {
            if choices(ui, "settingsThumbsExisting", &[(0u8, "Move them"), (1, "Leave them"), (2, "Delete them")], &mut mode) {
                ui.data_mut(|d| d.insert_temp(mode_id, mode));
            }
        });
    }
    let existing = held.then(|| ["move", "leave", "discard"][mode.min(2) as usize]);
    let ask = |mut p: Value| {
        if let Some(e) = existing {
            p["existing"] = json!(e);
        }
        p
    };
    let mut asked = None;
    ui.horizontal(|ui| {
        ui.add_space(LABEL_W);
        if app.services.pick_folder.is_some()
            && super::controls::button(ui, "settingsThumbsChoose", "Choose Folder…", !busy)
            && let Some(dir) = app.services.pick_folder.as_mut().and_then(|f| f())
        {
            asked = Some(ask(json!({"path": dir})));
        }
        if super::controls::button(ui, "settingsThumbsReset", "Use Library Folder", custom && !busy) {
            asked = Some(ask(json!({"reset": true})));
        }
    });
    if let Some(p) = asked {
        // the folders are looked at on a worker; the change is made, or its refusal shown, when that ends
        let started = crate::thumbs_folder::change(app, &p, move |app, ctx, r| {
            // the folder changed (or not): looked at again at once
            probed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|_, p| p.running);
            match r {
                Ok(v) => {
                    let msg = thumbs_moved(&v["job"], v["same"].as_bool().unwrap_or(false));
                    app.toast(ctx, msg);
                }
                Err(e) => app.toast(ctx, e),
            }
        });
        if let Err(e) = started {
            app.toast(ui.ctx(), e);
        }
    }
    if checking {
        // (it appears away from the focus: announced as it appears)
        let line = ui.label(RichText::new(crate::i18n::tr("Checking the folders…")).font(Tokens::role(ui, TypeRole::Caption)).color(t.text_dim));
        ui.ctx().accesskit_node_builder(line.id, |node| node.set_live(egui::accesskit::Live::Polite));
    }
    hint(
        ui,
        t,
        crate::i18n::tr(
            "A fast local drive keeps the grid quick when the library itself is on a network or slow drive. Libraries may share a folder: each keeps it within its own size limit, and moving, deleting or discarding thumbnails there affects all of them. Thumbnails are made again when needed.",
        ),
    );
}

/// What the worker of [`thumb_cache_folder`] last found in the thumbnail cache folder (per library),
/// by the folder it looked at: the one in use, and others while their probe still runs.
#[cfg(not(target_arch = "wasm32"))]
type ThumbsProbe = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, ThumbsProbeState>>>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct ThumbsProbeState {
    /// The last answer of the probe (`{available, thumbnails}`), `None` before the first.
    found: Option<Value>,
    /// When (UI time) the probe running was asked for, or the last one answered; `None`: ask at once.
    asked_at: Option<f64>,
    running: bool,
    /// An answer landed since the last frame: the 2 s to the next probe start from that frame.
    landed: bool,
}

/// The last answer of the thumbnail folder probe for the folder `key` names, without waiting for
/// it: when 2 s have passed since that answer landed (or none was ever asked for) and no probe of that folder runs,
/// `probe` is started on a worker, which repaints when its answer lands. A probe of another folder
/// that still runs (a sleeping share chosen before) neither holds this one back nor answers for it;
/// the answers of other folders are dropped once their probes end. (Where no thread can be
/// started, it is asked again 2 s later.)
#[cfg(not(target_arch = "wasm32"))]
fn refresh_thumbs_probe(
    state: &ThumbsProbe,
    key: &str,
    now: f64,
    ctx: &egui::Context,
    probe: impl FnOnce() -> Value + Send + 'static,
) -> Option<Value> {
    let mut all = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|k, p| k == key || p.running);
    let st = all.entry(key.to_string()).or_default();
    // (a slow probe is not asked again on the frame its answer lands)
    if std::mem::take(&mut st.landed) {
        st.asked_at = Some(now);
    }
    if !st.running && st.asked_at.is_none_or(|at| now - at >= 2.0) {
        st.asked_at = Some(now);
        let (out, ctx, key) = (state.clone(), ctx.clone(), key.to_string());
        let work = move || {
            let found = probe();
            let mut all = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(st) = all.get_mut(&key) {
                st.found = Some(found);
                st.running = false;
                st.landed = true;
            }
            drop(all);
            ctx.request_repaint();
        };
        st.running = std::thread::Builder::new().name("lc-thumbs-probe".into()).spawn(work).is_ok();
    }
    st.found.clone()
}

/// The toast after the thumbnail cache folder changed, in the UI language: what happens to the
/// thumbnails left in the old folder (moved or deleted in the background, with a row in the activity
/// stack).
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_moved(job: &Value, same: bool) -> String {
    if same {
        return crate::i18n::tr("That is the folder in use: nothing was moved").to_string();
    }
    match (job["action"].as_str(), job["running"].as_bool().unwrap_or(false)) {
        (Some("move"), true) => crate::i18n::tr("Thumbnail cache folder changed; moving the thumbnails in the background").to_string(),
        (Some("discard"), true) => crate::i18n::tr("Thumbnail cache folder changed; deleting the old thumbnails in the background").to_string(),
        _ => crate::i18n::tr("Thumbnail cache folder changed").to_string(),
    }
}
