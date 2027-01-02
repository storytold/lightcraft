//! Which wgpu backends LightCraft lets wgpu use — for its compute device and for the desktop
//! window (eframe) — and the crash sentinel around device creation (issue #136).
//!
//! wgpu loads the system driver of *every* backend in the instance's set while it enumerates
//! adapters, even when it then picks another one: with Vulkan in the set, a broken Vulkan driver
//! can crash the process (an access violation inside the driver DLL, which nothing can catch)
//! although DX12 would have been used. So Windows defaults to DX12 alone. macOS uses Metal,
//! Linux GL for the window (eframe's default); compute may still use Vulkan.
//!
//! Overrides, read once per process:
//! - `LIGHTCRAFT_GPU_BACKEND` = `dx12` | `vulkan` | `metal` | `gl` (comma lists allowed), `auto`
//!   (the platform default), or `off` (no GPU compute; the window still needs one backend and
//!   keeps the platform default);
//! - else `WGPU_BACKEND` (wgpu's own variable, same names) for both the window and compute.
//! - `LIGHTCRAFT_GPU_ADAPTER` = (part of) a graphics card's name, any case (`4070`): the card for
//!   the compute devices — the render device, the denoise network's, the face detector's
//!   ([`pick_adapter`]). The window stays on the card that drives the screen.
//!
//! Backends this build doesn't contain (e.g. `gl`: the GL backend isn't compiled in) are ignored
//! with a warning and the platform default is used.

use std::path::PathBuf;
use std::sync::Mutex;

pub use wgpu::Backends;

/// What the environment asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendChoice {
    /// The platform default.
    Auto,
    /// No GPU compute.
    Off,
    /// These backends.
    Use(Backends),
}

/// Parse a backend list (`"dx12"`, `"vulkan,gl"`, `"auto"`, `"off"`…). `None`: nothing usable in
/// it (empty or unknown names).
pub fn parse_backends(s: &str) -> Option<BackendChoice> {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "" => None,
        "auto" | "default" => Some(BackendChoice::Auto),
        "off" | "none" | "cpu" | "0" | "false" | "no" => Some(BackendChoice::Off),
        // the window's OpenGL renderer (see `WindowRenderer`): compute keeps its default
        "glow" => Some(BackendChoice::Auto),
        _ => {
            let b = Backends::from_comma_list(&s);
            (!b.is_empty()).then_some(BackendChoice::Use(b))
        }
    }
}

/// The choice from `LIGHTCRAFT_GPU_BACKEND` (`lightcraft`) or else `WGPU_BACKEND` (`wgpu`): the
/// first one that parses wins; an unknown value is skipped (with a warning).
pub fn choose(lightcraft: Option<&str>, wgpu: Option<&str>) -> BackendChoice {
    for (name, v) in [("LIGHTCRAFT_GPU_BACKEND", lightcraft), ("WGPU_BACKEND", wgpu)] {
        let Some(v) = v else { continue };
        match parse_backends(v) {
            // WGPU_BACKEND is wgpu's variable: it selects backends, it never turns the GPU off
            Some(BackendChoice::Off) if name == "WGPU_BACKEND" => log::warn!("gpu: WGPU_BACKEND={v} ignored (use LIGHTCRAFT_GPU_BACKEND=off)"),
            Some(c) => return c,
            None => log::warn!("gpu: {name}={v} names no known backend; ignored"),
        }
    }
    BackendChoice::Auto
}

/// The backends compute devices use when nothing is asked for on `os` (`std::env::consts::OS`).
pub fn default_compute_backends(os: &str) -> Backends {
    match os {
        // never touch the Vulkan driver unless asked: see the module docs (issue #136)
        "windows" => Backends::DX12,
        "macos" | "ios" => Backends::METAL,
        _ => Backends::PRIMARY,
    }
}

/// The backends the window uses when nothing is asked for on `os`.
pub fn default_window_backends(os: &str) -> Backends {
    match os {
        "windows" => Backends::DX12,
        "macos" | "ios" => Backends::METAL,
        // eframe's default (GL only when the build has it)
        "linux" => Backends::GL,
        // FreeBSD and other BSDs: keep the previous Vulkan+GL default (PRIMARY includes Vulkan)
        "freebsd" | "openbsd" | "netbsd" | "dragonflybsd" => Backends::PRIMARY | Backends::GL,
        _ => Backends::PRIMARY | Backends::GL,
    }
}

/// Resolve `choice` against the backends this build contains (`compiled`): `None` = GPU off.
/// Asked-for backends that aren't compiled in fall back to `default`.
pub fn resolve(choice: BackendChoice, default: Backends, compiled: Backends) -> Option<Backends> {
    match choice {
        BackendChoice::Off => None,
        BackendChoice::Auto => Some(default),
        BackendChoice::Use(b) if b.intersects(compiled) => Some(b & compiled),
        BackendChoice::Use(b) => {
            log::warn!("gpu: backend {b:?} is not in this build ({compiled:?}); using {default:?}");
            Some(default)
        }
    }
}

fn env_choice() -> BackendChoice {
    static C: std::sync::OnceLock<BackendChoice> = std::sync::OnceLock::new();
    *C.get_or_init(|| {
        let lc = std::env::var("LIGHTCRAFT_GPU_BACKEND").ok();
        let wg = std::env::var("WGPU_BACKEND").ok();
        choose(lc.as_deref(), wg.as_deref())
    })
}

/// The backends of the compute device (`None`: `LIGHTCRAFT_GPU_BACKEND=off`).
pub fn compute_backends() -> Option<Backends> {
    resolve(env_choice(), default_compute_backends(std::env::consts::OS), wgpu::Instance::enabled_backend_features())
}

/// The backends for the desktop window's renderer (eframe/egui-wgpu). The window always needs
/// one: `off` keeps the platform default.
pub fn window_backends() -> Backends {
    window_backends_for(env_choice(), std::env::consts::OS, wgpu::Instance::enabled_backend_features())
}

/// [`window_backends`] for an explicit environment choice, platform and compiled backend set.
pub fn window_backends_for(choice: BackendChoice, os: &str, compiled: Backends) -> Backends {
    let default = default_window_backends(os);
    // the window always needs one backend: `off` keeps the platform default
    let choice = match choice {
        BackendChoice::Off => BackendChoice::Auto,
        c => c,
    };
    resolve(choice, default, compiled).unwrap_or(default)
}

/// The DX12 shader compiler: FXC (`d3dcompiler_47.dll`, part of Windows) unless
/// `WGPU_DX12_COMPILER` (`wgpu`, wgpu's own variable: `fxc`, `dxc`, `auto`…) names another.
///
/// Issue #471: wgpu's default (`Auto`) loads whichever `dxcompiler.dll` the DLL search path finds
/// first — LightCraft ships none, so it is some other program's (an SDK's, a folder on `PATH`). A
/// copy without its `dxil.dll` beside it warns that the DXIL is unsigned; wgpu takes the warning for
/// a compile error, its own validation pipelines fail, the device is lost and the window never
/// opens. FXC is always there and compiles everything LightCraft's shaders need.
pub fn dx12_compiler(env: Option<&str>) -> wgpu::Dx12Compiler {
    let Some(v) = env else { return wgpu::Dx12Compiler::Fxc };
    v.parse().unwrap_or_else(|e| {
        log::warn!("gpu: WGPU_DX12_COMPILER={v} ignored: {e}");
        wgpu::Dx12Compiler::Fxc
    })
}

/// wgpu's backend options for every instance LightCraft creates — the window's and the compute
/// devices': wgpu's environment variables, with the DX12 compiler from [`dx12_compiler`].
pub fn backend_options() -> wgpu::BackendOptions {
    let mut o = wgpu::BackendOptions::from_env_or_default();
    o.dx12.shader_compiler = dx12_compiler(std::env::var("WGPU_DX12_COMPILER").ok().as_deref());
    o
}

/// wgpu's instance flags for every instance LightCraft creates, from `flags` (wgpu's defaults with its
/// environment variables applied) without `VALIDATION_INDIRECT_CALL`, unless
/// `WGPU_VALIDATION_INDIRECT_CALL` asks for it (any value but `0`). That validation builds an internal
/// compute pipeline when each device is created; Intel Macs' Metal compiler fails on it ("Compiler
/// encountered an internal error"), the device is lost and the window never opens (#250). It only
/// guards indirect draws and dispatches, which neither LightCraft nor egui issue.
pub fn instance_flags(flags: wgpu::InstanceFlags, env: Option<&str>) -> wgpu::InstanceFlags {
    if env.is_some_and(|v| v != "0") {
        flags | wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL
    } else {
        flags - wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL
    }
}

/// [`instance_flags`] with wgpu's environment variables applied to `flags` (`WGPU_VALIDATION`,
/// `WGPU_DEBUG`, `WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER`…, see `wgpu::InstanceFlags::with_env`)
/// and `WGPU_VALIDATION_INDIRECT_CALL` read from the environment. The compute devices pass wgpu's
/// defaults here, so this is where those variables reach them: a Vulkan driver that reports no
/// conformance version, like Mesa's Dozen (the only one on WSL2), is listed only with
/// `WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER=1`.
pub fn instance_flags_from_env(flags: wgpu::InstanceFlags) -> wgpu::InstanceFlags {
    instance_flags(flags.with_env(), std::env::var("WGPU_VALIDATION_INDIRECT_CALL").ok().as_deref())
}

/// The graphics card `LIGHTCRAFT_GPU_ADAPTER` asks for: (part of) its name, trimmed and in lower
/// case; `None` when it is unset or blank.
pub fn wanted_adapter() -> Option<String> {
    wanted_adapter_from(std::env::var("LIGHTCRAFT_GPU_ADAPTER").ok().as_deref())
}

/// [`wanted_adapter`] from the variable's value `env`.
pub fn wanted_adapter_from(env: Option<&str>) -> Option<String> {
    env.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty())
}

/// Whether the adapter called `name` is the one `wanted` asks for: `wanted` is part of its name,
/// ignoring case (`4070` matches "NVIDIA GeForce RTX 4070 SUPER").
pub fn adapter_name_matches(wanted: &str, name: &str) -> bool {
    let wanted = wanted.trim().to_lowercase();
    !wanted.is_empty() && name.to_lowercase().contains(&wanted)
}

