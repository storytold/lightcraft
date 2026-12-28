use super::{GESTURE_TIMEOUT_MS, InjectedDrop, InjectedPress, LightcraftApp, drop_overlay, import, panels};

/// The buttons that hold a drag: a side button press while one is down is ignored ([`LightcraftApp::take_side_buttons`]).
const HELD_BUTTONS: [egui::PointerButton; 3] = [egui::PointerButton::Primary, egui::PointerButton::Secondary, egui::PointerButton::Middle];

impl LightcraftApp {
    /// Preserve the currently queued handles while a prompt or blocking library window owns
    /// drops. Hosts call this in their UI phase even if the app is not ready to draw yet.
    pub fn defer_dropped_files(&mut self) {
        self.deferred_dropped_file_count = self.dropped_files.len();
    }

    /// Take the host's dropped files, exactly once. The queue is filled by `raw_input_hook`, so a
    /// hidden logic tick can never replay the last pass's drop. Web hosts call this in their UI
    /// phase (they need `bytes_async`, which is not available on a native file path).
    pub fn take_dropped_files(&mut self) -> Vec<egui::DroppedFileHandle> {
        self.deferred_dropped_file_count = 0;
        std::mem::take(&mut self.dropped_files)
    }

    /// Take only drops that did not wait behind a prompt or blocking library window.
    /// Hosts call this in the UI phase to refuse fresh arrivals behind an ordinary dialog
    /// while preserving the earlier protected prefix for a later pass.
    pub fn take_unprotected_dropped_files(&mut self) -> Vec<egui::DroppedFileHandle> {
        if self.deferred_dropped_file_count == 0 {
            return self.take_dropped_files();
        }
        self.dropped_files.split_off(self.deferred_dropped_file_count.min(self.dropped_files.len()))
    }

