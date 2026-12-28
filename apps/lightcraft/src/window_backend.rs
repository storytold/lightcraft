//! Which display server the window opens on (Linux and the BSDs). LightCraft prefers X11, through
//! XWayland on a Wayland desktop, because only X11 gives windows file drag-and-drop. winit creates
//! one event loop per process. Probe X11 before startup when Wayland is available. On Linux, an
//! HDR window can prefer Wayland and retry on X11 in a fresh process if Wayland startup fails.

use crate::window_gpu::Files;
use craft::host::target::Backend;
use eframe::egui_wgpu::{WgpuConfiguration, WgpuError, WgpuSetup};
use lightcraft_engine::gpu::backend::{Backends, WindowRenderer};
use lightcraft_ui_egui::panels::notices::{GRAPHICS_PROBLEM, Notice};
use std::ffi::{OsStr, OsString};
use std::os::unix::process::CommandExt as _;
use winit::error::EventLoopError;
use winit::platform::{wayland::EventLoopBuilderExtWayland, x11::EventLoopBuilderExtX11};

/// The choice for this start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowBackend {
    /// X11, forced even on a Wayland desktop.
    ForceX11,
    /// winit's own choice.
    Native,
    /// Wayland, explicitly requested.
    ForceWayland,
    /// Wayland for HDR, with a reachable X server for a startup retry.
    WaylandWithX11Fallback,
    /// Wayland because the X server could not be reached.
    WaylandFallback,
}

impl WindowBackend {
    /// The backend the window opens on, for the UI runtime.
    pub fn backend(self) -> Backend {
        match self {
            Self::ForceX11 => Backend::X11,
            Self::Native => Backend::from_env(),
            Self::ForceWayland | Self::WaylandWithX11Fallback | Self::WaylandFallback => Backend::Wayland,
        }
    }

    pub fn configure_event_loop(self, options: &mut eframe::NativeOptions) {
        options.event_loop_builder = match self {
            Self::ForceX11 => Some(Box::new(|b| {
                b.with_x11();
            })),
            Self::ForceWayland | Self::WaylandWithX11Fallback | Self::WaylandFallback => Some(Box::new(|b| {
                b.with_wayland();
            })),
            Self::Native => None,
        };
    }

    fn configure_wgpu(self, options: &mut WgpuConfiguration, wayland: bool) {
        options.prefer_hdr &= self != Self::ForceX11 && wayland;
        // Keep GL for the X11 retry. GL on Wayland would lose file drops and stay SDR.
        if self == Self::WaylandWithX11Fallback
            && let WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup
        {
            setup.instance_descriptor.backends &= Backends::VULKAN;
        }
    }