/// One adapter as [`choose_named_adapter`] sees it, in wgpu's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub name: &'a str,
    /// Order among several matching cards, lower first ([`kind_rank`]).
    pub rank: u8,
    /// A software renderer (WARP, llvmpipe): never picked, the CPU pipeline is faster.
    pub software: bool,
}

impl<'a> Candidate<'a> {
    /// A candidate from an adapter's name and kind.
    pub fn of(name: &'a str, kind: wgpu::DeviceType) -> Candidate<'a> {
        Candidate { name, rank: kind_rank(kind), software: kind == wgpu::DeviceType::Cpu }
    }
}

/// The order among cards that all match: dedicated, built-in, virtual, other, software.
pub fn kind_rank(kind: wgpu::DeviceType) -> u8 {
    match kind {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

/// What a `LIGHTCRAFT_GPU_ADAPTER` name picks among the candidates ([`choose_named_adapter`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamedChoice {
    /// The card used (the first of `matches`), `None`: the default choice.
    pub index: Option<usize>,
    /// Every hardware card whose name matches, in the defined order.
    pub matches: Vec<usize>,
    /// Software renderers whose name matches (never used).
    pub software: Vec<usize>,
}

/// Which of `candidates` (in wgpu's order) `wanted` picks: of the hardware cards whose name
/// contains it (any case), the one whose whole name it is, then dedicated before built-in before
/// virtual cards ([`kind_rank`]), then wgpu's order. Software renderers are never picked.
pub fn choose_named_adapter(wanted: &str, candidates: &[Candidate<'_>]) -> NamedChoice {
    let w = wanted.trim().to_lowercase();
    let hits = || candidates.iter().enumerate().filter(|(_, c)| adapter_name_matches(&w, c.name));
    let software: Vec<usize> = hits().filter(|(_, c)| c.software).map(|(i, _)| i).collect();
    let mut ranked: Vec<(bool, u8, usize)> =
        hits().filter(|(_, c)| !c.software).map(|(i, c)| (c.name.trim().to_lowercase() != w, c.rank, i)).collect();
    // (the index last: equal ones keep wgpu's order)
    ranked.sort_unstable();
    let matches: Vec<usize> = ranked.into_iter().map(|(_, _, i)| i).collect();
    NamedChoice { index: matches.first().copied(), matches, software }
}

/// The log line for `choice` (warning: `true`): which card the name picked and why, or why none.
pub fn named_choice_note(wanted: &str, choice: &NamedChoice, candidates: &[Candidate<'_>]) -> (bool, String) {
    let name = |i: &usize| candidates.get(*i).map_or("?", |c| c.name);
    let list = |v: &[usize]| v.iter().map(name).collect::<Vec<_>>().join(", ");
    match (choice.index, choice.matches.len()) {
        (Some(i), 1) => (false, format!("gpu: LIGHTCRAFT_GPU_ADAPTER={wanted}: using {}", name(&i))),
        (Some(i), n) => (
            false,
            format!(
                "gpu: LIGHTCRAFT_GPU_ADAPTER={wanted} matches {n} graphics cards ({}): using {} (a card's whole name first, then dedicated before built-in cards, then the system's order); give more of the name to pick another",
                list(&choice.matches),
                name(&i)
            ),
        ),
        (None, _) if !choice.software.is_empty() => (
            true,
            format!(
                "gpu: LIGHTCRAFT_GPU_ADAPTER={wanted} names only a software renderer ({}), never used: the processor is faster; using the default choice",
                list(&choice.software)
            ),
        ),
        (None, _) => {
            let all: Vec<&str> = candidates.iter().map(|c| c.name).collect();
            (true, format!("gpu: LIGHTCRAFT_GPU_ADAPTER={wanted} names none of the graphics cards ({}); using the default choice", all.join(", ")))
        }
    }
}

/// Lines already logged by [`log_once`] (each device that picks a card asks again).
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Log `line` (as a warning when `warn`) the first time only; whether it was logged now.
pub fn log_once(warn: bool, line: &str) -> bool {
    let mut seen = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    if seen.iter().any(|l| l == line) {
        return false;
    }
    // (a handful of distinct lines in a run; the cap only bounds a pathological caller)
    if seen.len() < 64 {
        seen.push(line.to_string());
    }
    if warn {
        log::warn!("{line}");
    } else {
        log::info!("{line}");
    }
    true
}

/// Which of `adapters` (name and kind, in wgpu's order) `wanted` picks ([`choose_named_adapter`]).
pub fn find_named_adapter<'a>(wanted: &str, adapters: impl IntoIterator<Item = (&'a str, wgpu::DeviceType)>) -> Option<usize> {
    let candidates: Vec<Candidate<'a>> = adapters.into_iter().map(|(n, k)| Candidate::of(n, k)).collect();
    choose_named_adapter(wanted, &candidates).index
}

/// Create an instance and select an adapter. On Windows, a probe that includes DX12 runs with a
/// deadline: driver calls can hang even while wgpu drops an unused adapter (#6489). If the
/// deadline passes, the worker can remain in the driver and this process skips further DX12
/// probes. Device creation and pipeline compilation follow on the caller's thread.
pub fn instance_and_adapter(
    desc: wgpu::InstanceDescriptor,
    select: impl FnOnce(&wgpu::Instance) -> Result<wgpu::Adapter, String> + Send + 'static,
) -> Result<(wgpu::Instance, wgpu::Adapter), String> {
    instance_and_adapter_in(desc, false, select)
}

/// [`instance_and_adapter`] for a compute device (render, denoise, faces, SAM 3): the worker's
/// instance creation and `select` run under the init marker on the worker's own thread. The scope
/// ends only after a late result (one the caller no longer waits for) is dropped
/// on the worker. When the deadline passes and the caller's marker scope ends, the worker's scope
/// still counts, so the marker file stays until the driver returns; if the process ends first, the
/// next launch finds it and keeps the GPU off instead of stalling again. The window probes use
/// [`instance_and_adapter`]: they have their own marker.
pub(crate) fn compute_instance_and_adapter(
    desc: wgpu::InstanceDescriptor,
    select: impl FnOnce(&wgpu::Instance) -> Result<wgpu::Adapter, String> + Send + 'static,
) -> Result<(wgpu::Instance, wgpu::Adapter), String> {
    instance_and_adapter_in(desc, true, select)
}

fn instance_and_adapter_in(
    desc: wgpu::InstanceDescriptor,
    marked: bool,
    select: impl FnOnce(&wgpu::Instance) -> Result<wgpu::Adapter, String> + Send + 'static,
) -> Result<(wgpu::Instance, wgpu::Adapter), String> {
    #[cfg(windows)]
    let uses_dx12 = desc.backends.contains(Backends::DX12);
    let backends = desc.backends;
    // The marker scope travels with the result: after a timeout the worker drops a late
    // (instance, adapter) pair itself, a driver call too, and only then ends its scope.
    let probe = move || {
        let scope = marked.then(|| marker_scope(&format!("adapter selection (backends {backends:?})")));
        let instance = wgpu::Instance::new(desc);
        let adapter = select(&instance)?;
        Ok((instance, adapter, scope))
    };
    #[cfg(windows)]
    if uses_dx12 {
        static TIMED_OUT: Mutex<bool> = Mutex::new(false);
        return probe_dx12(&TIMED_OUT, std::time::Duration::from_secs(30), probe).map(|(instance, adapter, _scope)| (instance, adapter));
    }
    probe().map(|(instance, adapter, _scope)| (instance, adapter))
}

#[cfg(any(windows, test))]
fn probe_dx12<T: Send + 'static>(
    timed_out: &Mutex<bool>,
    timeout: std::time::Duration,
    probe: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};

    // Serialize DX12 lookups so a second caller cannot enter the driver beside a stalled probe.
    let mut timed_out = timed_out.lock().unwrap_or_else(|e| e.into_inner());
    if *timed_out {
        return Err("a DX12 adapter probe already timed out, skipping DX12 for this process".into());
    }

    let work = crate::exit::enter().ok_or("LightCraft is closing")?;
    // A rendezvous hands the result directly to a waiting caller. After a timeout the worker
    // drops any late result itself, with its shutdown guard still held.
    let (send, receive) = sync_channel(0);
    std::thread::Builder::new()
        .name("lc-dx12-adapter".into())
        .spawn(move || {
            let _work = work;
            let _ = send.send(probe());
        })
        .map_err(|e| format!("could not start the DX12 adapter probe: {e}"))?;
    match receive.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => Err("DX12 adapter probe worker exited without a result".into()),
        Err(RecvTimeoutError::Timeout) => {
            *timed_out = true;
            Err(format!("DX12 adapter probe timed out after {timeout:?}"))
        }
    }
}

/// The wgpu instance options and flags shared by the compute devices.
pub(crate) fn compute_instance_descriptor(backends: Backends) -> wgpu::InstanceDescriptor {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    // only these drivers are loaded (never Vulkan on Windows unless asked)
    desc.backends = backends;
    // DX12 shaders compile with FXC (issue #471)
    desc.backend_options = backend_options();
    // no indirect-call validation pipeline: Intel Metal fails to compile it (#250)
    desc.flags = instance_flags_from_env(desc.flags);
    desc
}

/// The instance and preferred adapter for the render, denoise and face detection devices.
pub(crate) fn compute_adapter(backends: Backends) -> Result<(wgpu::Instance, wgpu::Adapter), String> {
    compute_instance_and_adapter(compute_instance_descriptor(backends), move |instance| pick_adapter(instance, backends))
}

/// Whether the graphics card called `name` is an older AMD one (GCN, up to Polaris) that macOS
/// drives with `AMDRadeonX4000`: GPU rendering has frozen the whole Mac on these (#5813, #5951).
/// Vega, Navi and later, Intel, Apple and NVIDIA cards are not. Any case.
pub fn is_older_amd(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let has = |t: &str| tokens.contains(&t);
    if !(has("radeon") || has("firepro")) || has("vega") || has("navi") {
        return false;
    }
    // FirePro D300/D500/D700 (and the HD / R-series cards before them)
    if has("firepro") || has("hd") {
        return true;
    }
    // R9 M395, R7 240, R5, R3, R2
    if tokens.iter().any(|t| matches!(*t, "r2" | "r3" | "r5" | "r7" | "r9")) {
        return true;
    }
    // Radeon Pro 560, RX 580: the model is the token after "pro" / "rx"
    tokens.windows(2).any(|w| matches!(w, [a, m] if (*a == "pro" || *a == "rx") && is_polaris_model(m)))
}

