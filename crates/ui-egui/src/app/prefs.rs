use super::{LightcraftApp, SCREEN_PROFILE, theme};

impl LightcraftApp {
    /// The system's appearance: the host's answer first, then egui's (none: unknown).
    pub fn system_theme(&self, ctx: &egui::Context) -> Option<egui::Theme> {
        self.services.system_theme.as_ref().and_then(|read| read(ctx)).or_else(|| ctx.system_theme())
    }

    /// Whether motion is reduced: the user's choice, else the system's Reduce Motion (off when unknown).
    pub fn reduce_motion(&self) -> bool {
        self.ui.settings.reduce_motion.unwrap_or(self.system_reduce_motion.unwrap_or(false))
    }

    /// Whether there is a system Reduce Motion to follow: a reader that has answered.
    pub(crate) fn system_reduce_motion_available(&self) -> bool {
        self.services.system_reduce_motion.is_some() && self.system_reduce_motion.is_some()
    }

    /// Read the system's Reduce Motion (`services.system_reduce_motion`) at most once a second.
    fn follow_system_reduce_motion(&mut self) {
        let now = self.tick_now();
        if self.system_reduce_motion_read.is_some_and(|t| (0.0..1.0).contains(&(now - t))) {
            return;
        }
        let Some(read) = self.services.system_reduce_motion.as_mut() else { return };
        self.system_reduce_motion_read = Some(now);
        self.system_reduce_motion = read();
    }

    /// Restyle `ctx` when the theme the settings select (Appearance Mode, the dark and light
    /// themes, the system's appearance in Auto) is not the one it shows. A no-op otherwise.
    pub fn sync_theme(&mut self, ctx: &egui::Context) {
        self.follow_system_reduce_motion();
        crate::motion::sync(ctx, self.reduce_motion());
        let wanted = self.ui.settings.theme(self.system_theme(ctx));
        if theme::current(ctx) != Some(wanted) {
            theme::apply_kind(ctx, wanted);
        }
    }

