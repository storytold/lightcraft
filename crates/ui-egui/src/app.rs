use super::clock::{AppClock, monotonic_ms};
use super::services::Services;
use super::state::{GestureFrame, InjectedDrop, InjectedPress, PendingCropReset, Zoom};
use super::{
    AiModel, Caches, CommandError, ControlRequest, ControlResponse, ERROR_TOAST_SECONDS, ErrorKind, GESTURE_TIMEOUT_MS, LightcraftApp,
    MAX_PENDING_GESTURES, MAX_PENDING_SHOTS, MAX_SHOT_BYTES, MAX_SHOT_TOTAL_BYTES, MAX_TEXTURE_SIDE, PendingGesture, PendingShot, Perf, Receiver,
    SCREEN_PROFILE, SCREENSHOT_FALLBACK_MS, SCREENSHOT_SETTLE_MS, SHOT_FORCE_BUSY_MS, SHOT_SETTLE_FRAMES, SHOT_SETTLE_MS, Sender, Session,
    ShotGeometry, TOAST_SECONDS, UiState, Value, docking, drop_overlay, export_task, focus_scan, frame_rate, headless, i18n, import,
    lightroom_import, menus, merge, panels, pick, recheck, render, shortcuts, slideshow_export, state, sync, tasks, theme, trash_run, updates_ui,
    widgets,
};
use craft::host::target::{Caps, ShellInfo};
use lightcraft_catalog::PhotoId;

mod completion;
mod control;
mod cull_toast;
mod frame;
pub(super) use frame::RefusedTextSaves;
mod input;
mod paste;
mod prefs;
mod screenshot;
mod shell;

pub(crate) use frame::FullscreenCursor;
#[cfg(test)]
pub(crate) use frame::import_tick_allowed;
#[cfg(test)]
pub(crate) use screenshot::shot_ready;
pub(crate) use shell::role_size;

/// How long the Sky fallback notice stays up, in seconds.
const LEGACY_SKY_NOTICE_SECONDS: f64 = 6.0;

/// Installs the framework runtime for a context without a native menu service, such as a headless view.
pub(crate) fn install_runtime(ctx: &egui::Context) -> Result<(), String> {
    install_runtime_for_host(ctx, ShellInfo::default(), false)
}