/// Three digits 400..=599 and at most one letter after them ("560", "570X").
fn is_polaris_model(token: &str) -> bool {
    let Some((num, suffix)) = token.split_at_checked(3) else { return false };
    num.bytes().all(|b| b.is_ascii_digit())
        && num.parse::<u32>().is_ok_and(|n| (400..=599).contains(&n))
        && suffix.len() <= 1
        && suffix.bytes().all(|b| b.is_ascii_alphabetic())
}

/// The name of the card [`pick_adapter`] would choose for compute when it is an older AMD one
/// ([`is_older_amd`]). Only macOS looks (once; only an adapter is made, never a device): `None`
/// elsewhere, and when the adapter can't be found.
pub fn older_amd_card() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        static CARD: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        CARD.get_or_init(probe_older_amd).as_deref()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn probe_older_amd() -> Option<String> {
    let backends = compute_backends()?;
    // (enumerating adapters loads the driver: under the crash marker like device creation)
    let name = with_marker("graphics card probe", || {
        std::panic::catch_unwind(|| compute_adapter(backends).ok().map(|(_instance, adapter)| adapter.get_info().name)).ok().flatten()
    })?;
    is_older_amd(&name).then_some(name)
}

/// The adapter for a compute device (the render device, the denoise network's, the face detector's)
/// on `instance` with `backends`: the card `LIGHTCRAFT_GPU_ADAPTER` names, else the
/// high-performance one. A name that matches no card is logged (once) and the high-performance one
/// is used; never a panic. Each device makes its own instance and device on the card, so two
/// devices never share a buffer, pipeline or queue.
pub fn pick_adapter(instance: &wgpu::Instance, backends: Backends) -> Result<wgpu::Adapter, String> {
    pick_adapter_named(instance, backends, wanted_adapter().as_deref())
}

/// [`pick_adapter`] for an explicit `wanted` name (part of it, any case) instead of the variable's.
pub fn pick_adapter_named(instance: &wgpu::Instance, backends: Backends, wanted: Option<&str>) -> Result<wgpu::Adapter, String> {
    if let Some(w) = wanted {
        let all = pollster::block_on(instance.enumerate_adapters(backends));
        let infos: Vec<wgpu::AdapterInfo> = all.iter().map(|a| a.get_info()).collect();
        let candidates: Vec<Candidate<'_>> = infos.iter().map(|i| Candidate::of(&i.name, i.device_type)).collect();
        let choice = choose_named_adapter(w, &candidates);
        let (warn, line) = named_choice_note(w, &choice, &candidates);
        log_once(warn, &line);
        if let Some(adapter) = choice.index.and_then(|i| all.into_iter().nth(i)) {
            return Ok(adapter);
        }
    }
    pollster::block_on(
        instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() }),
    )
    .map_err(|e| format!("no GPU adapter among {backends:?} ({e})"))
}

/// Whether the render device may share the window's device (adapter `window_adapter`): yes unless
/// `LIGHTCRAFT_GPU_ADAPTER` names another card, which then renders on a device of its own (the
/// window stays on the card that drives the screen; renders come back as pixels).
pub fn may_adopt_window_device(window_adapter: &str) -> bool {
    may_adopt_window_device_for(wanted_adapter().as_deref(), window_adapter)
}

/// [`may_adopt_window_device`] for an explicit `wanted` name.
pub fn may_adopt_window_device_for(wanted: Option<&str>, window_adapter: &str) -> bool {
    wanted.is_none_or(|w| adapter_name_matches(w, window_adapter))
}

/// `LIGHTCRAFT_GPU_BACKEND=off`.
pub(crate) fn env_off() -> bool {
    env_choice() == BackendChoice::Off
}

static MARKER: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Scopes of driver work (device creation, shader and pipeline compilation) running now, so
/// that overlapping ones (the window-side warm-up and a first denoise) share one marker file.
static ACTIVE: Mutex<u32> = Mutex::new(0);

/// Write this file before the compute device is created or any shader / pipeline is compiled
/// (the kernels, the denoise network's), and remove it once that returned (successfully or not).
/// A file still there at the next launch can mean the process died inside the driver, for example
/// when Apple's Metal compiler (`MTLCompilerService`) aborts on a kernel (issue #250), or quit
/// while driver work was still in progress (issue #3068). See [`take_init_marker`].
/// `None` (the default) writes nothing.
pub fn set_init_marker(path: Option<PathBuf>) {
    *MARKER.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// The marker's text: what started, and when.
fn marker_text(what: &str, secs: u64) -> String {
    format!("GPU {what} started (unix time {secs})\n")
}

fn write_synced(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

/// Enter a driver-work scope on `marker`: the first one writes the file.
fn arm(marker: &std::path::Path, active: &Mutex<u32>, what: &str) {
    let mut n = active.lock().unwrap_or_else(|e| e.into_inner());
    if *n == 0 {
        if let Some(d) = marker.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // on disk before the driver work starts: a machine reset may follow it
        let _ = write_synced(marker, &marker_text(what, secs));
    }
    *n += 1;
}

/// Leave a scope: the last one removes the file.
fn disarm(marker: &std::path::Path, active: &Mutex<u32>) {
    let mut n = active.lock().unwrap_or_else(|e| e.into_inner());
    *n = n.saturating_sub(1);
    if *n == 0 {
        let _ = std::fs::remove_file(marker);
    }
}

/// Removes the marker on the way out, a panic included (the process survived).
struct Armed<'a>(Option<PathBuf>, &'a Mutex<u32>);

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        if let Some(m) = &self.0 {
            disarm(m, self.1);
        }
    }
}

/// Enter a driver-work scope on the init marker (if one is set) that ends when the returned guard
/// is dropped. Use it for work that spans threads.
fn marker_scope(what: &str) -> Armed<'static> {
    let marker = MARKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(m) = &marker {
        arm(m, &ACTIVE, what);
    }
    Armed(marker, &ACTIVE)
}

/// Run driver work `f` (`what`: "device creation", "kernel compilation"…) between writing and
/// removing the init marker (if one is set).
#[cfg(any(target_os = "macos", feature = "denoise"))]
pub(crate) fn with_marker<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let marker = MARKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    with_marker_on(marker, &ACTIVE, what, f)
}

/// Run work under an explicit marker path and scope counter so tests can keep their scopes
/// separate from parallel device creation.
fn with_marker_on<T>(marker: Option<PathBuf>, active: &Mutex<u32>, what: &str, f: impl FnOnce() -> T) -> T {
    if let Some(m) = &marker {
        arm(m, active, what);
    }
    let _armed = Armed(marker, active);
    f()
}

/// The init marker (if one is set) and its scope counter, taken on the thread that asks for a device
/// and carried to the thread that creates it (`init.rs`, issue #3068): the marker stays while the
/// driver work really runs, also past the caller's time limit.
pub(crate) struct InitMarker {
    path: Option<PathBuf>,
    active: &'static Mutex<u32>,
}

impl InitMarker {
    /// The process-wide marker ([`set_init_marker`]).
    pub(crate) fn current() -> InitMarker {
        InitMarker { path: MARKER.lock().unwrap_or_else(|e| e.into_inner()).clone(), active: &ACTIVE }
    }

    /// A marker at `path` on its own scope counter (tests: other tests create real devices through
    /// the process-wide one).
    #[cfg(test)]
    pub(crate) fn at(path: PathBuf, active: &'static Mutex<u32>) -> InitMarker {
        InitMarker { path: Some(path), active }
    }

    /// Run device creation (and the kernel build that follows it) `f` on `backends` between writing
    /// and removing the marker.
    pub(crate) fn run<T>(self, backends: Backends, f: impl FnOnce() -> T) -> T {
        with_marker_on(self.path, self.active, &format!("device and kernel creation (backends {backends:?})"), f)
    }
}

/// How long a render may run, after the first one in the process succeeded, before the marker is
/// armed for it.
const SLOW_RENDER: std::time::Duration = std::time::Duration::from_secs(5);

/// A render in flight, as the watcher sees it.
struct Flight {
    id: u64,
    start: std::time::Instant,
    marker: PathBuf,
    armed: bool,
}

#[derive(Default)]
struct WatchState {
    next_id: u64,
    flights: Vec<Flight>,
    watcher_started: bool,
}

/// The crash marker around GPU renders (a driver that hangs a render can freeze the machine, #5951).
/// Until one render has finished successfully in the process, each is marked from its start (the
/// first ones are the likeliest to hit a kernel the driver can't run). After that, renders touch
/// no file; a thread, started on the first one and asleep while nothing is in flight, marks any
/// render that has run longer than `slow_after`.
pub(crate) struct RenderWatch {
    state: Mutex<WatchState>,
    wake: std::sync::Condvar,
    first_done: std::sync::atomic::AtomicBool,
    active: &'static Mutex<u32>,
    slow_after: std::time::Duration,
}

/// Held while a render runs; the marker it armed goes when it is dropped, a panic included.
pub(crate) struct RenderGuard {
    inner: Option<GuardInner>,
}

struct GuardInner {
    watch: &'static RenderWatch,
    marker: PathBuf,
    /// Marked from the start (no render has succeeded yet), not by the watcher.
    first: bool,
    id: u64,
    ok: bool,
}

impl RenderWatch {
    pub(crate) const fn new(active: &'static Mutex<u32>, slow_after: std::time::Duration) -> RenderWatch {
        RenderWatch {
            state: Mutex::new(WatchState { next_id: 0, flights: Vec::new(), watcher_started: false }),
            wake: std::sync::Condvar::new(),
            first_done: std::sync::atomic::AtomicBool::new(false),
            active,
            slow_after,
        }
    }

    /// A render starts, with the marker file `marker` (`None`: nothing is written, no thread starts).
    pub(crate) fn enter(&'static self, marker: Option<PathBuf>) -> RenderGuard {
        let Some(marker) = marker else { return RenderGuard { inner: None } };
        if !self.first_done.load(std::sync::atomic::Ordering::Acquire) {
            arm(&marker, self.active, "rendering");
            return RenderGuard { inner: Some(GuardInner { watch: self, marker, first: true, id: 0, ok: false }) };
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1);
        st.flights.push(Flight { id, start: std::time::Instant::now(), marker: marker.clone(), armed: false });
        if !st.watcher_started {
            // (once: a failed start is not retried by every render)
            st.watcher_started = true;
            let spawned = std::thread::Builder::new().name("lc-gpu-watch".into()).spawn(move || self.watch());
            if let Err(e) = spawned {
                log::warn!("gpu: no watcher for slow renders: {e}");
            }
        }
        drop(st);
        self.wake.notify_one();
        RenderGuard { inner: Some(GuardInner { watch: self, marker, first: false, id, ok: false }) }
    }

