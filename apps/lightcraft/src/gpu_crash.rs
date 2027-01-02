use super::prefs::config_dir;
use super::window_gpu;
use lightcraft_ui_egui::i18n::tr;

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
/// (`lightcraft_gpu::backend::set_init_marker`); still there after a quit while a creation that
/// passed its time limit was stuck in the driver (#3068). Not with `LIGHTCRAFT_NO_PREFS` (tests,
/// scripts).
fn gpu_marker_path() -> Option<std::path::PathBuf> {
    if std::env::var_os("LIGHTCRAFT_NO_PREFS").is_some() {
        return None;
    }
    config_dir().map(|d| d.join("gpu-init.marker"))
}

/// Arm the GPU crash sentinel; if the previous launch left it behind (it died inside the GPU
/// driver while creating the device, or was quit while a creation that passed its time limit was
/// still in the driver), the notice to show — GPU rendering then starts off.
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
        "LightCraft closed unexpectedly, or was closed while the graphics driver was still setting up the GPU, last time ({what}), so GPU rendering is now off and photos render on the CPU. \
         To try the GPU again, turn on Settings → Performance → Use the GPU for rendering; to try another graphics backend, start LightCraft with \
         LIGHTCRAFT_GPU_BACKEND=dx12, vulkan or off (see docs/gpu-pipeline.md → Troubleshooting)."
    )
}

/// Written when the window stopped drawing after the GPU device was lost (issue #1337): the next
/// launch renders on the CPU and says why.
pub(crate) fn gpu_lost_marker_path() -> Option<std::path::PathBuf> {
    gpu_marker_path().map(|p| p.with_file_name("gpu-lost.marker"))
}

/// Why the GPU pipeline stopped after a failure in this process, if it reported one.
pub(crate) fn gpu_lost_reason() -> Option<String> {
    lightcraft_engine::gpu::unavailable_reason().and_then(|r| r.strip_prefix("stopped after a GPU failure: ").map(str::to_string))
}

/// Record that LightCraft stopped after the GPU was lost, for the next launch.
/// `false`: nothing was written (no marker path, or the write failed).
pub(crate) fn record_gpu_lost(marker: Option<&std::path::Path>, reason: &str) -> bool {
    let Some(m) = marker else { return false };
    if let Some(d) = m.parent()
        && let Err(e) = std::fs::create_dir_all(d)
    {
        log::warn!("could not create {}: {e}", d.display());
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
    let reason = match std::fs::read_to_string(m) {
        Ok(reason) => reason,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("could not read {}: {e}", m.display());
            }
            return None;
        }
    };
    if !in_memory
        && let Err(e) = std::fs::remove_file(m)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("could not remove {}: {e}", m.display());
    }
    Some(format!(
        "{} ({}). {}",
        tr("There was a GPU failure in the previous session"),
        reason.trim(),
        tr(
            "GPU rendering is now off and photos render on the CPU. To try the GPU again, turn on Settings → Performance → Use the GPU for rendering."
        ),
    ))
}

/// Record, for the next launch, that a GPU render came back incomplete in this session
/// ([`lightcraft_engine::gpu::incomplete_image_reason`]): the driver dropped work, as after a reset,
/// and the GPU is off for the rest of the session. Only that one: other fatal failures (a readback
/// timeout, #1948) must not switch the saved preference off. Nothing for a `--memory` session.
/// `true`: written.
pub(crate) fn record_incomplete_image(reason: Option<&str>, marker: Option<&std::path::Path>, in_memory: bool) -> bool {
    let Some(reason) = reason else { return false };
    !in_memory && record_gpu_lost(marker, reason)
}

/// How long after a failed write [`remember_incomplete_image`] tries again.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

/// [`record_incomplete_image`] for the running process, until it is written once; cheap enough for
/// every frame. A failed write is tried again after [`RETRY_AFTER`], or at once with `now` (quitting).
pub(crate) fn remember_incomplete_image(in_memory: bool, now: bool) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static FAILED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    use std::sync::atomic::Ordering::Relaxed;
    if DONE.load(Relaxed) {
        return;
    }
    let Some(reason) = lightcraft_engine::gpu::incomplete_image_reason() else { return };
    let mut failed = FAILED.lock().unwrap_or_else(|e| e.into_inner());
    if !now && failed.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
        return;
    }
    if in_memory || record_incomplete_image(Some(&reason), gpu_lost_marker_path().as_deref(), in_memory) {
        DONE.store(true, Relaxed);
    } else {
        *failed = Some(std::time::Instant::now());
    }
}

/// What the first start on an older AMD card does ([`older_amd_start`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OlderAmdStart {
    /// What to tell the user: only when the GPU preference was on.
    pub notice: Option<String>,
}

/// The start on a Mac whose graphics card is an older AMD one (`backend::older_amd_card`): GPU
/// rendering has frozen such Macs (#5813, #5951), so the first start (`checked` unset) turns the
/// preference off, once; after that the user's checkbox rules. `None`: nothing to do — the
/// environment decides (`env_off`, `env_on`), the start was made already, or the card is not one.
/// `card` is asked last: it looks the card up.
pub(crate) fn older_amd_start(
    env_off: bool,
    env_on: bool,
    checked: bool,
    gpu_preference: bool,
    card: impl FnOnce() -> Option<&'static str>,
) -> Option<OlderAmdStart> {
    if env_off || env_on || checked {
        return None;
    }
    let card = card()?;
    let notice = gpu_preference.then(|| older_amd_notice(card));
    Some(OlderAmdStart { notice })
}

