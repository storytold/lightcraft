use super::prefs::config_dir;
use super::window_gpu;

/// The window's renderer (egui-wgpu): eframe's defaults, with LightCraft's backend choice — DX12
/// alone on Windows unless `LIGHTCRAFT_GPU_BACKEND` / `WGPU_BACKEND` say otherwise (issue #136:
/// with Vulkan in the set, wgpu loads the Vulkan driver even when it then picks DX12) — and DX12
/// shaders compiled with FXC, never a stray `dxcompiler.dll` (issue #471).
/// The fallback chain on top of it (DX12 → Vulkan → GL → glow) is in `window_gpu`.
#[cfg(test)]
pub(crate) fn window_wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    window_gpu::base_options()
}

/// Where the window's renderer files live (`window_gpu::Files`): nothing for `--memory` sessions
/// and `LIGHTCRAFT_NO_PREFS`.
pub(crate) fn window_files(in_memory: bool) -> window_gpu::Files {
    window_gpu::Files::new(config_dir().filter(|_| !in_memory && std::env::var_os("LIGHTCRAFT_NO_PREFS").is_none()))
}

/// Written while the GPU compute device is created, removed once that returned
/// (`lightcraft_gpu::backend::set_init_marker`). Not with `LIGHTCRAFT_NO_PREFS` (tests, scripts).
fn gpu_marker_path() -> Option<std::path::PathBuf> {
    if std::env::var_os("LIGHTCRAFT_NO_PREFS").is_some() {
        return None;
    }
    config_dir().map(|d| d.join("gpu-init.marker"))
}

/// Arm the GPU crash sentinel; if the previous launch left it behind (it died inside the GPU
/// driver while creating the device), the notice to show — GPU rendering then starts off.
///
/// A `--memory` session writes nothing (issue #169): it neither arms the sentinel — which would
/// create the settings folder — nor removes a marker it finds. It still honours one, so the GPU
/// starts off there too, and the next ordinary launch reports and clears it.
pub(crate) fn gpu_crash_check(in_memory: bool) -> Option<String> {
    gpu_crash_check_at(gpu_marker_path(), in_memory)
}

pub(crate) fn gpu_crash_check_at(marker: Option<std::path::PathBuf>, in_memory: bool) -> Option<String> {
    use lightcraft_engine::gpu::backend;
    let left = if in_memory {
        marker.as_deref().and_then(backend::read_init_marker)
    } else {
        let left = marker.as_deref().and_then(backend::take_init_marker);
        backend::set_init_marker(marker);
        left
    };
    left.map(|what| gpu_crash_notice(&what))
}

pub(crate) fn gpu_crash_notice(what: &str) -> String {
    format!(
        "LightCraft closed unexpectedly while starting the GPU last time ({what}), so GPU rendering is now off and photos render on the CPU. \
         To try the GPU again, turn on Settings → Performance → Use the GPU for rendering; to try another graphics backend, start LightCraft with \
         LIGHTCRAFT_GPU_BACKEND=dx12, vulkan or off (see docs/gpu-pipeline.md → Troubleshooting)."
    )
}

/// Written when the window stopped drawing after the GPU device was lost (issue #1337): the next
/// launch renders on the CPU and says why.
pub(crate) fn gpu_lost_marker_path() -> Option<std::path::PathBuf> {
    gpu_marker_path().map(|p| p.with_file_name("gpu-lost.marker"))
}

/// Why the GPU was lost, when the GPU pipeline stopped after a device failure in this process (a
/// driver reset, a hang, the Windows watchdog): `None` for other reasons it is off, or when it
/// never failed.
pub(crate) fn gpu_lost_reason() -> Option<String> {
    lightcraft_engine::gpu::unavailable_reason().and_then(|r| r.strip_prefix("stopped after a GPU failure: ").map(str::to_string))
}