    /// Import native drops as presets, face models or photos.
    pub(super) fn import_dropped_files(&mut self, ctx: &egui::Context) {
        // A drop that waited behind a prompt or the library window is not dropped again just
        // because a dialog, Lightroom catalog import, a running Synchronize Folder or the import
        // a library open started is still running when the barrier goes. Keep it queued and try
        // the next pass. A drop made outside the barrier keeps the deliberate "close the
        // dialog"/"An import is running" refusal below.
        if self.deferred_dropped_file_count > 0
            && (self.ui.dialog.is_some() || self.lightroom.is_some() || self.sync_run.is_some() || import::running(self))
        {
            // Only the earlier barrier-held prefix waits. Fresh drops must still be handled
            // under the current dialog/import policy instead of inheriting that protection.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let fresh = self.take_unprotected_dropped_files();
                self.handle_dropped_files(ctx, fresh);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let dropped = self.take_dropped_files();
        if dropped.is_empty() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.handle_dropped_files(ctx, dropped);
        #[cfg(target_arch = "wasm32")]
        let _ = (dropped, ctx);
    }

    /// Files dropped on the window: face models open their licence dialog, presets import as
    /// presets, photos and folders go to the import review (or straight in, Settings ▸ Import).
    #[cfg(not(target_arch = "wasm32"))]
    fn handle_dropped_files(&mut self, ctx: &egui::Context, dropped: Vec<egui::DroppedFileHandle>) {
        let dropped: Vec<String> =
            dropped.iter().map(|f| egui::DroppedFile::path(f.as_ref()).to_string_lossy().to_string()).filter(|p| !p.is_empty()).collect();
        if dropped.is_empty() {
            return;
        }
        // a dialog is on screen: the review would replace it, losing what it holds
        if self.ui.dialog.is_some() {
            self.toast(ctx, crate::i18n::tr("Close the open dialog, then drop the files again"));
            return;
        }
        let drop = drop_overlay::classify(dropped);
        if let Some(model) = drop.models.first() {
            // no library open yet (the launch list, a library that failed to open): its licence
            // dialog would open behind the window that owns input. The drop is refused like a
            // preset; photos below still wait for the library chosen.
            if panels::library_problem::holds_drops(self) {
                self.toast(ctx, crate::i18n::tr("Open a library first, then drop the model again"));
            } else if let Err(e) = panels::faces::open_dialog(self, model) {
                self.toast(ctx, e);
            }
        }
        if !drop.presets.is_empty() {
            // presets live in a library: with none open they would go with the session it replaces
            if panels::library_problem::holds_drops(self) {
                self.toast(ctx, crate::i18n::tr("Open a library first, then drop the presets again"));
            } else {
                let _ = self.run("file.importPresets", serde_json::json!({"paths": drop.presets}));
            }
        }
        if drop.photos.is_empty() {
            return;
        }
        // no library open yet (the launch list, a library that failed to open): they wait for one
        let Some(photos) = panels::library_problem::hold_dropped(self, ctx, drop.photos) else { return };
        if self.lightroom.is_some() {
            self.toast(ctx, crate::i18n::tr("Finish Lightroom catalog import before adding photos"));
            return;
        }
        if import::running(self) {
            self.toast(ctx, crate::i18n::tr("An import is running"));
            return;
        }
        let started = if self.ui.settings.import_dropped_directly {
            // read and added on a worker thread (dropped folders can be large, or on a slow drive)
            import::start_paths(self, photos).map(|_| ())
        } else {
            import::open(self, photos).map(|_| ())
        };
        if let Err(e) = started {
            self.toast(ctx, e);
        }
    }

    /// Whether a batch may be cut at a Tab press (#7023). Not while a dialog, a prompt, the blocking library window,
    /// an update prompt or a library waiting to open owns the keyboard: their barriers drop the keys they do not let
    /// through, which the part held back for a later pass would escape, and reach whatever has the keyboard then.
    fn tab_split_allowed(&self) -> bool {
        self.ui.dialog.is_none()
            && !panels::notices::blocks_input(self)
            && !panels::library_problem::blocks_dialog_input(self)
            && !crate::updates_ui::blocks_input(self)
            && !crate::library_open::blocks_input(self)
    }

    /// A file dropped by the host, kept for the next UI pass (web hosts consume their own queue).
    fn queue_dropped_files(&mut self, raw: &mut egui::RawInput) {
        if !raw.dropped_files.is_empty() {
            self.dropped_files.append(&mut raw.dropped_files);
        }
    }

    /// Take the host's dropped files once and inject synthetic events (pointer events one per
    /// frame; key sequences up to the release).
    ///
    /// The hook also runs before a hidden logic-only tick, so it injects at most one batch and
    /// keeps that batch in flight until a completed UI pass consumed it. It never injects while
    /// the fonts are not installed (the pass would draw nothing and the events would be lost).
    ///
    /// Then the mouse's Back / Forward buttons are taken out of the input, the host's and the
    /// injected ones alike ([`Self::take_side_buttons`]).
    pub fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let prefix = self.folder_shortcut_prefix_len.take().unwrap_or(0).min(raw.events.len());
        raw.events.splice(prefix..prefix, std::mem::take(&mut self.after_folder_shortcut));
        self.hold_user_edits(ctx, raw);
        // A hidden tick must still discard its Back/Forward presses in take_side_buttons.
        // The host replays the other events, so split them when a visible pass can draw.
        if raw.viewports.get(&raw.viewport_id).and_then(egui::ViewportInfo::visible) != Some(false)
            && let Some(end) = [
                crate::shortcuts::folder_branch_batch_end(self, ctx, raw.events.iter()),
                // a Left/Right press and a Tab press are not in one pass: the Tab moves the focus the press goes by (#7023)
                self.tab_split_allowed().then(|| crate::shortcuts::tab_batch_end(raw.events.iter())).flatten(),
            ]
            .into_iter()
            .flatten()
            .min()
        {
            self.after_folder_shortcut = raw.events.split_off(end);
            ctx.request_repaint();
        }
        self.host_clipboard = raw.events.iter().any(|e| matches!(e, egui::Event::Cut | egui::Event::Paste(_)));
        self.host_pastes = u32::try_from(raw.events.iter().filter(|e| matches!(e, egui::Event::Paste(_))).count()).unwrap_or(u32::MAX);
        self.prepare_raw_input(ctx, raw);
        panels::detail::prepare_brush_wheel(self, ctx, raw);
        let held = ctx.input(|i| HELD_BUTTONS.map(|b| i.pointer.button_down(b)));
        self.take_side_buttons(raw, held);
        // The framework routes Escape to its captured press or focused control and removes it
        // from egui input. The app's drop targets must see that cancellation too, before a
        // primary release in the same pass can commit a drop. Keep the key for the framework.
        let escape = raw.events.iter().any(|event| matches!(event, egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. }));
        let area = matches!(self.gesture, Some(panels::detail::Gesture::ColorArea { .. }));
        self.drop_cancel_requested |= (self.ui.drag_active() || area) && escape;
        self.text_save_escape |= escape;
        // Decide the app-owned bare panel shortcut before the framework's Tab traversal. Then
        // retain clipboard events on the actual input egui gets for the shortcut pass.
        crate::shortcuts::reserve_panel_tab(ctx, raw);
        crate::shortcuts::note_clipboard(ctx, raw);
        if !self.after_folder_shortcut.is_empty() {
            self.folder_shortcut_prefix_len = Some(raw.events.len());
        }
        if self.synthetic_in_flight {
            self.synthetic_input_len = raw.events.len();
        }
    }

    /// A batch a hidden logic tick took is still in flight: the host hands that tick's input, the
    /// batch with it, to the next pass, ahead of what came since. What came since waits for the
    /// pass after it when it is the user's editing of a field naming a program Edit In starts, so
    /// that it never shares a pass with a batch that may edit there (#2551). It comes back first.
    fn hold_user_edits(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !(self.synthetic_in_flight && self.synthetic_edits) {
            raw.events.splice(0..0, std::mem::take(&mut self.held_input));
            return;
        }
        let since = self.synthetic_input_len.min(raw.events.len());
        if !self.held_input.is_empty() || user_edits_a_program(ctx, &raw.events[since..]) {
            self.held_input.extend(raw.events.drain(since..));
            ctx.request_repaint();
        }
    }

    /// Take the mouse's Back / Forward button events (`Extra1` / `Extra2`) out of `raw` and keep
    /// their presses for this host frame's UI pass's shortcuts (issue #3303). egui treats any pressed
    /// button as the start of a click or drag: left in, Back pressed over a slider would set it
    /// to the pointer, on the photo navigation is about to switch to. A press is kept only when no
    /// other button (primary, secondary or middle) was down at that point of the batch (`held` is
    /// their state before the batch): a press made mid-drag is ignored even when the drag's release
    /// follows it in the same batch. `PointerGone` leaves that state as it is, as egui does: a
    /// slider held while the pointer leaves the window keeps dragging until the release.
    ///
    /// Presses an earlier call kept are dropped first: no UI pass took them, because the host ran a
    /// hidden logic-only tick (the window minimized or occluded). The host hands that tick's other
    /// input to the next visible pass, but a press made while the photo could not be seen must not
    /// step it once the window is back.
    fn take_side_buttons(&mut self, raw: &mut egui::RawInput, mut held: [bool; 3]) {
        self.side_button_presses.clear();
        raw.events.retain(|event| match event {
            egui::Event::PointerButton { button: button @ (egui::PointerButton::Extra1 | egui::PointerButton::Extra2), pressed, .. } => {
                if *pressed && !held.contains(&true) {
                    self.side_button_presses.push(*button);
                }
                false
            }
            egui::Event::PointerButton { button, pressed, .. } => {
                if let Some(slot) = HELD_BUTTONS.iter().position(|b| b == button) {
                    held[slot] = *pressed;
                }
                true
            }
            _ => true,
        });
    }

    /// [`Self::raw_input_hook`] up to the Back / Forward buttons and the clipboard events the
    /// shortcuts keep.
    fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        super::shell::prepare(self, ctx);
        let file = |p: &String| (!p.is_empty()).then(|| std::path::PathBuf::from(p));
        if !self.drop_pending.is_empty() {
            raw.dropped_files = std::mem::take(&mut self.drop_pending)
                .into_iter()
                .map(|p| std::sync::Arc::new(InjectedDrop(p.into())) as egui::DroppedFileHandle)
                .collect();
        }
        if !self.drop_hover.is_empty() {
            raw.hovered_files = self.drop_hover.iter().map(|p| egui::HoveredFile { path: file(p), ..Default::default() }).collect();
        }
        // Queue after injecting, so a `ui.dropFiles` request is consumed exactly once by the UI phase.
        self.queue_dropped_files(raw);
        // Track the real host modifier state separately from the app's synthetic ownership. A host
        // change means the host now owns the modifier state: relinquish any synthetic claim and do
        // not later synthesise a release for a key that is physically held.
        if let Some(host_mods) = raw.events.iter().rev().find_map(|event| match event {
            egui::Event::ModifiersChanged(modifiers) => Some(*modifiers),
            _ => None,
        }) {
            self.host_mods = host_mods;
            self.synthetic_mods = egui::Modifiers::NONE;
            self.synthetic_mods_release = false;
        }
        // A prompt owns all input. On its first host frame this also removes pointer/touch input
        // before egui computes its hit test; later frames keep only key releases, the prompt's own
        // keys, and AccessKit actions targeted at a prompt button. See `notices::filter_raw_input`.
        let batch_in_flight = self.synthetic_in_flight;
        if crate::panels::notices::prepare_raw_input(self, ctx, raw) {
            // A prompt appearing during a synthetic drag must abort the drag, not let its remaining
            // move/release events act under the prompt or after it is dismissed. If a whole batch
            // was already injected, it is unsafe as well: this frame's prompt filter drops it
            // before a panel sees it, so it must not report a successful delivery.
            self.cancel_gestures_for_barrier(batch_in_flight, "a modal prompt appeared");
            self.queue_pointer_cleanup();
        }
        // A library waiting to open owns the keyboard: no key or text reaches a background widget.
        crate::library_open::filter_raw_input(self, raw);
        // Enforce the stall deadline before injecting another event: a request that expired during
        // a long frame gap must not get one more event on the frame that resumes.
        self.expire_gestures();
        // A canceled press is released by resetting egui's pointer state before its next input
        // pass, even while another batch is in flight or the fonts are not ready, so the pointer
        // cannot stay down. No move/release event is injected: either could start a drag or
        // become a click on the widget being canceled.
        self.apply_pointer_cleanup(ctx, raw);
        if !self.fonts_ready || self.synthetic_in_flight {
            return;
        }
        if self.drop_gestures_stale_before_injection(ctx) {
            // The stale check can cancel the head gesture while its press is already down.
            self.apply_pointer_cleanup(ctx, raw);
            return;
        }
        // the frame after a synthetic release / key: restore the host's physical modifiers, not
        // necessarily NONE (Shift may still be held while a synthetic Alt gesture is released)
        if std::mem::take(&mut self.synthetic_mods_release) && self.synthetic_mods != egui::Modifiers::NONE {
            self.synthetic_mods = egui::Modifiers::NONE;
            raw.events.push(egui::Event::ModifiersChanged(self.host_mods));
        }
        if self.synthetic.is_empty() || !self.after_folder_shortcut.is_empty() {
            crate::panels::edit::prepare_keys(self, ctx, raw);
            return;
        }
        let pointer =
            |e: &egui::Event| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. });
        let n = if pointer(&self.synthetic[0]) {
            1
        } else {
            // a key sequence up to its release; a key held down (no release yet) stops before the
            // pointer events that follow, which then still come one per frame
            let release = self.synthetic.iter().position(|e| matches!(e, egui::Event::Key { pressed: false, .. })).map(|i| i + 1);
            let next_pointer = self.synthetic.iter().position(pointer);
            match (release, next_pointer) {
                (Some(r), Some(q)) => r.min(q),
                (r, q) => r.or(q).unwrap_or(self.synthetic.len()),
            }
        };
        // The host's events come first in the pass, so a synthetic Left/Right press and a host Tab press (or the other
        // way round) are split like two host ones (#7023).
        let n = [
            crate::shortcuts::folder_branch_batch_end(self, ctx, raw.events.iter().chain(&self.synthetic[..n])),
            self.tab_split_allowed().then(|| crate::shortcuts::tab_batch_end(raw.events.iter().chain(&self.synthetic[..n]))).flatten(),
        ]
        .into_iter()
        .flatten()
        .min()
        .map_or(n, |end| end.saturating_sub(raw.events.len()));
        if n == 0 {
            // A host action got this pass. Leave the synthetic shortcut and its completion in
            // the injection queue until the sidebar has drawn.
            ctx.request_repaint();
            crate::panels::edit::prepare_keys(self, ctx, raw);
            return;
        }
        // What a synthetic pass that may edit text changes in the fields naming a program Edit In
        // starts is taken back (#2551), so the user's own typing there never shares a pass with
        // such a batch: it waits for the next one. A batch that only moves the pointer, scrolls or
        // zooms, with no modifier of the client's held, edits nothing and goes ahead. An assistive
        // technology's request (set the value, replace the selection) is the user's too: clients
        // cannot send those. One naming such a field sets it without its focus.
        let edits = self.synthetic_mods != egui::Modifiers::NONE
            || !self.synthetic[..n].iter().all(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseWheel { .. } | egui::Event::Zoom(_)));
        if edits && user_edits_a_program(ctx, &raw.events) {
            ctx.request_repaint();
            crate::panels::edit::prepare_keys(self, ctx, raw);
            return;
        }
        // A press needs the pointer at its position before the button event; the move that is
        // itself the first event is delivered by the drain below, so it must not be sent twice.
        if let Some(egui::Event::PointerButton { pos: p, .. }) = self.synthetic.first() {
            raw.events.push(egui::Event::PointerMoved(*p));
        }
        // egui's `input.modifiers` follow `ModifiersChanged` events, not the modifiers carried by
        // pointer/key events: announce the injected events' modifiers (held from button down to
        // the frame after up), so ⌥-drag, ⇧-click … work through the control channel
        let carried = self.synthetic[..n].iter().find_map(|e| match e {
            egui::Event::PointerButton { pressed, modifiers, .. } => Some((*modifiers, !pressed)),
            egui::Event::Key { modifiers, .. } => Some((*modifiers, true)),
            _ => None,
        });
        if let Some((m, ends)) = carried {
            if m != self.synthetic_mods {
                self.synthetic_mods = m;
                raw.events.push(egui::Event::ModifiersChanged(m));
            }
            self.synthetic_mods_release = ends;
        }
        let blocked_by_prompt = self.synthetic[..n].iter().any(|event| !crate::panels::notices::prompt_allows_event(self, event));
        let head = self.head_gesture();
        if let Some(head) = head {
            let gesture = &mut self.pending_gestures[head];
            for event in &self.synthetic[..n] {
                match event {
                    egui::Event::PointerButton { button, pressed: true, .. } => {
                        gesture.pressed = Some(InjectedPress { button: *button });
                    }
                    egui::Event::PointerButton { button, pressed: false, .. }
                        if gesture.pressed.as_ref().is_some_and(|press| press.button == *button) =>
                    {
                        gesture.pressed = None;
                    }
                    _ => {}
                }
            }
            gesture.started = true;
            gesture.remaining_events = gesture.remaining_events.saturating_sub(n);
        }
        raw.events.extend(self.synthetic.drain(..n));
        // The same barrier applies after injection: only the prompt's own keys and targeted
        // AccessKit actions survive; host input and `ui.text`/clipboard never reach the background.
        crate::panels::notices::filter_raw_input(self, raw);
        if blocked_by_prompt && let Some(index) = head {
            // A settled prompt is already laid out, so this is not the prompt-creation-cancels-all
            // path: only the gesture whose batch the barrier removed fails. Allowed prompt keys,
            // pointer input and targeted AccessKit actions still report a successful delivery.
            let gesture = self.pending_gestures.remove(index);
            self.cancel_gesture_events(&gesture, true);
            let _ = gesture.reply.send(serde_json::json!({
                "ok": false,
                "error": format!("{} canceled: the open modal prompt blocked this input", gesture.method),
            }));
        }
        // The 5 s deadline is a delivery-stall limit, not a limit on a gesture's frame count: a
        // drag feeds one event per host frame, so every batch that the app consumes proves the UI
        // is alive and restarts the clock for the whole queue.
        let now = self.tick_now_ms();
        for gesture in &mut self.pending_gestures {
            gesture.deadline_ms = now + GESTURE_TIMEOUT_MS;
        }
        self.synthetic_in_flight = true;
        self.synthetic_edits = edits;
        crate::panels::edit::prepare_keys(self, ctx, raw);
    }
}