/// Installs the runtime once per context, with egui's wheel modifiers and the menu service the host provides.
fn install_runtime_for_host(ctx: &egui::Context, mut shell: ShellInfo, native_menu: bool) -> Result<(), String> {
    if !native_menu {
        // macOS can provide a native menu, but this host needs the SDK to draw its in-window titles.
        shell.caps.remove(Caps::NATIVE_MENU_BAR);
    }
    let mut spec = craft::ui::InstallSpec::new(shell, std::sync::Arc::new(craft::window::system::NoWindows));
    ctx.options(|options| {
        spec.wheel.zoom = options.input_options.zoom_modifier;
        spec.wheel.sideways = options.input_options.horizontal_scroll_modifier;
    });
    // ahead of the runtime's own input hook, which takes the keys it routes out of egui's input
    ctx.add_plugin(crate::panels::scroll_focus::FocusWalkKeys);
    ctx.add_plugin(crate::widgets::slider_wheel::SliderWheel);
    match craft::ui::install(ctx, spec) {
        Ok(()) | Err(craft::ui::InstallError::AlreadyInstalled) => Ok(()),
        Err(error) => Err(format!("Cannot install the LightCraft UI runtime: {error}")),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ZoomSource {
    Touch(f64),
    Pinch,
    Wheel,
}

/// The remembered level before the current pinch or wheel movement, even if it was unset.
#[derive(Clone, Copy)]
pub(super) struct DetailZoomGesture {
    photo: lightcraft_catalog::PhotoId,
    before: Option<f32>,
    source: ZoomSource,
    until: f64,
}

impl LightcraftApp {
    fn detail_loupe(&self) -> bool {
        (self.ui.fullscreen || self.ui.view == state::ViewMode::Detail) && self.ui.slideshow.is_none()
    }

    /// Apply a zoom from a magnification control or gesture.
    pub(crate) fn set_manual_zoom(&mut self, zoom: Zoom) {
        self.detail_zoom_gesture = None;
        if self.detail_loupe()
            && let Zoom::Percent(percent) = zoom
        {
            self.last_detail_zoom = Some(percent);
        }
        self.ui.zoom = zoom;
    }

    /// Each percentage is usable immediately if the user stops here. Only reaching Fit
    /// discards the intermediate levels of this gesture. Pan-only updates leave it alone.
    pub(crate) fn navigate_image(&mut self, ctx: &egui::Context, factor: f32, params: Value) {
        let previous = self.detail_zoom_gesture;
        let last = self.last_detail_zoom;
        if self.run("view.navigate", params).is_err() || factor == 1.0 || !self.detail_loupe() {
            return;
        }
        let Some(photo) = self.session.active() else { return };
        let (now, source, wheel_start) = ctx.input(|i| {
            let source = if let Some(touch) = i.multi_touch() {
                ZoomSource::Touch(touch.start_time)
            } else if i.raw.events.iter().any(|e| matches!(e, egui::Event::Zoom(_))) {
                ZoomSource::Pinch
            } else {
                ZoomSource::Wheel
            };
            // The momentum macOS adds after a finger lift also begins with `Start`; it continues that scroll.
            let wheel_start = i.raw.events.iter().any(|e| {
                matches!(e, egui::Event::MouseWheel { phase: egui::TouchPhase::Start, source, .. } if *source != egui::MouseWheelSource::Momentum)
            });
            (i.time, source, wheel_start)
        });
        // A zoom-in without a touch ID establishes a new level even on a quick reversal.
        if !matches!(source, ZoomSource::Touch(_)) && factor > 1.0 {
            return;
        }
        let before = previous
            .filter(|g| g.photo == photo && g.source == source && now < g.until && !(source == ZoomSource::Wheel && wheel_start))
            .map_or(last, |g| g.before);
        if self.ui.zoom == Zoom::Fit {
            self.last_detail_zoom = before;
        } else {
            // Touch start times distinguish finger lifts. Native Zoom events and wheel notches
            // carry no gesture boundary, so allow a pause (fingers resting, or re-gripping
            // the wheel).
            let until = match source {
                ZoomSource::Touch(_) => f64::INFINITY,
                ZoomSource::Pinch | ZoomSource::Wheel => now + 0.75,
            };
            self.detail_zoom_gesture = Some(DetailZoomGesture { photo, before, source, until });
        }
    }

    /// Toggle from the logical zoom state, even while the previous transition is animating.
    pub(crate) fn toggle_zoom(&mut self) {
        self.detail_zoom_gesture = None;
        self.ui.zoom = if self.ui.zoom == Zoom::Fit { Zoom::Percent(self.ui.click_zoom_mode().target(self.last_detail_zoom)) } else { Zoom::Fit };
        self.ui.zoom_anim = true;
    }

    /// Installs the framework runtime before this context's first pass and supplies the shell's
    /// presentation values. It does not replace LightCraft's fonts, commands or saved workspace.
    pub fn install_framework(&self, ctx: &egui::Context) {
        // A host that cannot install the runtime cannot draw the app at all; `assert!` reports it,
        // since the crate denies `expect` and `panic!`.
        let installed = self.try_install_framework(ctx);
        assert!(installed.is_ok(), "LightCraft requires the UI runtime before the first pass: {installed:?}");
    }

    /// A host must not report successful startup with an unsensed SDK shell or About dialog.
    /// Set `native_menu` to the host's choice before the first installation on this context.
    pub fn try_install_framework(&self, ctx: &egui::Context) -> Result<(), String> {
        // On native Wayland the runtime must know to avoid misaligned bitmap cursors under
        // display scaling.
        let shell = ShellInfo::default().backend(self.window_backend);
        install_runtime_for_host(ctx, shell, self.native_menu)?;
        // (before LightCraft's own fonts reach the context in its first pass)
        theme::tell_framework_fonts(ctx);
        completion::install(ctx);
        shell::prepare(self, ctx);
        Ok(())
    }

    /// Build the app with default UI, renderer, cache and control state, and move AI segmentation
    /// to a worker so frames apply results instead of waiting.
    pub fn new(mut session: Session, services: Services) -> Self {
        // AI mask requests run on the model's worker; frames apply their results (never wait)
        session.segmenter.background = true;
        Self {
            session,
            ui: UiState::default(),
            last_detail_zoom: None,
            detail_zoom_gesture: None,
            services,
            renderer: render::Renderer::default(),
            perf: Perf::default(),
            caches: Caches::default(),
            integrated_titlebar: false,
            window_movable: None,
            native_menu: false,
            window_backend: Default::default(),
            native_shortcuts: Default::default(),
            recording_shortcut: None,
            text_focus: false,
            headless_host: false,
            #[cfg(not(target_arch = "wasm32"))]
            reclaimed_while_hidden: false,
            notices: vec![],
            updates_rt: Default::default(),
            auto_import_retries: Default::default(),
            quit_prompt: None,
            notice_input: Default::default(),
            smart_rules_refocus: Default::default(),
            quit_confirmed: false,
            quit_given_up: Default::default(),
            quit_tasks_confirmed: false,
            quit_waiting_for_trash: None,
            quit_closing: false,
            quit_force_trash: false,
            exit_file_work_wait: std::time::Duration::from_secs(60),
            exit_file_work_started: false,
            exit_file_work_unfinished: None,
            quit_warned_of_opens: false,
            egui_ctx: None,
            dock_revealed: None,
            dock_room: None,
            dock_front: None,
            dock_flyout: None,
            dock_focus: None,
            scope_strip: None,
            edit_saves_refused: None,
            text_save_escape: false,
            control_rx: None,
            #[cfg(not(target_arch = "wasm32"))]
            agents: Default::default(),
            pending_screenshots: vec![],
            pending_gestures: vec![],
            layout_epoch: 0,
            screenshot_token: 0,
            shot_bytes: 0,
            shot_geometry_epoch: 0,
            last_shot_geometry: None,
            max_texture_side: MAX_TEXTURE_SIDE,
            clock: AppClock::new(),
            accesskit_language: None,
            selection_seen: (0, 0),
            slideshow_hidden_at: None,
            slideshow_auto_paused: false,
            dropped_files: vec![],
            deferred_dropped_file_count: 0,
            synthetic_in_flight: false,
            synthetic_edits: false,
            synthetic_input_len: 0,
            held_input: Vec::new(),
            after_folder_shortcut: Vec::new(),
            folder_shortcut_prefix_len: None,
            host_clipboard: false,
            client_pastes_asked: 0,
            host_pastes: 0,
            ui_passes: 0,
            #[cfg(test)]
            library_passes: vec![],
            #[cfg(test)]
            prep_ticks: 0,
            shadow: None,
            drawing_offscreen: false,
            full_demand_stale: false,
            shot_lacks_pixels: false,
            fullscreen_cursor: Default::default(),
            drop_cancel_requested: false,
            synthetic: vec![],
            side_button_presses: vec![],
            pointer_cleanup: false,
            drop_hover: vec![],
            drop_pending: vec![],
            copied: None,
            clipboard_photo: None,
            export_size: Default::default(),
            pending_picks: vec![],
            opening_library: None,
            missing: Default::default(),
            synthetic_mods: egui::Modifiers::NONE,
            synthetic_mods_release: false,
            host_mods: egui::Modifiers::NONE,
            styled: false,
            font_language: i18n::Locale::En,
            chinese_font: None,
            #[cfg(not(target_arch = "wasm32"))]
            os_font_candidates: std::sync::Arc::new(craft::ui::fonts::SystemCandidates),
            #[cfg(target_arch = "wasm32")]
            font_fetcher: None,
            fonts_ready: false,
            last_time: 0.0,
            canvas_rect: None,
            image_rect: None,
            after_pane: None,
            grid_scroll: None,
            film_scroll: None,
            film_hover: None,
            map_drawn: Default::default(),
            map_points: Default::default(),
            mini_map: None,
            map_tracks: Default::default(),
            widgets: vec![],
            widget_hits: vec![],
            next_widgets: vec![],
            next_widget_hits: vec![],
            gesture: None,
            crop_owner: None,
            wb_loupe: Default::default(),
            space_hand: None,
            brush_live: None,
            loupe_shown: None,
            loupe_timing: Default::default(),
            prep_synced: false,
            look_ahead: Default::default(),
            region_view: None,
            region_before_view: None,
            size_hold: Default::default(),
            drag_scale: Default::default(),
            window_refused: None,
            region_tiles: Default::default(),
            compare_windows: [None; 2],
            compare_tiles: Default::default(),
            compare_hold_until: f64::NEG_INFINITY,
            survey_motion: Default::default(),
            merge: merge::MergeState::default(),
            import: None,
            scan: None,
            scans_stopping: Default::default(),
            waiting_import: Default::default(),
            camera: None,
            host_import: Default::default(),
            review_listed: None,
            sync: None,
            sync_changes: None,
            sync_run: None,
            #[cfg(not(target_arch = "wasm32"))]
            immich_thumb_busy: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(not(target_arch = "wasm32"))]
            immich_task: None,
            #[cfg(not(target_arch = "wasm32"))]
            immich_replies: Vec::new(),
            trash_run: None,
            trash_erase_later: Default::default(),
            lightroom: None,
            lightroom_last: None,
            other_drives_waiting: Vec::new(),
            other_drives_waiting_in: 0,
            lightroom_waiting: Vec::new(),
            lightroom_queue: None,
            lightroom_results: Vec::new(),
            review_pending: None,
            review_pending_listed: None,
            shown_library: None,
            pending_crop_reset: None,
            export: None,
            export_queue: Default::default(),
            tasks: Default::default(),
            recipes: Default::default(),
            lens_lookup: None,
            last_export_result: None,
            slideshow_export_reported: true,
            hover_preview: None,
            window_is_fullscreen: false,
            gpu_applied: None,
            gpu_notice: false,
            disk_space_notice: false,
            disk_notice: None,
            memory_applied: None,
            hot_pixels_applied: None,
            display_applied: None,
            display_error: None,
            screen_profile: None,
            screen_profile_read: None,
            awake_told: None,
            awake_failed: None,
            system_reduce_motion: None,
            system_reduce_motion_read: None,
            library_problem: None,
            library_window_input: Default::default(),
            alt_asks_for_library: false,
            recent_checks: Default::default(),
            activity_expanded: false,
        }
    }

    /// Supply the browser's separately downloaded Simplified Chinese font before the first frame.
    pub fn with_chinese_font(mut self, bytes: Vec<u8>) -> Self {
        if !bytes.is_empty() {
            self.chinese_font = Some(std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        }
        self
    }

    /// Supply the browser fetcher used on WASM to load served craft-fonts faces (`fonts/ui/`) and the fonts the host
    /// lists (`host`, from [`lightcraft_engine::host_fonts::read_manifest`]) on demand.
    #[cfg(target_arch = "wasm32")]
    pub fn with_font_fetcher(mut self, fetcher: std::sync::Arc<dyn craft::ui::fonts::FontFetcher>, host: Vec<lightcraft_engine::ServedFace>) -> Self {
        self.font_fetcher = Some(std::sync::Arc::new(crate::host_fonts::HostFonts::new(host, fetcher)));
        self
    }

    /// Attach the control-channel receiver and keep CPU copies of photo textures, which headless
    /// screenshots need; returns the app for chaining.
    pub fn with_control(mut self, rx: Receiver<ControlRequest>) -> Self {
        self.control_rx = Some(rx);
        // keep CPU copies of photo textures so `ui.screenshot {"headless": true}` can draw them
        self.renderer.keep_pixels = true;
        self
    }

    /// Attach the agent link ([`crate::agents`]). With the suite's `AI-MCP` flag, keep CPU copies of
    /// photo textures from the first render on, as `--control` does: an agent's
    /// `ui.screenshot {"headless": true}` draws them, and a texture made without one isn't remade
    /// when the launcher's switch turns on later.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_agents(mut self, agents: crate::agents::Agents) -> Self {
        if agents.mcp_flag() {
            self.renderer.keep_pixels = true;
        }
        self.agents = agents;
        self
    }

    /// Seconds on the app's monotonic clock. Every timer that must advance while the window is
    /// hidden (imports, autosave, playback, toasts, captures) uses this, never `i.time`.
    pub fn tick_now(&self) -> f64 {
        self.clock.now()
    }

    /// The app clock in milliseconds, for control deadlines and timers.
    fn tick_now_ms(&self) -> f64 {
        self.clock.now() * 1000.0
    }

    /// Give a headless driver its simulated time (`None` returns to the monotonic host clock).
    pub fn set_simulated_clock(&mut self, seconds: Option<f64>) {
        self.clock.simulated = seconds.filter(|s| s.is_finite() && *s >= 0.0);
    }

    /// The open person page, the way back to it, and the photo it was opened from follow a rename.
    fn follow_renamed_person(&mut self, from: &str, to: &str) {
        let same = |n: &str| n.trim().to_lowercase() == from.trim().to_lowercase();
        if self.ui.person_page.as_deref().is_some_and(same) {
            self.ui.person_page = Some(to.to_string());
        }
        if self.ui.last_person.as_deref().is_some_and(same) {
            self.ui.last_person = Some(to.to_string());
        }
        if let Some((Some(name), photo)) = self.ui.person_from.clone()
            && same(&name)
        {
            self.ui.person_from = Some((Some(to.to_string()), photo));
        }
    }

    /// End a Brush stroke being painted, if one is: what already went to the photo stays (its undo step is
    /// closed), what didn't is dropped. The pointer still held paints nothing more until it is let go.
    /// Other gestures are left alone.
    pub(crate) fn cancel_brush_gesture(&mut self) {
        let Some(crate::panels::detail::Gesture::Brush { live, .. }) = &self.gesture else { return };
        let went_live = live.is_some();
        self.gesture = None;
        self.brush_live = None;
        if went_live {
            self.end_drag();
        }
    }

    /// Finish the drag in progress (a panel or tool that is left ends it first). It goes through the command, so an
    /// Auto white balance the commit kept for a photo that did not load is toasted as it is after a slider release.
    /// (`run_command`, not `run`: the command this is part of notes the panels and the selection once, at its end)
    pub(crate) fn end_drag(&mut self) {
        let _ = self.try_end_drag();
    }

    /// A command that ends a drag must report a failed write to its caller.
    pub(crate) fn try_end_drag(&mut self) -> Result<(), String> {
        // A panel or tool change interrupts the mixer. Its SDK release commits through its own serial.
        if let Some(ctx) = self.egui_ctx.clone() {
            panels::masking::mixer::cancel(self, &ctx);
        }
        // (with none open the command would do nothing but add an entry to the command journal)
        if self.session.interaction.is_none() {
            return Ok(());
        }
        self.run_command("develop.endInteraction", serde_json::json!({})).map(|_| ()).map_err(|e| e.message)
    }

    /// Run a UI or engine command by id. The single entry point for every frontend path.
    pub fn run(&mut self, id: &str, params: Value) -> Result<Value, String> {
        self.run_typed(id, params).map_err(|e| e.message)
    }

    /// [`LightcraftApp::run`], keeping what kind of error a refusal is: for code that decides on it
    /// (offer a model's download, treat a cancel as one) instead of reading the message.
    pub fn run_typed(&mut self, id: &str, params: Value) -> Result<Value, CommandError> {
        // it may change what the views show; a hidden window needs a pass to tell
        self.full_demand_stale = true;
        // a brush stroke being painted belongs to the mask and photo it started on: picking another (also by
        // stepping through the photos with the arrow keys) ends it first, so its next live update or its release
        // can't land on the one picked; so does Undo, which takes the live stroke away (the next update would
        // otherwise replace the stroke before it)
        if brush_stroke_ends_before(id) {
            self.cancel_brush_gesture();
        }
        panels::masking::mixer::before_command(self, id, &params);
        // (seen before and after each command, so a selection changed and changed back between two
        // UI passes still counts as changed)
        self.selection_changes();
        self.ui.cancel_stale_grading_pick(&self.session);
        self.check_face_editor();
        let mask = self.session.active_mask;
        let (photo, left_out) = self.masks_left_out();
        let toast_before = self.ui.toast.clone();
        let r = self.run_command(id, params);
        // (any other command that went on to another photo: hiding or deleting the one being painted on)
        if self.session.active() != photo {
            self.cancel_brush_gesture();
        }
        // (the commands that add or show a mask: Lens Blur's Find Subject adds one too)
        if ["mask.", "tool.", "lensBlur."].iter().any(|family| id.starts_with(family)) {
            let (now, past) = self.masks_left_out();
            if now == photo && past > left_out {
                self.mask_limit_notice(toast_before.as_ref());
            }
        }
        self.check_face_editor();
        // A fixed perspective shortcut can leave Guided while its drawing tool is still open.
        if self.ui.tool == "guidedUpright"
            && (id == "geometry.upright" || id.starts_with("geometry.upright."))
            && r.as_ref().is_ok_and(|v| v["mode"] != "guided")
        {
            self.ui.tool.clear();
        }
        // a gradient picked to draw a component goes into the mask selected when it was picked: selecting another
        // mask (or another photo) puts it down, so the drag can't add it to a mask nobody chose it for
        if self.session.active_mask != mask && crate::panels::detail::gradient_tool(&self.ui.tool).is_some_and(|(_, op)| op.is_some()) {
            self.ui.tool.clear();
        }
        // the panel a command left on show is noted now, not at the next frame, success or not: the next command
        // of the same frame (a script, queued shortcuts) sees it (Close Panel, B, Done = the column stays hidden)
        self.ui.note_right();
        self.ui.note_grid();
        let selected = crate::panels::compare::deselect_hidden(self);
        self.selection_changes();
        self.ui.cancel_stale_grading_pick(&self.session);
        // A script can move to another photo and back before a single frame is drawn.
        self.ui.scope_region = self.ui.scope_region.for_session(&self.session);
        self.end_stale_mask_preview();
        self.end_stale_mask_curve_drag();
        self.cancel_stale_spot_stroke();
        // after each command, not at the next frame: the next command of the same frame (a script) must not find
        // a way back left over from a loupe since left
        self.forget_person_from_outside_loupe();
        // (the command's own error first)
        r.and_then(|v| selected.map(|()| v))
    }

    /// The way back to a person's page lasts while the loupe (or a comparison opened from it) is on show; any other
    /// view forgets it (People does so itself), so a later Escape doesn't jump to People.
    fn forget_person_from_outside_loupe(&mut self) {
        if !matches!(
            self.ui.view,
            state::ViewMode::Detail | state::ViewMode::Compare | state::ViewMode::Survey | state::ViewMode::Reference | state::ViewMode::People
        ) {
            self.ui.person_from = None;
        }
    }

    /// How many times the selection has been seen to change, counting a change to other photos and
    /// back as two. Each command and each finished UI pass looks at the selection.
    pub(crate) fn selection_changes(&mut self) -> u64 {
        let s = &self.session.selection;
        let key = if s.ids.is_empty() { crate::key_of(s.active.as_slice()) } else { crate::key_of(s.ids.as_slice()) };
        if key != self.selection_seen.0 {
            self.selection_seen = (key, self.selection_seen.1.wrapping_add(1));
        }
        self.selection_seen.1
    }

    // Two commands between frames can remove a face and put an identical
    // one in its slot. Observe each change while the editor owns focus.
    fn check_face_editor(&mut self) {
        if let Some(editor) = &mut self.ui.name_edit {
            let photo = self.session.catalog.photo(lightcraft_catalog::PhotoId(editor.photo));
            editor.check_target(photo.map(AsRef::as_ref));
        }
    }

    /// The notices a command's result `r` carries for photos it left partly as they were (`after_command`).
    fn toast_kept_notices(&mut self, r: Option<&Value>) {
        // an edit carried to photos (Sync, Paste, Auto Sync, a preset) that some of them couldn't take whole: their
        // profile is made for another camera, so they kept their own. Said, not passed over as a full success (the
        // warning that a photo's pixels couldn't be read shows apart from it, on its own line)
        if let Some(text) = r.and_then(|v| kept_own_profile_text(kept_own_profile_count(v))) {
            let until = self.tick_now() + TOAST_SECONDS;
            self.ui.toast = Some((text, until, None));
        }
        // photos whose Auto white balance stayed as it was, their pixels not loading: said, not only logged (shown
        // apart from the toast, so the same command's kept-profile notice stays with it)
        let kept = r.and_then(|v| v.get("autoWbKept")).and_then(Value::as_array).map_or(0, Vec::len);
        if kept > 0 {
            let message =
                i18n::tr_format!("Auto white balance kept on {count} photo{}: the pixels could not be read.", i18n::plural_s(kept), count = kept);
            let until = self.tick_now() + TOAST_SECONDS;
            self.ui.kept_wb_toast = Some((message, until));
        }
    }

    /// Raws that could be developed now but stay on their embedded preview, because their old Smart Preview couldn't be
    /// replaced: the located photo, or copies of it already at that file. Says which and why. The reload tries that
    /// again; it takes the selected photos, and Locate also works on one that isn't.
    fn toast_relinked_preview_only(&mut self, id: &str, r: &Result<Value, CommandError>) {
        if id != "photo.relink" {
            return;
        }
        let held = r.as_ref().ok().and_then(|v| v["heldBack"].as_array()).map(Vec::as_slice).unwrap_or_default();
        let photo = |h: &Value| {
            let p = self.session.catalog.photo(lightcraft_catalog::PhotoId(h["id"].as_u64()?))?;
            // (a copy by its own name too: it shares the photo's file name)
            let name = p.copy_name.as_ref().map_or_else(|| p.file_name.clone(), |c| format!("{} ({c})", p.file_name));
            Some((name, h["reason"].as_str()?.to_string()))
        };
        let held: Vec<_> = held.iter().filter_map(photo).collect();
        if !held.is_empty() {
            self.toast_error_now(still_preview_only(&held));
        }
    }

    /// The toast for a command that measured several frames: how many could not be measured (a conversion of a
    /// selection, a paste or a sync), or how many a roll measurement used.
    /// A keyboard move in a Custom Order with nothing to move says so, instead of looking like it did nothing.
    fn toast_unmoved(&mut self, id: &str, r: &Result<Value, CommandError>) {
        if let Ok(v) = r
            && matches!(id, "album.moveEarlier" | "album.moveLater")
            && v.get("moved").and_then(Value::as_bool) == Some(false)
        {
            let text = if id == "album.moveLater" { "Already last in the album" } else { "Already first in the album" };
            let until = self.tick_now() + TOAST_SECONDS;
            self.ui.toast = Some((i18n::tr(text).into(), until, None));
        }
    }

    fn toast_measurements(&mut self, id: &str, r: &Result<Value, CommandError>) {
        // several frames, some of which could not be measured (a conversion of a selection, a paste or a sync)
        if matches!(id, "develop.negative" | "develop.paste" | "develop.pastePrevious" | "develop.sync")
            && let Some(list) = r.as_ref().ok().and_then(|v| v.get("notMeasured")).and_then(Value::as_array).filter(|l| !l.is_empty())
        {
            // one frame: the reason, as a conversion of one photo says it
            let why = if let [one] = list.as_slice() { one.get("reason").and_then(Value::as_str) } else { None };
            let message = match why {
                Some(why) => i18n::tr_format!("The scan could not be measured, so the film preset's levels are used: {why}", why = why),
                None => i18n::tr_format!(
                    "{count} frame{} could not be measured, so the film preset's levels are used.",
                    i18n::plural_s(list.len()),
                    count = list.len()
                ),
            };
            // (the kept-profile notice of the same command stays with it, joined, not replaced)
            let message = match r.as_ref().ok().and_then(|v| kept_own_profile_text(kept_own_profile_count(v))) {
                Some(kept) => format!("{message} {kept}"),
                None => message,
            };
            let until = self.tick_now() + 6.0;
            self.ui.toast = Some((message, until, None));
        }
        if id == "develop.negativeRoll"
            && let Some(v) = r.as_ref().ok()
        {
            let measured = v.get("measured").and_then(Value::as_array).map_or(0, Vec::len);
            let skipped = v.get("skipped").and_then(Value::as_array).map_or(0, Vec::len);
            let message = if skipped == 0 {
                i18n::tr_format!("Measured {count} frame{} as a roll.", i18n::plural_s(measured), count = measured)
            } else {
                i18n::tr_format!(
                    "Measured {count} frame{} as a roll. {skipped} could not be measured.",
                    i18n::plural_s(measured),
                    count = measured,
                    skipped = skipped
                )
            };
            let until = self.tick_now() + 6.0;
            self.ui.toast = Some((message, until, None));
        }
    }

    /// The engine's check of the `interaction` a call names, for a command of the engine that the app may carry out
    /// itself: a call the engine would refuse starts nothing (issue #7190), and is told as any refusal is.
    pub(crate) fn check_interaction(&mut self, id: &str, params: &Value) -> Result<(), CommandError> {
        let checked = id != "develop.beginInteraction" && params.get("interaction").is_some() && lightcraft_engine::find_command(id).is_some();
        if !checked {
            return Ok(());
        }
        let refused = self.session.check_interaction_param(id, params).map(|()| Value::Null).map_err(CommandError::from);
        if refused.is_err() {
            self.after_command(id, params, &refused);
        }
        refused.map(drop)
    }

    fn run_command(&mut self, id: &str, params: Value) -> Result<Value, CommandError> {
        self.check_interaction(id, &params)?;
        panels::compare::check_selection(self, id, &params)?;
        if let Some(r) = menus::run_ui_command(self, id, &params) {
            // a panel this command showed drops Hide All Panels' snapshot at once, so a batch that
            // shows and closes a panel within one frame doesn't leave it stale
            self.ui.forget_hidden_panels_once_shown();
            if r.is_ok() {
                docking::reveal_command(self, id)?;
            }
            return r.map_err(CommandError::from);
        }
        let params = if id == "crop.aspect"
            && params.get("aspect").and_then(Value::as_str) == Some("toggle")
            && self.crop_tool_aspect().is_some()
            && self.session.active().and_then(|id| self.session.develop_of(id)).is_some_and(|d| d.crop == lightcraft_develop::Crop::default())
        {
            serde_json::json!({"aspect": "free"})
        } else {
            params
        };
        // The redo is not done yet, and the answer says so (`pending`). A control request is answered instead with the
        // redo's own result or refusal when the check ends (`control::handle`).
        #[cfg(not(target_arch = "wasm32"))]
        if id == "edit.redo"
            && let Some(started) = self.start_dng_redo(&params)
        {
            started?;
            return Ok(serde_json::json!({"pending": true, "checkingDng": true}));
        }
        // the photos a rating, flag or label command acts on, read before it moves the selection on
        let cull_targets = cull_toast::targets(self, id, &params);
        let relinked = if id == "photo.relink" {
            params
                .get("id")
                .and_then(Value::as_u64)
                .map(lightcraft_catalog::PhotoId)
                .or(self.session.active())
                .and_then(|id| self.session.catalog.photo(id).cloned())
        } else {
            None
        };
        let redo_relink = id == "edit.redo" && self.session.redo_is_relink();
        let reset_photo = if id == "crop.reset" { self.session.active() } else { None };
        let pending_reset = self.live_crop_reset();
        let reset_preview = self.session.interaction.as_ref().filter(|i| Some(i.photo) == reset_photo).map(|i| {
            // Cancelling comes back to the edit a command committed in the interaction, else to the settings it began with.
            let restore = i.base();
            PendingCropReset {
                library: self.session.library_generation(),
                interaction: i.serial,
                photo: i.photo,
                // a Reset already made in this interaction keeps counting when a commit (Rotate) has since made it the restore point
                restores_crop: restore.crop != lightcraft_develop::Crop::default()
                    || pending_reset.is_some_and(|reset| reset.photo == i.photo && reset.restores_crop),
            }
        });
        // Auto Sync uses the selection at commit, which can also happen inside another command such as library.select.
        let reset_peers = reset_photo
            .filter(|_| reset_preview.is_none())
            .or_else(|| pending_reset.filter(|_| id != "develop.cancelInteraction").map(|reset| reset.photo))
            .map_or_else(Vec::new, |photo| self.crop_reset_peers(photo));
        // (the files of a Move Files to Trash step are put back, or moved again, off this thread)
        let (r, files) = if matches!(id, "edit.undo" | "edit.redo") {
            self.session.execute_trash_history_apart(id, &params)
        } else {
            (self.session.execute(id, &params), None)
        };
        let mut r = r.map_err(CommandError::from);
        let not_saved = r.as_ref().is_err_and(|e| e.kind == ErrorKind::NotSaved);
        let applied = r.is_ok() || not_saved;
        let library = self.session.library_generation();
        if self.live_crop_reset().is_none() {
            self.pending_crop_reset = None;
            // The interaction is gone: the command committed it, even if it then failed (`library.select` commits
            // before it refuses a mode), so the reset stands. A cancel keeps it only when it comes back to a state that
            // a commit made after the reset (Rotate), which still has the full frame of a photo that was cropped.
            if let Some(reset) = pending_reset.filter(|reset| reset.library == library && (id != "develop.cancelInteraction" || reset.restores_crop))
                && self.has_default_crop(reset.photo)
            {
                self.record_crop_reset(reset.photo, &reset_peers);
            }
        }
        if applied {
            if let Some(preview) = reset_preview {
                self.pending_crop_reset = Some(preview);
            } else if let Some(photo) = reset_photo {
                self.record_crop_reset(photo, &reset_peers);
            }
            if redo_relink {
                self.recipes.forget_library(library);
            }
            if let Some(photo) = relinked {
                // A relink can replace bytes at a path shared by copies with other spellings or hashes.
                // Invalidate the old path and every family path without probing the disk again.
                let root = photo.copy_of.unwrap_or(photo.id);
                let paths = std::iter::once(&photo)
                    .chain(self.session.catalog.photos().filter(|p| p.copy_of.unwrap_or(p.id) == root))
                    .filter_map(|p| match &p.source {
                        lightcraft_catalog::Source::File { path } => Some(path.as_str()),
                        _ => None,
                    })
                    .collect();
                self.recipes.forget_paths(library, &paths);
            }
            if matches!(id, "library.findMissing" | "library.findMissingOnOtherDrives") {
                let found = r
                    .as_ref()
                    .ok()
                    .or((id == "library.findMissing").then_some(&params))
                    .and_then(|value| value.get("found"))
                    .and_then(Value::as_array);
                if let Some(found) = found {
                    let paths = found.iter().flat_map(|hit| ["from", "to"].map(|field| hit.get(field).and_then(Value::as_str))).flatten().collect();
                    self.recipes.forget_paths(library, &paths);
                } else if not_saved {
                    // A direct search applied the relinks in memory but lost the updated paths with the result.
                    self.recipes.forget_library(library);
                }
            }
        }
        self.after_command(id, &params, &r);
        if let Some(files) = files {
            // a waiting control request is answered when the files have moved; the window's own call
            // is told now that they are still on their way (after the notices above, which the
            // work's own note replaces when it is done)
            let reply = if r.is_ok() { self.tasks.reply_later.take() } else { None };
            let answer = r.as_ref().ok().cloned();
            if reply.is_none()
                && let Ok(Value::Object(answer)) = &mut r
            {
                answer.insert("pending".into(), Value::Bool(true));
            }
            crate::trash_run::start_history(self, files, id == "edit.undo", answer, reply);
        }
        if r.is_ok()
            && let Some(targets) = cull_targets
            && let Some((text, color)) = cull_toast::feedback(self, id, &params, &targets)
        {
            self.ui.toast = Some((text, self.tick_now() + TOAST_SECONDS, color));
        }
        r
    }

    /// Redo of a Convert to DNG step whose DNG must be read again first: the read runs on a worker thread, then the
    /// redo is applied. A control request waiting in [`crate::tasks::Tasks::reply_later`] gets the redo's result or
    /// refusal then. A refusal nobody hears (the window's own Redo, or a control caller that stopped waiting) is
    /// toasted, another library opened during the check included. `None` when the redo needs no check, so the engine
    /// runs it in place.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_dng_redo(&mut self, params: &Value) -> Option<Result<(), CommandError>> {
        let check = self.session.dng_redo_job()?;
        let reply = self.tasks.reply_later.take();
        let generation = self.session.library_generation();
        let params = params.clone();
        // (a panic in the check is answered to the control request with its message: it would wait for the reply in vain)
        let guarded = move || lightcraft_engine::guard::catch("Checking converted DNG", check);
        let started = crate::tasks::spawn(self, "Checking converted DNG", Some("dngRedo"), guarded, move |app, ctx, result| {
            // `false`: no one hears the answer (no control request, or its caller stopped waiting)
            let heard = |answer| reply.is_some_and(|reply| reply.send(answer).is_ok());
            if app.session.library_generation() != generation {
                // (nothing was redone; the redo step belonged to the library before)
                if !heard(crate::control::failure("edit.redo: another library was opened before the DNG check ended")) {
                    app.toast_error(
                        ctx,
                        crate::i18n::tr("Another library was opened while the converted DNG was being checked. Nothing was redone."),
                    );
                }
                return;
            }
            let finish = |verified: lightcraft_engine::CheckedDngRedo| {
                // the interaction the call named may have ended while the DNG was read (issue #7634)
                app.session.check_interaction_param("edit.redo", &params)?;
                verified.finish(&mut app.session)
            };
            let r = result.map_err(CommandError::from).and_then(|checked| checked.and_then(finish).map_err(CommandError::from));
            app.after_command("edit.redo", &params, &r);
            match r {
                Ok(v) => {
                    heard(crate::control::success(v));
                }
                Err(e) => {
                    if !heard(crate::control::failure(&e.message)) {
                        app.toast_error(ctx, crate::i18n::tr(&e.message));
                    }
                }
            }
        });
        Some(started.map_err(CommandError::from))
    }

    /// After `id` succeeded with `params`: a `crop.aspect` that chose a ratio updates the one picked in the menu ([`Self::set_picked_aspect`]).
    fn picked_aspect_after(&mut self, id: &str, params: &Value) {
        if id != "crop.aspect" || matches!(params.get("aspect").and_then(Value::as_str), Some("toggle" | "current")) {
            return;
        }
        // a ratio chosen anywhere is no longer the saved one picked by name; the menu names it again after this. A
        // built-in's key names only that built-in, from the menu or from automation alike, so it is the one picked
        // and a saved ratio of the same shape does not take its place (Free and Original need no pick)
        let builtin = params
            .get("aspect")
            .and_then(Value::as_str)
            .filter(|k| !matches!(*k, "free" | "original") && lightcraft_engine::cmd::crop_aspects::BUILTIN_ASPECTS.iter().any(|(_, b)| b == k))
            .map(|k| crate::state::PickedAspect::Builtin(k.to_owned()));
        self.set_picked_aspect(builtin);
    }

    fn invalidate_face_matching(&mut self, top_changed: bool) {
        self.caches.faces_epoch = self.caches.faces_epoch.wrapping_add(1);
        self.caches.person_page = None;
        if top_changed {
            self.caches.unnamed = None;
        }
    }

    /// The matching settings are shared between sessions. Recheck them before reusing cached suggestions.
    pub(crate) fn check_face_matching(&mut self) {
        let now = self.tick_now();
        let previous = self.caches.face_matching_seen;
        if previous.is_some_and(|(at, _)| (0.0..1.0).contains(&(now - at))) {
            return;
        }
        let basis = self.session.face_matching_basis();
        if let Some((_, old)) = previous
            && old != basis
        {
            self.invalidate_face_matching(old.0 != basis.0);
        }
        self.caches.face_matching_seen = Some((now, basis));
    }

    /// Brings the UI in line with a command's result: crop/filter/mask controls, completion toasts, the
    /// kept Auto white balance warning, the unmeasured-negative notice, and status or follow-up on errors.
    pub(crate) fn after_command(&mut self, id: &str, params: &Value, r: &Result<Value, CommandError>) {
        if r.is_ok() {
            self.picked_aspect_after(id, params);
            if id == "faces.matching" && (params.get("topFaces").is_some() || params.get("skipOdd").is_some()) {
                self.invalidate_face_matching(true);
                self.caches.face_matching_seen = None;
            }
        }
        let applied = r.as_ref().map_or_else(|e| e.kind == ErrorKind::NotSaved, |_| true);
        crate::panels::masking::color_range_target_after(self, id, params, applied);
        if r.is_ok() && matches!(id, "crop.aspect" | "crop.rotateAspect") {
            self.ui.crop_reset_photos.clear();
            self.pending_crop_reset = None;
            self.ui.crop_default_aspect = if id == "crop.aspect" && params.get("aspect").and_then(Value::as_str) == Some("original") {
                Some(serde_json::json!("original"))
            } else {
                self.session.active().and_then(|id| Some((self.session.catalog.photo(id)?, self.session.develop_of(id)?))).map(|(p, d)| {
                    let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
                    let original = [lightcraft_develop::Crop::original_aspect(w, h), lightcraft_develop::Crop::original_aspect(h, w)];
                    match d.crop.aspect {
                        None => serde_json::json!("free"),
                        // (turned, or locked again; as numbers it would be a fixed ratio on the next photo)
                        Some(lock) if original.contains(&lock) => serde_json::json!("original"),
                        Some((w, h)) => serde_json::json!([w as f64 / 100.0, h as f64 / 100.0]),
                    }
                })
            };
        }
        if r.is_ok() && id == "library.toggleFilters" {
            // the search field shows the text filter: empty while the filters are off, back with them
            self.ui.search = self.session.filter.text.clone();
        }
        if r.is_ok() && id == "library.clearFilter" {
            // the search field shows the text filter: cleared from anywhere (the loupe's pill, the
            // menu), it must not keep a search that no longer applies (issue #1648)
            self.ui.search.clear();
        }
        if r.is_ok() && id == "mask.addComponent" && matches!(self.ui.tool.as_str(), "colorRange" | "brush" | "object") {
            // The eyedropper, the brush and the object tool take every press on the photo, so the
            // handles of a gradient (or any other shape) added meanwhile would be dead: disarm them.
            // A component of the tool's own kind keeps it (Pick → another colour range, Brush →
            // Brush, Object → another object). An omitted kind is a brush, as in the engine.
            let kind = params.get("kind").and_then(Value::as_str).unwrap_or("brush");
            if kind != self.ui.tool {
                self.ui.tool.clear();
            }
        }
        let whole_photo = (id == "mask.add" || id == "mask.addComponent") && params.get("kind").and_then(Value::as_str) == Some("wholePhoto");
        if applied
            && whole_photo
            && (matches!(self.ui.tool.as_str(), "colorRange" | "brush" | "object") || crate::panels::detail::gradient_tool(&self.ui.tool).is_some())
        {
            // nothing in it is drawn or picked: a tool that paints, picks or draws into a mask would act on the next
            // press on the photo. A tool with nothing to do with masks (a picker, Straighten, Spot Removal, the Lens
            // Blur brush) stays armed, as with any other component.
            self.ui.tool.clear();
        }
        self.legacy_mask_notice(id, r);
        // (a mask's sliders don't switch the overlay off, and creating or picking a mask doesn't
        // switch it on: one rule decides when it shows, see `panels::detail::overlay_mask`)
        if r.is_ok() && !self.ui.mask_overlay_hidden.is_empty() {
            // a mask an undo, a history step or pasted settings took away frees its id for the next new
            // mask: whether O hid its overlay goes with it
            crate::panels::masking::forget_missing_overlays(self);
        }
        if r.is_ok() {
            // These commands finish synchronously, so their completion would otherwise
            // be invisible once the activity stack is gone. Never show success on error.
            let completed = match id {
                "photo.convertToDng" => r.as_ref().ok().and_then(|v| v["warnings"].as_array()).map(|warnings| {
                    let names = warnings
                        .iter()
                        .filter_map(|w| self.session.catalog.photo(lightcraft_catalog::PhotoId(w[0].as_u64()?)))
                        .map(|p| p.file_name.as_str())
                        .collect::<Vec<_>>();
                    format!(
                        "{} {}",
                        i18n::tr("DNG converted but Smart Preview could not be copied. Run Build Smart Previews before going offline."),
                        names.join(", ")
                    )
                }),
                "photo.hide" => r.as_ref().ok().and_then(|v| v["hidden"].as_u64()).map(|n| {
                    // where they went and how to have them back: the next photo is in their place already
                    i18n::tr_format!("Photos hidden: {n} (View → Show Hidden Photos)", n = n)
                }),
                "library.compact" => Some(format!("✓ {}", i18n::tr("Optimize Library"))),
                "library.clearPreviews" => Some(format!("✓ {}", i18n::tr("Discard Preview Cache"))),
                "develop.autoSync" => Some(format!("{}: {}", i18n::tr("Auto Sync"), i18n::tr(if self.session.auto_sync { "On" } else { "Off" }))),
                _ => None,
            };
            if let Some(message) = completed {
                let until = self.tick_now() + TOAST_SECONDS;
                self.ui.toast = Some((message, until, None));
            }
        }
        // a raw Convert to DNG left as it was, with the reason: nothing else in the window would tell. Virtual copies,
        // DNGs and other files were never to be converted.
        if id == "photo.convertToDng"
            && let Some(message) = r.as_ref().ok().and_then(|v| not_converted_message(&self.session.catalog, v))
        {
            // (the Smart Preview warning just above stays readable)
            let warning = self.ui.toast.take().filter(|_| r.as_ref().is_ok_and(|v| v["warnings"].is_array())).map(|t| t.0);
            let message = warning.into_iter().chain([message]).collect::<Vec<_>>().join("\n");
            // (longer for more than one reason)
            let until = self.tick_now() + ERROR_TOAST_SECONDS * message.lines().count() as f64;
            self.ui.toast = Some((message, until, None));
        }
        self.toast_unmoved(id, r);
        self.toast_relinked_preview_only(id, r);
        self.toast_kept_notices(r.as_ref().ok());
        // a conversion that went on without a measurement: the scan could not be measured (rule: no partial result as success)
        if matches!(id, "develop.negative" | "develop.negativePick")
            && let Some(why) = r.as_ref().ok().and_then(|v| v.get("notMeasured")).and_then(Value::as_str)
        {
            let message = i18n::tr_format!("The scan could not be measured, so the film preset's levels are used: {why}", why = why);
            let until = self.tick_now() + 6.0;
            self.ui.toast = Some((message, until, None));
        }
        self.toast_measurements(id, r);
        match r {
            Err(e) => {
                log::warn!("{id}: {e}");
                self.ui.status = e.message.clone();
                // no detector yet: offer it (its terms first) instead of only saying so
                if id == "faces.detect" && e.kind == ErrorKind::ModelMissing(AiModel::FaceDetector) {
                    panels::faces::offer_detector(self);
                }
            }
            Ok(v) if id == "faces.detect" => self.ui.status = detect_summary(v),
            // (a read or save with no failures clears an earlier one's: it would otherwise stay beside the new result)
            Ok(v) if ["photo.readMetadataFromFile", "photo.saveMetadataToFile"].contains(&id) => {
                let until = self.tick_now() + ERROR_TOAST_SECONDS;
                self.ui.metadata_failed_toast = metadata_file_failures(id, v).map(|message| (message, until));
            }
            Ok(v) if id == "faces.renamePerson" => {
                let to = v["to"].as_str().unwrap_or("").to_string();
                let from = params.get("from").and_then(Value::as_str).unwrap_or("");
                if !to.is_empty() {
                    self.follow_renamed_person(from, &to);
                }
            }
            Ok(_) => {}
        }
        if matches!(id, "develop.paste" | "develop.pastePrevious") {
            self.paste_feedback(r);
        }
    }

    fn crop_aspect_pair(parts: &[Value]) -> Option<(u32, u32)> {
        let number = |i: usize| {
            let v = parts.get(i)?.as_f64()? * 100.0;
            (v.is_finite() && v >= 1.0 && v <= f64::from(u32::MAX)).then_some(v.round() as u32)
        };
        Some((number(0)?, number(1)?))
    }

    fn live_crop_reset(&self) -> Option<PendingCropReset> {
        self.pending_crop_reset
            .filter(|reset| reset.library == self.session.library_generation() && self.session.interaction_serial() == Some(reset.interaction))
    }

    fn has_default_crop(&self, photo: PhotoId) -> bool {
        self.session.develop_of(photo).is_some_and(|d| d.crop == lightcraft_develop::Crop::default())
    }

    fn crop_reset_peers(&self, photo: PhotoId) -> Vec<PhotoId> {
        if !self.session.auto_sync || self.session.active() != Some(photo) {
            return Vec::new();
        }
        // Peers that were already uncropped keep the remembered ratio.
        self.session
            .selection
            .ids
            .iter()
            .copied()
            .filter(|&peer| peer != photo && self.session.develop_of(peer).is_some_and(|d| d.crop != lightcraft_develop::Crop::default()))
            .collect()
    }

    fn record_crop_reset(&mut self, photo: PhotoId, peers: &[PhotoId]) {
        let session = &self.session;
        let library = session.library_generation();
        let reset_peers = peers
            .iter()
            .copied()
            .filter_map(|peer| session.develop_of(peer).is_some_and(|d| d.crop == lightcraft_develop::Crop::default()).then_some((library, peer)));
        self.ui.crop_reset_photos.insert((library, photo));
        self.ui.crop_reset_photos.extend(reset_peers);
    }

    /// The aspect to offer before the next crop edit. `None` defaults to Original.
    pub(crate) fn crop_tool_default_aspect(&self, photo: PhotoId) -> Option<&Value> {
        let aspect = self.ui.crop_default_aspect.as_ref()?;
        if let Value::Array(parts) = aspect
            && (self.ui.crop_reset_photos.contains(&(self.session.library_generation(), photo))
                || self.live_crop_reset().is_some_and(|reset| reset.photo == photo))
        {
            let (aw, ah) = Self::crop_aspect_pair(parts)?;
            let p = self.session.catalog.photo(photo)?;
            let (w, h) = (p.width.max(1), p.height.max(1));
            // The remembered ratio follows the photo's orientation. Keep it if it fits the full frame.
            if u64::from(aw.min(ah)) * u64::from(w.max(h)) != u64::from(aw.max(ah)) * u64::from(w.min(h)) {
                return None;
            }
        }
        Some(aspect)
    }

    /// The remembered ratio belongs to the tool until the user starts editing the crop.
    pub(crate) fn crop_tool_aspect(&self) -> Option<(u32, u32)> {
        let photo = self.session.active()?;
        let d = self.session.develop_of(photo)?;
        if d.crop != lightcraft_develop::Crop::default() {
            return d.crop.aspect;
        }
        if let Value::Array(a) = self.remembered_lock(photo)? {
            let number = |i: usize| Some((a.get(i)?.as_f64()? * 100.0).round() as u32);
            return Some((number(0)?, number(1)?));
        }
        let p = self.session.catalog.photo(photo)?;
        let (w, h) = (p.width.max(1).saturating_mul(100), p.height.max(1).saturating_mul(100));
        Some(if d.orientation.swaps_axes() { (h, w) } else { (w, h) })
    }

    /// The ratio remembered for `photo` as a command takes it: `"original"`, or a pair of numbers it accepts. `None` with
    /// the ratio left free, and for a value the command refuses (a hand-edited settings file).
    fn remembered_lock(&self, photo: PhotoId) -> Option<Value> {
        // nothing chosen yet: locked to the photo's own shape, as Lightroom starts (#991); one
        // Lock toggle (remembered as "free") unlocks it for good
        let remembered = self.crop_tool_default_aspect(photo).cloned().unwrap_or_else(|| Value::String("original".into()));
        let valid = match &remembered {
            Value::Array(a) => match a.iter().map(Value::as_f64).collect::<Option<Vec<_>>>().as_deref() {
                Some(&[w, h]) => lightcraft_engine::cmd::crop_aspects::valid_ratio(w, h),
                _ => false,
            },
            other => other == "original",
        };
        valid.then_some(remembered)
    }

    /// The remembered ratio an untouched crop gets, as a command takes it: a lock pair ([`Self::crop_tool_aspect`])
    /// doesn't tell `"original"` from numbers that are the photo's own size. `None` on a crop already touched.
    pub(crate) fn remembered_crop_lock(&self) -> Option<Value> {
        let photo = self.session.active()?;
        if self.session.develop_of(photo)?.crop != lightcraft_develop::Crop::default() {
            return None;
        }
        self.remembered_lock(photo)
    }

    /// The box the crop tool shows on an untouched photo with a remembered ratio (issue #3029): fitted
    /// as `begin_crop` (and Return) will apply it, so the box matches the dropdown before any edit.
    pub(crate) fn crop_tool_preview(&self) -> Option<lightcraft_geom::CropGeometry> {
        let photo = self.session.active()?;
        let d = self.session.develop_of(photo)?;
        if d.crop != lightcraft_develop::Crop::default() {
            return None;
        }
        let (aw, ah) = Self::crop_aspect_pair(self.crop_tool_default_aspect(photo)?.as_array()?)?;
        let p = self.session.catalog.photo(photo)?;
        let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
        let (w, h) = if d.orientation.swaps_axes() { (h, w) } else { (w, h) };
        // turned like the photo's full-frame crop, as `crop.aspect` with `orientation: "crop"` does
        let (aw, ah) = if (aw >= ah) != (w >= h) { (ah, aw) } else { (aw, ah) };
        Some(lightcraft_geom::crop_fit_angle(w, h, d.crop.geometry.angle, Some(f64::from(aw) / f64::from(ah.max(1)))))
    }

    /// Return on an untouched photo crops it to the remembered ratio's box the tool showed.
    pub(crate) fn apply_crop_preview(&mut self) {
        if self.crop_tool_preview().is_some()
            && let Some(aspect) = self.ui.crop_default_aspect.clone()
        {
            match self.session.execute("crop.aspect", &serde_json::json!({"aspect": aspect, "orientation": "crop"})) {
                Ok(_) => self.picked_aspect_follows_to_active(),
                Err(e) => self.ui.status = e.to_string(),
            }
        }
    }

    /// The remembered ratio was just applied to the active photo: the ratio picked with it in the menu names that
    /// photo's crop too, and with none a ratio picked there earlier goes. The photos it was picked on keep it.
    fn picked_aspect_follows_to_active(&mut self) {
        if let Some(active) = self.session.active() {
            match self.ui.crop_aspect_picked_last.clone() {
                Some(picked) => self.ui.crop_aspect_picked.insert(active, picked),
                None => self.ui.crop_aspect_picked.remove(&active),
            };
        }
    }

    /// The saved or built-in ratio picked in the menu on the active photo, or none (Custom or a ratio chosen outside the
    /// menu): it names that photo's crop and goes with the remembered ratio.
    pub(crate) fn set_picked_aspect(&mut self, picked: Option<crate::state::PickedAspect>) {
        if let Some(active) = self.session.active() {
            match &picked {
                Some(picked) => self.ui.crop_aspect_picked.insert(active, picked.clone()),
                None => self.ui.crop_aspect_picked.remove(&active),
            };
        }
        self.ui.crop_aspect_picked_last = picked;
    }

    /// Called only after a crop gesture begins, inside its undo transaction.
    pub(crate) fn begin_crop(&mut self) -> Result<(), String> {
        if self.session.interaction.is_some()
            && let Some(photo) = self.session.active()
            && self.session.develop_of(photo).is_some_and(|d| d.crop == lightcraft_develop::Crop::default())
        {
            let aspect = self.crop_tool_default_aspect(photo).cloned().unwrap_or_else(|| serde_json::json!("original"));
            if aspect == "free" {
                return Ok(());
            }
            // the remembered ratio, turned like the new photo's crop (as a named ratio is)
            match self.session.execute("crop.aspect", &serde_json::json!({"aspect": aspect, "orientation": "crop"})) {
                Ok(_) if aspect.is_array() => self.picked_aspect_follows_to_active(),
                Ok(_) => {
                    self.ui.crop_aspect_picked.remove(&photo);
                }
                Err(e) => {
                    // A remembered value the command refuses (a hand-edited settings file) would refuse
                    // every crop drag on an untouched photo: forget it and let this drag go ahead.
                    self.ui.crop_default_aspect = None;
                    self.ui.status = e.to_string();
                }
            }
        }
        Ok(())
    }

    /// Advance a running slideshow, but not while the window is hidden: in 0.36 `i.time` froze
    /// there, and a minimized show must not keep waking the event loop or requesting full-size
    /// slide renders overnight. Playback is auto-paused on hide and resumed on unhide with the
    /// slide's remaining time preserved.
    fn slideshow_tick(&mut self, ctx: &egui::Context, now: f64) {
        let hidden = ctx.input(|i| i.viewport().visible() == Some(false));
        let Some(run) = self.ui.slideshow.as_mut() else {
            self.slideshow_hidden_at = None;
            self.slideshow_auto_paused = false;
            return;
        };
        if hidden {
            if self.slideshow_hidden_at.is_none() {
                self.slideshow_hidden_at = Some(now);
                if !run.play.is_paused() {
                    run.play.toggle_pause(now);
                    self.slideshow_auto_paused = true;
                }
            }
            return;
        }
        if self.slideshow_hidden_at.take().is_some() && self.slideshow_auto_paused {
            self.slideshow_auto_paused = false;
            if run.play.is_paused() {
                run.play.toggle_pause(now);
            }
        }
        panels::slideshow::tick(self, ctx, now);
    }

    /// A task waiting in line whose lane freed while nothing was asked starts now (commands start them too); then the
    /// run in progress is looked at, so that one started here is polled for its end from this frame on.
    pub(crate) fn tick_preview_builds(&mut self, ctx: &egui::Context) {
        self.session.start_waiting();
        self.preview_build_status(ctx);
    }

    /// Refresh thumbnails and report the results of newly finished preview builds, oldest first.
    fn preview_build_status(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::Ordering;
        let mut ended = self.session.take_unreported_builds();
        if let Some(b) = &self.session.preview_build {
            if b.finished.load(Ordering::Acquire) {
                if !b.reported.load(Ordering::Relaxed) {
                    ended.push(b.clone());
                }
            } else if !b.deferred_for_visibility() {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        ended.retain(|b| !b.reported.swap(true, Ordering::Relaxed));
        if ended.is_empty() {
            return;
        }
        // A thumbnail saved before the build stopped can replace a cell's cloud icon.
        self.renderer.retry_online_only(None);
        let msgs: Vec<_> = ended.iter().filter_map(|b| Self::build_message(b)).collect();
        if !msgs.is_empty() {
            self.toast(ctx, msgs.join("; "));
        }
    }

    /// Interrupted automatic builds only report failures. Explicit builds also report progress when stopped.
    fn build_message(b: &lightcraft_engine::cmd::previews::PreviewBuild) -> Option<String> {
        use std::sync::atomic::Ordering;
        let done = b.done.load(Ordering::Relaxed);
        let failed = b.failed.load(Ordering::Relaxed);
        let error = b.error();
        let cancelled = b.cancel.load(Ordering::Relaxed);
        if b.automatic && done < b.total && (cancelled || b.deferred_for_visibility()) && error.is_none() {
            return (failed > 0).then(|| {
                let plural = crate::i18n::plural_s(failed);
                crate::i18n::tr_format!("Couldn't render previews for {failed} photo{plural}", failed = failed, plural = plural)
            });
        }
        let plural = crate::i18n::plural_s(done);
        let mut msg = match (error, b.what) {
            (Some(e), what) => {
                let what = crate::i18n::tr(if what.is_empty() { "previews" } else { what });
                crate::i18n::tr_format!("{what}: {e}", what = what, e = e)
            }
            (None, what) if cancelled && done < b.total => {
                let what = crate::i18n::tr(if what.is_empty() { "previews" } else { what });
                crate::i18n::tr_format!("Stopped ({what}): {done} photo{plural} processed", what = what, done = done, plural = plural)
            }
            (None, "") => crate::i18n::tr_format!("Previews ready for {done} photo{plural}", done = done, plural = plural),
            (None, what) => {
                crate::i18n::tr_format!("Done ({what}): {done} photo{plural}", done = done, plural = plural, what = crate::i18n::tr(what))
            }
        };
        if failed > 0 {
            msg.push_str(&crate::i18n::tr_format!(" · {failed} couldn't be rendered", failed = failed));
        }
        let wrong = b.wrong_size.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
        if wrong > 0 {
            msg.push_str(&crate::i18n::tr_format!(
                " · {wrong} without a large preview: the stored size doesn't match the file (use Reload from Disk)",
                wrong = wrong
            ));
        }
        let again = b.again();
        if again > 0 {
            let plural = crate::i18n::plural_s(again);
            msg.push_str(&crate::i18n::tr_format!(
                " · {again} photo{plural} will follow with the new camera profile",
                again = again,
                plural = plural
            ));
        }
        Some(msg)
    }

    /// Announce when saving the library starts failing (changes then live only in memory and are
    /// retried) and when it works again; the top bar's cloud icon shows the state meanwhile.
    fn save_status(&mut self, ctx: &egui::Context) {
        let unsaved = self.session.unsaved().map(|(n, e)| (n, e.to_string()));
        match (unsaved, self.ui.unsaved_seen) {
            (Some((n, e)), false) => {
                self.ui.unsaved_seen = true;
                let t = self.tick_now();
                let notice = crate::i18n::tr_format!(
                    "{n} change{} saved in memory but not written to disk: {e} — LightCraft will retry",
                    if n == 1 { "" } else { "s" },
                    n = n,
                    e = e
                );
                // a toast still up whose message must not be lost (a synchronize's, with what it left out) takes it in
                match (self.ui.toast.as_mut(), self.ui.toast_once_saved.as_mut()) {
                    (Some((text, until, _)), Some((shown, rest))) if text == shown && *until > t => {
                        *text = format!("{rest}\n\n{notice}");
                        *until = until.max(t + 12.0);
                        shown.clone_from(text);
                    }
                    _ => self.ui.toast = Some((notice, t + 6.0, None)),
                }
            }
            (None, true) => {
                self.ui.unsaved_seen = false;
                let now = self.tick_now();
                // a toast still up that tells of more than the save keeps the rest, until the same time
                match (self.ui.toast.as_mut(), self.ui.toast_once_saved.take()) {
                    (Some((text, until, _)), Some((shown, rest))) if *text == shown && *until > now => {
                        text.clone_from(&rest);
                        // (and keeps it should the next save fail)
                        self.ui.toast_once_saved = Some((rest.clone(), rest));
                    }
                    _ => self.toast(ctx, crate::i18n::tr("Library saved")),
                }
            }
            (Some(_), true) => ctx.request_repaint_after(std::time::Duration::from_secs(2)), // retry
            (None, false) => {}
        }
    }

    /// Whether shutdown still needs to take ownership of a Trash move or history task.
    pub fn trash_work_needs_exit(&self) -> bool {
        !self.exit_file_work_started && trash_run::file_work_running(self)
    }

    /// A host is already exiting and can no longer settle Trash work on later frames: it is settled
    /// here, by the rule of an ordinary close, before the library closes. `Some`: file work that
    /// was still under way when the wait for it ended; what to tell the person.
    pub fn finish_background_file_work_at_exit(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.exit_file_work_started, true) {
            return self.exit_file_work_unfinished.clone();
        }
        self.exit_file_work_unfinished = trash_run::settle_at_exit(self);
        // a Photo Server import quit in the middle leaves its downloads in the temp folder otherwise
        #[cfg(not(target_arch = "wasm32"))]
        self.session.stop_immich_import_at_exit(std::time::Duration::from_secs(2));
        self.exit_file_work_unfinished.clone()
    }

    pub fn toast(&mut self, ctx: &egui::Context, text: impl Into<String>) {
        self.toast_for(ctx, text, TOAST_SECONDS);
    }

    /// The active photo and how many of its masks are past its limit ([`lightcraft_engine::Session::masks_past_limit`]).
    fn masks_left_out(&self) -> (Option<lightcraft_catalog::PhotoId>, usize) {
        let photo = self.session.active();
        (photo, photo.map_or(0, |id| self.session.masks_past_limit(id).len()))
    }

    /// Says that a mask just added, copied or shown is past the active photo's limit: adjusting it will change nothing.
    /// `before` is the toast from before the work that added the mask. A toast on screen stays, with this sentence
    /// after it: one different from `before` was set by that same work (an error, the once-a-session advice on basic
    /// detection), and an unchanged one that has not expired is an earlier refusal (a refused paste to submit again)
    /// that the add did not replace. Only an expired one is replaced.
    fn mask_limit_notice(&mut self, before: Option<&(String, f64, Option<lightcraft_catalog::ColorLabel>)>) {
        if let Some(max) = self.session.active().and_then(|id| self.session.max_masks(id)) {
            let now_secs = self.tick_now();
            let until = now_secs + LEGACY_SKY_NOTICE_SECONDS;
            let text = crate::panels::masking::mask_limit_text(max);
            self.ui.toast = match self.ui.toast.take() {
                Some(now) if before != Some(&now) || now.1 >= now_secs => {
                    let joined = if now.0.contains(&text) { now.0 } else { format!("{} {text}", now.0) };
                    Some((joined, now.1.max(until), now.2))
                }
                _ => Some((text, until, None)),
            };
        }
    }

    /// Says once per session when a mask selection fell back to legacy detection.
    fn legacy_mask_notice(&mut self, id: &str, r: &Result<Value, CommandError>) {
        if !matches!(id, "mask.add" | "mask.addComponent") {
            return;
        }
        let legacy = |key: &str| r.as_ref().is_ok_and(|v| v.get(key) == Some(&Value::Bool(true)));
        if legacy("legacySky") {
            self.legacy_sky_notice();
        }
        if legacy("legacySubject") {
            self.legacy_subject_notice();
        }
    }

    /// Say once per session that Sky ran without SAM 3: nothing else tells a legacy selection from
    /// a SAM one. Not in a build that can't use the model, or while it is already downloading.
    fn legacy_sky_notice(&mut self) {
        use lightcraft_engine::segment::Segmenter;
        if self.ui.legacy_sky_noticed || !Segmenter::AVAILABLE || self.session.segmenter.download_status().running {
            return;
        }
        self.ui.legacy_sky_noticed = true;
        // long enough to read: a sentence with something to do, unlike a one-word confirmation
        let until = self.tick_now() + LEGACY_SKY_NOTICE_SECONDS;
        self.ui.toast = Some((i18n::tr("Sky used basic detection. Install the SAM 3 model for better results.").to_string(), until, None));
    }

    /// As [`Self::legacy_sky_notice`], for Subject and Background (once per session).
    fn legacy_subject_notice(&mut self) {
        use lightcraft_engine::segment::Segmenter;
        if self.ui.legacy_subject_noticed || !Segmenter::AVAILABLE || self.session.segmenter.download_status().running {
            return;
        }
        self.ui.legacy_subject_noticed = true;
        let until = self.tick_now() + LEGACY_SKY_NOTICE_SECONDS;
        self.ui.toast = Some((i18n::tr("Subject used basic detection. Install the SAM 3 model for better results.").to_string(), until, None));
    }

    /// Auto straighten (the crop panel's Auto, a double-click with the Straighten tool), saying so
    /// when it finds nothing to level by instead of leaving the photo as it is without a word.
    pub fn auto_straighten(&mut self, ctx: &egui::Context) {
        match self.run("crop.autoStraighten", serde_json::json!({})) {
            Ok(r) if r.get("changed").and_then(Value::as_bool) == Some(false) => {
                self.toast(ctx, crate::i18n::tr("No horizon or vertical lines to level by"));
            }
            Ok(_) => {}
            Err(e) => self.toast(ctx, e),
        }
    }

    /// A toast that stays `secs` seconds (messages that say where to look or what to do next).
    pub fn toast_for(&mut self, _ctx: &egui::Context, text: impl Into<String>, secs: f64) {
        let until = self.tick_now() + secs;
        self.ui.toast = Some((text.into(), until, None));
    }

    /// Reverse geocoding: say how a place-names download ended (a failure stays readable, with what to do).
    fn place_names_outcome(&mut self, ctx: &egui::Context) {
        use lightcraft_engine::cmd::geocode::DownloadOutcome;
        match self.session.place_names.take_outcome() {
            Some(DownloadOutcome::Done(_)) => self.toast(ctx, crate::i18n::tr("Place names downloaded")),
            Some(DownloadOutcome::Cancelled) => self.toast(ctx, crate::i18n::tr("Place names download cancelled")),
            Some(DownloadOutcome::Failed(e)) => self.toast_error(ctx, e),
            None if self.session.place_names.downloading() => ctx.request_repaint_after(std::time::Duration::from_millis(500)),
            None => {}
        }
    }

    /// As the app quits, before the app settings are written: a change the session made to the app-wide settings it keeps
    /// (the crop tool's aspect list, background preparation) since the last logic pass is copied to them, or the last
    /// change would be lost. Before the first pass the session hasn't taken the settings yet, and nothing is copied.
    pub fn sync_settings_at_exit(&mut self) {
        if self.prep_synced {
            self.sync_prep_settings();
        }
    }

    /// The app-wide background preparation settings live with the app settings (`ui.json`): taken
    /// into the session once, then a change made through `prefs.setBackgroundPrep` is saved with
    /// them. Run at the start of every logic pass, before any command of that pass (also before
    /// the fonts are ready and the window is drawn).
    fn sync_prep_settings(&mut self) {
        if !self.prep_synced {
            self.session.prep.app = self.ui.settings.background_prep.sanitized();
            // the crop tool's aspect list too: app-wide, the same in every library (#1854)
            self.session.crop_aspects = self.ui.settings.crop_aspects.clone().sanitized();
            self.prep_synced = true;
        } else {
            if self.session.prep.app != self.ui.settings.background_prep {
                self.ui.settings.background_prep = self.session.prep.app;
            }
            if self.session.crop_aspects != self.ui.settings.crop_aspects {
                self.ui.settings.crop_aspects.clone_from(&self.session.crop_aspects);
            }
        }
    }

    /// Keep preparing at the light pace when the user works in another app too. The logic pass
    /// catches hidden windows and the return to idle, the UI pass catches fresh input.
    fn pace_previews(&self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.raw.focused && i.viewport().focused != Some(false));
        self.session.prep.set_light(!focused || panels::faces::background_pace(self, ctx, self.tick_now()) != "normal");
    }

    pub(crate) fn defer_previews(&self, ctx: &egui::Context) -> bool {
        !cfg!(target_arch = "wasm32") && !self.headless_host && ctx.input(|i| i.viewport().visible() == Some(false))
    }

    /// Preparing photos in the background ([`lightcraft_engine::prep`]): the whole view's previews
    /// once the user is culling in the loupe, built from the photo on screen in the direction of travel.
    /// An interrupted build can also resume in the grid once the view settles.
    /// Advanced on visible logic passes. A hidden desktop viewport defers speculative work.
    pub(crate) fn background_prep(&mut self, ctx: &egui::Context) {
        // the background build makes previews at Build Standard-Sized Previews' size (#3947)
        self.session.prep.edge = self.ui.settings.standard_build_edge(self.session.loupe_edge) as usize;
        // (only an automatic size is rounded up: a chosen limit is built as it is)
        self.session.prep.round_up = self.ui.settings.preview_limit == 0;
        let mode = panels::detail::prep_mode(self);
        // Quit Anyway can still leave the unsaved-changes prompt open. Resume only if quitting is cancelled.
        if self.defer_previews(ctx) || self.ui.quit || self.quit_confirmed || matches!(self.quit_prompt, Some(crate::QuitPrompt::Unsaved(_))) {
            self.session.defer_prep(mode);
            return;
        }
        #[cfg(test)]
        {
            self.prep_ticks += 1;
        }
        let loupe = self.ui.fullscreen || self.ui.view == state::ViewMode::Detail;
        let at = if loupe { self.session.active() } else { None };
        let backward = self.look_ahead.backward();
        self.pace_previews(ctx);
        self.session.prep_tick(mode, at, backward);
        if self.session.preview_build.as_ref().is_some_and(|b| b.running() && !b.deferred_for_visibility()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        // the build's photos are planned a slice a frame: the next frame goes on with them
        if self.session.prep_planning() {
            ctx.request_repaint();
        }
        // Wake an idle grid when the view settles or a failed start is due for retry.
        if let Some(wait) = self.session.prep_retry_in() {
            ctx.request_repaint_after(wait);
        }
    }

    /// The background preparation waiting for the library's denoise index (it was just opened):
    /// run after this pass's denoise pump, it asks for the pass at the next pump, also when nothing
    /// else draws a frame. Once the index is made, that pass looks at the view and the wait ends.
    pub(crate) fn prep_index_wake(&self, ctx: &egui::Context, now: f64) {
        if self.session.prep_waits_for_denoise_index() {
            ctx.request_repaint_after(panels::denoise::next_pump_in(self, now));
        }
    }

    pub(crate) fn apply_ai_mask_results(&mut self, ctx: &egui::Context, now: f64, polled: lightcraft_engine::segment::Polled) {
        if polled.changed {
            if !self.ui.mask_overlay_hidden.is_empty() {
                crate::panels::masking::forget_missing_overlays(self);
            }
            // (a request that failed took its component away)
            crate::panels::masking::color_range_target_after(self, "", &Value::Null, true);
            ctx.request_repaint();
        }
        if let Some(mask) = polled.refine {
            // (a new selection from a click or a description shows by the overlay rule while its
            // mask has no settings: `panels::detail::overlay_mask`)
            self.ui.detail_due = Some((now + 0.3, mask));
        }
        let toast_before = self.ui.toast.clone();
        if let Some(e) = polled.messages.into_iter().last() {
            self.ai_error(ctx, e, None);
        }
        if polled.past_limit {
            self.mask_limit_notice(toast_before.as_ref());
        }
    }

    /// AI masks: apply finished background requests (clicks, descriptions, detail passes) and
    /// show their errors; start a zoomed-in detail pass once the clicking stops
    /// (`ui.detail_due`); watch the model download. Never waits for the model.
    fn ai_mask_detail(&mut self, ctx: &egui::Context, now: f64) {
        let polled = self.session.segment_poll();
        self.apply_ai_mask_results(ctx, now, polled);
        let seg = &self.session.segmenter;
        if seg.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let download = seg.download_status();
        if download.running {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        // a download finishing while its dialog is closed: say so once
        if self.ui.sam_downloading && !download.running {
            self.ui.sam_downloading = false;
            let open = matches!(self.ui.dialog, Some(state::Dialog::SamModel { .. }));
            match sam_download_ended(&download) {
                _ if open => {}
                Some((text, true)) => self.toast_error(ctx, text),
                Some((text, false)) => self.toast(ctx, text),
                None => {}
            }
        }
        if let Some((due, mask)) = self.ui.detail_due {
            if now >= due && !self.session.segmenter.busy() && !self.session.segmenter.detail_busy() {
                self.ui.detail_due = None;
                if let Err(e) = self.run("mask.refineDetail", serde_json::json!({"id": mask})) {
                    log::warn!("detail pass: {e}");
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
        }
        if self.session.segmenter.detail_busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }

    /// An AI mask error: when the model isn't installed, the dialog that offers to download it
    /// (`then`: the AI mask to start afterwards); otherwise a toast. Decided on the error's kind
    /// ([`ErrorKind::ModelMissing`]), not its words.
    pub fn ai_error(&mut self, ctx: &egui::Context, e: impl Into<CommandError>, then: Option<(&str, &str)>) {
        let e = e.into();
        if lightcraft_engine::segment::Segmenter::AVAILABLE && e.kind == ErrorKind::ModelMissing(AiModel::Sam3) {
            self.offer_sam_download(then);
        } else {
            self.toast_error(ctx, e.message);
        }
    }

    /// Open the dialog offering the SAM 3 download (never downloads by itself).
    pub fn offer_sam_download(&mut self, then: Option<(&str, &str)>) {
        if self.ui.dialog.is_none() || matches!(self.ui.dialog, Some(state::Dialog::SamModel { .. })) {
            self.ui.dialog = Some(state::Dialog::SamModel { then: then.map(|(k, o)| (k.to_string(), o.to_string())), error: None });
        }
    }

    /// A toast for an error the user has to read and act on (stays [`ERROR_TOAST_SECONDS`]).
    pub fn toast_error(&mut self, _ctx: &egui::Context, text: impl Into<String>) {
        self.toast_error_now(text);
    }

    /// [`Self::toast_error`] for a caller without an egui context (a native menu command).
    pub fn toast_error_now(&mut self, text: impl Into<String>) {
        let until = self.tick_now() + ERROR_TOAST_SECONDS;
        self.ui.toast = Some((text.into(), until, None));
        // (one of the same frame ends at the same time)
        self.ui.toast_over_dialogs = None;
    }

    /// The process is about to end (settings and library are saved by then): make sure nothing is
    /// inside the GPU driver when it does (issue #620: a render running on a worker thread while
    /// the process exits crashes in the driver). No GPU work starts from here on; the render
    /// workers get up to `timeout` to finish their jobs, and what is left of it goes to GPU work
    /// on other threads (export, denoise). A device warm-up still inside the driver can't be given
    /// up on, so it is waited for past `timeout`, up to [`WARM_UP_EXIT_WAIT`]. `false`: a deadline
    /// passed first (the host exits anyway). The app renders nothing afterwards.
    pub fn shutdown(&mut self, timeout: std::time::Duration) -> bool {
        self.release_keep_awake();
        lightcraft_engine::gpu::begin_shutdown();
        #[cfg(not(target_arch = "wasm32"))]
        let t0 = std::time::Instant::now();
        let stopped = self.renderer.shutdown(timeout);
        #[cfg(not(target_arch = "wasm32"))]
        let timeout = timeout.saturating_sub(t0.elapsed());
        let idle = lightcraft_engine::gpu::wait_idle(timeout);
        // The device warm-up is not a render that can be given up on: it can't be called off once
        // it is inside the driver, and a process that ends meanwhile blocks in the Vulkan loader's
        // teardown until it leaves, then crashes there (issue #620: a quit while a slow device
        // start-up was still loading the driver). So it gets the time it needs, past `timeout`
        // (bounded), as dropping the app gives it when the process ends without this.
        #[cfg(not(target_arch = "wasm32"))]
        let idle = lightcraft_engine::gpu::wait_warm_up(WARM_UP_EXIT_WAIT) && idle;
        stopped && idle
    }

    /// Background and queue work. Called before layout on every host pass and, while the window is
    /// hidden, from `Context::run_logic`. It may read the refreshed viewport fields only: never
    /// `i.time`, events, keys or dropped files.
    pub fn logic(&mut self, ctx: &egui::Context) {
        crate::shortcuts::note_os(ctx);
        self.drain_ui_completions(ctx);
        self.ui.note_grid();
        self.sync_prep_settings();
        i18n::set_language(self.ui.language);
        if self.egui_ctx.is_none() {
            self.egui_ctx = Some(ctx.clone());
        }
        // The fork's AccessKit root language and bidi runs follow the locale; presentation only.
        // Compare against the cached string: `Context::language()` allocates on every call, and
        // this runs on every UI pass and every hidden logic tick.
        let language = self.ui.language.code();
        if self.accesskit_language.as_deref() != Some(language) {
            ctx.set_language(Some(language.to_owned()));
            self.accesskit_language = Some(language.to_owned());
        }
        let t0 = monotonic_ms();
        crate::library_open::run_pending(self, ctx);
        self.ui.cancel_stale_grading_pick(&self.session);
        self.note_max_texture_side(ctx);
        self.note_shot_geometry(ctx);
        self.ensure_fonts(ctx);
        // Applying the theme belongs to logic: a host that only calls `logic` (and every hidden
        // tick) must see an Appearance Mode / system-theme change, and the UI pass that follows
        // then draws with the new visuals. `ui` keeps its own call for a settings change made by
        // a command during the same pass; it is a no-op when the theme already matches.
        self.sync_theme(ctx);
        // (also here, for a view changed without a command)
        self.forget_person_from_outside_loupe();
        self.logic_background(ctx);
        // A Local browse visit can change even while the Library panel is hidden.
        crate::panels::left::observe_browse(self, ctx);
        self.perf.logic_ms = monotonic_ms() - t0;
    }

    /// Frame timings once layout is done (`t0`: when layout started).
    fn end_frame(&mut self, ctx: &egui::Context, t0: f64) {
        if self.ui.frame_rate {
            frame_rate::show(ctx, self);
        } else {
            frame_rate::forget(ctx);
        }
        // (the offscreen frame of a screenshot draws a copy of the window's memory: a wheel
        // drag its pointer still holds is not its to end)
        if !self.drawing_offscreen {
            if ctx.will_discard() {
                self.session.media.discard_full_source_frame();
            } else {
                let can_zoom =
                    self.ui.fullscreen || matches!(self.ui.view, state::ViewMode::Detail | state::ViewMode::Compare | state::ViewMode::Reference);
                self.session.media.finish_full_source_frame(can_zoom);
                self.full_demand_stale = false;
            }
            self.expire_full_sources(ctx);
            panels::edit::wheel_pointer_frame_end(self, ctx);
            // The loupe may have been hidden or skipped when the primary button was released.
            self.cancel_stale_spot_stroke();
            if matches!(self.gesture, Some(panels::detail::Gesture::Spot { .. }))
                && ctx.input(|i| !i.pointer.primary_down() || i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
            {
                self.cancel_spot_stroke();
            }
        }
        panels::right::forget_stale_enter_keywords(self, ctx);
        ctx.output(|o| {
            for c in &o.commands {
                if let egui::OutputCommand::CopyText(text) = c {
                    self.copied = Some(text.clone());
                }
            }
        });
        self.open_requested_links(ctx);
        self.perf.frame_ms = monotonic_ms() - t0;
        self.perf.update_ms = self.perf.logic_ms + self.perf.frame_ms;
        self.perf.max_update_ms = self.perf.max_update_ms.max(self.perf.update_ms);
    }

    /// Links opened this pass go to the host's `open_url`, as LightCraft's own links do: those asked of
    /// the framework (its `Link`s, such as the update prompt's What's New), which waits for the app to
    /// open them, and those asked of egui (`Context::open_url`, such as the prompt's Download): the
    /// desktop build leaves out egui's own link opener (eframe without default features), so egui
    /// drops them (issue #3689). A host without `open_url` keeps them for its own integration.
    fn open_requested_links(&mut self, ctx: &egui::Context) {
        use craft::ui::runtime::{frame, open};

        if self.services.open_url.is_none() {
            return;
        }
        let mut urls = Vec::new();
        for request in frame::take_output(ctx).opened {
            if let open::OpenRequest::Url { url, .. } = request {
                urls.push(url);
            } else if let Err(e) = open::run(ctx, &request) {
                self.toast_error(ctx, e);
            }
        }
        ctx.output_mut(|o| {
            o.commands.retain(|c| match c {
                egui::OutputCommand::OpenUrl(open) => {
                    urls.push(open.url.clone());
                    false
                }
                _ => true,
            });
        });
        for url in urls {
            if let Err(e) = crate::links::open(self, &url) {
                self.toast_error(ctx, crate::i18n::tr_format!("Couldn't open {url}: {e}", url = url, e = e));
            }
        }
    }

    /// Ends drags that must not go on, before any panel or dialog sees the frame: Esc gives up a
    /// drag and is taken, so a dialog open over it doesn't also close; and a drag outlives its
    /// button in no layout (full screen and the slideshow don't run the panels that end it).
    /// The frame a button is released in is left to the drop targets, except in full screen, which has none.
    fn end_drags(&mut self, ctx: &egui::Context) {
        if self.drawing_offscreen {
            return;
        }
        let escape_requested = std::mem::take(&mut self.drop_cancel_requested);
        self.end_color_area(ctx, escape_requested);
        if !self.ui.drag_active() {
            return;
        }
        let (esc, down, released) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.pointer.any_down(), i.pointer.any_released()));
        let esc = escape_requested || esc;
        // a release is left to the drop targets, except in full screen, where there are none: the
        // drag ends on that frame, so an Esc on the next one can't find it still going
        if !esc && (down || (released && !self.ui.fullscreen)) {
            return;
        }
        if esc {
            widgets::take_escape(ctx);
        }
        if self.ui.dragging_album.take().is_some() {
            panels::left::forget_hover(self, ctx);
        }
        self.ui.dragging_photos = None;
        self.ui.dragging_section = None;
        self.ui.dragging_keyword = None;
    }

    /// The Colour Range eyedropper's rectangle: Esc during the drag gives up only the rectangle
    /// and is taken, so the tool stays armed, and a tool put down takes it along. The release is
    /// left to [`panels::detail`], which samples it.
    fn end_color_area(&mut self, ctx: &egui::Context, escape_requested: bool) {
        let dragging = matches!(self.gesture, Some(panels::detail::Gesture::ColorArea { .. }));
        let (esc, down, released) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.pointer.any_down(), i.pointer.any_released()));
        let esc = dragging && (escape_requested || esc);
        if esc {
            widgets::take_escape(ctx);
        }
        // (nor does a rectangle outlive its button where the photo isn't drawn to end it)
        if esc || self.ui.tool != "colorRange" || (!down && !released) {
            if dragging {
                self.gesture = None;
            }
            panels::detail::forget_color_area_press(ctx);
        }
    }

    /// Lay out the whole window: input/setup for the known UI phase, then presentation, then the
    /// frame bookkeeping. A hidden `run_logic` never reaches this.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        i18n::set_language(self.ui.language);
        let ctx = ui.ctx().clone();
        self.drain_ui_completions(&ctx);
        if !self.fonts_ready {
            ctx.request_repaint();
            return;
        }
        let escape = std::mem::take(&mut self.text_save_escape) || ctx.input(|i| i.key_pressed(egui::Key::Escape));
        self.sync_theme(&ctx);
        crate::shortcuts::hold_alt_digits(self, &ctx);
        self.ui_pass(&ctx);
        self.draw_window(ui);
        crate::shortcuts::finish_deferred(self, &ctx);
        // Capture for the next input pass using the sidebar visibility and focus just drawn.
        crate::shortcuts::hold_folder_branch_shortcuts(self, &ctx);
        if escape {
            // Keep edits still drawn, such as a field whose own menu used Escape.
            drop(crate::text_field::take_left_behind(&ctx, ctx.viewport_id(), ctx.cumulative_pass_nr()));
        }
        self.capture_ui_completion(&ctx);
    }
}