    /// Arms the marker for each render that has been in flight for `slow_after`; asleep when
    /// none is. (Armed under the lock: a render that ends meanwhile then disarms what was armed.)
    fn watch(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = std::time::Instant::now();
            let mut next: Option<std::time::Instant> = None;
            for f in st.flights.iter_mut().filter(|f| !f.armed) {
                let due = f.start + self.slow_after;
                if due <= now {
                    arm(&f.marker, self.active, "slow rendering");
                    f.armed = true;
                } else {
                    next = Some(next.map_or(due, |n| n.min(due)));
                }
            }
            st = match next {
                Some(due) => {
                    let wait = due.saturating_duration_since(std::time::Instant::now());
                    self.wake.wait_timeout(st, wait).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0)
                }
                None => self.wake.wait(st).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }
}

impl RenderGuard {
    /// The render produced its image (not a fallback): the first one ends the marking of every start.
    pub(crate) fn succeeded(&mut self) {
        if let Some(g) = &mut self.inner {
            g.ok = true;
        }
    }
}

impl Drop for RenderGuard {
    fn drop(&mut self) {
        let Some(g) = self.inner.take() else { return };
        let w = g.watch;
        if g.first {
            if g.ok {
                w.first_done.store(true, std::sync::atomic::Ordering::Release);
            }
            disarm(&g.marker, w.active);
            return;
        }
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = st.flights.iter().position(|f| f.id == g.id) {
            let f = st.flights.swap_remove(i);
            if f.armed {
                disarm(&f.marker, w.active);
            }
        }
    }
}

/// Mark the render that starts now (see [`RenderWatch`]).
pub(crate) fn render_guard() -> RenderGuard {
    static WATCH: RenderWatch = RenderWatch::new(&ACTIVE, SLOW_RENDER);
    let marker = MARKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    WATCH.enter(marker)
}

/// If the init marker `path` is present — the last process died while creating the GPU device —
/// remove it and return what it recorded.
pub fn take_init_marker(path: &std::path::Path) -> Option<String> {
    let text = read_init_marker(path)?;
    let _ = std::fs::remove_file(path);
    Some(text)
}

/// What the init marker `path` recorded, if it is present — without removing it. For sessions
/// that must leave the disk as they found it (`--memory`, issues #164 and #169): GPU rendering
/// still starts off, and the marker stays for the next ordinary launch to report and clear.
pub fn read_init_marker(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.trim().to_string())
}

/// What draws the desktop window: egui-wgpu on one wgpu backend, or eframe's OpenGL renderer
/// (glow) as the last resort when no wgpu backend can build the window's pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRenderer {
    /// egui-wgpu with one or more backend choices.
    Wgpu(Backends),
    /// eframe's glow (OpenGL) renderer.
    Glow,
}

impl WindowRenderer {
    /// The renderer's display name, used in logs and the single-renderer preference.
    pub fn name(self) -> &'static str {
        match self {
            WindowRenderer::Glow => "glow",
            WindowRenderer::Wgpu(b) if b == Backends::DX12 => "dx12",
            WindowRenderer::Wgpu(b) if b == Backends::VULKAN => "vulkan",
            WindowRenderer::Wgpu(b) if b == Backends::METAL => "metal",
            WindowRenderer::Wgpu(b) if b == Backends::GL => "gl",
            WindowRenderer::Wgpu(_) => "wgpu",
        }
    }

    /// One renderer name (`dx12`, `vulkan`, `metal`, `gl`, `glow`); anything else (lists, `auto`,
    /// `off`, unknown names) is `None`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        if s == "glow" {
            return Some(WindowRenderer::Glow);
        }
        match parse_backends(&s)? {
            BackendChoice::Use(b) if [Backends::DX12, Backends::VULKAN, Backends::METAL, Backends::GL].contains(&b) => Some(WindowRenderer::Wgpu(b)),
            _ => None,
        }
    }
}

/// The renderer the environment forces for the window: `LIGHTCRAFT_GPU_BACKEND` (`app`), else
/// `WGPU_BACKEND` (`wgpu`), when it names exactly one renderer.
pub fn forced_window_renderer(app: Option<&str>, wgpu: Option<&str>) -> Option<WindowRenderer> {
    app.and_then(WindowRenderer::parse).or_else(|| wgpu.and_then(WindowRenderer::parse))
}

/// The order in which the window's renderers are tried on `os`: the forced one (environment)
/// first, then the one remembered from the last good start, then the platform chain — on Windows
/// DX12, GL, then glow; on Linux glow first when nothing is forced, remembered or failed (no
/// retry is possible then), else GL, Vulkan, then glow; on other platforms (e.g. FreeBSD) Vulkan,
/// GL, then glow. On Windows Vulkan is used only when the environment asks for it: with Vulkan
/// loaded, a broken Vulkan driver can crash the process uncatchably (issue #136), so it is never
/// in the automatic chain, and the renderer remembered from the last run cannot put it first
/// either.
/// `failed` (the renderer the last start died in) goes last, as a last resort only. Backends not
/// in `compiled`, and glow without `glow`, are left out. The list is never empty: when no usable
/// renderer exists and glow is unavailable it falls back to the platform default, so callers
/// never receive an empty backend set as a renderer.
pub fn window_renderer_order(
    forced: Option<WindowRenderer>,
    remembered: Option<WindowRenderer>,
    failed: Option<WindowRenderer>,
    os: &str,
    compiled: Backends,
    glow: bool,
) -> Vec<WindowRenderer> {
    let platform = match os {
        // no Vulkan on Windows: its driver can crash the process uncatchably (issue #136)
        "windows" => vec![Backends::DX12, Backends::GL],
        "macos" | "ios" => vec![Backends::METAL],
        // Linux: GL first, then Vulkan as the fallback after a failed GL start
        "linux" => vec![Backends::GL, Backends::VULKAN],
        // FreeBSD and other BSDs: Vulkan first, then GL (matching PRIMARY|GL default)
        "freebsd" | "openbsd" | "netbsd" | "dragonflybsd" => vec![Backends::VULKAN, Backends::GL],
        _ => vec![Backends::VULKAN, Backends::GL],
    };
    // On Linux the wgpu window backend is GL: with nothing forced, remembered or failed there is
    // no retry to fall back on, so glow is tried first (issue #3885).
    let glow_first = os == "linux" && forced.is_none() && remembered.is_none() && failed.is_none();
    let chain: Vec<WindowRenderer> = if glow_first {
        std::iter::once(WindowRenderer::Glow).chain(platform.into_iter().map(WindowRenderer::Wgpu)).collect()
    } else {
        platform.into_iter().map(WindowRenderer::Wgpu).chain([WindowRenderer::Glow]).collect()
    };
    let usable = |r: &WindowRenderer| match r {
        WindowRenderer::Glow => glow,
        WindowRenderer::Wgpu(b) => !b.is_empty() && compiled.contains(*b),
    };
    let not_failed = |r: &WindowRenderer| Some(*r) != failed;
    // On Windows the Vulkan driver is loaded only when the environment asks for it (the forced
    // renderer): a broken one crashes the process uncatchably (issue #136). So neither the
    // renderer remembered from the last run nor the one the last start died in can bring it back.
    // On Linux Vulkan is the fallback after GL, so a remembered or failed Vulkan may still be tried.
    let no_vulkan = |r: &WindowRenderer| os != "windows" || !matches!(r, WindowRenderer::Wgpu(b) if b.contains(Backends::VULKAN));
    let candidates = forced
        .into_iter()
        .chain(remembered.filter(|r| not_failed(r) && no_vulkan(r)))
        .chain(chain.into_iter().filter(not_failed))
        .chain(failed.filter(no_vulkan));
    let mut out: Vec<WindowRenderer> = Vec::new();
    for r in candidates {
        if usable(&r) && !out.contains(&r) {
            out.push(r);
        }
    }
    if out.is_empty() {
        let fallback = default_window_backends(os) & compiled;
        if !fallback.is_empty() {
            out.push(WindowRenderer::Wgpu(fallback));
        } else {
            // No compiled backend is usable and glow is unavailable: keep the
            // never-empty contract with the platform default, which on
            // Windows and Linux names no Vulkan (issue #136). The caller
            // probes it and falls back when it cannot build a device.
            out.push(WindowRenderer::Wgpu(default_window_backends(os)));
        }
    }
    out
}

/// Whether the window should start directly with glow when no startup marker can be written
/// (`--memory` / `LIGHTCRAFT_NO_PREFS`: the window files have no directory). Without a marker
/// a failed wgpu start cannot be relaunched with the next renderer, so on Linux — where the
/// wgpu window backend is GL — starting with glow avoids a wgpu-GL initialisation failure that
/// would otherwise leave no fallback. A forced renderer still wins; with a marker available the
/// existing marker-based retry is unchanged.
pub fn glow_without_marker(forced: Option<WindowRenderer>, marker_available: bool, os: &str, glow: bool) -> bool {
    !marker_available && glow && os == "linux" && forced.is_none()
}