    /// Back from an external editor: pick up the files it saved. Reads `i.focused`, which
    /// `run_logic` does not refresh, so it belongs to the UI phase.
    pub(crate) fn check_external_editor(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.focused);
        if focused && !self.ui.was_focused && !self.ui.external_edits.is_empty() {
            let ids = self.ui.external_edits.clone();
            if let Ok(r) = self.session.execute("photo.reload", &serde_json::json!({"ids": ids})) {
                if r["reloaded"].as_array().is_some_and(|a| !a.is_empty()) {
                    self.toast(ctx, crate::i18n::tr("Updated the edits saved in the external editor"));
                }
                // only failures not reported yet; one that reads again is forgotten
                let failed = r["failed"].as_array().map(Vec::as_slice).unwrap_or_default();
                let new: Vec<_> = failed.iter().filter(|f| !f["id"].as_u64().is_some_and(|id| self.ui.external_failed.contains(&id))).collect();
                if let Some(first) = new.first() {
                    crate::reload::report_read_failures(self, ctx, new.len(), first["error"].as_str().unwrap_or_default());
                }
                self.ui.external_failed = failed.iter().filter_map(|f| f["id"].as_u64()).collect();
            }
        }
        self.ui.was_focused = focused;
    }

    /// Apply settings that act outside the UI state: GPU rendering and window full screen.
    pub(super) fn apply_settings(&mut self, ctx: &egui::Context) {
        use lightcraft_engine::gpu;
        if self.gpu_applied != Some(self.ui.settings.gpu) {
            self.gpu_applied = Some(self.ui.settings.gpu);
            gpu::set_enabled(self.ui.settings.gpu);
        }
        // Apply the preference even in an empty window. Warm up off the UI thread once a library
        // has photos to render, including photos added after startup.
        if !self.session.catalog.is_empty() && !gpu::ready() {
            gpu::warm_up();
        }
        let mb = self.ui.settings.memory_mb;
        // automatic at startup: leave the engine's default alone
        if self.memory_applied != Some(mb) && (mb > 0 || self.memory_applied.is_some()) {
            // 0 = automatic: the default may be under the 64 MB an explicit budget needs
            let _ = self.session.execute("app.memoryBudget", &serde_json::json!({"mb": mb}));
        }
        self.memory_applied = Some(mb);
        let limit = self.ui.settings.hot_pixel_limit;
        if self.hot_pixels_applied != Some(limit) {
            self.hot_pixels_applied = Some(limit);
            // (a value the engine refuses, from a hand-edited file, leaves its limit as it was)
            let _ = self.session.execute("app.hotPixelLimit", &serde_json::json!({"percent": limit}));
        }
        // the monitor profile (Settings ▸ Display): previews follow it from the next frame
        if self.display_applied.as_ref() != Some(&self.ui.settings.display_profile) {
            let path = self.ui.settings.display_profile.clone();
            match lightcraft_engine::display::Display::load_opt(&path) {
                Ok(d) => {
                    self.renderer.set_display(d);
                    self.display_error = None;
                }
                Err(msg) => {
                    // a profile that can't be used: previews are sRGB, the setting is kept
                    self.renderer.set_display(None);
                    log::warn!("display profile: {msg}");
                    self.toast_error(ctx, format!("{}: {msg}", crate::i18n::tr("Display profile not used")));
                    self.display_error = Some(msg);
                }
            }
            self.display_applied = Some(path);
            // none chosen again: the screen's profile is read afresh
            self.screen_profile = None;
            self.screen_profile_read = None;
        }
        self.follow_screen_profile(ctx);
        self.flush_window_fullscreen(ctx);
    }

    /// Read the host state before control commands decide whether preview owns fullscreen.
    pub(super) fn sync_window_fullscreen(&mut self, ctx: &egui::Context) {
        // A discarded layout pass still sees the same host snapshot, before any commands
        // sent in the first pass can take effect.
        if ctx.current_pass_index() != 0 {
            return;
        }
        let (fullscreen, maximized) = ctx.input(|i| (i.viewport().fullscreen, i.viewport().maximized));
        if let Some(fs) = fullscreen {
            // A direct command can queue preview entry against the previous snapshot. Yield to
            // newly reported external fullscreen if no fullscreen command has been sent yet.
            if fs
                && !self.window_is_fullscreen
                && self.fullscreen_preview_entered_window
                && self.ui.window_fullscreen == Some(true)
                && self.window_fullscreen_request_outstanding.is_none()
            {
                self.ui.window_fullscreen = None;
                self.fullscreen_preview_entered_window = false;
            }
            self.window_is_fullscreen = fs;
            if fs {
                if self.fullscreen_preview_entered_window {
                    self.fullscreen_preview_confirmed_window = true;
                }
                if let Some(exit) = &mut self.preview_exit {
                    exit.confirmed_window = true;
                }
            }
        }
        let expired_enter_request = self.poll_fullscreen_ack(ctx, fullscreen);
        // A windowed report only ends the old fullscreen session once there is no native
        // enter request still awaiting acknowledgment.
        let awaiting_enter = self.window_fullscreen_request_outstanding.is_some_and(|(target, _)| target);
        if fullscreen == Some(false) && !awaiting_enter {
            // An expired entry request can still land. Only retire ownership after the
            // host has actually reported the fullscreen state that preview acquired.
            if self.ui.window_fullscreen != Some(true) && std::mem::take(&mut self.fullscreen_preview_confirmed_window) {
                self.fullscreen_preview_entered_window = false;
            }
            // If the host already left a confirmed preview-owned fullscreen externally during
            // Stage 1, no deferred native exit is needed.
            if self.preview_exit.is_some_and(|exit| exit.confirmed_window) {
                self.preview_exit = None;
            }
        }
        self.sync_window_fullscreen_transition(ctx);
        // A preview that borrowed existing or pending fullscreen gets one chance to acquire
        // it if the host reports windowed after the borrowed request has expired.
        if self.fullscreen_preview_check_host
            && (fullscreen == Some(true) || (self.ui.window_fullscreen.is_none() && self.window_fullscreen_request_outstanding.is_none()))
        {
            self.fullscreen_preview_check_host = false;
            if fullscreen == Some(false) {
                self.ui.window_fullscreen = Some(true);
                self.fullscreen_preview_entered_window = true;
            }
        }
        if fullscreen == Some(false) && !awaiting_enter {
            let preview_owns_cleanup = self.fullscreen_preview_entered_window || self.preview_exit.is_some();
            if !preview_owns_cleanup && std::mem::take(&mut self.window_maximized_before_fullscreen) {
                // On Windows, a failed manual two-step entry already sent `Maximized(false)`.
                // Restore maximized state so the window is not left stranded unmaximized.
                if expired_enter_request && ctx.os() == egui::os::OperatingSystem::Windows && maximized != Some(true) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                }
            }
        }
        if let Some(deadline) = self.window_maximize_restore_deadline {
            let remaining = deadline - self.tick_now();
            if fullscreen == Some(false) || remaining <= 0.0 {
                self.window_maximize_restore_deadline = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            }
        }
    }

    /// Track acknowledgment of an in-flight native full-screen request, returning `true` if a
    /// `Fullscreen(true)` request just expired while the host still reported windowed.
    fn poll_fullscreen_ack(&mut self, ctx: &egui::Context, fullscreen: Option<bool>) -> bool {
        let Some((target, deadline)) = self.window_fullscreen_request_outstanding else {
            return false;
        };
        let remaining = deadline - self.tick_now();
        if fullscreen == Some(target) || remaining <= 0.0 {
            let expired_enter = target && fullscreen == Some(false) && remaining <= 0.0;
            self.window_fullscreen_request_outstanding = None;
            expired_enter
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            false
        }
    }

    /// Advance a deferred two-stage preview exit after a non-discarded UI pass.
    ///
    /// Stage 1 marks that at least one workspace frame has been presented inside the still-
    /// fullscreen window and requests a repaint; Stage 2 queues `Fullscreen(false)` so the
    /// trailing flush dispatches it on the following frame.
    pub(super) fn advance_preview_exit(&mut self, ctx: &egui::Context) {
        let Some(exit) = &mut self.preview_exit else {
            return;
        };
        if self.ui.fullscreen {
            return;
        }
        if !exit.workspace_presented {
            if !self.last_presented_fullscreen {
                exit.workspace_presented = true;
            }
            ctx.request_repaint();
        } else {
            self.preview_exit = None;
            if self.ui.window_fullscreen.is_none() {
                self.ui.window_fullscreen = Some(false);
            }
        }
    }

    /// Effective native window full-screen state, accounting for any queued or in-flight request
    /// that the host viewport has not yet reported back.
    pub(crate) fn effective_window_fullscreen(&self) -> bool {
        self.ui
            .window_fullscreen
            .or(self.window_fullscreen_request_outstanding.map(|(target, _)| target))
            .or_else(|| self.window_fullscreen_transition.map(|t| t.target))
            .unwrap_or(self.window_is_fullscreen)
    }

    /// Whether a native window full-screen transition is currently in flight (used by the Windows
    /// host to suppress DWM restore/maximize animations while the window changes state).
    pub fn window_fullscreen_transitioning(&self) -> bool {
        self.window_fullscreen_transition.is_some()
    }

    /// Whether `draw_window` and the loupe should present the full-screen preview layout on this
    /// frame. While entering native full screen, this holds `hold_preview` (the workspace layout
    /// drawn on the previous frame) so preview never flashes at the windowed size; exiting preview
    /// leaves photo-only presentation immediately in Stage 1 before Stage 2 flushes
    /// `Fullscreen(false)`.
    pub(crate) fn presenting_fullscreen(&self) -> bool {
        self.window_fullscreen_transition.map_or(self.ui.fullscreen, |t| t.hold_preview)
    }

    /// Wait for the host state and a settled resize before switching layouts. Windows can report
    /// fullscreen/maximized before its final resize, so the first changed size is not enough.
    /// The bounded fallback also covers hosts that ignore fullscreen or keep the same size.
    fn sync_window_fullscreen_transition(&mut self, ctx: &egui::Context) {
        let now = self.tick_now();
        let Some(transition) = &mut self.window_fullscreen_transition else {
            return;
        };
        let (host_fs, host_max, size) = ctx.input(|i| (i.viewport().fullscreen, i.viewport().maximized, i.content_rect().size()));
        let host_ready = host_fs == Some(transition.target) && (!transition.expect_maximized || host_max == Some(true));
        let settled = if !host_ready || (!self.headless_host && (size - transition.start_size).length_sq() <= 1.0) {
            transition.stable_size = None;
            false
        } else if self.headless_host {
            true
        } else if let Some((previous, since)) = transition.stable_size
            && previous == size
        {
            now - since >= 0.032
        } else {
            transition.stable_size = Some((size, now));
            false
        };
        if settled || now >= transition.deadline {
            self.window_fullscreen_transition = None;
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// Deliver a queued native window full-screen change to the host viewport immediately.
    ///
    /// On Windows (`winit#4756`), `winit` keeps `WS_MAXIMIZE` when entering borderless full screen
    /// from a maximized window, causing a black taskbar strip and mis-restored placement on exit;
    /// restore from maximized first and re-maximize after leaving full screen.
    pub(super) fn flush_window_fullscreen(&mut self, ctx: &egui::Context) -> bool {
        let Some(on) = self.ui.window_fullscreen.take() else {
            return false;
        };
        let keep_apart = ctx.os() == egui::os::OperatingSystem::Windows;
        let (host_fs, host_max, start_size) = ctx.input(|i| (i.viewport().fullscreen, i.viewport().maximized, i.content_rect().size()));
        let reverses_request = self.window_fullscreen_request_outstanding.is_some_and(|(target, _)| target != on);
        let now = self.tick_now();
        let ack_timeout = std::time::Duration::from_secs(2);
        let mut restored_maximized = false;
        if on {
            // An unacknowledged exit flushed earlier may already have queued `Maximized(true)`.
            // Carry over the restore obligation only while that exit is still in flight; a new
            // preview after a completed exit reads only the host's current maximized state.
            if keep_apart
                && ((!self.window_is_fullscreen && host_max == Some(true)) || (reverses_request && self.window_maximize_restore_deadline.is_some()))
            {
                self.window_maximize_restore_deadline = None;
                self.window_maximized_before_fullscreen = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
            } else {
                self.window_maximize_restore_deadline = None;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            if keep_apart && std::mem::take(&mut self.window_maximized_before_fullscreen) {
                restored_maximized = true;
                self.window_maximize_restore_deadline = Some(now + ack_timeout.as_secs_f64());
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
        self.window_is_fullscreen = on;
        // Give the host longer to acknowledge than the layout can safely stay frozen, but
        // eventually trust the viewport again if the host ignores the command.
        self.window_fullscreen_request_outstanding = Some((on, now + ack_timeout.as_secs_f64()));
        ctx.request_repaint_after(ack_timeout);

        if let Some(transition) = &mut self.window_fullscreen_transition {
            // Both requests can reach the host even when the latest target matches the old
            // snapshot. Keep holding presentation and the Windows animation guard.
            if transition.target != on {
                transition.target = on;
                transition.expect_maximized = restored_maximized;
                transition.stable_size = None;
                transition.deadline = now + 0.15;
            }
        } else if host_fs == Some(!on) || reverses_request || (restored_maximized && host_max != Some(true)) {
            self.window_fullscreen_transition = Some(crate::WindowFullscreenTransition {
                target: on,
                expect_maximized: restored_maximized,
                hold_preview: self.last_presented_fullscreen,
                start_size,
                stable_size: None,
                deadline: now + 0.15,
            });
        }
        if self.window_fullscreen_transition.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        true
    }

    /// Follow the host's screen profile while no display profile is chosen.
    fn follow_screen_profile(&mut self, ctx: &egui::Context) {
        if matches!(self.services.screen_profile, Some(crate::ScreenProfile::Poll(_))) {
            if !self.ui.settings.display_profile.is_empty() {
                return;
            }
            // Detect monitor and profile changes on hosts that need to be polled, even when idle.
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
            let now = self.tick_now();
            if self.screen_profile_read.is_some_and(|t| (0.0..1.0).contains(&(now - t))) {
                return;
            }
            self.screen_profile_read = Some(now);
        }
        self.apply_screen_profile();
    }

    /// Read the screen's profile now and show previews through it (sRGB without one).
    pub(crate) fn apply_screen_profile(&mut self) {
        let automatic = self.ui.settings.display_profile.is_empty();
        let icc = match self.services.screen_profile.as_mut() {
            Some(crate::ScreenProfile::Poll(read)) if automatic => read(),
            Some(crate::ScreenProfile::Watch(watch)) => {
                let icc = watch(automatic);
                if !automatic {
                    return;
                }
                icc
            }
            _ => return,
        };
        if icc == self.screen_profile {
            return;
        }
        let display = icc.as_deref().and_then(|bytes| match lightcraft_engine::display::Display::from_bytes(SCREEN_PROFILE, bytes) {
            Ok(d) => Some(std::sync::Arc::new(d)),
            Err(msg) => {
                // a profile we can't use: previews stay sRGB, as before #787
                log::warn!("screen profile: {msg}");
                None
            }
        });
        self.renderer.set_display(display);
        self.screen_profile = icc;
    }
}
