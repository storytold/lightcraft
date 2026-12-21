//! Files macOS asks LightCraft to open: Finder's Open With, a double-click, a drop on the Dock icon,
//! `open -a LightCraft photo.jpg`. They arrive as the open-documents Apple event, not as launch
//! arguments, and winit doesn't handle it: without a handler AppKit answers that LightCraft can't
//! open files of that format (issues #506, #6069). craft-platform's handler receives it, with the
//! quit event, and queues both in a [`FileIntake`]; each logic pass [`OsOpen::deliver`] gives the
//! files to the window-drop path ([`LightcraftApp::open_from_os`]) and a quit to the app's Quit.
//!
//! The bundle's `CFBundleDocumentTypes` (packaging/macos/Info.plist.in) is what makes Finder offer
//! LightCraft for these files in the first place.
//!
//! Known limit: `fmv-macos-events` 0.1.0, the version craft-platform pins, reads only an event
//! whose direct object is a list, so an open of a single file (the usual Open With) never reaches
//! the intake; two or more files do. Its 0.2.0 reads both forms.

use std::sync::{Arc, OnceLock};

use craft::host::Wake;
use craft::platform::open::{FileIntake, Intake, apple_events};
use lightcraft_ui_egui::LightcraftApp;

/// The registered Apple-event handlers and the requests they queued. Keep it until the event loop returns.
pub(crate) struct OsOpen {
    intake: FileIntake,
    /// The window's context, to wake it when a request arrives; empty until the window is up.
    ctx: Arc<OnceLock<egui::Context>>,
    _events: apple_events::AppleEvents,
}

impl OsOpen {
    /// Registers the handlers. Call on the main thread before the event loop starts, so the event
    /// that launched the app (a Finder double-click) is caught too; it waits for the window.
    pub(crate) fn install() -> Self {
        let ctx = Arc::new(OnceLock::<egui::Context>::new());
        let woken = Arc::clone(&ctx);
        let (intake, sender) = FileIntake::new(Wake::new(move || {
            if let Some(ctx) = woken.get() {
                ctx.request_repaint();
            }
        }));
        let events = apple_events::install(sender);
        Self { intake, ctx, _events: events }
    }

    /// The window is up: requests wake it from now on, and one that came before it is delivered
    /// on the next pass.
    pub(crate) fn attach(&self, ctx: &egui::Context) {
        let _ = self.ctx.set(ctx.clone());
        ctx.request_repaint();
    }

    /// Hands what macOS asked for since the last pass to the app.
    pub(crate) fn deliver(&self, app: &mut LightcraftApp) {
        for request in self.intake.take() {
            match request {
                Intake::Open(paths) => app.open_from_os(paths),
                // the app's own Quit, with its unsaved-changes check (Quit from the Dock, logging out)
                Intake::Quit => {
                    if let Err(e) = app.run("app.quit", serde_json::json!({})) {
                        log::warn!("quit from macOS: {e}");
                    }
                }
                // only other hosts send these (window drops, files as bytes, app actions)
                Intake::Dropped { .. } | Intake::OpenFor { .. } | Intake::Bytes { .. } => {}
            }
        }
    }
}