/// The window renderer to start with, without depending on writing a startup marker: the forced
/// renderer when there is one, glow on Linux when no marker can be written
/// ([`glow_without_marker`]) unless a wgpu renderer is remembered from a good start, otherwise
/// the first renderer of [`window_renderer_order`]. With a marker available the marker-based
/// retry is preserved: on Linux the platform's wgpu renderer is tried first and glow stays the
/// last resort, and elsewhere the order is remembered first, failed last. That list is never
/// empty, so this always returns an entry; never an empty backend set as a renderer.
pub fn initial_window_renderer(
    forced: Option<WindowRenderer>,
    remembered: Option<WindowRenderer>,
    failed: Option<WindowRenderer>,
    marker_available: bool,
    os: &str,
    compiled: Backends,
    glow: bool,
) -> Option<WindowRenderer> {
    // Without a marker a remembered Vulkan renderer on Linux would be tried
    // first with no retry possible (issue #136): only a remembered non-Vulkan
    // wgpu renderer is kept, anything else starts with glow. A renderer the
    // last start died in is never retried first: with no marker there is no
    // retry, so a failed glow falls through to `window_renderer_order`, which
    // puts it last. A remembered renderer that is also the failed one is
    // excluded the same way, including a remembered glow.
    let remembered_vulkan = matches!(remembered, Some(WindowRenderer::Wgpu(b)) if b.contains(Backends::VULKAN));
    if glow_without_marker(forced, marker_available, os, glow)
        && failed != Some(WindowRenderer::Glow)
        && (remembered.is_none() || remembered != failed)
        && (remembered_vulkan || !matches!(remembered, Some(WindowRenderer::Wgpu(_))))
    {
        return Some(WindowRenderer::Glow);
    }
    // Without a marker a remembered Vulkan renderer is not tried first on Linux either: there is
    // no retry, so it is left out and the GL-first order decides
    let remembered = if !marker_available && os == "linux" && remembered_vulkan { None } else { remembered };
    let order = window_renderer_order(forced, remembered, failed, os, compiled, glow);
    // With a marker a failed start is retried with the next renderer, so on Linux the platform's
    // wgpu renderer is tried first and glow stays the last resort (issue #3885).
    if marker_available && os == "linux" && forced.is_none() && remembered.is_none() && failed.is_none() {
        return order.iter().copied().find(|r| *r != WindowRenderer::Glow).or_else(|| order.first().copied());
    }
    order.first().copied()
}

