use super::completion::Snapshot;
use super::{
    LightcraftApp, drop_overlay, export_task, focus_scan, import, lightroom_import, merge, monotonic_ms, panels, pick, recheck, shortcuts,
    slideshow_export, state, sync, tasks, theme, trash_run, updates_ui, widgets,
};
use crate::startup;

/// How long after the host could not take a hold before it is asked again for the same reason, in seconds: under the
/// one-second repaint a holding job asks for, and not on every frame of a busy window.
const AWAKE_RETRY: f64 = 0.5;

impl LightcraftApp {
    fn install_ui_fonts(&self, ctx: &egui::Context) {
        if self.headless_host {
            theme::install_fonts_with_chinese(ctx, self.chinese_font.as_ref());
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            theme::install_fonts_with_os_fallback(ctx, self.chinese_font.as_ref(), self.os_font_candidates.clone());
            #[cfg(target_arch = "wasm32")]
            if let Some(fetcher) = self.font_fetcher.clone() {
                theme::install_fonts_with_served(
                    ctx,
                    self.chinese_font.as_ref(),
                    lightcraft_engine::CRAFT_FONTS,
                    lightcraft_engine::SERVED_FONTS,
                    Some(fetcher),
                );
            } else {
                theme::install_fonts_with_chinese(ctx, self.chinese_font.as_ref());
            }
        }
    }

    /// Install/refresh fonts once and watch the device and availability caches. Setup, not input.
    pub(super) fn ensure_fonts(&mut self, ctx: &egui::Context) {
        if !self.styled {
            self.install_ui_fonts(ctx);
            theme::apply(ctx);
            Self::drop_legacy_panel_state(ctx);
            // File → Add from Device lists cards scanned in the background: show hot-plugs
            let repaint = ctx.clone();
            lightcraft_engine::devices::on_change(move || repaint.request_repaint());
            // Task starts, cancellations and completions wake the main window even if it is idle.
            let repaint = ctx.clone();
            self.session.activity.set_wake(move || repaint.request_repaint_of(egui::ViewportId::ROOT));
            // "is the original there?" (grid, Info panel, Missing Photos) answers from a cache a
            // worker fills: a sleeping NAS or a dropped share never stalls a frame
            let repaint = ctx.clone();
            self.session.media.availability.run_in_background(std::sync::Arc::new(move || repaint.request_repaint()));
            // …which gives way to the file work of an import, a scan, a Synchronize Folder and the Local view's
            // listings: one share, one stream of reads. The task guards decide, so a task that ends, fails or
            // panics lets go; a listing hung on a dead mount holds the sweep back until it returns.
            self.session.media.availability.sweep_yields_to(crate::clock::sweep_gives_way(self.session.activity.clone(), ctx));
            let repaint = ctx.clone();
            self.session.media.smart_availability.run_in_background(std::sync::Arc::new(move || repaint.request_repaint()));
            self.styled = true;
            self.font_language = self.ui.language;
        } else if self.font_language != self.ui.language {
            // Shared Han characters take the active language's forms (Japanese faces for 日本語,
            // the Simplified Chinese face for 简体中文): rebuild the fallback order.
            self.install_ui_fonts(ctx);
            self.font_language = self.ui.language;
        } else {
            self.fonts_ready = true;
        }
        // First run ever, or a fresh version: the tour, or What's New. Never headless —
        // snapshots and scripted runs hold session-local state and must not gain a modal.
        // Every frame until it shows: another dialog open on the first frame (a delivered file)
        // keeps its place, and so does the blocking library window (the launch chooser or a
        // library error — it is not in `ui.dialog`). The startup dialog opens once that window
        // closes or is dismissed. Choosing it here is only dueing it: the version is recorded
        // when the dialog is actually presented (`dialogs::show`), so a host that runs `logic`
        // and quits before a visible frame does not burn the tour.
        if self.ui.dialog.is_none()
            && self.library_problem.as_ref().is_none_or(|p| p.dismissed)
            && let Some(dialog) = startup::open_at_startup(self.ui.seen_version.as_deref(), self.headless_host)
        {
            self.ui.dialog = Some(dialog);
            // a drop queued on this same frame (a delivered file, a host drop on the first pass)
            // arrived before the dialog did: mark it, so it waits behind the dialog and imports
            // once it closes instead of taking the close-the-dialog refusal on the first UI pass
            self.defer_dropped_files();
        }
    }

    /// 0.36 stored each `PanelState` under the panel's exact `Id`; 0.37 stores it under
    /// `parent_ui.scope_id().with_salt(id_salt)`, so the old entries are unreachable and the
    /// panels reset once by simply not finding them. Remove the old keys anyway so egui memory
    /// does not retain dead entries (no document, workspace JSON, catalog or XMP data is
    /// migrated; nothing above a user's photo edits depends on them).
    fn drop_legacy_panel_state(ctx: &egui::Context) {
        for salt in ["top_bar", "bottom_bar", "tool_strip", "library-problem-banner"] {
            ctx.data_mut(|d| d.remove::<egui::containers::panel::PanelState>(egui::Id::unique(salt)));
        }
    }

    /// Tell the host what should keep the machine awake (`services.keep_awake`), when that changes. While a job
    /// holds, a repaint is asked for every second so its end is noticed (and the hold released) even when nothing
    /// else is drawn. A reason the host could not take is not counted as told: it is asked again on a later pass, no
    /// sooner than [`AWAKE_RETRY`] after the failure (a new reason is asked for at once). Once the app is shutting
    /// down the hold is gone for good ([`LightcraftApp::release_keep_awake`]).
    pub(super) fn sync_keep_awake(&mut self, ctx: &egui::Context) {
        if lightcraft_engine::gpu::shutting_down() {
            return;
        }
        let now = self.tick_now();
        let Some(keep_awake) = self.services.keep_awake.as_mut() else { return };
        let reason = self.session.activity.wake_reason();
        if reason.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        if reason == self.awake_told {
            self.awake_failed = None;
            return;
        }
        if let Some((at, failed)) = &self.awake_failed
            && reason.as_ref() == Some(failed)
            && (0.0..AWAKE_RETRY).contains(&(now - at))
        {
            return;
        }
        if keep_awake(reason.as_deref()) {
            self.awake_told = reason;
            self.awake_failed = None;
        } else {
            self.awake_failed = reason.map(|r| (now, r));
        }
    }