/// Photo work or an explicit GPU request can start warming up the GPU on a thread that loads the
/// driver. A process that ends while it does crashes inside the driver (issue #620; in CI, tests
/// killed by SIGSEGV after they had passed). The window ends through [`LightcraftApp::shutdown`],
/// which decides that itself; any other end (a test returning, a headless run) passes through here
/// first, so it settles file moves and gives the warm-up time to finish. The web host moves fields
/// out of the app and runs neither worker.
#[cfg(not(target_arch = "wasm32"))]
impl Drop for LightcraftApp {
    fn drop(&mut self) {
        if self.trash_work_needs_exit() {
            let _ = self.finish_background_file_work_at_exit();
            if let Err(e) = self.session.close_library() {
                log::error!("saving the library failed: {e}");
            }
        }
        if !lightcraft_engine::gpu::shutting_down() {
            let _ = lightcraft_engine::gpu::wait_warm_up(WARM_UP_EXIT_WAIT);
        }
    }
}

/// How long ending the process waits for a device warm-up still inside the driver
/// ([`LightcraftApp::shutdown`], and dropping the app without it).
#[cfg(not(target_arch = "wasm32"))]
const WARM_UP_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The photos a command's result says kept their own profile (`keptOwnProfile`, at its top or in its `report`, as a
/// catalog import gives it): 0 when none did.
pub(crate) fn kept_own_profile_count(v: &Value) -> usize {
    let n = v.get("keptOwnProfile").or_else(|| v.get("report")?.get("keptOwnProfile")).and_then(Value::as_u64).unwrap_or(0);
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// The photos that kept their own profile, as every result the app shows says it (`None` when none did): what they
/// were given names a profile made for another camera, so they didn't take all of it. The one wording for command
/// toasts, the file import's summary and the catalog import's result.
pub(crate) fn kept_own_profile_text(n: usize) -> Option<String> {
    (n > 0).then(|| {
        i18n::tr_format!(
            "{n} photo{} kept {} own profile: the profile is made for another camera",
            i18n::plural_s(n),
            if n == 1 { "its" } else { "their" },
            n = n
        )
    })
}

/// "Found 3 faces in 2 photos" for a `faces.detect` result.
pub(crate) fn detect_summary(v: &Value) -> String {
    let photos = v["photos"].as_array().map(Vec::as_slice).unwrap_or_default();
    let counts: Vec<usize> = photos.iter().map(|p| p["faces"].as_array().map_or(0, Vec::len)).collect();
    let (faces, with) = (counts.iter().sum::<usize>(), counts.iter().filter(|n| **n > 0).count());
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match (faces, photos.len()) {
        (0, 1) => "No faces found".into(),
        (0, n) => format!("No faces found in {}", plural(n, "photo")),
        (f, 1) => format!("Found {}", plural(f, "face")),
        (f, _) => format!("Found {} in {}", plural(f, "face"), plural(with, "photo")),
    }
}

/// What the window says about raws that stay on their embedded preview: their names and why, each with its own reason
/// where the reasons differ. `held` has at least one.
pub(crate) fn still_preview_only(held: &[(String, String)]) -> String {
    if let [(name, why)] = held {
        return i18n::tr_format!(
            "{name} is not yet developed from the raw data. Select it and choose Photo → Reload from Disk to try again. {why}",
            name = name,
            why = why
        );
    }
    let same = held.windows(2).all(|two| two[0].1 == two[1].1);
    let why = if same { held[0].1.clone() } else { held.iter().map(|(name, why)| format!("{name}: {why}")).collect::<Vec<_>>().join("; ") };
    i18n::tr_format!(
        "{names} are not yet developed from the raw data. Select them and choose Photo → Reload from Disk to try again. {why}",
        names = held.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", "),
        why = why
    )
}