/// The window renderer selected for a non-probed start from `app` (`LIGHTCRAFT_GPU_BACKEND`) and
/// `wgpu` (`WGPU_BACKEND`), given `failed` and `marker_available` on `os` with `compiled`
/// backends and `glow` availability.
///
/// On Linux without a startup marker (`--memory` / `LIGHTCRAFT_NO_PREFS`), glow is chosen when
/// available unless the environment names an explicit backend or backend list
/// (`BackendChoice::Use`) or a forced renderer. With a marker available, or on other non-Windows
/// platforms, the existing selection (forced glow, glow after a failed non-glow start, else
/// `window_backends`) is preserved.
pub fn choose_non_windows_window_renderer(
    app: Option<&str>,
    wgpu: Option<&str>,
    failed: Option<WindowRenderer>,
    marker_available: bool,
    os: &str,
    compiled: Backends,
    glow: bool,
) -> WindowRenderer {
    let forced = forced_window_renderer(app, wgpu);
    let choice = choose(app, wgpu);
    if glow
        && (glow_without_marker(forced, marker_available, os, glow) && !matches!(choice, BackendChoice::Use(_))
            || forced == Some(WindowRenderer::Glow)
            || (forced.is_none() && failed.is_some_and(|f| f != WindowRenderer::Glow)))
    {
        WindowRenderer::Glow
    } else if let Some(WindowRenderer::Wgpu(b)) = forced {
        WindowRenderer::Wgpu(resolve(BackendChoice::Use(b), default_window_backends(os), compiled).unwrap_or_else(|| default_window_backends(os)))
    } else {
        WindowRenderer::Wgpu(window_backends_for(choice, os, compiled))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc::{Sender, channel};
    use std::thread::{self, ThreadId};
    use std::time::Duration;

    use super::*;

    const PROBE_TEST_WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn adapter_probe_transfers_the_worker_result() {
        let timed_out = Mutex::new(false);
        let worker = probe_dx12(&timed_out, PROBE_TEST_WAIT, || Ok(thread::current().id())).unwrap();
        assert_ne!(worker, thread::current().id());
        let error = probe_dx12(&timed_out, PROBE_TEST_WAIT, || Err::<(), _>("driver refused the adapter".into()));
        assert_eq!(error, Err("driver refused the adapter".into()));
    }

    #[test]
    fn timed_out_adapter_probe_skips_retries_and_drops_its_late_result_on_the_worker() {
        struct DropReport(Sender<ThreadId>);
        impl Drop for DropReport {
            fn drop(&mut self) {
                let _ = self.0.send(thread::current().id());
            }
        }

        let timed_out = Mutex::new(false);
        let (entered, wait_entered) = channel();
        let (release, wait_release) = channel();
        let (dropped, wait_dropped) = channel();
        // The worker cannot finish until the caller releases it after receiving the timeout.
        let result = probe_dx12(&timed_out, Duration::ZERO, move || {
            entered.send(thread::current().id()).unwrap();
            wait_release.recv_timeout(PROBE_TEST_WAIT).unwrap();
            Ok(DropReport(dropped))
        });
        assert!(result.is_err_and(|e| e.contains("timed out")));
        let worker = wait_entered.recv_timeout(PROBE_TEST_WAIT).unwrap();

        let retry = probe_dx12(&timed_out, PROBE_TEST_WAIT, || Ok(()));
        assert!(retry.is_err_and(|e| e.contains("already timed out")));
        release.send(()).unwrap();
        assert_eq!(wait_dropped.recv_timeout(PROBE_TEST_WAIT).unwrap(), worker);
    }

    /// A timed-out probe's marker scope outlives the caller's, and ends only after the worker has
    /// dropped the late result: the file stays until then.
    #[test]
    fn timed_out_adapter_probe_keeps_the_marker_until_the_worker_returns() {
        // a static scope counter of its own: other tests create real devices through the process-wide one
        static ACTIVE_HERE: Mutex<u32> = Mutex::new(0);
        struct Late {
            marker: PathBuf,
            seen: Sender<bool>,
            _scope: Armed<'static>,
        }
        impl Drop for Late {
            fn drop(&mut self) {
                // runs before the scope field is dropped
                let _ = self.seen.send(self.marker.exists());
            }
        }

        let dir = std::env::temp_dir().join(format!("lc-gpu-probe-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let m = dir.join("gpu-init.marker");
        let timed_out = Mutex::new(false);
        let (entered, wait_entered) = channel();
        let (release, wait_release) = channel();
        let (seen, wait_seen) = channel();
        let (probe_marker, caller_marker) = (m.clone(), m.clone());
        let result = with_marker_on(Some(caller_marker), &ACTIVE_HERE, "device creation", || {
            probe_dx12(&timed_out, Duration::ZERO, move || {
                arm(&probe_marker, &ACTIVE_HERE, "adapter selection");
                let _scope = Armed(Some(probe_marker.clone()), &ACTIVE_HERE);
                entered.send(()).unwrap();
                wait_release.recv_timeout(PROBE_TEST_WAIT).unwrap();
                Ok(Late { marker: probe_marker, seen, _scope })
            })
        });
        assert!(result.is_err_and(|e| e.contains("timed out")));
        wait_entered.recv_timeout(PROBE_TEST_WAIT).unwrap();
        assert!(m.exists(), "the caller's scope ended, the stuck worker's did not");
        release.send(()).unwrap();
        assert!(wait_seen.recv_timeout(PROBE_TEST_WAIT).unwrap(), "the marker is there while the late result is dropped");
        let end = std::time::Instant::now() + PROBE_TEST_WAIT;
        while m.exists() && std::time::Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!m.exists(), "removed once the worker is done");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #250: the indirect-call validation pipeline is off unless asked for; other flags are kept.
    #[test]
    fn indirect_call_validation_is_off_unless_asked_for() {
        use wgpu::InstanceFlags as F;
        let base = F::VALIDATION_INDIRECT_CALL | F::DEBUG;
        assert_eq!(instance_flags(base, None), F::DEBUG);
        assert_eq!(instance_flags(base, Some("0")), F::DEBUG);
        assert_eq!(instance_flags(F::empty(), Some("1")), F::VALIDATION_INDIRECT_CALL);
        assert_eq!(instance_flags(F::empty(), None), F::empty());
    }

    /// #3636: the compute devices start from wgpu's default flags, so `instance_flags_from_env` applies
    /// wgpu's own variables. Run in a child process, which has them set.
    #[test]
    fn instance_flags_from_env_reads_wgpu_variables() {
        use wgpu::InstanceFlags as F;
        const CHILD: &str = "LIGHTCRAFT_TEST_WGPU_FLAGS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "backend::tests::instance_flags_from_env_reads_wgpu_variables", "--nocapture"])
                .env(CHILD, "1")
                .env("WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER", "1")
                .env("WGPU_VALIDATION", "0")
                .env_remove("WGPU_VALIDATION_INDIRECT_CALL")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let flags = instance_flags_from_env(F::VALIDATION | F::VALIDATION_INDIRECT_CALL);
        assert!(flags.contains(F::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER), "{flags:?}");
        assert!(!flags.intersects(F::VALIDATION | F::VALIDATION_INDIRECT_CALL), "{flags:?}");
    }

    #[test]
    fn parses_backend_names() {
        assert_eq!(parse_backends("dx12"), Some(BackendChoice::Use(Backends::DX12)));
        assert_eq!(parse_backends(" D3D12 "), Some(BackendChoice::Use(Backends::DX12)));
        assert_eq!(parse_backends("vulkan"), Some(BackendChoice::Use(Backends::VULKAN)));
        assert_eq!(parse_backends("vk,gl"), Some(BackendChoice::Use(Backends::VULKAN | Backends::GL)));
        assert_eq!(parse_backends("metal"), Some(BackendChoice::Use(Backends::METAL)));
        assert_eq!(parse_backends("auto"), Some(BackendChoice::Auto));
        for off in ["off", "OFF", "none", "cpu", "0"] {
            assert_eq!(parse_backends(off), Some(BackendChoice::Off), "{off}");
        }
        assert_eq!(parse_backends(""), None);
        assert_eq!(parse_backends("directx9"), None);
    }

    #[test]
    fn lightcraft_variable_wins_over_wgpu_backend() {
        assert_eq!(choose(None, None), BackendChoice::Auto);
        assert_eq!(choose(None, Some("dx12")), BackendChoice::Use(Backends::DX12));
        assert_eq!(choose(Some("vulkan"), Some("dx12")), BackendChoice::Use(Backends::VULKAN));
        assert_eq!(choose(Some("off"), Some("dx12")), BackendChoice::Off);
        // unknown LightCraft value: WGPU_BACKEND still applies
        assert_eq!(choose(Some("bogus"), Some("gl")), BackendChoice::Use(Backends::GL));
        // WGPU_BACKEND never turns the GPU off
        assert_eq!(choose(None, Some("off")), BackendChoice::Auto);
    }

    /// Issue #136: Windows must not load the Vulkan driver unless asked to.
    #[test]
    fn windows_defaults_to_dx12_only() {
        assert_eq!(default_compute_backends("windows"), Backends::DX12);
        assert_eq!(default_window_backends("windows"), Backends::DX12);
        assert!(!default_window_backends("windows").contains(Backends::VULKAN));
        assert_eq!(default_compute_backends("macos"), Backends::METAL);
        assert!(default_compute_backends("linux").contains(Backends::VULKAN));
        assert!(!default_window_backends("linux").contains(Backends::VULKAN));
        assert!(default_window_backends("linux").contains(Backends::GL));
    }

    /// Issue #471: DX12 shaders compile with FXC, never a `dxcompiler.dll` found on the search path,
    /// unless `WGPU_DX12_COMPILER` asks for it.
    #[test]
    fn dx12_compiles_with_fxc_unless_asked() {
        assert!(matches!(dx12_compiler(None), wgpu::Dx12Compiler::Fxc));
        assert!(matches!(dx12_compiler(Some("bogus")), wgpu::Dx12Compiler::Fxc));
        assert!(matches!(dx12_compiler(Some("FXC")), wgpu::Dx12Compiler::Fxc));
        assert!(matches!(dx12_compiler(Some("dxc")), wgpu::Dx12Compiler::DynamicDxc { .. }));
        assert!(matches!(dx12_compiler(Some("auto")), wgpu::Dx12Compiler::Auto));
        if std::env::var_os("WGPU_DX12_COMPILER").is_none() {
            assert!(matches!(backend_options().dx12.shader_compiler, wgpu::Dx12Compiler::Fxc));
        }
    }

    /// `LIGHTCRAFT_GPU_ADAPTER` picks a card by part of its name, any case; software adapters never.
    #[test]
    fn gpu_adapter_variable_matches_part_of_the_card_name() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
        assert_eq!(wanted_adapter_from(None), None);
        assert_eq!(wanted_adapter_from(Some("  ")), None);
        assert_eq!(wanted_adapter_from(Some(" RTX 4070 ")).as_deref(), Some("rtx 4070"));
        assert!(adapter_name_matches("4070", "NVIDIA GeForce RTX 4070 SUPER"));
        assert!(adapter_name_matches("geforce rtx 4070 super", "NVIDIA GeForce RTX 4070 SUPER"));
        assert!(adapter_name_matches(" Super ", "NVIDIA GeForce RTX 4070 SUPER"));
        assert!(!adapter_name_matches("4070", "NVIDIA GeForce RTX 5070"));
        assert!(!adapter_name_matches("", "NVIDIA GeForce RTX 5070"), "a blank name matches nothing");
        // two cards: the screen's card first in wgpu's order, as here
        let two = [("NVIDIA GeForce RTX 5070", DiscreteGpu), ("NVIDIA GeForce RTX 4070 SUPER", DiscreteGpu), ("Microsoft Basic Render Driver", Cpu)];
        assert_eq!(find_named_adapter("4070", two), Some(1));
        assert_eq!(find_named_adapter("5070", two), Some(0));
        // "070" is in both: the first one in wgpu's order
        assert_eq!(find_named_adapter("070", two), Some(0));
        assert_eq!(find_named_adapter("radeon", two), None, "no match: the caller falls back to the default choice");
        assert_eq!(find_named_adapter("basic render", two), None, "a software adapter is never picked");
        assert_eq!(find_named_adapter("intel", [("Intel(R) UHD Graphics 770", IntegratedGpu)]), Some(0));
        assert_eq!(find_named_adapter("4070", [] as [(&str, wgpu::DeviceType); 0]), None);
    }

    /// A fake adapter list (a laptop: built-in card first, a dedicated one, WARP; and two of a
    /// kind): no match, several matches, software, and the one log line each gives.
    #[test]
    fn a_fake_adapter_list_picks_in_a_defined_order() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, VirtualGpu};
        let laptop = [
            Candidate::of("Intel(R) Iris(R) Xe Graphics", IntegratedGpu),
            Candidate::of("NVIDIA GeForce RTX 4060 Laptop GPU", DiscreteGpu),
            Candidate::of("Microsoft Basic Render Driver", Cpu),
        ];
        // no match: the default choice, and a warning that lists the cards
        let none = choose_named_adapter("radeon", &laptop);
        assert_eq!(none, NamedChoice::default());
        let (warn, line) = named_choice_note("radeon", &none, &laptop);
        assert!(warn && line.contains("names none") && line.contains("RTX 4060 Laptop GPU") && line.contains("default choice"), "{line}");
        // several: dedicated before built-in although the built-in card comes first in wgpu's order
        let g = choose_named_adapter("g", &laptop);
        assert_eq!((g.index, g.matches.clone()), (Some(1), vec![1, 0]));
        let (warn, line) = named_choice_note("g", &g, &laptop);
        assert!(!warn && line.contains("matches 2") && line.contains("using NVIDIA GeForce RTX 4060 Laptop GPU"), "{line}");
        // one: says which
        let one = choose_named_adapter("iris", &laptop);
        assert_eq!(one.index, Some(0));
        assert_eq!(
            named_choice_note("iris", &one, &laptop),
            (false, "gpu: LIGHTCRAFT_GPU_ADAPTER=iris: using Intel(R) Iris(R) Xe Graphics".to_string())
        );
        // a software renderer: never, and the warning says so
        let warp = choose_named_adapter("basic render", &laptop);
        assert_eq!((warp.index, warp.software.clone()), (None, vec![2]));
        let (warn, line) = named_choice_note("basic render", &warp, &laptop);
        assert!(warn && line.contains("only a software renderer"), "{line}");
        // a card's whole name beats a longer name that contains it, wherever it is listed
        let twins = [
            Candidate::of("NVIDIA GeForce RTX 4070 SUPER", DiscreteGpu),
            Candidate::of("NVIDIA GeForce RTX 4070", DiscreteGpu),
            Candidate::of("Virtual RTX 4070", VirtualGpu),
        ];
        assert_eq!(choose_named_adapter("nvidia geforce rtx 4070", &twins).matches, vec![1, 0]);
        // same kind: wgpu's order; virtual after dedicated
        assert_eq!(choose_named_adapter("4070", &twins).matches, vec![0, 1, 2]);
        // the same card on two backends (Vulkan and GL on Linux): the first listed
        let both = [Candidate::of("AMD Radeon RX 7800 XT", DiscreteGpu), Candidate::of("AMD Radeon RX 7800 XT", DiscreteGpu)];
        assert_eq!(choose_named_adapter("7800", &both).index, Some(0));
        assert_eq!(choose_named_adapter("7800", &[]), NamedChoice::default());
    }

    /// The render device, the denoise network's and the face detector's each ask for a card: the
    /// line about it is logged once, not three times.
    #[test]
    fn a_choice_is_logged_once() {
        let line = "gpu: LIGHTCRAFT_GPU_ADAPTER=test-only-name names none of the graphics cards (); using the default choice";
        assert!(log_once(true, line));
        assert!(!log_once(true, line));
        assert!(!log_once(false, line));
        assert!(log_once(true, &format!("{line} (another)")));
    }

    /// The render device shares the window's device only when the variable names the window's card.
    #[test]
    fn window_device_is_adopted_only_for_the_wanted_card() {
        assert!(may_adopt_window_device_for(None, "NVIDIA GeForce RTX 5070"));
        assert!(may_adopt_window_device_for(Some("5070"), "NVIDIA GeForce RTX 5070"));
        assert!(!may_adopt_window_device_for(Some("4070"), "NVIDIA GeForce RTX 5070"));
        assert!(may_adopt_window_device_for(Some("4070"), "NVIDIA GeForce RTX 4070 SUPER"));
    }

    #[test]
    fn resolves_against_the_build() {
        let compiled = Backends::DX12 | Backends::VULKAN;
        let def = Backends::DX12;
        assert_eq!(resolve(BackendChoice::Auto, def, compiled), Some(def));
        assert_eq!(resolve(BackendChoice::Off, def, compiled), None);
        assert_eq!(resolve(BackendChoice::Use(Backends::VULKAN), def, compiled), Some(Backends::VULKAN));
        assert_eq!(resolve(BackendChoice::Use(Backends::VULKAN | Backends::GL), def, compiled), Some(Backends::VULKAN));
        // GL isn't compiled in: the default, not an empty set (no adapter at all)
        assert_eq!(resolve(BackendChoice::Use(Backends::GL), def, compiled), Some(def));
    }

    #[test]
    fn init_marker_is_written_during_creation_and_removed_after() {
        let dir = std::env::temp_dir().join(format!("lc-gpu-marker-{}", std::process::id()));
        let m = dir.join("gpu-init.marker");
        let _ = std::fs::remove_dir_all(&dir);
        // exclusive: a directory planted at this predictable name fails the test instead of receiving the marker
        std::fs::create_dir(&dir).unwrap();
        // a local scope counter: other tests create real devices through the process-wide one
        let active = Mutex::new(0);
        let seen = with_marker_on(Some(m.clone()), &active, "device creation", || m.exists());
        assert!(seen, "the marker exists while the device is created");
        assert!(!m.exists(), "and is removed afterwards");
        // a marker left behind by a crashed process is reported once; reading it leaves it in place
        std::fs::write(&m, "GPU device and kernel creation started (backends DX12)").unwrap();
        assert!(read_init_marker(&m).unwrap().contains("DX12"));
        assert!(m.exists(), "read_init_marker leaves the marker for the next launch");
        assert!(take_init_marker(&m).unwrap().contains("DX12"));
        assert_eq!(take_init_marker(&m), None);
        assert_eq!(read_init_marker(&m), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_current_init_marker_is_the_process_wide_one() {
        let dir = std::env::temp_dir().join(format!("lc-gpu-global-{}", std::process::id()));
        let m = dir.join("gpu-init.marker");
        let _ = std::fs::remove_dir_all(&dir);
        // exclusive: a directory planted at this predictable name fails the test instead of receiving the marker
        std::fs::create_dir(&dir).unwrap();
        set_init_marker(Some(m.clone()));
        let seen = InitMarker::current().run(Backends::DX12, || m.exists());
        set_init_marker(None);
        // not checked for removal: device-creating tests running in parallel may still hold the file
        // (the test above checks removal on its own scope counter)
        assert!(seen, "the marker set with set_init_marker exists while the device is created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The window's renderer fallback: forced, remembered, the platform chain, the failed one last.
    /// On Windows Vulkan is not in the chain (issue #136) — see
    /// `windows_never_uses_vulkan_unless_it_is_asked_for`.
    #[test]
    fn window_renderer_fallback_order() {
        use WindowRenderer::{Glow, Wgpu};
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let (dx, vk, gl) = (Wgpu(Backends::DX12), Wgpu(Backends::VULKAN), Wgpu(Backends::GL));
        assert_eq!(window_renderer_order(None, None, None, "windows", all, true), [dx, gl, Glow]);
        assert_eq!(window_renderer_order(None, None, None, "windows", all, false), [dx, gl]);
        // a build without GL
        assert_eq!(window_renderer_order(None, None, None, "windows", Backends::DX12 | Backends::VULKAN, true), [dx, Glow]);
        // remembered from the last good start goes first
        assert_eq!(window_renderer_order(None, Some(gl), None, "windows", all, true), [gl, dx, Glow]);
        // the environment wins over the remembered one
        assert_eq!(window_renderer_order(Some(gl), Some(dx), None, "windows", all, true), [gl, dx, Glow]);
        assert_eq!(window_renderer_order(Some(Glow), None, None, "windows", all, true)[0], Glow);
        // the last start died in DX12: tried last only (also when it was remembered)
        assert_eq!(window_renderer_order(None, Some(dx), Some(dx), "windows", all, true), [gl, Glow, dx]);
        // a forced backend that is not in the build is skipped
        assert_eq!(window_renderer_order(Some(Wgpu(Backends::METAL)), None, None, "windows", Backends::DX12, false), [dx]);
        // never empty
        assert!(!window_renderer_order(None, None, None, "windows", Backends::empty(), false).is_empty());
        assert_eq!(window_renderer_order(None, None, None, "macos", all, true), [Wgpu(Backends::METAL), Glow]);
        // Vulkan is asked for on Windows: it is used
        assert_eq!(window_renderer_order(Some(vk), None, None, "windows", all, true), [vk, dx, gl, Glow]);
    }

    /// Issue #136: on Windows the Vulkan driver is never loaded unless it is asked for — a
    /// broken one crashes the process uncatchably. The renderer remembered from the last run
    /// must not put Vulkan before DX12 either.
    #[test]
    fn windows_never_uses_vulkan_unless_it_is_asked_for() {
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        // the automatic chain: DX12 first, no Vulkan in it
        let automatic = window_renderer_order(None, None, None, "windows", all, true);
        assert!(!automatic.contains(&vk), "the automatic Windows chain must not contain Vulkan: {automatic:?}");
        assert_eq!(automatic.first(), Some(&dx));
        // the renderer remembered from the last run does not put Vulkan first either
        let remembered = window_renderer_order(None, Some(vk), None, "windows", all, true);
        assert!(!remembered.contains(&vk), "a remembered Vulkan must not be tried: {remembered:?}");
        assert_eq!(remembered.first(), Some(&dx));
        // asked for explicitly (the environment), Vulkan is used
        assert_eq!(window_renderer_order(Some(vk), None, None, "windows", all, true).first(), Some(&vk));
    }

    /// On Linux the window defaults to GL, like eframe: Vulkan must not be loaded by
    /// default, and the automatic renderer chain must not try it first.
    #[test]
    fn linux_window_backends_exclude_vulkan_by_default() {
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let gl = WindowRenderer::Wgpu(Backends::GL);
        let default = default_window_backends("linux");
        assert!(!default.contains(Backends::VULKAN), "the default Linux window backends must not contain Vulkan: {default:?}");
        assert!(default.contains(Backends::GL), "the default Linux window backends must contain GL: {default:?}");
        let automatic = window_renderer_order(None, None, None, "linux", all, true);
        assert_eq!(automatic, [WindowRenderer::Glow, gl, vk], "glow first without a marker, then GL, Vulkan as the fallback: {automatic:?}");
    }

    /// FreeBSD keeps the previous PRIMARY|GL window default (not Linux's GL-only), and on
    /// Linux a remembered Vulkan renderer is tried first and a failed one last (Vulkan is
    /// the fallback after GL there), while a forced one always is.
    #[test]
    fn freebsd_window_backends_keep_vulkan_default() {
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let gl = WindowRenderer::Wgpu(Backends::GL);
        assert_eq!(default_window_backends("linux"), Backends::GL);
        assert_eq!(default_window_backends("freebsd"), Backends::PRIMARY | Backends::GL);
        let remembered = window_renderer_order(None, Some(vk), None, "linux", all, true);
        assert_eq!(remembered.first(), Some(&vk), "a remembered Vulkan is tried first on Linux: {remembered:?}");
        let failed = window_renderer_order(None, None, Some(vk), "linux", all, true);
        assert_eq!(failed.last(), Some(&vk), "a failed Vulkan is the last resort on Linux: {failed:?}");
        assert_eq!(failed.first(), Some(&gl));
        assert_eq!(window_renderer_order(Some(vk), None, None, "linux", all, true).first(), Some(&vk));
    }

    /// FreeBSD (and other non-Linux platforms) keep Vulkan in the automatic window renderer
    /// chain, matching `default_window_backends`' PRIMARY|GL default: a system with Vulkan but
    /// no GL must still try Vulkan without an explicit override.
    #[test]
    fn freebsd_window_renderer_order_contains_vulkan() {
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let gl = WindowRenderer::Wgpu(Backends::GL);
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let order = window_renderer_order(None, None, None, "freebsd", all, true);
        assert!(order.contains(&vk), "FreeBSD order must contain Vulkan: {order:?}");
        assert_eq!(order.first(), Some(&vk));
        // Vulkan usable, GL not compiled in: Vulkan is still tried automatically
        let order = window_renderer_order(None, None, None, "freebsd", Backends::VULKAN, true);
        assert_eq!(order.first(), Some(&vk));
        assert!(!order.contains(&gl));
        // Linux tries glow first without a marker, then GL, with Vulkan as the fallback
        let linux = window_renderer_order(None, None, None, "linux", all, true);
        assert_eq!(linux.first(), Some(&WindowRenderer::Glow));
        assert_eq!(linux.get(1), Some(&gl));
        assert_eq!(linux.get(2), Some(&vk));
    }

    /// Without a marker, non-Linux platforms keep their default renderer: FreeBSD
    /// starts with Vulkan, not glow.
    #[test]
    fn freebsd_without_a_marker_does_not_start_with_glow() {
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        assert!(!glow_without_marker(None, false, "freebsd", true));
        assert_eq!(initial_window_renderer(None, None, None, false, "freebsd", all, true), Some(vk));
    }

    /// Without a startup marker (`--memory` / no prefs directory) a failed wgpu-GL start cannot
    /// be relaunched with the next renderer, so Linux starts with glow directly; with a marker
    /// the existing order (GL first, glow last) is kept, and a forced renderer still wins.
    #[test]
    fn linux_without_a_marker_starts_with_glow() {
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        let gl = WindowRenderer::Wgpu(Backends::GL);
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        assert!(glow_without_marker(None, false, "linux", true));
        assert!(!glow_without_marker(None, true, "linux", true));
        assert!(!glow_without_marker(Some(vk), false, "linux", true));
        assert!(!glow_without_marker(None, false, "linux", false));
        assert!(!glow_without_marker(None, false, "windows", true));
        assert_eq!(initial_window_renderer(None, None, None, false, "linux", all, true), Some(WindowRenderer::Glow));
        // a glow the last start died in is not retried first without a marker
        assert_eq!(initial_window_renderer(None, None, Some(WindowRenderer::Glow), false, "linux", all, true), Some(gl));
        assert_eq!(initial_window_renderer(None, Some(vk), Some(WindowRenderer::Glow), false, "linux", all, true), Some(gl));
        // a remembered wgpu renderer that worked is kept even without a marker
        assert_eq!(initial_window_renderer(None, Some(gl), None, false, "linux", all, true), Some(gl));
        // a remembered renderer that is also the failed one is not retried
        // first without a marker, even when it is not Vulkan
        // GL is not retried first: the next renderer in the Linux order (Vulkan) starts
        assert_eq!(initial_window_renderer(None, Some(gl), Some(gl), false, "linux", all, true), Some(vk));
        assert_eq!(initial_window_renderer(None, Some(WindowRenderer::Glow), Some(WindowRenderer::Glow), false, "linux", all, true), Some(gl));
        // a remembered Vulkan renderer is not kept without a marker: it would be
        // tried first with no retry possible, so Linux starts with glow instead
        assert_eq!(initial_window_renderer(None, Some(vk), None, false, "linux", all, true), Some(WindowRenderer::Glow));
        assert_eq!(initial_window_renderer(None, None, None, true, "linux", all, true), Some(gl));
        assert_eq!(initial_window_renderer(Some(vk), None, None, false, "linux", all, true), Some(vk));
        assert_eq!(initial_window_renderer(None, None, None, false, "linux", all, false), Some(gl));
        // with a marker available the existing order is kept: remembered first, failed last
        assert_eq!(initial_window_renderer(None, Some(gl), None, true, "windows", all, true), Some(gl));
        assert_eq!(initial_window_renderer(None, Some(gl), Some(gl), true, "windows", all, true), Some(WindowRenderer::Wgpu(Backends::DX12)));
        assert_eq!(initial_window_renderer(None, None, Some(gl), true, "windows", all, true), Some(WindowRenderer::Wgpu(Backends::DX12)));
        // the marker-less order starts with glow when glow is available
        let order = window_renderer_order(None, None, None, "linux", all, true);
        assert_eq!(order.first(), Some(&WindowRenderer::Glow));
    }

    /// The empty-order fallback must not yield an empty backend set as a
    /// usable renderer: with GL not compiled in, Vulkan (the Linux fallback) is used when it is
    /// compiled, and with neither compiled the never-empty platform default (GL) is kept; with
    /// glow available it falls back to glow.
    #[test]
    fn empty_order_fallback_is_usable_when_gl_not_compiled() {
        let order = window_renderer_order(None, None, None, "linux", Backends::VULKAN, false);
        assert_eq!(order.first(), Some(&WindowRenderer::Wgpu(Backends::VULKAN)), "Vulkan is the usable fallback: {order:?}");
        let order = window_renderer_order(None, None, None, "linux", Backends::VULKAN, true);
        assert_eq!(order, [WindowRenderer::Glow, WindowRenderer::Wgpu(Backends::VULKAN)], "glow first, Vulkan the usable fallback: {order:?}");
        // Metal is not a Linux window backend, so it does not count as a
        // compiled fallback; the platform default (GL) is kept instead
        let order = window_renderer_order(None, None, None, "linux", Backends::METAL, false);
        assert_eq!(order.first(), Some(&WindowRenderer::Wgpu(Backends::GL)), "Metal is not a Linux fallback: {order:?}");
        let order = window_renderer_order(None, None, None, "linux", Backends::VULKAN | Backends::GL, false);
        assert_eq!(order.first(), Some(&WindowRenderer::Wgpu(Backends::GL)));
    }

    #[test]
    fn window_renderer_names_round_trip() {
        for n in ["dx12", "vulkan", "metal", "gl", "glow"] {
            assert_eq!(WindowRenderer::parse(n).map(WindowRenderer::name), Some(n));
        }
        assert_eq!(WindowRenderer::parse(" DX12 "), Some(WindowRenderer::Wgpu(Backends::DX12)));
        for n in ["auto", "off", "vulkan,gl", "", "bogus"] {
            assert_eq!(WindowRenderer::parse(n), None, "{n}");
        }
        assert_eq!(forced_window_renderer(Some("glow"), Some("dx12")), Some(WindowRenderer::Glow));
        assert_eq!(forced_window_renderer(Some("auto"), Some("vulkan")), Some(WindowRenderer::Wgpu(Backends::VULKAN)));
        assert_eq!(forced_window_renderer(None, None), None);
        // `glow` only concerns the window: compute keeps its default, without a warning
        assert_eq!(parse_backends("glow"), Some(BackendChoice::Auto));
    }

    /// The `--memory` glow case lives in the pure helpers, not in `forced_window_renderer`:
    /// `forced_window_renderer` only parses the environment names.
    #[test]
    fn memory_glow_case_is_in_the_pure_helpers() {
        let all = Backends::DX12 | Backends::VULKAN | Backends::GL | Backends::METAL;
        assert!(glow_without_marker(None, false, "linux", true));
        assert_eq!(initial_window_renderer(None, None, None, false, "linux", Backends::GL, true), Some(WindowRenderer::Glow));
        assert_eq!(forced_window_renderer(None, None), None);
        // Linux without a marker starts with glow unless an explicit backend or list is given
        assert_eq!(choose_non_windows_window_renderer(None, None, None, false, "linux", all, true), WindowRenderer::Glow);
        assert_eq!(choose_non_windows_window_renderer(Some("auto"), None, None, false, "linux", all, true), WindowRenderer::Glow);
        assert_eq!(choose_non_windows_window_renderer(Some("off"), None, None, false, "linux", all, true), WindowRenderer::Glow);
        // Linux with a marker starts with wgpu GL and falls back to glow after a failed start
        assert_eq!(choose_non_windows_window_renderer(None, None, None, true, "linux", all, true), WindowRenderer::Wgpu(Backends::GL));
        assert_eq!(
            choose_non_windows_window_renderer(None, None, Some(WindowRenderer::Wgpu(Backends::GL)), true, "linux", all, true),
            WindowRenderer::Glow
        );
        // Explicit backend lists and forced renderers bypass the no-marker glow override
        assert_eq!(
            choose_non_windows_window_renderer(Some("vulkan,gl"), None, None, false, "linux", all, true),
            WindowRenderer::Wgpu(Backends::VULKAN | Backends::GL)
        );
        assert_eq!(
            choose_non_windows_window_renderer(None, Some("vulkan,gl"), None, false, "linux", all, true),
            WindowRenderer::Wgpu(Backends::VULKAN | Backends::GL)
        );
        assert_eq!(choose_non_windows_window_renderer(Some("vulkan"), None, None, false, "linux", all, true), WindowRenderer::Wgpu(Backends::VULKAN));
        // Non-Linux control keeps its platform wgpu backends with or without a marker
        assert_eq!(
            choose_non_windows_window_renderer(None, None, None, false, "freebsd", all, true),
            WindowRenderer::Wgpu(default_window_backends("freebsd"))
        );
        assert_eq!(choose_non_windows_window_renderer(None, None, None, false, "macos", all, true), WindowRenderer::Wgpu(Backends::METAL));
    }

    #[test]
    fn overlapping_scopes_share_one_marker_until_the_last_ends() {
        let dir = std::env::temp_dir().join(format!("lc-gpu-scopes-{}", std::process::id()));
        let m = dir.join("gpu-init.marker");
        let _ = std::fs::remove_dir_all(&dir);
        // exclusive: a directory planted at this predictable name fails the test instead of receiving the marker
        std::fs::create_dir(&dir).unwrap();
        let active = Mutex::new(0);
        arm(&m, &active, "device creation");
        assert!(read_init_marker(&m).unwrap().contains("device creation"));
        // a second scope (a denoise network's kernels) keeps the first's text and the file
        arm(&m, &active, "denoise kernel compilation");
        assert!(read_init_marker(&m).unwrap().contains("device creation"));
        disarm(&m, &active);
        assert!(m.exists(), "the first scope is still running");
        disarm(&m, &active);
        assert!(!m.exists(), "the last scope removes it");
        // a stray extra disarm does not underflow or break the next scope
        disarm(&m, &active);
        arm(&m, &active, "kernel compilation");
        assert!(m.exists());
        disarm(&m, &active);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_panic_inside_the_scope_still_removes_the_marker() {
        let dir = std::env::temp_dir().join(format!("lc-gpu-panic-{}", std::process::id()));
        let m = dir.join("gpu-init.marker");
        let _ = std::fs::remove_dir_all(&dir);
        // exclusive: a directory planted at this predictable name fails the test instead of receiving the marker
        std::fs::create_dir(&dir).unwrap();
        let active = Mutex::new(0);
        let r = std::panic::catch_unwind(|| with_marker_on(Some(m.clone()), &active, "kernel compilation", || panic!("compile")));
        assert!(r.is_err());
        assert!(!m.exists(), "the process survived, so nothing is left to report");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_panicking_scope_keeps_other_active_work_marked() {
        let dir = std::env::temp_dir().join(format!("lc-gpu-overlap-panic-{}", std::process::id()));
        let m = dir.join("gpu-init.marker");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let active = Mutex::new(0);
        let observed = Mutex::new(0);
        with_marker_on(Some(m.clone()), &active, "device creation", || {
            let r = std::panic::catch_unwind(|| {
                with_marker_on(Some(m.clone()), &active, "kernel compilation", || {
                    *observed.lock().unwrap() = *active.lock().unwrap();
                    panic!("compile");
                })
            });
            assert!(r.is_err());
            assert_eq!(*observed.lock().unwrap(), 2);
            assert!(m.exists(), "other driver work is still active after the inner panic");
            assert_eq!(*active.lock().unwrap(), 1);
        });
        assert!(!m.exists(), "the last surviving scope removes the marker");
        assert_eq!(*active.lock().unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Older AMD cards (GCN to Polaris, `AMDRadeonX4000` on macOS) are told from Vega, Navi and other makers.
    #[test]
    fn older_amd_cards_are_told_from_newer_and_other_ones() {
        for old in [
            "AMD Radeon Pro 560",
            "AMD Radeon R9 M395",
            "AMD Radeon R7 240",
            "AMD Radeon HD 7970M",
            "AMD FirePro D500",
            "amd radeon pro 555x",
            "AMD Radeon Pro 450",
            "AMD Radeon Pro 580X",
            "AMD Radeon RX 480",
            "AMD Radeon RX 590",
            "AMD Radeon RX 550",
        ] {
            assert!(is_older_amd(old), "{old}");
        }
        for new in [
            "AMD Radeon Pro Vega 20",
            "AMD Radeon RX Vega 64",
            "AMD Radeon Pro 5300M",
            "AMD Radeon Pro 5500M",
            "AMD Radeon Pro 5700 XT",
            "AMD Radeon Pro W5700X",
            "AMD Radeon RX 5700",
            "AMD Radeon RX 6800",
            "AMD Radeon RX 600",
            "AMD Radeon 780M",
            "Intel(R) Iris(TM) Plus Graphics 655",
            "Apple M2 Pro",
            "NVIDIA GeForce GTX 560",
            "",
            "Radeon Pro",
        ] {
            assert!(!is_older_amd(new), "{new}");
        }
    }

    /// A scratch folder and marker path for a render-watch test.
    fn watch_marker(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("lc-gpu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let m = dir.join("gpu-init.marker");
        (dir, m)
    }

    /// Issue #5951: a render is marked from its start until one has succeeded (a fallback is no
    /// success); then a quick render touches no file and only a slow one is marked, until it ends.
    #[test]
    fn renders_are_marked_until_the_first_succeeds_then_only_when_slow() {
        static COUNT: Mutex<u32> = Mutex::new(0);
        static WATCH: RenderWatch = RenderWatch::new(&COUNT, std::time::Duration::from_millis(300));
        let (dir, m) = watch_marker("render-marker");
        // no marker path (tests, --memory, the CLI): nothing is written
        drop(WATCH.enter(None));
        assert!(!m.exists());
        {
            let _failed = WATCH.enter(Some(m.clone()));
            assert!(m.exists(), "the first render is marked from its start");
        }
        assert!(!m.exists(), "removed when it ends");
        {
            let _fell_back = WATCH.enter(Some(m.clone()));
            assert!(m.exists(), "a fallback was no first success: still marked");
        }
        {
            let mut ok = WATCH.enter(Some(m.clone()));
            assert!(m.exists());
            ok.succeeded();
        }
        assert!(!m.exists());
        {
            let _quick = WATCH.enter(Some(m.clone()));
            assert!(!m.exists(), "after a success a quick render writes nothing");
        }
        {
            let _slow = WATCH.enter(Some(m.clone()));
            let give_up = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !m.exists() && std::time::Instant::now() < give_up {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(m.exists(), "a render that runs long is marked");
        }
        assert!(!m.exists(), "removed when the slow render ends");
        assert_eq!(*COUNT.lock().unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