    /// Let go of the hold the host was told about, if any (quitting).
    pub(super) fn release_keep_awake(&mut self) {
        if let Some(keep_awake) = self.services.keep_awake.as_mut()
            && self.awake_told.take().is_some()
        {
            keep_awake(None);
        }
    }

    /// Queues and timers. Each consumed queue is drained once per call; time-gated work uses the
    /// monotonic app clock, so a hidden `run_logic` keeps it advancing and a second layout pass is
    /// a no-op rather than a duplicate.
    pub(super) fn logic_background(&mut self, ctx: &egui::Context) {
        self.background_prep(ctx);
        self.sync_keep_awake(ctx);
        panels::notices::logic(self, ctx);
        // closing the window (or Quit) with changes only in memory: retry, else ask first
        if ctx.input(|i| i.viewport().close_requested()) && !self.may_close_after_saving_edits(ctx) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let now = self.tick_now();
        // Commands can arrive before the first task poll. They must write to this host's context.
        self.tasks.repaint = Some(ctx.clone());
        self.drain_control(ctx);
        // a panel shown since Hide All Panels drops its snapshot (commands do it as they run)
        self.ui.forget_hidden_panels_once_shown();
        self.apply_settings(ctx);
        if self.queued_input_needs_repaint() {
            ctx.request_repaint();
        }
        self.ui.scope_region = self.ui.scope_region.for_session(&self.session);
        if self.ui.fullscreen || !panels::scopes::area_available(self) {
            self.ui.scope_region.selecting = false;
        }
        self.renderer.measure_scopes = panels::scopes::drawn(self);
        self.renderer.measure_lab = self.ui.histogram && self.ui.histogram_mode == crate::state::HistogramMode::Lab;
        self.renderer.scope_region = self.ui.scope_region;
        // Alt may have changed since the last frame: the renders collected now are judged against what it wants now
        let alt = ctx.input(|i| i.modifiers.alt);
        self.renderer.want_preview_states(panels::detail::active_previews_saturated_grading(self, alt));
        self.renderer.poll(ctx, &mut self.session);
        self.expire_full_sources(ctx);
        merge::poll(self, ctx);
        crate::camera_import::poll(self, ctx);
        import::poll_scan(self, ctx);
        sync::poll(self, ctx);
        sync::poll_run(self, ctx);
        trash_run::poll(self, ctx);
        panels::notices::poll_trash_quit(self);
        // Import commits batches and must not run twice in one host frame. The first layout pass
        // and a hidden logic tick both report pass index 0; a second pass reports 1. A wall-clock
        // gate cannot express that (a slow discarded first pass would re-run it).
        if import_tick_allowed(ctx) {
            import::tick(self, ctx);
        }
        panels::library_problem::import_waiting(self, ctx);
        #[cfg(not(target_arch = "wasm32"))]
        crate::immich::tick(self, ctx);
        lightroom_import::tick(self, ctx);
        recheck::tick(self);
        tasks::poll(self, ctx);
        // Apply the previous lens lookup batch before scheduling the next one.
        crate::lens_db::tick(self);
        updates_ui::tick(self, ctx);
        self.tick_preview_builds(ctx);
        self.save_status(ctx);
        self.ai_mask_detail(ctx, now);
        self.place_names_outcome(ctx);
        panels::detail::settle_wheel_edit(self, ctx);
        self.slideshow_tick(ctx, now);
        panels::denoise::pump_background(self, ctx, now);
        self.prep_index_wake(ctx, now);
        panels::aidefringe::pump_background(self, ctx, now);
        panels::faces::pump_background(self, ctx, now);
        panels::locations::pump(self, ctx, now);
        focus_scan::pump(self, ctx, now);
        // auto import: list the watched folder every few seconds (on a worker thread: it may be on
        // a network share), then import what's new like any import (also on a worker thread)
        // a folder that couldn't be read stops being one once another is watched (or none)
        if self.ui.auto_import_error.as_ref().is_some_and(|(f, _)| self.session.import_defaults.auto_folder.as_ref() != Some(f)) {
            self.ui.auto_import_error = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(folder) = self.session.import_defaults.auto_folder.clone() {
            const LABEL: &str = "Auto Import";
            if now - self.ui.auto_import_at >= 3.0
                && !import::running(self)
                && self.sync.is_none()
                && self.sync_run.is_none()
                && !sync::scanning_for_request(self)
                && self.lightroom.is_none()
                // the other import path commits through the engine: do not overlap undo windows
                && self.session.immich_import.as_ref().is_none_or(|j| j.finished.is_some())
                && !self.tasks.is_running(LABEL)
            {
                self.ui.auto_import_at = now;
                let listed = folder.clone();
                let work = move || lightcraft_engine::cmd::library::list_auto_import_folder(&listed);
                let done = move |app: &mut LightcraftApp, _ctx: &egui::Context, listing: Result<Vec<(String, u64)>, String>| {
                    // the watched folder changed while this one was listed: its result is for nothing on screen
                    if app.session.import_defaults.auto_folder.as_ref() != Some(&folder) {
                        return;
                    }
                    let mut listing = match listing {
                        Ok(l) => {
                            if app.ui.auto_import_error.as_ref().is_some_and(|(f, _)| *f == folder) {
                                app.ui.auto_import_error = None;
                                log::info!("auto import: the watched folder can be read again: {folder}");
                            }
                            l
                        }
                        // removed, renamed, unmounted or not allowed: said once, not every few seconds
                        Err(e) => {
                            let error = Some((folder, e));
                            if app.ui.auto_import_error != error {
                                if let Some((_, e)) = &error {
                                    log::warn!("auto import: can't read the watched folder {e}");
                                }
                                app.ui.auto_import_error = error;
                            }
                            return;
                        }
                    };
                    // an import, a scan (a finished Local browse replaces `app.import`), a Synchronize Folder (its scan,
                    // the dialog's or a control request's, or its run), a Lightroom migration or an Immich import that
                    // started while the folder was listed: scanning now would mark the new files as tried without
                    // importing them; the next listing picks them up
                    let synchronizing = app.sync.is_some() || app.sync_run.is_some() || sync::scanning_for_request(app);
                    let downloading = app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none());
                    if import::running(app) || synchronizing || app.lightroom.is_some() || downloading {
                        return;
                    }
                    app.auto_import_retries.filter(&mut listing, &app.session, app.tick_now());
                    let p = serde_json::json!({"listing": listing, "start": false});
                    let Ok(r) = app.session.execute("library.autoImportScan", &p) else { return };
                    let Some(mut params) = r.get("import").cloned().filter(|_| app.import.is_none()) else { return };
                    let paths: Vec<String> =
                        params["paths"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
                    if let Some(o) = params.as_object_mut() {
                        o.remove("paths");
                    }
                    let undo0 = app.session.undo.len();
                    app.import = Some(import::ImportTask::new(paths, params, undo0, false).auto());
                };
                // listed every few seconds: quiet, no row in the activity stack
                if let Err(e) = tasks::spawn(self, LABEL, None, work, done) {
                    log::warn!("{e}");
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(3));
        }
        // Preferences → XMP sidecars → "Re-read sidecars changed by other apps": list the .xmp files of the photos'
        // folders every few seconds (on a worker thread: they may be on a network share); the engine waits until a
        // file has held still and re-reads its photos (issue #3175)
        #[cfg(not(target_arch = "wasm32"))]
        if self.session.xmp.reread_changed {
            const LABEL: &str = "Sidecar Scan";
            const READ: &str = "Sidecar Read";
            use lightcraft_engine::cmd::xmp::{ReadFiles, read_probe};
            use lightcraft_engine::sidecar::watch::SidecarScan;
            // as Auto Import: not while something else is changing the library
            let busy = |app: &LightcraftApp| {
                import::running(app)
                    || app.sync.is_some()
                    || app.sync_run.is_some()
                    || sync::scanning_for_request(app)
                    || app.lightroom.is_some()
                    || app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none())
            };
            if now - self.ui.sidecar_scan_at >= 3.0 && !busy(self) && !self.tasks.is_running(LABEL) && !self.tasks.is_running(READ) {
                self.ui.sidecar_scan_at = now;
                let folders = self.session.sidecar_watch_folders();
                let generation = self.session.library_generation();
                let watch = self.session.sidecar_watch_generation();
                let work = move || lightcraft_engine::sidecar::watch::list_sidecars(&folders);
                // another library was opened meanwhile (those are not its sidecars), or the watch started over (the
                // setting toggled: LightCraft's writes since are not in the listing, and priming with it would read them
                // back as another app's change). Nor does a scan commit its undo step while an import or a folder sync is
                // changing the library. A scan dropped here is found again by the next one.
                let stale = move |app: &LightcraftApp| {
                    app.session.library_generation() != generation || app.session.sidecar_watch_generation() != watch || busy(app)
                };
                let commit = |app: &mut LightcraftApp, ctx: &egui::Context, scan: SidecarScan, files: Vec<ReadFiles>| {
                    let Ok(r) = app.session.execute_fn("library.sidecarScan", |s| s.finish_sidecar_scan(scan, files)) else { return };
                    let count = |k: &str| r[k].as_array().map_or(0, Vec::len);
                    let (updated, skipped) = (count("updated"), count("skipped"));
                    let mut notes = Vec::new();
                    if updated > 0 {
                        notes.push(crate::i18n::tr_format!("Updated {} photo{} from XMP sidecars", updated, crate::i18n::plural_s(updated)));
                    }
                    if skipped > 0 {
                        notes.push(crate::i18n::tr_format!(
                            "Skipped {} photo{} whose own XMP sidecar write is still waiting",
                            skipped,
                            crate::i18n::plural_s(skipped)
                        ));
                    }
                    if !notes.is_empty() {
                        app.toast(ctx, notes.join(". "));
                    }
                };
                let done = move |app: &mut LightcraftApp, ctx: &egui::Context, listing: Vec<(String, u64, u64)>| {
                    if stale(app) {
                        return;
                    }
                    let at = app.tick_now();
                    let Ok(scan) = app.session.plan_sidecar_scan(&listing, at) else { return };
                    if scan.is_empty() {
                        return commit(app, ctx, scan, Vec::new());
                    }
                    // the photos' files are read on a worker too: an original is read in full
                    let probe = read_probe(&app.session);
                    let work = move || {
                        let files = scan.read_files(probe.as_ref());
                        (scan, files)
                    };
                    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, (scan, files): (SidecarScan, Vec<ReadFiles>)| {
                        if !stale(app) {
                            commit(app, ctx, scan, files);
                        }
                    };
                    if let Err(e) = tasks::spawn(app, READ, None, work, done) {
                        log::warn!("{e}");
                    }
                };
                if let Err(e) = tasks::spawn(self, LABEL, None, work, done) {
                    log::warn!("{e}");
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(3));
        }
        // automatic XMP writes that failed (a network share offline): tried again every few seconds once their files
        // are reachable, and said once when they start waiting and once when they're written
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.session.unsaved_sidecars() > 0 {
                if now - self.ui.sidecar_retry_at >= 10.0 {
                    self.ui.sidecar_retry_at = now;
                    self.session.retry_unsaved_sidecars();
                }
                ctx.request_repaint_after(std::time::Duration::from_secs(10));
            }
            let waiting = self.session.unsaved_sidecars();
            let library = self.session.library_generation();
            let was_waiting = self.ui.sidecars_waiting_in == Some(library);
            if waiting > 0 && !was_waiting {
                self.toast_for(
                    ctx,
                    crate::i18n::tr_format!(
                        "The XMP sidecars of {n} photos couldn't be written (is their folder offline?). LightCraft keeps trying.",
                        n = waiting
                    ),
                    8.0,
                );
            } else if waiting == 0 && was_waiting {
                self.toast(ctx, crate::i18n::tr("Wrote the XMP sidecars that were waiting"));
            }
            self.ui.sidecars_waiting_in = (waiting > 0).then_some(library);
        }
        // Settings → Import: open the import review when a camera or card is connected
        #[cfg(not(target_arch = "wasm32"))]
        if self.session.import_defaults.show_on_card {
            if let Some(now) = lightcraft_engine::devices::devices_scanned() {
                import::cards_seen(self, now);
            }
            ctx.request_repaint_after(lightcraft_engine::devices::MAX_AGE);
        } else {
            self.ui.known_cards = None;
        }
        // the sidebar starts the checks of the library's files; another library opened drops them, sidebar or not
        self.caches.drop_other_library_check(self.session.library_generation(), &self.session.media.availability);
        // (a check that has started gathers its files to the end, sidebar or not)
        if self.caches.step_file_list(&self.session.catalog, &self.session.media.availability) {
            ctx.request_repaint();
        }
        self.session.persist_if_dirty();
        self.expire_gestures();
        #[cfg(not(target_arch = "wasm32"))]
        self.reclaim_cold_caches_when_hidden(ctx);
        self.collect_screenshots(ctx);
        self.issue_screenshots(ctx);
        self.request_paint_while_hidden(ctx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn reclaim_cold_caches_when_hidden(&mut self, ctx: &egui::Context) {
        use lightcraft_catalog::PhotoId;

        if self.headless_host {
            return;
        }
        match ctx.input(|i| i.viewport().visible()) {
            Some(false) if !self.reclaimed_while_hidden => self.reclaimed_while_hidden = true,
            Some(true) => {
                self.reclaimed_while_hidden = false;
                return;
            }
            Some(false) => return,
            // A restored window. Windows never reports occlusion, so it reads
            // `minimized: Some(false)` with `occluded: None`, which `visible()` calls unknown.
            // Headless input (`minimized: None`) stays unknown and does not rearm.
            None => {
                if ctx.input(|i| i.viewport().minimized) == Some(false) {
                    self.reclaimed_while_hidden = false;
                }
                return;
            }
        }

        let mut keep: std::collections::HashSet<_> = self.renderer.thumbnail_photos_in_use().collect();
        keep.extend(self.session.active());
        keep.extend(self.session.interaction.as_ref().map(|edit| edit.photo));
        match self.ui.view {
            state::ViewMode::Compare => {
                if let Some((a, b)) = self.ui.compare {
                    keep.extend([PhotoId(a), PhotoId(b)]);
                }
            }
            state::ViewMode::Reference => keep.extend(self.ui.reference.map(PhotoId)),
            state::ViewMode::Survey => keep.extend(crate::panels::compare::survey_photos(self)),
            _ => {}
        }
        keep.extend(crate::panels::second::photos_in_use(self));
        self.session.media.release_cold_sources(|id| keep.contains(&id));
        self.renderer.release_unused_thumbnail_textures(|id| keep.contains(id));
        lightcraft_engine::memory::release();
    }

    /// While hidden, queued captures and an injected gesture step need a real UI pass; a pending
    /// screenshot command paints by itself once issued.
    fn request_paint_while_hidden(&self, ctx: &egui::Context) {
        // `logic` runs per layout pass; one command per host frame is enough.
        if ctx.current_pass_index() != 0 {
            return;
        }
        // `ViewportInfo::visible()`: minimized or fully occluded is `Some(false)`; `None`
        // (headless, `RawInput::default()`) is normal and must not be treated as hidden.
        let hidden = ctx.input(|i| i.viewport().visible() == Some(false));
        if hidden && self.needs_ui_pass_while_hidden() {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        }
    }

    /// A hidden window needs a real UI pass for queued/settling captures, for control gestures
    /// that still have to resolve or deliver, and for an injected synthetic step. So does a
    /// command run since the last pass while originals are in demand: only a pass can drop that
    /// demand and let them expire. An already issued screenshot has its own compositor-driven
    /// paint and must not request another `RequestPaintWhileHidden`; its fallback and timeout
    /// keep running from `logic`.
    pub(crate) fn needs_ui_pass_while_hidden(&self) -> bool {
        !self.pending_gestures.is_empty()
            || self.pointer_cleanup
            || self.pending_screenshots.iter().any(|shot| shot.sent_at_ms.is_none())
            || !self.synthetic.is_empty()
            || self.synthetic_in_flight
            || (self.full_demand_stale && self.session.media.has_full_demand())
    }

    /// Queued synthetic input, including a queued pointer cancellation that is not part of
    /// `synthetic`, needs the next visible frame even when an earlier stall left the synthetic
    /// queue empty.
    pub(crate) fn queued_input_needs_repaint(&self) -> bool {
        !self.synthetic.is_empty() || !self.after_folder_shortcut.is_empty() || self.pointer_cleanup
    }

    /// Input, layout and setup for a known UI phase: at most once per host frame, and never from a
    /// hidden logic tick. `current_pass_index() == 0` is the first pass of this `run_ui`; a second
    /// pass has empty events.
    pub(super) fn ui_pass(&mut self, ctx: &egui::Context) {
        if ctx.current_pass_index() != 0 {
            return;
        }
        self.folder_shortcut_prefix_len = None;
        // A prompt owns the keyboard and focus. A notice may have been added by this frame's logic
        // after `raw_input_hook`; capture its Tab/Enter/Space/Escape and drop everything else
        // before any panel, focused control or shortcut reads the input. A new prompt gets a
        // shielding pass whose background is not drawn at all (see `draw_window`).
        let batch_in_flight = self.synthetic_in_flight;
        if panels::notices::prepare_ui_pass(self, ctx) {
            self.cancel_gestures_for_barrier(batch_in_flight, "a modal prompt appeared");
        }
        panels::library_problem::prepare_ui_pass(self, ctx, batch_in_flight);
        panels::detail::end_crop_gesture_off_loupe(self);
        let now = self.tick_now();
        // the last pass's time is fine here: this is a UI phase, not a hidden tick
        let t = ctx.input(|i| i.time);
        let dt = t - self.last_time;
        if dt > 0.0 {
            self.perf.fps = self.perf.fps * 0.9 + (1.0 / dt).min(240.0) * 0.1;
        }
        self.last_time = t;
        panels::denoise::pump_ui_input(self, ctx, now);
        panels::faces::pump_ui_input(self, ctx, now);
        self.pace_previews(ctx);
        // A prompt or the blocking library window owns the library too: files dropped while either
        // is up wait in the queue and are imported on the first UI pass after it goes away, never
        // behind it. With no library open the window's `hold_dropped` path still takes the photos
        // once its own dialog and asynchronous library picker are gone, so `blocks_file_drops`
        // only holds them back until then. Mark those drops: once the barrier opens they may find
        // a dialog, Lightroom import or import that the library's own open started still running.
        if panels::notices::blocks_input(self) || panels::library_problem::blocks_file_drops(self) {
            self.defer_dropped_files();
        } else {
            self.import_dropped_files(ctx);
        }
        self.check_external_editor(ctx);
        theme::refresh_window_on_first_focus(ctx);
        // Alt (Option on macOS) while a slider is dragged shows its temporary preview
        self.ui.alt_held = ctx.input(|i| i.modifiers.alt);
        // Recent-library checks and launch-list keys read focus/time/keys: they belong to the UI
        // phase, not the hidden-capable `logic` tick (plan §4.5 / migration input contract).
        panels::library_problem::logic(self, ctx);
        if self.fonts_ready && !updates_ui::blocks_input(self) {
            shortcuts::handle(self, ctx);
        }
        // the side buttons' presses are for this pass's shortcuts only: a second pass in the frame must not step again
        self.side_button_presses.clear();
        panels::edit::color_frame_begin(self, ctx);
        panels::edit::curve_frame_begin(self);
    }

    /// Lights Out: veil everything but the photo (the loupe's image, or the grid / Compare /
    /// Survey area) in black. Painted above the panels, below dialogs and notices.
    fn lights_out(&self, ctx: &egui::Context) {
        let a = self.ui.lights_out.veil();
        if a <= 0.0 {
            return;
        }
        let screen = ctx.content_rect();
        let keep = if self.ui.view == state::ViewMode::Detail { self.image_rect.or(self.canvas_rect) } else { self.canvas_rect };
        let veil = crate::theme::Tokens::get(ctx).shade((a.clamp(0.0, 1.0) * 255.0).round() as u8);
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::unique("lights-out")));
        let k = keep.unwrap_or(egui::Rect::NOTHING).intersect(screen);
        if !k.is_positive() {
            p.rect_filled(screen, 0.0, veil);
            return;
        }
        // four bands around the photo
        use egui::{Rect, pos2};
        p.rect_filled(Rect::from_min_max(screen.min, pos2(screen.right(), k.top())), 0.0, veil);
        p.rect_filled(Rect::from_min_max(pos2(screen.left(), k.bottom()), screen.max), 0.0, veil);
        p.rect_filled(Rect::from_min_max(pos2(screen.left(), k.top()), pos2(k.left(), k.bottom())), 0.0, veil);
        p.rect_filled(Rect::from_min_max(pos2(k.right(), k.top()), pos2(screen.right(), k.bottom())), 0.0, veil);
    }

    /// Once per library opened (at launch too): name it in the window title, so nobody edits in
    /// the wrong one, and put it first in File ▸ Open Recent Library.
    pub(crate) fn library_changed(&mut self, ctx: &egui::Context) {
        let generation = self.session.library_generation();
        if self.shown_library == Some(generation) {
            return;
        }
        // (the first library shown takes the place of none: nothing was searching another one)
        if self.shown_library.is_some() {
            crate::find_similar::library_changed(self);
            // the aspect ratios picked per photo are of the other library's photos, which share ids with these
            self.ui.crop_aspect_picked.clear();
            // The control queue may have already set an area on the new library.
            self.ui.scope_region = self.ui.scope_region.for_session(&self.session);
            self.renderer.scope_region = self.ui.scope_region;
            self.ui.second_follow = crate::state::SecondFollow::Normal;
            self.ui.second_compare = None;
            self.cancel_stale_second_photo(generation);
        }
        self.shown_library = Some(generation);
        // an edit still recorded names photos of the library that was left (their ids are local to
        // it): it is dropped, never run against this one
        drop(crate::text_field::take_all(ctx));
        self.edit_saves_refused.1.clear();
        if let Some(l) = self.session.library.as_ref().filter(|l| l.on_disk) {
            let path = l.dir.to_string_lossy().into_owned();
            panels::settings::remember_library(&mut self.ui.settings.recent_libraries, &path);
            // it is open: whatever an earlier check said about it is over
            self.recent_checks.opened(&path);
            // when, for the launch window (issue #1290); only the listed libraries keep a time
            let settings = &mut self.ui.settings;
            settings.recent_opened.insert(path, (self.session.clock)());
            settings.recent_opened.retain(|p, _| settings.recent_libraries.contains(p));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(self.window_title()));
    }

    /// "LightCraft — <library name>" (just the channel's name for a library that isn't saved).
    pub fn window_title(&self) -> String {
        crate::channel::window_title(panels::settings::open_library_name(self).as_deref())
    }

    /// The browser page's title: "<file name>[ •] — LightCraft" for the active photo (• while
    /// `unsaved`: changes not yet written to storage), else the window title. The web build has no
    /// window for `ViewportCommand::Title`; a host embedding it reads this title to tell which
    /// document a drop opened and whether it is saved (issue #2397).
    pub fn page_title(&self, unsaved: bool) -> String {
        let dot = if unsaved { " •" } else { "" };
        match self.session.active().and_then(|id| self.session.catalog.photo(id)) {
            Some(p) => format!("{}{dot} — {}", p.file_name, crate::channel::name()),
            None => format!("{}{dot}", self.window_title()),
        }
    }

    /// A completed, nondiscarded pass is a settled frame; a discarded pass threw its widgets away
    /// and must not advance the geometry generation a capture binds to.
    pub(crate) fn finish_ui_pass(&mut self, ctx: &egui::Context) {
        // Any pass consumed the injected batch; a discarded pass still read its events and the
        // next pass has none. Only a nondiscarded pass, however, is a settled frame a capture may
        // bind to and a control gesture may resolve against.
        self.synthetic_in_flight = false;
        if ctx.will_discard() {
            self.next_widgets.clear();
            self.next_widget_hits.clear();
            return;
        }
        let mut body = self.presentation_snapshot(ctx);
        body.gestures.pastes = None; // legacy direct body completion retains its existing command sink
        self.apply_ui_completion(ctx, body);
    }

    pub(super) fn presentation_snapshot(&mut self, ctx: &egui::Context) -> Snapshot {
        // The host applies completions on its next tick, even if the disappearing field was
        // the only thing that needed another frame.
        if crate::text_field::has_left_behind(ctx) {
            ctx.request_repaint();
        }
        Snapshot {
            widgets: std::mem::take(&mut self.next_widgets),
            hits: std::mem::take(&mut self.next_widget_hits),
            image: self.image_rect,
            ui_time: ctx.input(|i| i.time),
            hidden: ctx.input(|i| i.viewport().visible() == Some(false)),
            viewport: ctx.viewport_id(),
            text_pass: ctx.cumulative_pass_nr(),
            gestures: self.completion_gestures(ctx, self.layout_epoch.wrapping_add(1), self.ui_passes.wrapping_add(1)),
            notice: panels::notices::capture_completion(self),
            library: panels::library_problem::capture_completion(self),
            client_edits: false,
            client_pastes: 0,
        }
    }
    pub(super) fn apply_ui_completion(&mut self, ctx: &egui::Context, body: Snapshot) {
        self.widgets = body.widgets;
        self.widget_hits = body.hits;
        self.image_rect = body.image;
        let left = crate::text_field::take_left_behind(ctx, body.viewport, body.text_pass);
        if !self.text_save_library_changed()
            && let Err(e) = self.run_saves(ctx, left)
        {
            self.toast_error(ctx, e);
        }
        if self.edit_saves_refused.0 < body.text_pass && !crate::text_field::any_unfinished(ctx, body.viewport) {
            self.edit_saves_refused.1.clear();
        }
        // a frame without the loupe (grid, Compare, Survey, slideshow…) ends the loupe's step timing
        self.loupe_timing.end_frame(body.ui_time);
        // Age thumbnail requests once the host accepts a drawn frame. Hidden logic ticks do not age them.
        self.renderer.frame_drawn();
        panels::notices::apply_completion(self, body.notice);
        panels::library_problem::apply_completion(self, body.library);
        self.client_pastes_asked = self.client_pastes_asked.saturating_add(body.client_pastes);
        self.ui_passes = body.gestures.passes;
        self.layout_epoch = body.gestures.epoch;
        if body.gestures.pastes.is_none() {
            self.resolve_pending_gestures(ctx);
            self.reply_delivered_gestures();
        } else {
            self.resolve_gestures_at(ctx, &body.gestures);
            self.reply_gestures_at(body.gestures.now_ms);
        }
        if self.pointer_cleanup {
            // A canceled press may be discovered by a timeout after the synthetic queue emptied;
            // nothing else may ask for the frame that applies its cancellation.
            ctx.request_repaint();
        }
    }

    /// Save the text edits under way, whether their fields are drawn or not: the window is closing
    /// (or Quit was chosen), before the question about unsaved changes, which they may add to; or a
    /// change is about to move what other boxes were typed for (Remove on a text overlay).
    /// A save the engine refuses is an `Err` with its message, and the caller stops: the fields
    /// still hold their text and record the saves again. Offered again unchanged, once the error
    /// was shown, that text is given up (`Ok`): the person asked to leave twice.
    pub fn save_unfinished_edits(&mut self, ctx: &egui::Context) -> Result<(), String> {
        let saves = crate::text_field::take_all(ctx);
        // (the same text offered again, after the error was shown: the person asked to leave twice;
        // text put right or typed since is a new edit and is saved)
        let refused = std::mem::take(&mut self.edit_saves_refused).1;
        if self.text_save_library_changed() || (!saves.is_empty() && refused == saves) {
            return Ok(());
        }
        let saved = self.run_saves(ctx, saves.clone());
        if saved.is_err() {
            self.edit_saves_refused = (ctx.cumulative_pass_nr(), saves);
        }
        saved
    }

    fn text_save_library_changed(&self) -> bool {
        self.shown_library.is_some_and(|generation| generation != self.session.library_generation())
    }

    /// The one way to the question "may the app close now?", for the window's close button and
    /// the menu bar's Quit alike: the edits under way are saved first (they may be the change the
    /// unsaved-changes question is about), then [`panels::notices::may_close`] asks. A save the
    /// engine refuses keeps the app open with the error shown. `false`: stay open.
    pub fn may_close_after_saving_edits(&mut self, ctx: &egui::Context) -> bool {
        match self.save_unfinished_edits(ctx) {
            Ok(()) => panels::notices::may_close(self),
            Err(e) => {
                panels::notices::quit_refused(self);
                self.toast_error(ctx, e);
                false
            }
        }
    }

    /// [`Self::save_unfinished_edits`] where no frame is at hand: before a library closes (Open
    /// Library, New Library), whose photos the text was typed for.
    pub(crate) fn save_edits_before_library_closes(&mut self) -> Result<(), String> {
        match self.egui_ctx.clone() {
            Some(ctx) => self.save_unfinished_edits(&ctx),
            None => Ok(()),
        }
    }

    /// Run the saves fields declared ([`crate::text_field::Save`]), all of them; the first
    /// refusal's message is the `Err`. A text overlay's save whose list changed while it was
    /// typed in is not run (it would bring back a removed overlay or overwrite another one); that
    /// is an `Err` too, so the person is told the text was not saved.
    fn run_saves(&mut self, ctx: &egui::Context, saves: Vec<crate::text_field::Save>) -> Result<(), String> {
        if saves.is_empty() {
            return Ok(());
        }
        let mut refused = Ok(());
        let total = saves.len();
        let saves: Vec<_> =
            saves.into_iter().filter(|save| save.overlay_texts.as_ref().is_none_or(|texts| *texts == self.session.slide_overlays.texts)).collect();
        let dropped = total - saves.len();
        for save in saves {
            if let Err(e) = self.run(save.command, save.params) {
                refused = refused.and(Err(e));
            }
        }
        if dropped > 0 {
            refused = refused.and(Err(crate::i18n::tr("The text overlay changed while it was being typed in; the text was not saved").to_string()));
        }
        ctx.request_repaint();
        refused
    }

    pub(crate) fn request_view_render(&mut self, slot: crate::render::Slot, job: lightcraft_engine::media::RenderJob, priority: u32) {
        if job.needs_full_source() {
            self.need_full_source(job.photo);
        }
        self.renderer.request(slot, job, priority);
    }

    pub(crate) fn need_full_source(&mut self, photo: lightcraft_catalog::PhotoId) {
        if !self.drawing_offscreen {
            self.session.media.need_full_source(photo);
        }
    }

    pub(super) fn expire_full_sources(&mut self, ctx: &egui::Context) {
        let now = std::time::Duration::try_from_secs_f64(self.tick_now()).unwrap_or(std::time::Duration::MAX);
        if let Some(delay) = self.session.media.expire_full_sources(now) {
            ctx.request_repaint_after(delay);
        }
    }

    /// Presentation only: the window's panels, dialogs and overlays.
    pub(super) fn draw_window(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let t0 = monotonic_ms();
        panels::notices::begin_draw(self);
        panels::library_problem::begin_draw(self);
        // A command or shortcut drawn before this can create the window after `ui_pass`; catch it
        // here before any panel draws with the still-focused background text field.
        let batch_in_flight = self.synthetic_in_flight;
        panels::library_problem::prepare_ui_pass(self, &ctx, batch_in_flight);
        // A newly shown blocking library window gets the same barrier as a prompt: its first Area
        // layout is non-interactable and hit testing still uses the previous pass, so background
        // panels (and a focused text field) must not draw in that pass.
        if panels::library_problem::shield_pass(self, &ctx) {
            #[cfg(test)]
            self.library_passes.push(panels::library_problem::LibraryPass::Shield);
            panels::library_problem::show(self, &ctx, false);
            (self.next_widgets, self.next_widget_hits) = widgets::take_registries(&ctx);
            ctx.request_discard("library problem: shield the window's creation frame");
            self.end_frame(&ctx, t0);
            return;
        }
        // A newly shown prompt gets one pass with no background. egui's first Area layout is
        // non-interactable and its hit test uses the previous pass, so drawing panels here would
        // let a pointer press/release in the prompt's creation frame act underneath it. `ui()` then
        // reruns this pass with empty raw input, where the settled prompt and the full window draw
        // together. This is a state/input-routing barrier, not a wholesale input disable: once
        // settled, raw pointer input still reaches the prompt backdrop (a no-op) or its buttons.
        if panels::notices::shield_pass(self, &ctx) {
            panels::notices::show(self, &ctx);
            (self.next_widgets, self.next_widget_hits) = widgets::take_registries(&ctx);
            ctx.request_discard("notice: shield the prompt's creation frame");
            self.end_frame(&ctx, t0);
            return;
        }
        #[cfg(test)]
        self.library_passes.push(panels::library_problem::LibraryPass::Background);
        // Disable a separate background UI for About and Save Effect; their SDK dialogs mount on the enabled root.
        let mut about_background;
        let background = if matches!(self.ui.dialog, Some(crate::state::Dialog::About | crate::state::Dialog::SaveEffect { .. })) {
            about_background = ui.new_child(egui::UiBuilder::new().id_salt("about-background").max_rect(ui.max_rect()));
            &mut about_background
        } else {
            &mut *ui
        };
        panels::dialogs::prepare(self, background);
        // Freeze this frame's notice barrier before `notices::show` can dismiss a prompt: the same
        // click or key must never be acted on again by the dialog drawn after it.
        let notice_blocks = panels::notices::blocks_input(self);
        self.end_drags(&ctx);
        // what the panels below read to refuse a right-click's menu while photos are carried
        widgets::set_carrying(&ctx, self.ui.dragging_photos.is_some() && ctx.input(|i| i.pointer.primary_down()));
        if std::mem::take(&mut self.ui.quit) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.library_changed(&ctx);
        // (a tool panel opened some other way still remembers the panel it took the place of)
        self.ui.note_right();
        self.ui.second_hover = None;
        // panels set it again this frame while the pointer rests on a preset or profile
        self.hover_preview = None;
        // (and the mask pin or component row under the pointer: the overlay shows that mask)
        self.ui.mask_hover_prev = self.ui.mask_hover.take();
        self.end_stale_mask_preview();
        if self.ui.fullscreen {
            // Capture pointer, scroll/wheel, pinch and touch activity before panels::detail::show
            // can consume and zero `smooth_scroll_delta` during gesture navigation (#5532).
            let pointer_active = Self::fullscreen_pointer_active(&ctx);
            // full-screen preview: the photo alone on the theme's photo shade, or on the chosen loupe
            // background (a slideshow composes its own slides on the photo shade)
            let fixed = if self.ui.slideshow.is_some() { None } else { self.ui.settings.loupe_background.color() };
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(fixed.unwrap_or_else(|| crate::theme::Tokens::get(&ctx).photo_shade)))
                .show(background, |ui| if self.ui.slideshow.is_some() { panels::slideshow::show(self, ui) } else { panels::detail::show(self, ui) });
            panels::second::show(self, &ctx);
            updates_ui::show(self, &ctx);
            panels::dialogs::show_root(self, ui, notice_blocks);
            panels::library_problem::show(self, &ctx, notice_blocks);
            // (the prompt last, above every other modal of the pass)
            if notice_blocks {
                panels::notices::restore_prompt_pointer(self, &ctx);
            }
            panels::notices::show(self, &ctx);
            if notice_blocks {
                panels::notices::hide_background_pointer(&ctx);
            }
            crate::library_open::show(self, &ctx);
            panels::toast(self, &ctx);
            drop_overlay::show(self, &ctx);
            if notice_blocks {
                // Keep the real press/release state for the next pass: an ordinary click spans
                // host frames, and resetting it above must only hide it from this pass's dialogs.
                panels::notices::restore_prompt_pointer(self, &ctx);
            }
            self.repaint_on_mask_hover_change(&ctx);
            self.update_fullscreen_cursor(&ctx, notice_blocks, pointer_active);
            (self.next_widgets, self.next_widget_hits) = widgets::take_registries(&ctx);
            // the docking pass, which says so otherwise, doesn't run: no map is drawn, clear its
            // state and stop fetching its tiles
            self.mini_map = None;
            panels::map::tiles::end_frame(&self.session, &ctx);
            self.end_frame(&ctx, t0);
            return;
        }
        self.fullscreen_cursor.reset();
        // The framework allocates the real title/search bar, tool rail and workspace regions.
        // The saved docking model still owns all panel placement inside that workspace.
        super::shell::show(self, background);
        self.lights_out(&ctx);
        panels::second::show(self, &ctx);
        updates_ui::show(self, &ctx);
        panels::dialogs::show_root(self, ui, notice_blocks);
        panels::library_problem::show(self, &ctx, notice_blocks);
        // The prompt is shown after every other modal of the pass: the framework makes the last modal shown the one
        // that takes the window's hits, and the prompt stands above whatever dialog it covers.
        if notice_blocks {
            panels::notices::restore_prompt_pointer(self, &ctx);
        }
        panels::notices::show(self, &ctx);
        if notice_blocks {
            panels::notices::hide_background_pointer(&ctx);
        }
        export_task::poll(self, &ctx);
        slideshow_export::poll(self, &ctx);
        panels::activity::show(self, &ctx);
        export_task::poll_photos(self, &ctx);
        pick::poll(self, &ctx);
        // (each ends its drag when the button is up, which an offscreen frame's pointer never is)
        if !self.drawing_offscreen {
            panels::grid::drag_feedback(self, &ctx);
            panels::left::album_drag_feedback(self, &ctx);
            panels::left::section_drag_feedback(self, &ctx);
            panels::keyword_list::drag_feedback(self, &ctx);
        }
        crate::library_open::show(self, &ctx);
        panels::toast(self, &ctx);
        drop_overlay::show(self, &ctx);
        // AppKit moves the window on a drag anywhere in the title-bar band unless the window isn't
        // movable: it stops being movable while the pointer is on a bar control or a panel over it
        #[cfg(target_os = "macos")]
        crate::title_bar::sync_movable(&ctx, &mut self.window_movable);
        if notice_blocks {
            // Keep the real press/release state for the next pass: an ordinary click spans host
            // frames, and resetting it above must only hide it from this pass's dialogs.
            panels::notices::restore_prompt_pointer(self, &ctx);
        }
        self.repaint_on_mask_hover_change(&ctx);
        (self.next_widgets, self.next_widget_hits) = widgets::take_registries(&ctx);
        self.text_focus = crate::text_field::typing(&ctx);
        self.end_frame(&ctx, t0);
    }