    pub fn retry_on_x11(self, error: &eframe::Error, in_memory: bool, files: &Files) -> bool {
        !in_memory
            && self == Self::WaylandWithX11Fallback
            && files.armed()
            && matches!(
                error,
                eframe::Error::Winit(_)
                    | eframe::Error::WinitEventLoop(EventLoopError::Os(_) | EventLoopError::NotSupported(_))
                    | eframe::Error::Wgpu(
                        WgpuError::RequestAdapterError(_)
                            | WgpuError::CustomNativeAdapterSelectionError(_)
                            | WgpuError::RequestDeviceError(_)
                            | WgpuError::CreateRenderer(_)
                            | WgpuError::NoSurfaceFormatsAvailable
                            | WgpuError::CreateSurfaceError(_)
                            | WgpuError::ConfigureSurface(_)
                            | WgpuError::HandleError(_)
                            | WgpuError::DeviceLost
                            | WgpuError::PollSurfaceDevice(_)
                    )
            )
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
pub fn choose(renderer: WindowRenderer, options: &mut WgpuConfiguration) -> WindowBackend {
    // as winit reads them: an empty variable is unset
    let set = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let wayland = set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET");
    let preference = std::env::var_os("LIGHTCRAFT_WAYLAND");
    let hdr_vulkan =
        cfg!(target_os = "linux") && options.prefer_hdr && matches!(renderer, WindowRenderer::Wgpu(backends) if backends.contains(Backends::VULKAN));
    let backend =
        choose_with(set("DISPLAY"), wayland, preference.as_deref(), hdr_vulkan, || x11rb::connect(None).map(drop).map_err(|e| e.to_string()));
    backend.configure_wgpu(options, wayland);
    backend
}

fn choose_with(
    display: bool,
    wayland: bool,
    preference: Option<&OsStr>,
    hdr_vulkan: bool,
    probe: impl FnOnce() -> Result<(), String>,
) -> WindowBackend {
    // without a Wayland display, winit picks the backend that exists
    if preference == Some(OsStr::new("1")) && wayland {
        return WindowBackend::ForceWayland;
    }
    if !display || preference.is_some_and(|p| p != OsStr::new("0")) {
        return WindowBackend::Native;
    }
    // without Wayland there is nothing to fall back to: winit reports the real error
    if !wayland {
        return WindowBackend::ForceX11;
    }
    match probe() {
        Ok(()) if preference.is_none() && hdr_vulkan => WindowBackend::WaylandWithX11Fallback,
        Ok(()) => WindowBackend::ForceX11,
        Err(reason) => {
            log::warn!("window: can't reach the X server ({reason}); using Wayland");
            WindowBackend::WaylandFallback
        }
    }
}

/// winit permits one event loop per process. Keep the renderer and arguments for the X11 attempt.
pub fn retry_on_x11(
    error: &eframe::Error,
    args: &[OsString],
    files: &Files,
    renderer: WindowRenderer,
    crash_notice_shown: bool,
    finish: impl FnOnce(),
) {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            log::error!("Could not locate LightCraft for an X11 restart: {error}");
            return;
        }
    };
    let mut retry = std::process::Command::new(exe);
    retry.args(args).env("LIGHTCRAFT_WAYLAND", "0");
    // The hand-off counts against the same bound as a renderer relaunch; at the bound, nothing is touched.
    if !crate::window_gpu::charge_relaunch(&mut retry) {
        return;
    }
    log::warn!("Wayland could not start the window ({error}). Retrying on X11.");
    // Empty the marker so the X11 copy reads no failed start, but keep its lock until the exec
    // succeeds: another copy cannot take it, and a failed exec can still try the next renderer.
    let armed = files.armed();
    files.empty_for_handoff();
    finish();
    if crash_notice_shown {
        // The notice turns off compute at startup and leaves the runtime toggle usable.
        retry.env(crate::gpu_crash::X11_RECOVERY, std::process::id().to_string());
    }
    let error = retry.exec();
    log::error!("Could not restart on X11: {error}");
    if armed {
        files.arm(renderer);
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

    #[test]
    fn x11_is_probed_only_when_wayland_could_take_over() {
        use WindowBackend::{ForceWayland, ForceX11, Native, WaylandFallback, WaylandWithX11Fallback};
        let asked = std::cell::Cell::new(false);
        let unreachable_server = || {
            asked.set(true);
            Err("no server".to_string())
        };
        assert_eq!(choose_with(false, true, None, true, unreachable_server), Native);
        assert_eq!(choose_with(true, true, Some(OsStr::new("1")), true, unreachable_server), ForceWayland);
        assert_eq!(choose_with(true, false, Some(OsStr::new("1")), true, unreachable_server), Native, "no Wayland display to force");
        assert_eq!(choose_with(true, false, None, true, unreachable_server), ForceX11);
        assert!(!asked.get());
        assert_eq!(choose_with(true, true, None, false, unreachable_server), WaylandFallback);
        assert_eq!(choose_with(true, true, None, true, unreachable_server), WaylandFallback);
        assert_eq!(choose_with(true, true, None, false, || Ok(())), ForceX11);
        assert_eq!(choose_with(true, true, None, true, || Ok(())), WaylandWithX11Fallback);
        assert_eq!(choose_with(true, true, Some(OsStr::new("0")), true, || Ok(())), ForceX11);
    }

    #[test]
    fn only_the_automatic_wayland_attempt_requires_vulkan() {
        use WindowBackend::{ForceWayland, ForceX11, Native, WaylandFallback, WaylandWithX11Fallback};
        let both = Backends::VULKAN | Backends::GL;
        let launch = |display: WindowBackend, wayland| {
            let mut options = WgpuConfiguration { prefer_hdr: true, ..Default::default() };
            if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
                setup.instance_descriptor.backends = both;
            }
            display.configure_wgpu(&mut options, wayland);
            let WgpuSetup::CreateNew(setup) = options.wgpu_setup else { return None };
            Some((options.prefer_hdr, setup.instance_descriptor.backends))
        };
        assert_eq!(launch(WaylandWithX11Fallback, true), Some((true, Backends::VULKAN)));
        assert_eq!(launch(ForceX11, true), Some((false, both)), "the X11 retry keeps GL");
        assert_eq!(launch(ForceWayland, true), Some((true, both)));
        assert_eq!(launch(WaylandFallback, true), Some((true, both)));
        assert_eq!(launch(Native, true), Some((true, both)), "Wayland only");
        assert_eq!(launch(Native, false), Some((false, both)));
    }

    #[test]
    fn automatic_wayland_retries_window_initialization_failures_on_x11() {
        use WindowBackend::{ForceWayland, ForceX11, Native, WaylandFallback, WaylandWithX11Fallback};
        let dir = std::env::temp_dir().join(format!("lc-x11-retry-{}", std::process::id()));
        let files = Files::new(Some(dir.clone()));
        files.arm(WindowRenderer::Wgpu(Backends::VULKAN));
        let no_prefs = Files::new(None);
        let errors = [
            WgpuError::NoSurfaceFormatsAvailable,
            WgpuError::CustomNativeAdapterSelectionError("no compatible adapter".into()),
            WgpuError::CreateRenderer(eframe::wgpu::Error::Internal {
                source: "pipeline creation failed".into(),
                description: "window renderer".into(),
            }),
            WgpuError::DeviceLost,
            WgpuError::PollSurfaceDevice(eframe::wgpu::PollError::Timeout),
        ];
        for error in errors.map(eframe::Error::Wgpu) {
            assert!(WaylandWithX11Fallback.retry_on_x11(&error, false, &files), "{error}");
            assert!(!WaylandWithX11Fallback.retry_on_x11(&error, true, &files), "an in-memory session must not restart: {error}");
            assert!(!WaylandWithX11Fallback.retry_on_x11(&error, false, &no_prefs), "no startup marker: {error}");
            for display in [ForceWayland, ForceX11, Native, WaylandFallback] {
                assert!(!display.retry_on_x11(&error, false, &files), "{display:?}: {error}");
            }
        }
        assert!(!WaylandWithX11Fallback.retry_on_x11(&eframe::Error::AppCreation("library failed".into()), false, &files));
        files.disarm();
        assert!(!WaylandWithX11Fallback.retry_on_x11(&eframe::Error::Wgpu(WgpuError::DeviceLost), false, &files));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
