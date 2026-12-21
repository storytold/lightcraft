//! WebGL loss stops editing until an explicit reload. Backup stays outside the render loop.

#[derive(Default)]
struct State {
    active: bool,
    restored: bool,
    revision: u64,
    pending: Option<(Option<u32>, u64)>,
    reload_ready: bool,
}

impl State {
    fn lost(&mut self) {
        self.active = true;
        self.restored = false;
        self.revision = self.revision.wrapping_add(1);
        self.reload_ready = false;
    }

    fn restored(&mut self) {
        if self.active {
            self.restored = true;
        }
    }

    fn begin(&mut self) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.reload_ready = false;
        self.pending = Some((None, self.revision));
        true
    }

    fn started(&mut self, id: u32) {
        if let Some((pending, _)) = &mut self.pending {
            *pending = Some(id);
        }
    }

    fn failed(&mut self) {
        self.pending = None;
        self.reload_ready = false;
    }

    /// An older File backup or an earlier attempt cannot authorize this reload.
    fn finish(&mut self, id: u32, success: bool) -> bool {
        let Some((Some(pending), revision)) = self.pending else { return false };
        if id != pending {
            return false;
        }
        self.pending = None;
        self.reload_ready = success && revision == self.revision;
        true
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use dom::{active, backup_completed, dismiss, install, paused_message, request_backup};

#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::rc::Rc;

    use lightcraft_ui_egui::i18n::tr;
    use wasm_bindgen::{JsCast, prelude::*};
    use web_sys::{HtmlButtonElement, HtmlDialogElement, HtmlElement};

    use super::State;

    thread_local! {
        static PANEL: RefCell<Option<Rc<Panel>>> = const { RefCell::new(None) };
    }

    struct Panel {
        state: RefCell<State>,
        dialog: HtmlDialogElement,
        title: HtmlElement,
        explanation: HtmlElement,
        backup: HtmlButtonElement,
        reload: HtmlButtonElement,
        status: HtmlElement,
    }

    pub(crate) fn paused_message() -> String {
        tr("Editing is paused after graphics loss. Back up the library, then reload to continue.").to_string()
    }

    pub(crate) fn active() -> bool {
        PANEL.with(|slot| slot.borrow().as_ref().is_some_and(|panel| panel.state.borrow().active))
    }

    fn panel() -> Option<Rc<Panel>> {
        PANEL.with(|slot| slot.borrow().clone())
    }

    impl Panel {
        fn new() -> Result<Self, JsValue> {
            let doc = web_sys::window().and_then(|w| w.document()).ok_or_else(|| JsValue::from_str("no document"))?;
            let dialog: HtmlDialogElement = doc.create_element("dialog")?.dyn_into()?;
            dialog.set_id("lightcraft_graphics_recovery");
            dialog.set_attribute("role", "alertdialog")?;
            dialog.set_attribute("aria-modal", "true")?;
            dialog.set_attribute("aria-labelledby", "lightcraft_graphics_title")?;
            dialog.set_attribute("aria-describedby", "lightcraft_graphics_explanation")?;
            dialog.set_tab_index(-1);
            // System colours preserve forced-colour/high-contrast settings and the browser's
            // native focus indicators. No canvas drawing or page-specific stylesheet is needed.
            dialog.style().set_css_text(
                "width:42rem;max-width:calc(100vw - 2rem);max-height:calc(100vh - 2rem);box-sizing:border-box;overflow:auto;padding:1.5rem;background:Canvas;color:CanvasText;border:2px solid CanvasText;font:1rem/1.5 system-ui;white-space:normal",
            );
            let title: HtmlElement = doc.create_element("h1")?.dyn_into()?;
            title.set_id("lightcraft_graphics_title");
            title.set_attribute("aria-live", "polite")?;
            let explanation: HtmlElement = doc.create_element("p")?.dyn_into()?;
            explanation.set_id("lightcraft_graphics_explanation");
            let controls: HtmlElement = doc.create_element("div")?.dyn_into()?;
            controls.style().set_css_text("display:flex;flex-wrap:wrap;gap:1rem");
            let backup: HtmlButtonElement = doc.create_element("button")?.dyn_into()?;
            let reload: HtmlButtonElement = doc.create_element("button")?.dyn_into()?;
            for button in [&backup, &reload] {
                button.set_type("button");
                button.style().set_css_text("font:inherit;min-height:2.75rem;padding:.5rem 1rem;background:ButtonFace;color:ButtonText");
                controls.append_child(button)?;
            }
            let status: HtmlElement = doc.create_element("p")?.dyn_into()?;
            status.set_id("lightcraft_graphics_status");
            status.set_attribute("role", "status")?;
            status.set_attribute("aria-live", "polite")?;
            status.set_attribute("aria-atomic", "true")?;
            status.set_tab_index(0);
            status.style().set_css_text("white-space:pre-wrap;overflow-wrap:anywhere");
            for element in [&title, &explanation, &controls, &status] {
                dialog.append_child(element)?;
            }
            doc.body().ok_or_else(|| JsValue::from_str("no body"))?.append_child(&dialog)?;
            Ok(Self { state: RefCell::new(State::default()), dialog, title, explanation, backup, reload, status })
        }

        fn refresh(&self) {
            let state = self.state.borrow();
            self.title.set_text_content(Some(tr(if state.restored {
                "Graphics restored — restart after protecting your work"
            } else {
                "The browser's graphics connection was lost"
            })));
            self.explanation.set_text_content(Some(tr(
                "Editing is paused. Back up before reloading. The backup includes edits and available originals. Keep your source photos too. Reloading discards a temporary memory session; restore its ZIP in a browser-storage session.",
            )));
            self.backup.set_text_content(Some(tr("Back up library")));
            self.reload.set_text_content(Some(tr("Reload after backup")));
            self.backup.set_disabled(state.pending.is_some());
            self.reload.set_disabled(!state.reload_ready);
        }

        fn focus(&self) {
            if !self.backup.disabled() {
                let _ = self.backup.focus();
            } else {
                let _ = self.dialog.focus();
            }
        }

        fn tab(&self, event: &web_sys::KeyboardEvent) {
            if event.key() != "Tab" {
                return;
            }
            event.prevent_default();
            let targets: [Option<HtmlElement>; 3] = [
                (!self.backup.disabled()).then(|| self.backup.clone().unchecked_into()),
                (!self.reload.disabled()).then(|| self.reload.clone().unchecked_into()),
                Some(self.status.clone()),
            ];
            let active = self.dialog.owner_document().and_then(|doc| doc.active_element());
            let current = targets.iter().position(|target| {
                target.as_ref().is_some_and(|target| active.as_ref().is_some_and(|active| js_sys::Object::is(active.as_ref(), target.as_ref())))
            });
            let start = current.unwrap_or(if event.shift_key() { 0 } else { targets.len() - 1 });
            for offset in 1..=targets.len() {
                let next = if event.shift_key() { (start + targets.len() - offset) % targets.len() } else { (start + offset) % targets.len() };
                if let Some(target) = &targets[next] {
                    let _ = target.focus();
                    break;
                }
            }
        }
    }

    pub(crate) fn install(canvas: &web_sys::HtmlCanvasElement) -> Result<(), JsValue> {
        let panel = Rc::new(Panel::new()?);
        PANEL.with(|slot| *slot.borrow_mut() = Some(panel.clone()));
        let on_cancel = Closure::<dyn Fn(web_sys::Event)>::new(|event: web_sys::Event| event.prevent_default());
        panel.dialog.add_event_listener_with_callback("cancel", on_cancel.as_ref().unchecked_ref())?;
        on_cancel.forget();
        let keys = panel.clone();
        let on_key = Closure::<dyn Fn(web_sys::KeyboardEvent)>::new(move |event| keys.tab(&event));
        panel.dialog.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref())?;
        on_key.forget();
        let on_backup = Closure::<dyn Fn()>::new(|| {
            let _ = request_backup();
        });
        panel.backup.add_event_listener_with_callback("click", on_backup.as_ref().unchecked_ref())?;
        on_backup.forget();
        let reloading = panel.clone();
        let on_reload = Closure::<dyn Fn()>::new(move || {
            if !reloading.state.borrow().reload_ready {
                return;
            }
            if crate::safety::confirm(tr(
                "Have you saved the backup ZIP and kept any missing source photos? Reloading discards a temporary session and unsaved changes. Restore the ZIP with File > Restore Library from Backup in a browser-storage session.",
            )) && let Some(window) = web_sys::window()
            {
                let _ = window.location().reload();
            }
        });
        panel.reload.add_event_listener_with_callback("click", on_reload.as_ref().unchecked_ref())?;
        on_reload.forget();
        let lost = panel.clone();
        let on_lost = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
            event.prevent_default(); // Allow restoration, but never resume stale GPU work.
            if !lost.dialog.is_connected() {
                return; // A fatal error replaced the panel.
            }
            lost.state.borrow_mut().lost();
            lost.refresh();
            if lost.state.borrow().pending.is_none() {
                lost.status.set_text_content(Some(tr("Back up the library before reloading.")));
            }
            crate::web::pause_for_recovery();
            if !lost.dialog.open()
                && let Err(error) = lost.dialog.show_modal()
            {
                log::error!("showing graphics recovery: {error:?}");
            }
            lost.focus();
        });
        canvas.add_event_listener_with_callback("webglcontextlost", on_lost.as_ref().unchecked_ref())?;
        on_lost.forget();
        let restored = panel;
        let on_restored = Closure::<dyn Fn()>::new(move || {
            restored.state.borrow_mut().restored();
            restored.refresh();
        });
        canvas.add_event_listener_with_callback("webglcontextrestored", on_restored.as_ref().unchecked_ref())?;
        on_restored.forget();
        Ok(())
    }

    pub(crate) fn request_backup() -> Result<serde_json::Value, String> {
        let panel = panel().ok_or_else(paused_message)?;
        if !panel.state.borrow_mut().begin() {
            return Err(tr("A library backup is already running. Keep this page open until it finishes.").to_string());
        }
        panel.refresh();
        panel.status.set_text_content(Some(tr("Preparing the backup. Keep this page open…")));
        let _ = panel.dialog.focus();
        match crate::web::start_recovery_backup() {
            Ok(id) => {
                panel.state.borrow_mut().started(id);
                Ok(serde_json::json!({"started": true, "backupId": id}))
            }
            Err(error) => {
                panel.state.borrow_mut().failed();
                panel.status.set_text_content(Some(&crate::backup::backup_outcome(&Err(error.clone()), false)));
                panel.refresh();
                panel.focus();
                Err(error)
            }
        }
    }

    pub(crate) fn backup_completed(id: u32, success: bool, outcome: &str) {
        let Some(panel) = panel() else { return };
        if !panel.state.borrow_mut().finish(id, success) {
            return;
        }
        let message = if success && !panel.state.borrow().reload_ready {
            format!("{outcome}\n{}", tr("Graphics changed during the backup. Back up again before reloading."))
        } else {
            outcome.to_string()
        };
        panel.status.set_text_content(Some(&message));
        panel.refresh();
        // Do not steal focus from a warning the user is reading. The status stays keyboard
        // reachable while both buttons are disabled and after completion.
    }

    pub(crate) fn dismiss() {
        if let Some(panel) = panel() {
            panel.dialog.close();
            panel.dialog.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::State;

    #[test]
    fn restored_then_lost_again_requires_a_new_backup() {
        let mut state = State::default();
        state.lost();
        assert!(state.begin());
        state.started(1);
        assert!(state.finish(1, true));
        assert!(state.reload_ready);
        state.restored();
        assert!(state.active && state.restored, "restoring WebGL never resumes editing");
        state.lost();
        assert!(!state.restored && !state.reload_ready);
        assert!(state.begin());
        state.started(2);
        assert!(!state.finish(1, true), "a stale completion cannot enable reload");
        assert!(!state.reload_ready);
        assert!(state.finish(2, true));
        assert!(state.reload_ready);
    }

    #[test]
    fn loss_during_backup_and_download_failure_keep_reload_disabled() {
        let mut state = State::default();
        state.lost();
        assert!(state.begin());
        state.started(10);
        assert!(!state.begin(), "repeated activation must not start a second backup");
        assert!(!state.finish(9, true), "an ordinary File backup is unrelated");
        state.restored();
        state.lost();
        assert!(state.finish(10, true));
        assert!(!state.reload_ready, "backup preceded the latest graphics loss");
        assert!(state.begin());
        state.started(11);
        assert!(state.finish(11, false));
        assert!(!state.reload_ready);
        assert!(state.begin());
        state.failed();
        assert!(!state.reload_ready);
        assert!(state.begin(), "capture failure leaves backup retryable");
    }
}