    /// Whether this frame carries pointer button, scroll/wheel, pinch, or touch activity.
    /// Read before panels run so image-view gestures that zero `smooth_scroll_delta` still count.
    fn fullscreen_pointer_active(ctx: &egui::Context) -> bool {
        ctx.input(|i| {
            i.pointer.any_down()
                || i.pointer.any_pressed()
                || i.pointer.any_released()
                || i.smooth_scroll_delta != egui::Vec2::ZERO
                || (i.zoom_delta() - 1.0).abs() > f32::EPSILON
                || i.translation_delta() != egui::Vec2::ZERO
                || i.multi_touch().is_some()
                || i.raw.events.iter().any(|event| match event {
                    egui::Event::MouseWheel { delta, .. } => (delta.x.is_finite() && delta.x != 0.0) || (delta.y.is_finite() && delta.y != 0.0),
                    egui::Event::Zoom(z) => z.is_finite() && (*z - 1.0).abs() > f32::EPSILON,
                    egui::Event::Touch { .. } | egui::Event::PointerButton { .. } => true,
                    _ => false,
                })
        })
    }

    /// Hide the mouse cursor immediately on entering full-screen preview, reveal it when the
    /// pointer moves, is pressed/scrolled/pinched, or an overlay opens, and auto-hide it again
    /// after brief pointer inactivity (#5532).
    fn update_fullscreen_cursor(&mut self, ctx: &egui::Context, notice_blocks: bool, pointer_active: bool) {
        if self.drawing_offscreen {
            return;
        }
        if !self.ui.fullscreen {
            self.fullscreen_cursor.reset();
            return;
        }
        let now = self.tick_now();
        let (pos, files_hovered) = ctx.input(|i| (i.pointer.latest_pos(), !i.raw.hovered_files.is_empty()));
        let overlay_open = notice_blocks
            || self.ui.dialog.is_some()
            || updates_ui::blocks_input(self)
            || self.library_problem.as_ref().is_some_and(|p| !p.dismissed)
            || self.space_hand.is_some()
            || files_hovered
            || egui::Popup::is_any_open(ctx)
            || craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Any);
        let slideshow_controls = self.ui.slideshow.as_ref().is_some_and(|run| run.controls_until > now);
        let state = &mut self.fullscreen_cursor;
        if !state.active {
            state.active = true;
            state.last_pos = pos;
            state.last_activity = overlay_open.then_some(now);
        } else {
            let moved = pos.is_some() && pos != state.last_pos;
            state.last_pos = pos;
            if moved || pointer_active || overlay_open {
                state.last_activity = Some(now);
            }
        }
        if overlay_open || slideshow_controls {
            return;
        }
        let Some(last_activity) = state.last_activity else {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            return;
        };
        let remaining = FULLSCREEN_CURSOR_IDLE_SECS - (now - last_activity);
        if remaining <= 0.0 {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining.clamp(0.016, FULLSCREEN_CURSOR_IDLE_SECS)));
        }
    }

    /// The pointer moved onto another mask pin or component row, or off them, this frame: the overlay drawn earlier in the
    /// frame still showed the last one (it falls back to it while panels set the new one), so one more frame shows
    /// the new one at once rather than at the next input (CodeRabbit on #2920).
    pub(crate) fn repaint_on_mask_hover_change(&self, ctx: &egui::Context) {
        if self.ui.mask_hover != self.ui.mask_hover_prev {
            ctx.request_repaint();
        }
    }
}