/// Record that LightCraft stopped after the GPU was lost, for the next launch.
/// `false`: nothing was written (no marker path, or the write failed).
pub(crate) fn record_gpu_lost(marker: Option<&std::path::Path>, reason: &str) -> bool {
    let Some(m) = marker else { return false };
    if let Some(d) = m.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::write(m, format!("{reason}\n")) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("could not write {}: {e}", m.display());
            false
        }
    }
}

/// A GPU loss the last launch stopped on: its notice, once (the marker is removed, except by a
/// `--memory` session, which leaves the disk as it found it).
pub(crate) fn gpu_lost_check_at(marker: Option<&std::path::Path>, in_memory: bool) -> Option<String> {
    let m = marker?;
    let reason = std::fs::read_to_string(m).ok()?;
    if !in_memory {
        let _ = std::fs::remove_file(m);
    }
    Some(format!(
        "LightCraft stopped last time after the graphics driver reset the GPU ({}) while photos rendered on it, so GPU rendering \
         is now off and photos render on the CPU. To try the GPU again, turn on Settings → Performance → Use the GPU for rendering; \
         an up-to-date graphics driver may help.",
        reason.trim()
    ))
}

/// Why the window's renderer panicked, when it was on a lost GPU device (issue #1337): wgpu-core
/// unwraps `Err(Lost)` in `PendingWrites::activate` after a driver reset, before any device-lost
/// callback runs, so the panic message is the only sign. `None` for any other panic.
pub(crate) fn lost_device_panic(payload: &(dyn std::any::Any + Send)) -> Option<String> {
    let msg = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied())?;
    let lower = msg.to_ascii_lowercase();
    let lost = msg.trim_end().ends_with("`Err` value: Lost") || lower.contains("device is lost") || lower.contains("device lost");
    lost.then(|| "the window's GPU device was lost".to_string())
}

/// The arguments for the restart: the options, without the files named at launch (they were
/// imported already and are not imported again). The library the launch chose (`--library` or a
/// `catalog.snap` / folder argument, resolved by [`crate::launch::launch_library_choice`]) is
/// passed as `--library`, so the restart opens the same one.
pub(crate) fn restart_args(args: impl IntoIterator<Item = std::ffi::OsString>, library: Option<&std::path::Path>) -> Vec<std::ffi::OsString> {
    let mut kept = Vec::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        match a.to_str() {
            // everything after it is a file
            Some("--") => break,
            Some("--library") => {
                args.next();
            }
            Some("--control") => {
                kept.push(a);
                kept.extend(args.next());
            }
            Some(o) if o.starts_with("--") => kept.push(a),
            _ => {}
        }
    }
    if let Some(dir) = library {
        kept.push("--library".into());
        kept.push(dir.as_os_str().to_owned());
    }
    kept
}

/// What the restarted window says.
fn gpu_lost_restart_notice() -> String {
    lightcraft_ui_egui::i18n::tr(
        "LightCraft restarted because the graphics driver reset the GPU. Your library was reopened; check that your latest changes are \
         there. An import or export that was still running when it happened has to be started again.",
    )
    .to_string()
}

/// The restarted start: the notice to show. `lost`: the last start left a GPU-lost record, which
/// together with [`window_gpu::relaunched`] says this start is [`restart_after_gpu_lost`]'s.
pub(crate) fn gpu_lost_restart_check(lost: bool) -> Option<String> {
    (lost && window_gpu::relaunched()).then(gpu_lost_restart_notice)
}

/// Start LightCraft again after the window stopped on a lost GPU device, through the same
/// bounded relaunch as a failed start ([`window_gpu::relaunch_after_gpu_lost`]). `false`: not
/// restarted (too many restarts in a row, or the program could not be started). `cpu_only`: the
/// loss could not be recorded for the next start, so the restart is told to keep the GPU off.
pub(crate) fn restart_after_gpu_lost(library: Option<&std::path::Path>, cpu_only: bool, before_spawn: impl FnOnce()) -> bool {
    window_gpu::relaunch_after_gpu_lost(restart_args(std::env::args_os().skip(1), library), cpu_only, before_spawn)
}