fn older_amd_notice(card: &str) -> String {
    format!(
        "{} ({card}). {}",
        tr("Photos render on the CPU because GPU rendering can freeze Macs with this graphics card"),
        tr("You can turn the GPU on in Settings → Performance → Use the GPU for rendering."),
    )
}

thread_local! {
    // Active only on the thread running the window. The first known device loss counts even
    // if another panic is caught during cleanup. The caller still checks the escaped panic.
    static WINDOW_PANIC: std::cell::Cell<(bool, Option<std::time::Instant>)> = const { std::cell::Cell::new((false, None)) };
}

/// Catch the window runner's panic and time a reported loss at the hook, before logging and
/// unwinding. Keep the existing panic reporters, including when this process has no log file.
pub(crate) fn catch_window_panic<T>(run: impl FnOnce() -> T) -> (std::thread::Result<T>, Option<std::time::Instant>) {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let at = std::time::Instant::now();
            WINDOW_PANIC.with(|capture| {
                if capture.get() == (true, None) && lost_device_panic(info.payload(), lightcraft_engine::gpu::window_device_lost()).is_some() {
                    capture.set((true, Some(at)));
                }
            });
            previous(info);
        }));
    });
    WINDOW_PANIC.with(|capture| {
        let outer = capture.replace((true, None));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        let (_, at) = capture.replace(outer);
        (result, at)
    })
}

/// The renderer is unwinding from a panic that the window's hook recognized as device loss.
pub(crate) fn window_loss_panicking() -> bool {
    WINDOW_PANIC.with(|capture| capture.get().1.is_some())
}

/// Why the window's renderer panicked, when it was on a lost GPU device (issue #1337): wgpu-core
/// unwraps `Err(Lost)` in `PendingWrites::activate` after a driver reset, before any device-lost
/// callback runs, so the panic message is the only sign. Issue #5566: on Linux/Vulkan egui-wgpu
/// panics with "Failed to create staging buffer" after the device it shares with the GPU renderer
/// was lost, so with `shared_device_lost` any panic that ends the window's run counts, whatever its
/// payload, because the window cannot draw on the lost device. `None` for any other panic.
pub(crate) fn lost_device_panic(payload: &(dyn std::any::Any + Send), shared_device_lost: bool) -> Option<String> {
    if shared_device_lost {
        return Some("the window's GPU device was lost".to_string());
    }
    let msg = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied())?;
    let lower = msg.to_ascii_lowercase();
    let lost = msg.trim_end().ends_with("`Err` value: Lost") || lower.contains("device is lost") || lower.contains("device lost");
    lost.then(|| "the window's GPU device was lost".to_string())
}

/// The arguments for the restart: the options, without the files named at launch (they were
/// imported already and are not imported again). The library open when the device was lost (the
/// launch's choice until a library is open on disk, see `RESTART_LIBRARY` in `main.rs`) is passed
/// as `--library`, so the restart opens the same one. A Nightly Launcher start's leading
/// `--launch-profile` / `--profile-root` header, with its values, is kept as it was: the child
/// parses it again, and without the values it would refuse to start.
pub(crate) fn restart_args(args: impl IntoIterator<Item = std::ffi::OsString>, library: Option<&std::path::Path>) -> Vec<std::ffi::OsString> {
    let mut kept = Vec::new();
    let mut args = args.into_iter().peekable();
    // the Nightly header, verbatim
    let mut header = false;
    while let Some(a) = args.peek() {
        let Some(t) = a.to_str() else { break };
        if t == "--launch-profile" || t == "--profile-root" {
            header = true;
            kept.extend(args.next());
            kept.extend(args.next());
        } else if t.starts_with("--launch-profile=") || t.starts_with("--profile-root=") {
            header = true;
            kept.extend(args.next());
        } else {
            break;
        }
    }
    // after the header's `--` everything is a file
    if header && args.peek().is_some_and(|a| a.to_str() == Some("--")) {
        args.by_ref().for_each(drop);
    }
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
    tr("LightCraft restarted because the window's GPU device was lost. Your library was reopened. Check that your latest changes are there. \
         Restart any import or export that was still running.")
    .to_string()
}

/// The restarted start: the notice to show. [`restart_after_gpu_lost`] marks its child in the
/// environment, so the notice does not depend on the GPU-lost record having been written.
pub(crate) fn gpu_lost_restart_check() -> Option<String> {
    window_gpu::relaunched_after_gpu_lost().then(gpu_lost_restart_notice)
}

/// A GPU loss this soon after a GPU-loss restart is not restarted again: the device dies as fast
/// as it comes up, and the dialog is the better ending.
pub(crate) const RAPID_REPEAT: std::time::Duration = std::time::Duration::from_secs(120);

/// The window lost its GPU again right after a restart that was itself made for a lost GPU.
/// `running_for`: the interval from process start to the first report of this loss.
pub(crate) fn lost_again_too_soon(restarted_after_loss: bool, running_for: std::time::Duration) -> bool {
    restarted_after_loss && running_for < RAPID_REPEAT
}

/// Start LightCraft again after the window stopped on a lost GPU device, through the same
/// bounded relaunch as a failed start ([`window_gpu::relaunch_after_gpu_lost`]). `false`: not
/// restarted (too many restarts in a row, or the program could not be started). `cpu_only`: the
/// loss could not be recorded for the next start, so the restart is told to keep the GPU off.
pub(crate) fn restart_after_gpu_lost(library: Option<&std::path::Path>, cpu_only: bool, before_spawn: impl FnOnce()) -> bool {
    window_gpu::relaunch_after_gpu_lost(restart_args(std::env::args_os().skip(1), library), cpu_only, before_spawn)
}