/// Seconds of pointer inactivity before full-screen preview hides the mouse cursor (#5532).
const FULLSCREEN_CURSOR_IDLE_SECS: f64 = 2.0;

/// Pointer inactivity state for auto-hiding the mouse cursor during full-screen preview.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FullscreenCursor {
    active: bool,
    last_pos: Option<egui::Pos2>,
    last_activity: Option<f64>,
}

impl FullscreenCursor {
    fn reset(&mut self) {
        self.active = false;
        self.last_pos = None;
        self.last_activity = None;
    }
}

/// Import commits batches at most once per host frame. The first layout pass and a hidden
/// `run_logic` tick both report pass index 0; a discarded frame's later passes report 1+. A
/// wall-clock gate cannot express that (a slow first pass could re-run it within one frame).
pub(crate) fn import_tick_allowed(ctx: &egui::Context) -> bool {
    ctx.current_pass_index() == 0
}

#[cfg(test)]
mod keep_awake_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::Services;
    use lightcraft_engine::activity::Cancel;

    use super::*;

    /// A context that records every delay it is asked to repaint after.
    fn recording_context() -> (egui::Context, Arc<Mutex<Vec<Duration>>>) {
        let ctx = egui::Context::default();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let sink = asked.clone();
        ctx.set_request_repaint_callback(move |info| sink.lock().unwrap().push(info.delay));
        (ctx, asked)
    }

    fn app_with_keep_awake() -> LightcraftApp {
        let keep_awake: crate::KeepAwakeFn = Box::new(|_| true);
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, keep_awake: Some(keep_awake), ..Default::default() })
    }

    #[test]
    fn a_holding_job_asks_for_a_repaint_within_a_second_and_an_idle_app_asks_for_none() {
        let (ctx, asked) = recording_context();
        let mut app = app_with_keep_awake();
        app.sync_keep_awake(&ctx);
        assert!(asked.lock().unwrap().is_empty(), "nothing runs: no repaint is asked for");

        let _job = app.session.activity.start("export", "Exporting", Cancel::Yes);
        app.sync_keep_awake(&ctx);
        assert_eq!(*asked.lock().unwrap(), [Duration::from_secs(1)], "the end of the job is looked for every second");
    }
}