/// The error toast of a Read Metadata from File or Save Metadata to File (`id`) whose result names photos it couldn't
/// read or write (`None` when it did them all): how many, and the first one's reason. It shows on its own line
/// ([`crate::state::UiState::metadata_failed_toast`]), so a mixed result keeps the profile notice
/// [`LightcraftApp::toast_kept_notices`] gave for the same read beside it.
pub(crate) fn metadata_file_failures(id: &str, v: &Value) -> Option<String> {
    let failed = v["failed"].as_array()?;
    let reason = failed.first()?["error"].as_str().unwrap_or_default();
    let n = failed.len();
    let s = i18n::plural_s(n);
    Some(if id == "photo.saveMetadataToFile" {
        i18n::tr_format!("Couldn't save metadata for {n} photo{}: {reason}", s, n = n, reason = reason)
    } else {
        i18n::tr_format!("Couldn't read metadata for {n} photo{}: {reason}", s, n = n, reason = reason)
    })
}

/// What to say when a SAM 3 download ended while its dialog was closed: the text, and whether it is
/// shown as an error toast. A cancel is told by `cancelled`, not by the error's words.
pub(crate) fn sam_download_ended(download: &lightcraft_engine::segment::DownloadStatus) -> Option<(String, bool)> {
    match &download.error {
        Some(_) if download.cancelled => {
            Some((crate::i18n::tr("SAM 3 download stopped: it resumes where it left off next time.").to_string(), false))
        }
        Some(e) => Some((crate::i18n::tr_format!("The SAM 3 download failed: {e}", e = e), true)),
        None if download.finished => Some((crate::i18n::tr("The SAM 3 model is installed: Object and Describe masks are ready.").to_string(), true)),
        None => None,
    }
}