/// The user's `events` edit a field naming a program Edit In starts: the focused one, or the one an
/// assistive technology's request names.
fn user_edits_a_program(ctx: &egui::Context, events: &[egui::Event]) -> bool {
    events.iter().any(crate::dialogs::settings::program_field_targeted)
        || crate::dialogs::settings::program_field_focused(ctx)
            && events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Text(_)
                        | egui::Event::Paste(_)
                        | egui::Event::Cut
                        | egui::Event::Ime(_)
                        | egui::Event::AccessKitActionRequest(_)
                        | egui::Event::Key { pressed: true, .. }
                )
            })
}

#[cfg(test)]
mod drop_tests {
    #[test]
    fn photo_sidecars_are_not_presets() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let dropped = v(&["/a/IMG_1.CR2", "/a/IMG_1.xmp", "/a/IMG_2.jpg", "/a/IMG_2.jpg.XMP", "/a/Look.xmp", "/b/IMG_1.xmp"]);
        let (presets, photos) = crate::split_presets(dropped);
        assert_eq!(photos, v(&["/a/IMG_1.CR2", "/a/IMG_2.jpg"]));
        assert_eq!(presets, v(&["/a/Look.xmp", "/b/IMG_1.xmp"]));
    }

    #[test]
    fn detection_results_are_summarised_in_words() {
        let r =
            |counts: &[usize]| serde_json::json!({"photos": counts.iter().map(|n| serde_json::json!({"faces": vec![0; *n]})).collect::<Vec<_>>()});
        assert_eq!(crate::app::detect_summary(&r(&[0])), "No faces found");
        assert_eq!(crate::app::detect_summary(&r(&[1])), "Found 1 face");
        assert_eq!(crate::app::detect_summary(&r(&[3])), "Found 3 faces");
        assert_eq!(crate::app::detect_summary(&r(&[0, 0])), "No faces found in 2 photos");
        assert_eq!(crate::app::detect_summary(&r(&[2, 0, 1])), "Found 3 faces in 2 photos");
        assert_eq!(crate::app::detect_summary(&serde_json::json!({})), "No faces found in 0 photos");
    }

    #[test]
    fn dropped_face_models_are_told_apart() {
        for p in ["/a/model.onnx", "/a/dir/M.ONNX"] {
            assert!(crate::is_model_file(p), "{p}");
        }
        for p in ["/a/model.onnx.jpg", "/a/onnx", "/a/b.png"] {
            assert!(!crate::is_model_file(p), "{p}");
        }
    }

    #[test]
    fn dropped_presets_are_told_apart_from_photos() {
        for p in ["/a/Look.lrtemplate", "/a/b.XMP", "/a/pack.zip", "/a/x.lcpreset", "/a/Magic Hour.mplumpack", "/a/Pop.lmp", "/a/Bundle.LMP"] {
            assert!(crate::is_preset_file(p), "{p}");
        }
        for p in ["/a/IMG_1.CR2", "/a/b.dng", "/a/c.jpg", "/a/folder"] {
            assert!(!crate::is_preset_file(p), "{p}");
        }
    }
}
