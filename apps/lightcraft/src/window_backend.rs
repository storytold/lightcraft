//! Which display server the window opens on (Linux and the BSDs). LightCraft prefers X11, through
//! XWayland on a Wayland desktop, because only X11 gives windows file drag-and-drop. winit creates
//! one event loop per process, so an X server that can't be reached has to be found out before the
//! window starts: then Wayland is used instead.

use crate::window_gpu::Files;
use craft::host::target::Backend;
use lightcraft_ui_egui::panels::notices::{GRAPHICS_PROBLEM, Notice};
use winit::error::EventLoopError;

/// The choice for this start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowBackend {
    /// X11, forced even on a Wayland desktop.
    ForceX11,
    /// winit's own choice.
    Native,
    /// The X server can't be reached: winit's own choice, which is Wayland.
    WaylandFallback,
}

impl WindowBackend {
    /// The backend the window opens on, for the UI runtime.
    pub fn backend(self) -> Backend {
        match self {
            Self::ForceX11 => Backend::X11,
            Self::Native => Backend::from_env(),
            Self::WaylandFallback => Backend::Wayland,
        }
    }

    /// What the user should know about the choice.
    pub fn notice(self) -> Option<Notice> {
        (self == Self::WaylandFallback).then(|| {
            Notice::new(
                GRAPHICS_PROBLEM,
                lightcraft_ui_egui::i18n::tr(
                    "LightCraft could not reach the X server, so it opened on Wayland. Dropping files from a file manager does not work in this session; use Import instead.",
                ),
            )
        })
    }
}

/// The choice from the environment, trying the X server when Wayland could take its place.
pub fn choose() -> WindowBackend {
    // as winit reads them: an empty variable is unset
    let set = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    choose_with(set("DISPLAY"), set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"), std::env::var_os("LIGHTCRAFT_WAYLAND").is_some(), || {
        x11rb::connect(None).map(drop).map_err(|e| e.to_string())
    })
}

fn choose_with(display: bool, wayland: bool, opted_into_wayland: bool, probe: impl FnOnce() -> Result<(), String>) -> WindowBackend {
    if !display || opted_into_wayland {
        return WindowBackend::Native;
    }
    // without Wayland there is nothing to fall back to: winit reports the real error
    if !wayland {
        return WindowBackend::ForceX11;
    }
    match probe() {
        Ok(()) => WindowBackend::ForceX11,
        Err(reason) => {
            log::warn!("window: can't reach the X server ({reason}); using Wayland");
            WindowBackend::WaylandFallback
        }
    }
}

/// A start that failed to reach the display server is no renderer's fault: clear the start marker,
/// so no other renderer is tried, now or at the next start. That is so only when the event loop
/// never ran (`event_loop_ran` false: eframe's window hook was not called), the one time winit
/// reports a display connection that could not be made. Once the loop ran, an OS error can be an X
/// error left behind by the window's renderer, which winit returns in place of the renderer's own
/// failure; it and an exit failure are left alone (a graphics driver may cause them).
pub fn forget_start_without_display(error: &eframe::Error, files: &Files, event_loop_ran: bool) {
    if is_display_failure(error, event_loop_ran) {
        files.disarm();
    }
}

fn is_display_failure(error: &eframe::Error, event_loop_ran: bool) -> bool {
    !event_loop_ran && matches!(error, eframe::Error::WinitEventLoop(EventLoopError::Os(_) | EventLoopError::NotSupported(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an event loop that never ran can have failed to reach the display server.
    #[test]
    fn a_failure_other_than_the_display_connection_keeps_the_start_marker() {
        let renderer_failed = eframe::Error::AppCreation("no adapter".into());
        assert!(!is_display_failure(&renderer_failed, false));
        assert!(!is_display_failure(&renderer_failed, true));
    }

    /// The X server is tried only when Wayland could take its place, and only then does a failure
    /// move the window to Wayland.
    #[test]
    fn x11_is_probed_only_when_wayland_could_take_over() {
        let asked = std::cell::Cell::new(false);
        let unreachable_server = || {
            asked.set(true);
            Err("no server".to_string())
        };
        assert_eq!(choose_with(false, true, false, unreachable_server), WindowBackend::Native);
        assert_eq!(choose_with(true, true, true, unreachable_server), WindowBackend::Native);
        assert_eq!(choose_with(true, false, false, unreachable_server), WindowBackend::ForceX11);
        assert!(!asked.get());
        assert_eq!(choose_with(true, true, false, unreachable_server), WindowBackend::WaylandFallback);
        assert_eq!(choose_with(true, true, false, || Ok(())), WindowBackend::ForceX11);
    }
}