/// Commands that end a Brush stroke being painted before they run ([`LightcraftApp::run_typed`]): the ones that pick
/// another mask or photo or make a mask or a part of one, and Undo / Redo, which change the strokes under it.
pub(crate) fn brush_stroke_ends_before(id: &str) -> bool {
    matches!(
        id,
        "mask.select"
            | "mask.add"
            | "mask.addComponent"
            | "library.select"
            | "library.next"
            | "library.previous"
            | "library.up"
            | "library.down"
            | "slideshow.next"
            | "slideshow.previous"
            | "edit.undo"
            | "edit.redo"
    )
}

/// The raws Convert to DNG left as they were (`skipped`: `[id, reason]` each, kinds by ID in `skippedKinds`):
/// one line for every kind of reason, with the first photo it applies to and how many more there are.
fn not_converted_message(catalog: &lightcraft_catalog::Catalog, result: &Value) -> Option<String> {
    let mut lines: Vec<(String, String, usize)> = Vec::new();
    for entry in result["skipped"].as_array()? {
        let Some((p, why)) = entry[0].as_u64().and_then(|id| Some((catalog.photo(lightcraft_catalog::PhotoId(id))?, entry[1].as_str()?))) else {
            continue;
        };
        if p.kind != lightcraft_catalog::MediaKind::Raw || p.copy_of.is_some() || p.format.eq_ignore_ascii_case("DNG") {
            continue;
        }
        let kind = result["skippedKinds"][p.id.0.to_string()].as_str().unwrap_or(why).to_string();
        match lines.iter_mut().find(|(k, ..)| *k == kind) {
            Some((.., more)) => *more += 1,
            None => lines.push((kind, format!("{}: {why}", p.file_name), 0)),
        }
    }
    // (a few lines fit on screen; the photos of further kinds are counted)
    const SHOWN: usize = 5;
    let rest: usize = lines.iter().skip(SHOWN).map(|(.., more)| more + 1).sum();
    let mut lines: Vec<_> = lines.into_iter().take(SHOWN).map(|(_, line, more)| if more > 0 { format!("{line} (+{more})") } else { line }).collect();
    if rest > 0 {
        lines.push(format!("(+{rest})"));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod runtime_menu_tests {
    use super::{Caps, ShellInfo, install_runtime_for_host};
    use craft::host::target::{MenuPlacement, Os, Runtime};
    use craft::ui::runtime::windows::WindowHost;

    #[test]
    fn installed_mac_shell_menu_follows_the_host_service() {
        let mut mac = ShellInfo::default();
        mac.os = Os::Mac;
        mac.runtime = Runtime::Native;
        mac.caps = Caps::native(Os::Mac);

        for (native_menu, placement) in [(false, MenuPlacement::InWindow), (true, MenuPlacement::ScreenTop)] {
            let ctx = egui::Context::default();
            install_runtime_for_host(&ctx, mac.clone(), native_menu).unwrap();
            let installed = WindowHost::of(&ctx).shell();
            assert_eq!(installed.menu(), placement);
            assert_eq!(installed.os, Os::Mac);
            assert_eq!(installed.window.chrome, mac.window.chrome);
            assert_eq!(installed.caps, if native_menu { mac.caps } else { mac.caps.difference(Caps::NATIVE_MENU_BAR) });
        }
    }
}
