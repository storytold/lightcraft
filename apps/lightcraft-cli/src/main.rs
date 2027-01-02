//! `lightcraft-cli`: headless LightCraft.
//!
//! ```text
//! lightcraft-cli run [--demo | --library DIR | --connect [ADDR]] [--import PATH]… CMD [key=value…]…
//! lightcraft-cli mcp [--headless] [--when-closed launch|headless|error] [--connect [ADDR]] [--demo] [--library DIR] [--command-tools] [--allow-trash-files] [FILES/FOLDERS…]
//! lightcraft-cli render <in> -o <out> [--set control=value]… [--settings FILE.json|FILE.lcpreset] [--preset ID] [--size N] [--quality Q]
//! lightcraft-cli snapshot [--library DIR | --demo] [--script FILE.jsonl] [-o OUT.png] [--size WxH] [--scale S] [FILES…]
//! lightcraft-cli merge hdr|panorama|hdr-panorama|hdr-batch [OPTIONS] FILES…
//! lightcraft-cli synth-merge hdr|panorama -o DIR
//! lightcraft-cli denoise-serve [--model ID] [--models DIR] [--listen ADDR] [--token-env VAR] [--run-on auto|gpu|cpu]
//! lightcraft-cli commands [--json]
//! lightcraft-cli controls [--json]
//! lightcraft-cli calibrate [--max N] [--out DIR] FOLDERS/FILES…
//! lightcraft-cli bench-cull FOLDER [--files K] [--n N] [--copy M] [--work DIR] [--json FILE]
//! ```
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod alloc_release;
mod bench_cull;

use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

use lightcraft_engine::Session;
use lightcraft_mcp::{Backend, DEFAULT_ADDR, Headless, Remote, Server, expand_paths, expand_startup_paths};
use serde_json::{Value, json};

const USAGE: &str = "\
lightcraft-cli — headless LightCraft (photo library + raw developer)

USAGE:
  lightcraft-cli run [OPTIONS] COMMAND [key=value | '{json}']… [COMMAND …]…
      Run one or more commands (ids from `commands`, or control-protocol methods such as
      engine.commands / ui.inspect / ui.screenshot) and print one JSON line per command:
      {\"command\", \"ok\", \"result\" | \"error\", \"ms\"}. A word without `=` starts the next
      command; values are JSON when they parse (1, true, [1,2], {…}), else strings. Exit status
      is non-zero when a command fails. Example:
        lightcraft-cli run --import ~/Photos/a.jpg develop.set control=light.exposure value=0.7 \\
            develop.auto app.export path=/tmp/a.jpg longEdge=1600
      Options:
        --demo            headless, the procedural demo library
        --library DIR     headless, open (or create) a LightCraft library; edits are saved
        --import PATH     headless, import a file or folder first (repeatable)
        --connect [ADDR]  drive the running app (`lightcraft --control 7980`; default 127.0.0.1:7980)
        --script FILE|-   also run JSON lines {\"command\": id, \"params\": {…}} (or {\"method\": …})
        --keep-going      continue after a failed command
  lightcraft-cli mcp [OPTIONS] [FILES/FOLDERS…]
      MCP server (JSON-RPC 2.0 over stdio). While the open LightCraft window accepts agents
      (Settings › AI Agents), each tool call goes to it (found by itself: no port or token to
      configure); otherwise, and with --headless, FILES, --demo or --library, to an
      in-process session without a window, with the given files imported. While LightCraft is
      closed, Settings › AI Agents › When LightCraft is closed decides. Options:
        --headless        always work without a window
        --when-closed launch|headless|error
                          while LightCraft is closed: open it, work without a window, or report an
                          error (overrides the setting)
        --connect [ADDR]  drive an app started with `lightcraft --control 7980` (default
                          127.0.0.1:7980)
        --demo            headless: start with the procedurally generated demo library
        --library DIR     headless: open (or create) a persistent LightCraft library; edits are saved
        --allow-trash-files   permit MCP Trash commands, including explicit erasure on disks without Trash
        --command-tools   also list one cmd_* tool per command (several hundred; by default commands run through command_run)
        --compact         accepted for old configs; it is now the default
  lightcraft-cli render <IN> -o <OUT> [OPTIONS]
      Develop one file and export it (.jpg, .png, .tif, .webp, .avif, .jxl, .psd or .dng by extension) with the
      same encoder as the app's Export dialog. Options:
        --set CONTROL=VALUE  set a develop slider, repeatable (e.g. --set light.exposure=0.5)
        --settings FILE      merge a partial develop-settings JSON file, or apply the one preset of a
                             .lcpreset (preset.export) or XMP preset
        --preset ID          apply a preset (see `commands`/presets.list)
        --size N             long edge in pixels (default: full size, cropped)
        --quality Q          JPEG/AVIF/JPEG XL quality 1..100 (default 92)
        --opt KEY=VALUE      any export option of `app.export` but a preset and those for the
                             file's name and place, repeatable (VALUE is JSON or a
                             string), e.g. --opt colorSpace=displayP3 --opt bitDepth=16
                             --opt percent=50 --opt shortEdge=1080 --opt ppi=300
                             --opt format=original (copy + XMP sidecar) --opt metadata=none
                             --opt addToPhotos=true --opt photosAlbum=NAME (macOS: then add
                             the file to Apple Photos, into that album)
  lightcraft-cli snapshot [OPTIONS] [FILES/FOLDERS…]
      Run the full app UI headlessly (no window, no GPU: CPU-rasterized egui) and write PNGs.
      Options:
        --demo            the procedural demo library (default unless --library or FILES)
        --library DIR     open (or create) a LightCraft library
        --script FILE|-   JSON-lines control-protocol requests (docs/control-protocol.md), one
                          per line: {\"method\": \"ui.set\", \"params\": {\"view\": \"detail\"}}.
                          Replies go to stdout. `ui.screenshot` without a path writes -o (then
                          OUT-2.png, OUT-3.png…); `ui.settle {timeoutMs?}` waits for renders and
                          the background checks of the library's files.
                          A failed request (\"ok\": false) does not stop the script, but the exit
                          status is non-zero when any request failed.
        -o, --output OUT  PNG path (a final screenshot is written here if the script took none)
        --size WxH        window size in points (default 1600x1000)
        --scale S         pixels per point (default 1)
  lightcraft-cli merge hdr|panorama|hdr-panorama|hdr-batch [OPTIONS] FILES…
      Photo Merge: writes <first>-HDR.dng / -Pano.dng / -HDR-Pano.dng next to the first file and
      prints the result as JSON. hdr-batch merges each bracket set among the files (photos taken
      less than a second apart at different exposures), e.g. a whole folder. Options:
        --deghost none|low|medium|high   --no-align   --bracket N (HDR panorama)
        --projection auto|spherical|cylindrical|perspective   --boundary-warp 0..100
        --auto-crop   --fill-edges   --no-auto-settings
        --max-megapixels N   (panorama, hdr-panorama) largest output size in megapixels
        --preview OUT.png   only render a ≤ 1024 px preview (nothing written next to the files)
  lightcraft-cli synth-merge hdr|panorama -o DIR
      Write synthetic merge inputs (procedural scene; bracketed DNGs or overlapping PNG views).
  lightcraft-cli denoise-serve [OPTIONS]
      Run AI Denoise tiles for LightCraft on other computers (LIGHTCRAFT_DENOISE_URL=<this host>:7990 and
      LIGHTCRAFT_DENOISE_TOKEN there; see docs/denoise.md). Serves the installed model selected in Settings,
      on this computer's graphics card when it can run it, else the CPU. Plain TCP: listen on a VPN/LAN
      address (e.g. the Tailscale IP) or firewall the port to it. Options:
        --model ID        an installed model other than the selected one
        --models DIR      the models folder (default: LIGHTCRAFT_DENOISE_MODELS, else this user's)
        --listen ADDR     address:port to listen on (default 127.0.0.1:7990)
        --token-env VAR   environment variable holding the shared token, ≥ 16 characters
                          (default LIGHTCRAFT_DENOISE_TOKEN)
        --run-on WHERE    auto (default), gpu or cpu
        --max-connections N   concurrent clients (default 8)
  lightcraft-cli commands [--json]   list every command id with its parameters
  lightcraft-cli controls [--json]   list every develop control id with its range
  lightcraft-cli calibrate [--max N] [--out DIR] FOLDERS/FILES…
      Fit a colour profile per camera model from raw files and their embedded camera JPEGs
      (Sony ARW and SR2, Nikon NEF and NRW, Fujifilm RAF, Canon CRW, CR2 and CR3, Panasonic and Leica RW2, RWL
      and RAW, Olympus ORF, Pentax PEF, Samsung SRW, Epson ERF, Minolta MRW): up to N files spread over the
      folders (default 300; 0 = all), pooled per model, written as <model>.json to DIR (default: the
      profiles folder LightCraft reads, <config>/camera-profiles, or $LIGHTCRAFT_CAMERA_PROFILES). Raws of
      a profiled model then take their colour from the profile and only their tone from their own JPEG.
  lightcraft-cli bench-cull FOLDER [--files K] [--n N] [--copy M] [--work DIR] [--json FILE]
      Time what culling a shoot costs on its own files: reading the folder (browse), the first
      screen of grid thumbnails, camera previews at loupe sizes and full size, a loupe render,
      rating, and importing N files in place (default 2000) and copying M (default 200). Libraries
      are made in a new folder under DIR (default: the temp folder); nothing is written next to the
      photos. --files K reads only the first K files by name (a sample of a slow network folder).
  lightcraft-cli --version | --help
";

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

/// Print the open library's warnings (an unlockable library, damaged settings files) on stderr:
/// stdout carries command results / MCP protocol messages only.
fn library_warnings(session: &mut Session, who: &str) {
    for w in session.take_library_warnings() {
        eprintln!("{who}: warning: {w}");
    }
}

/// Why the library cannot be opened and how several clients can share one owner.
fn library_error(dir: &str, e: lightcraft_engine::EngineError) -> String {
    match e {
        lightcraft_engine::EngineError::LibraryInUse(why) => format!(
            "{dir}: {why}\nUse only one headless `mcp --library` connection per library. To share it, close any headless owner, open the library in the desktop app with `--control PORT` and use `lightcraft-cli mcp --connect 127.0.0.1:PORT` for each client."
        ),
        e @ lightcraft_engine::EngineError::LightroomCatalog { .. } => format!(
            "{e}\nOpen a LightCraft library with `--library DIR` (an empty folder makes a new one) and run `library.importLightroom` with the catalog's path."
        ),
        e => format!("{dir}: {e}"),
    }
}

/// The desktop GUI's Launcher protocol is not a headless option: a CLI invoked with it (a shell
/// completing `lightcraft` to `lightcraft-cli`, say) must say so rather than import the profile path
/// as a folder. Checked before the arguments are otherwise read.
fn launch_profile_refusal(args: impl Iterator<Item = String>) -> Option<String> {
    for arg in args {
        // (`--` ends the options: a file after it may be named like one of these.)
        if arg == "--" {
            break;
        }
        if arg == "--launch-profile" || arg == "--profile-root" || arg.starts_with("--launch-profile=") || arg.starts_with("--profile-root=") {
            return Some(format!("lightcraft-cli: `{arg}` belongs to the LightCraft desktop app, not the headless CLI"));
        }
    }
    None
}

fn main() -> ExitCode {
    if let Some(refusal) = launch_profile_refusal(std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned())) {
        eprintln!("{refusal}");
        return ExitCode::from(2);
    }
    // `--features dhat-heap`: count allocations; the profile is written when `_heap` drops
    // (LIGHTCRAFT_DHAT_FILE, default dhat-heap.json).
    #[cfg(feature = "dhat-heap")]
    let _heap = {
        let file = std::env::var("LIGHTCRAFT_DHAT_FILE").unwrap_or_else(|_| "dhat-heap.json".into());
        lightcraft_engine::memory::set_heap_stats(|| {
            let s = dhat::HeapStats::get();
            lightcraft_engine::memory::HeapUsage { current: s.curr_bytes as u64, peak: s.max_bytes as u64 }
        });
        dhat::Profiler::builder().file_name(file).build()
    };
    alloc_release::install();
    // Warnings (a GPU render redone on the CPU, an unknown backend name) on stderr; LIGHTCRAFT_LOG
    // or RUST_LOG picks another level (#168).
    lightcraft_engine::logging::install("lightcraft-cli");
    let mut args: Vec<String> = Vec::new();
    for (index, arg) in std::env::args_os().skip(1).enumerate() {
        match arg.into_string() {
            Ok(arg) => args.push(arg),
            Err(_) => {
                eprintln!("lightcraft-cli: argument {} is not valid Unicode", index + 1);
                return ExitCode::FAILURE;
            }
        }
    }
    let r = match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("mcp") => mcp(&args[1..]),
        Some("render") => render(&args[1..]),
        Some("snapshot") => snapshot(&args[1..]),
        Some("commands") => commands(&args[1..]),
        Some("merge") => merge(&args[1..]),
        Some("synth-merge") => synth_merge(&args[1..]),
        Some("controls") => controls(&args[1..]),
        Some("denoise-serve") => denoise_serve(&args[1..]),
        Some("calibrate") => calibrate(&args[1..]),
        Some("bench-cull") => bench_cull::run(&args[1..]),
        Some("--version" | "-V" | "version") => {
            println!("lightcraft-cli {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h" | "help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown subcommand `{other}`\n\n{USAGE}")),
    };
    // No GPU work starts from here on, and what is still inside the driver (on Windows, a DX12
    // adapter lookup that outlived its deadline and went on on the CPU) gets a short, bounded
    // time to leave before the process ends (#620, #6489). It can't be given up on, so past the
    // wait the process ends anyway, as the desktop app does.
    lightcraft_engine::gpu::begin_shutdown();
    if !lightcraft_engine::gpu::wait_idle(GPU_EXIT_WAIT) {
        eprintln!("lightcraft-cli: GPU work is still inside the driver after {}s; exiting anyway", GPU_EXIT_WAIT.as_secs());
    }
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lightcraft-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Start rayon's global pool, so its threads show as `lc-rayon-N` in a thread dump (#3071). Each
/// subcommand that works on photos calls this once its arguments are read and before anything uses
/// rayon. Work a running app does (`--connect`), `commands` and `controls` need no pool here, so they
/// go on where the pool's threads can't start.
fn start_pool() -> Result<(), String> {
    lightcraft_engine::threads::start_global_pool().map_err(|e| format!("could not start: {e}"))
}

/// How long the CLI waits for GPU work still in the driver before it ends (the desktop app's
/// quit waits the same).
const GPU_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `calibrate` can learn from the file by its name: a raw whose colour is fitted to its own camera JPEG
/// ([`lightcraft_catalog::relative_wb_format`]). Other makers use `.raw` too, so such a file has to start as Panasonic's do.
fn calibrates(path: &Path) -> bool {
    let starts_as_rw2 = || {
        let mut head = [0; 4];
        path.is_file() && std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == *b"IIU\0"
    };
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| lightcraft_catalog::relative_wb_format(e) && (!e.eq_ignore_ascii_case("raw") || starts_as_rw2()))
}

/// Raw files below `path` (or `path` itself) that `calibrate` can learn from, skipping hidden and NAS metadata folders.
///
/// Folders go through the engine's bounded walk ([`lightcraft_engine::walk::files_in`]): it enters
/// a folder reached through a link once at most and stops at a depth and an entry budget. A
/// folder of links pointing back at their parents made the old recursive walk re-read the same
/// folders exponentially often before its depth limit cut it off (CWE-400).
fn raw_files(path: &Path, out: &mut Vec<std::path::PathBuf>) {
    if path.is_file() {
        if calibrates(path) {
            out.push(path.to_path_buf());
        }
        return;
    }
    // (hidden entries are left out by the walk; `@eaDir` and other NAS metadata folders and files
    // here, folders before they are listed so their entries do not use up the walk's budget)
    let nas_metadata = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('@'));
    let walked = lightcraft_engine::walk::files_in_entering(
        path,
        None,
        lightcraft_engine::walk::Limits::default(),
        |p| calibrates(p) && !nas_metadata(p) && p.is_file(),
        |p| !nas_metadata(p),
    );
    if walked.truncated {
        eprintln!("calibrate: {} has more folders or entries than a walk looks at; the rest is left out", path.display());
    }
    out.extend(walked.files);
}

fn calibrate(args: &[String]) -> Result<(), String> {
    let mut max = 300usize;
    let mut out: Option<std::path::PathBuf> = None;
    let mut inputs = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--max" => max = take_value(args, &mut i, "--max")?.parse().map_err(|_| "--max needs a number".to_string())?,
            "--out" => out = Some(take_value(args, &mut i, "--out")?.into()),
            a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
            f => inputs.push(f.to_string()),
        }
        i += 1;
    }
    if inputs.is_empty() {
        return Err("calibrate needs folders or raw files".into());
    }
    start_pool()?;
    let mut files = Vec::new();
    for input in &inputs {
        raw_files(Path::new(input), &mut files);
    }
    files.sort();
    files.dedup();
    let found = files.len();
    if max > 0 && files.len() > max {
        // spread over all folders (dates, scenes) rather than the first N
        files = (0..max).filter_map(|k| files.get(k * found / max).cloned()).collect();
    }
    eprintln!("calibrate: {} of {found} raw files", files.len());
    let dir = out.or_else(lightcraft_engine::camera_profiles::dir).ok_or("no profiles folder: pass --out DIR")?;
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 6);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let pools: Vec<lightcraft_engine::camera_profiles::Pool> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut pool = lightcraft_engine::camera_profiles::Pool::default();
                    while let Some(path) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let result = std::fs::read(path).map_err(|e| e.to_string()).and_then(|bytes| pool.add(&bytes));
                        let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        match result {
                            Ok(Some(added)) if added.colour => eprintln!("[{n}/{}] {} ({})", files.len(), path.display(), added.model),
                            Ok(Some(added)) => {
                                eprintln!("[{n}/{}] {} ({}, tone only: too dark or colourless)", files.len(), path.display(), added.model)
                            }
                            Ok(None) => eprintln!("[{n}/{}] {}: skipped (no usable or a black-and-white camera JPEG)", files.len(), path.display()),
                            Err(e) => eprintln!("[{n}/{}] {}: {e}", files.len(), path.display()),
                        }
                    }
                    pool
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut pool = lightcraft_engine::camera_profiles::Pool::default();
    for p in pools {
        pool.merge(p);
    }
    let mut written = 0;
    for result in pool.fit(5) {
        match result {
            Ok(profile) => {
                let path = lightcraft_engine::camera_profiles::save(&profile, &dir)?;
                println!(
                    "{}: {} photos, {} colour pairs, hue/saturation table {}, tone curve {} → {}",
                    profile.model,
                    profile.files,
                    profile.samples,
                    profile.hue_sat.is_some(),
                    profile.tone.is_some(),
                    path.display()
                );
                written += 1;
            }
            Err(e) => eprintln!("calibrate: {e}"),
        }
    }
    for (model, n) in pool.files() {
        if n < 5 {
            eprintln!("calibrate: {model}: only {n} usable photo(s), at least 5 needed");
        }
    }
    if written == 0 {
        return Err("no profile written".into());
    }
    Ok(())
}

fn optional_address(args: &[String], i: &mut usize) -> String {
    let Some(value) = args.get(*i + 1) else { return DEFAULT_ADDR.to_string() };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let address = if digits(value) {
        format!("127.0.0.1:{value}")
    } else if !value.contains(['=', '/', '\\']) && value.rsplit_once(':').is_some_and(|(host, port)| !host.is_empty() && digits(port)) {
        value.clone()
    } else {
        return DEFAULT_ADDR.to_string();
    };
    *i += 1;
    address
}

fn mcp(args: &[String]) -> Result<(), String> {
    let mut connect: Option<String> = None;
    let mut headless = false;
    let mut when_closed: Option<lightcraft_mcp::live::WhenAppClosed> = None;
    let mut demo = false;
    let mut library: Option<String> = None;
    let mut command_tools = false;
    let mut allow_trash = false;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--connect" => connect = Some(optional_address(args, &mut i)),
            a if a.starts_with("--connect=") => connect = Some(a["--connect=".len()..].to_string()),
            "--headless" => {
                connect = None;
                headless = true;
            }
            "--when-closed" => {
                let name = take_value(args, &mut i, "--when-closed")?;
                when_closed = Some(
                    lightcraft_mcp::live::WhenAppClosed::parse(name)
                        .ok_or_else(|| format!("--when-closed takes launch, headless or error, not `{name}`"))?,
                );
            }
            "--demo" => demo = true,
            "--command-tools" => command_tools = true,
            "--allow-trash-files" => allow_trash = true,
            "--compact" => command_tools = false,
            "--library" => library = Some(take_value(args, &mut i, "--library")?.to_string()),
            a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    // A session with files or a library of its own works without a window, as --headless does.
    let headless = headless || !files.is_empty() || demo || library.is_some();
    let live = connect.is_none() && !headless && lightcraft_mcp::live::mcp_flag();
    // the open window is found through the settings folder; without one, work without a window as before
    let live_dir = if live { lightcraft_engine::config::config_dir() } else { None };
    if live && live_dir.is_none() {
        eprintln!("lightcraft-cli mcp: no settings folder (no home folder, or LIGHTCRAFT_CONFIG_DIR is empty), so not looking for the open window");
    }
    let live = live_dir.is_some();
    if when_closed.is_some() && !live {
        return Err("--when-closed decides what happens while LightCraft is closed; this session works without a window (--headless, FILES, --demo, --library, --connect, no AI-MCP flag or no settings folder)".into());
    }
    // what went wrong reading the startup folders, for the client as well as stderr
    let mut startup_warnings = Vec::new();
    let backend: Box<dyn Backend> = match (connect, live_dir) {
        (Some(addr), _) => {
            if !files.is_empty() || demo || library.is_some() {
                return Err("FILES, --demo and --library apply to headless mode only (import through the `import` tool instead)".into());
            }
            match Remote::connect(&addr) {
                Ok(r) => {
                    eprintln!("lightcraft-cli mcp: connected to LightCraft at {addr}");
                    Box::new(r)
                }
                Err(e) => {
                    eprintln!("lightcraft-cli mcp: LightCraft is not reachable at {addr} yet ({e}); will retry on each call");
                    Box::new(Remote::lazy(&addr))
                }
            }
        }
        (None, Some(dir)) => {
            use lightcraft_mcp::live;
            let mut config = live::LiveConfig::new(
                dir,
                Box::new(|| {
                    start_pool()?;
                    Ok(Headless::default())
                }),
            );
            config.when_closed = when_closed;
            config.launch = std::env::current_exe().ok().and_then(|exe| live::launcher(&exe));
            Box::new(live::Live::new(config))
        }
        (None, None) => {
            let (paths, warnings) = expand_startup_paths(&files).inspect_err(|message| Server::reject_stdio(message))?;
            start_pool().inspect_err(|message| Server::reject_stdio(message))?;
            let mut h = match &library {
                Some(dir) => {
                    let mut h = Headless::default();
                    let r = h.session.open_library(dir, demo).map_err(|e| {
                        let message = library_error(dir, e);
                        // Clients may show only the protocol reply, never stderr (#579).
                        Server::reject_stdio(&message);
                        message
                    })?;
                    eprintln!("lightcraft-cli mcp: opened library {dir} ({r:?})");
                    library_warnings(&mut h.session, "lightcraft-cli mcp");
                    h
                }
                None if demo => Headless::demo(),
                None => Headless::default(),
            };
            for warning in &warnings {
                eprintln!("lightcraft-cli mcp: warning: {warning}");
            }
            startup_warnings = warnings;
            if !files.is_empty() {
                // A folder with no photos yet still serves (photos come later through `import`);
                // `library.import` refuses an empty list, which would end the server before it starts.
                if paths.is_empty() {
                    eprintln!("lightcraft-cli mcp: no photos found in {}; nothing imported", files.join(", "));
                } else {
                    let r = h.session.execute("library.import", &json!({"paths": paths})).map_err(|e| e.to_string())?;
                    eprintln!("lightcraft-cli mcp: imported {} photo(s)", r["imported"].as_array().map_or(0, Vec::len));
                }
            }
            Box::new(h)
        }
    };
    eprintln!("lightcraft-cli mcp: serving MCP on stdio ({})", backend.describe());
    let mut server = Server::new(backend).with_command_tools(command_tools).with_trash_files(allow_trash).with_startup_warnings(startup_warnings);
    server.serve_stdio(std::io::stdout()).map_err(|e| e.to_string())
}

fn merge(args: &[String]) -> Result<(), String> {
    let cmd = match args.first().map(String::as_str) {
        Some("hdr") => "merge.hdr",
        Some("panorama" | "pano") => "merge.panorama",
        Some("hdr-panorama") => "merge.hdrPanorama",
        Some("hdr-batch") => "merge.hdrBatch",
        _ => return Err("merge: expected hdr, panorama, hdr-panorama or hdr-batch".into()),
    };
    let mut p = serde_json::Map::new();
    let mut files = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--deghost" => {
                p.insert("deghost".into(), json!(take_value(args, &mut i, "--deghost")?));
            }
            "--no-align" => {
                p.insert("align".into(), json!(false));
            }
            "--bracket" => {
                p.insert("bracket".into(), json!(take_value(args, &mut i, "--bracket")?.parse::<u64>().map_err(|e| e.to_string())?));
            }
            "--projection" => {
                p.insert("projection".into(), json!(take_value(args, &mut i, "--projection")?));
            }
            "--boundary-warp" => {
                p.insert("boundaryWarp".into(), json!(take_value(args, &mut i, "--boundary-warp")?.parse::<f64>().map_err(|e| e.to_string())?));
            }
            "--max-megapixels" => {
                p.insert("maxMegapixels".into(), json!(take_value(args, &mut i, "--max-megapixels")?.parse::<f64>().map_err(|e| e.to_string())?));
            }
            "--auto-crop" => {
                p.insert("autoCrop".into(), json!(true));
            }
            "--fill-edges" => {
                p.insert("fillEdges".into(), json!(true));
            }
            "--no-auto-settings" => {
                p.insert("autoSettings".into(), json!(false));
            }
            "--preview" => {
                p.insert("preview".into(), json!(true));
                p.insert("previewPath".into(), json!(take_value(args, &mut i, "--preview")?));
                p.insert("showOverlay".into(), json!(true));
            }
            a if a.starts_with("--") => return Err(format!("unknown option `{a}`")),
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    start_pool()?;
    let mut s = file_session();
    let paths = expand_paths(&files);
    let r = s.execute("library.import", &json!({"paths": paths})).map_err(|e| e.to_string())?;
    // A merge of the frames that did import would be a different picture. A batch is left to go
    // on with the files it could read.
    if cmd != "merge.hdrBatch"
        && let Some(failed) = r["failed"].as_array().filter(|failed| !failed.is_empty())
    {
        return Err(format!("merge: could not read {} file(s): {}; nothing was merged", failed.len(), json!(failed)));
    }
    let mut ids: Vec<u64> = r["imported"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    // keep the command line's order
    ids.sort_by_key(|id| {
        paths.iter().position(|f| {
            s.catalog
                .photo(lightcraft_engine::catalog::PhotoId(*id))
                .is_some_and(|ph| matches!(&ph.source, lightcraft_engine::catalog::Source::File { path } if path == f))
        })
    });
    p.insert("ids".into(), json!(ids));
    let t0 = std::time::Instant::now();
    let mut out = s.execute(cmd, &Value::Object(p)).map_err(|e| e.to_string())?;
    out["seconds"] = json!(t0.elapsed().as_secs_f64());
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    Ok(())
}

fn synth_merge(args: &[String]) -> Result<(), String> {
    let kind = args.first().map(String::as_str).unwrap_or("");
    let mut dir = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--output" => dir = Some(take_value(args, &mut i, "-o")?.to_string()),
            a => return Err(format!("unknown option `{a}`")),
        }
        i += 1;
    }
    let dir = dir.ok_or("synth-merge needs -o DIR")?;
    start_pool()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut written = Vec::new();
    match kind {
        "hdr" => {
            for (k, b) in lightcraft_merge::synth::bracket_dngs(1800, 1200, &[-2.0, 0.0, 2.0]).map_err(|e| e.to_string())?.into_iter().enumerate() {
                let p = Path::new(&dir).join(format!("bracket-{k}.dng"));
                std::fs::write(&p, b).map_err(|e| e.to_string())?;
                written.push(p);
            }
        }
        "panorama" | "pano" => {
            for (k, v) in lightcraft_merge::synth::pano_views(1200, 900, 1000.0, &[-50.0, -25.0, 0.0, 25.0, 50.0])
                .map_err(|e| e.to_string())?
                .into_iter()
                .enumerate()
            {
                let p = Path::new(&dir).join(format!("view-{k}.png"));
                let img = v.to_srgb8();
                let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default())
                    .map_err(|e| e.to_string())?;
                std::fs::write(&p, png).map_err(|e| e.to_string())?;
                written.push(p);
            }
        }
        _ => return Err("synth-merge: expected hdr or panorama".into()),
    }
    for p in written {
        println!("{}", p.display());
    }
    Ok(())
}

/// One step of `lightcraft-cli run`: a command id (or control-protocol method) and its params.
#[derive(Debug, PartialEq)]
struct Step {
    id: String,
    params: Value,
}

/// Parse `CMD [key=value | {json}]… CMD …` into steps. A token without `=` that doesn't start
/// with `{` begins a new command; values are JSON when they parse, else strings.
fn parse_steps(tokens: &[String]) -> Result<Vec<Step>, String> {
    let mut steps: Vec<Step> = Vec::new();
    for t in tokens {
        if t.starts_with('{') {
            let v: Value = serde_json::from_str(t).map_err(|e| format!("bad JSON params `{t}`: {e}"))?;
            let step = steps.last_mut().ok_or_else(|| format!("params `{t}` before any command"))?;
            match (step.params.as_object_mut(), v) {
                (Some(o), Value::Object(m)) => o.extend(m),
                _ => return Err(format!("params `{t}` must be a JSON object")),
            }
        } else if let Some((k, v)) = t.split_once('=') {
            let step = steps.last_mut().ok_or_else(|| format!("param `{t}` before any command"))?;
            let v = serde_json::from_str(v).unwrap_or_else(|_| json!(v));
            step.params[k.trim()] = v;
        } else {
            steps.push(Step { id: t.clone(), params: json!({}) });
        }
    }
    Ok(steps)
}

/// Run one step: control-protocol methods (`ui.*`, `engine.*`) directly, everything else as a
/// command through `engine.execute`.
fn run_step(b: &mut dyn Backend, s: &Step) -> Result<Value, String> {
    let direct = s.id.starts_with("ui.") || s.id.starts_with("engine.") || s.id == "app.quit";
    if direct { b.call(&s.id, s.params.clone()) } else { b.call("engine.execute", json!({"command": s.id, "params": s.params})) }
}

fn read_script(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| e.to_string())?;
        Ok(s)
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
    }
}

fn script_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.trim_start_matches('\u{feff}').lines().enumerate().filter_map(|(n, line)| {
        let line = line.trim();
        (!line.is_empty() && !line.starts_with('#') && !line.starts_with("//")).then_some((n, line))
    })
}

fn run(args: &[String]) -> Result<(), String> {
    let mut connect: Option<String> = None;
    let mut demo = false;
    let mut library: Option<String> = None;
    let mut imports = Vec::new();
    let mut script: Option<String> = None;
    let mut keep_going = false;
    let mut i = 0;
    while i < args.len() && args[i].starts_with("--") {
        match args[i].as_str() {
            "--" => {
                i += 1;
                break;
            }
            "--connect" => connect = Some(optional_address(args, &mut i)),
            a if a.starts_with("--connect=") => connect = Some(a["--connect=".len()..].to_string()),
            "--demo" => demo = true,
            "--library" => library = Some(take_value(args, &mut i, "--library")?.to_string()),
            "--import" => imports.push(take_value(args, &mut i, "--import")?.to_string()),
            "--script" => script = Some(take_value(args, &mut i, "--script")?.to_string()),
            "--keep-going" => keep_going = true,
            a => return Err(format!("unknown option `{a}`")),
        }
        i += 1;
    }
    let mut steps = parse_steps(&args[i..])?;
    if let Some(path) = &script {
        let text = read_script(path)?;
        for (n, line) in script_lines(&text) {
            let v: Value = serde_json::from_str(line).map_err(|e| format!("{path}:{}: {e}", n + 1))?;
            // `{"command": id, "params": …}` or a control request `{"method": m, "params": …}`
            let id = v
                .get("command")
                .or(v.get("method"))
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{path}:{}: needs `command` or `method`", n + 1))?;
            let params = match v.get("params") {
                None | Some(Value::Null) => json!({}),
                Some(Value::Object(params)) => Value::Object(params.clone()),
                Some(_) => return Err(format!("{path}:{}: `params` must be a JSON object", n + 1)),
            };
            steps.push(Step { id: id.to_string(), params });
        }
    }
    if steps.is_empty() {
        return Err("run: no command given (see `lightcraft-cli commands`)".into());
    }
    let mut backend: Box<dyn Backend> =
        match connect {
            Some(addr) => {
                if demo || library.is_some() || !imports.is_empty() {
                    return Err("--demo, --library and --import apply to headless mode only".into());
                }
                Box::new(Remote::connect(&addr).map_err(|e| {
                    format!("LightCraft is not reachable at {addr} ({e}); start it with `lightcraft --control {}`", connect_port(&addr))
                })?)
            }
            None => {
                start_pool()?;
                let mut h = match &library {
                    Some(dir) => {
                        let mut h = Headless::default();
                        h.session.open_library(dir, demo).map_err(|e| library_error(dir, e))?;
                        library_warnings(&mut h.session, "lightcraft-cli");
                        h
                    }
                    None if demo => Headless::demo(),
                    None => Headless::default(),
                };
                if !imports.is_empty() {
                    import_and_select(&mut h.session, &imports)?;
                }
                Box::new(h)
            }
        };
    let mut out = std::io::stdout().lock();
    let mut failed = 0;
    for s in &steps {
        let t = std::time::Instant::now();
        let line = match run_step(backend.as_mut(), s) {
            Ok(r) => {
                // the result is told, and the run still fails: see `result_failed` for what counts
                if lightcraft_mcp::result_failed(&r) {
                    failed += 1;
                }
                json!({"command": s.id, "ok": true, "result": r, "ms": (t.elapsed().as_secs_f64() * 1e4).round() / 10.0})
            }
            Err(e) => {
                failed += 1;
                json!({"command": s.id, "ok": false, "error": e})
            }
        };
        writeln!(out, "{line}").map_err(|e| e.to_string())?;
        if failed > 0 && !keep_going {
            break;
        }
    }
    drop(backend); // a library session is flushed here
    if failed > 0 { Err(format!("{failed} command(s) failed")) } else { Ok(()) }
}

fn import_and_select(session: &mut Session, imports: &[String]) -> Result<(), String> {
    let selection = session.selection.clone();
    let paths = expand_paths(imports);
    let result = (|| {
        let r = session.execute("library.import", &json!({"paths": paths})).map_err(|e| format!("import failed: {e}; no commands were run"))?;
        let ids = import_targets(&r)?;
        let first = ids.first().cloned().ok_or("import found no photos to select; no commands were run")?;
        session.execute("library.select", &json!({"ids": ids, "active": first})).map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })();
    if result.is_err() {
        session.selection = selection;
    }
    result
}

fn import_targets(report: &Value) -> Result<Vec<Value>, String> {
    if let Some(failed) = report["failed"].as_array().filter(|failed| !failed.is_empty()) {
        return Err(format!("import failed for {} item(s): {}; no commands were run", failed.len(), json!(failed)));
    }
    let mut ids: Vec<Value> = report["imported"].as_array().cloned().unwrap_or_default();
    ids.extend(report["duplicates"].as_array().into_iter().flatten().filter_map(|d| d.get("existing").filter(|v| v.is_u64()).cloned()));
    ids.extend(report["restored"].as_array().into_iter().flatten().filter(|id| id.is_u64()).cloned());
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| id.as_u64().is_none_or(|id| seen.insert(id)));
    if ids.is_empty() { Err("import found no photos to select; no commands were run".into()) } else { Ok(ids) }
}

fn take_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i).map(String::as_str).ok_or_else(|| format!("{flag} needs a value"))
}

/// The port an `--connect` address names, for the recovery hint. The whole address when it has
/// no port, so a hint is never built from a guess.
fn connect_port(addr: &str) -> &str {
    addr.rsplit_once(':').map_or(addr, |(_, port)| port)
}

/// What `render --settings FILE` applies: a partial develop-settings object, or the one preset of
/// a preset file (`.lcpreset` from `preset.export`, XMP), applied as the app applies it. Merging a
/// `.lcpreset` as settings dropped its wrapper and applied nothing (#1730).
enum SettingsFile {
    Partial(Value),
    Preset(lightcraft_engine::develop::Preset),
}

fn read_settings(p: &str) -> Result<SettingsFile, String> {
    use lightcraft_engine::presets::{LCPRESET_EXT, parse_preset_file};
    let bytes = std::fs::read(p).map_err(|e| format!("{p}: {e}"))?;
    let ext = Path::new(p).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let json = serde_json::from_slice::<Value>(&bytes);
    // a settings object never has a top-level `presets` or `settings` key; a preset file always does
    let preset_file =
        ext == LCPRESET_EXT || ext == "xmp" || json.as_ref().is_ok_and(|v| v.is_array() || v.get("presets").is_some() || v.get("settings").is_some());
    if preset_file {
        let mut list = parse_preset_file(p, &bytes).map_err(|e| format!("{p}: {e}"))?;
        return match (list.pop(), list.len()) {
            (Some(preset), 0) => Ok(SettingsFile::Preset(preset)),
            (None, _) => Err(format!("{p}: no presets in this file")),
            (Some(_), n) => Err(format!("{p}: {} presets in this file; --settings applies one, export it on its own", n + 1)),
        };
    }
    match json.map_err(|e| format!("{p}: {e}"))? {
        v @ Value::Object(_) => Ok(SettingsFile::Partial(v)),
        _ => Err(format!("{p}: not a develop-settings object or a preset file")),
    }
}

/// The session `render` and `merge` develop files in: with the lens database the desktop app downloaded, when it is
/// there (never fetched from here: scripts and tests stay offline).
fn file_session() -> Session {
    let mut s = Session::new().with_fs().with_default_denoise_models().with_system_clock().with_default_lens_database();
    s.load_immich();
    s
}

/// A private folder in the system's temporary folder, removed with what it holds when dropped.
struct ScratchDir(std::path::PathBuf);

impl ScratchDir {
    fn new(temp: &Path) -> Result<Self, String> {
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        // a name that is taken is never used: the folder is a new one, so it holds only what this run writes
        for n in 0..1000 {
            let dir = temp.join(format!("lightcraft-render-{}-{n}", std::process::id()));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("can't make a temporary folder in {}: {e}", temp.display())),
            }
        }
        Err(format!("can't make a temporary folder in {}: every name is taken", temp.display()))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            eprintln!("lightcraft-cli: can't remove the temporary folder {}: {e}", self.0.display());
        }
    }
}

/// Exports photo `id` for `render`, which has no library: AI Denoise writes the cleaned picture to a file first, in a folder
/// of this run's own in `temp`. The folder is gone when this returns, so an output written afterwards is never in it,
/// whatever its path. Also says whether a wanted AI Denoise was left out because it can't take the photo.
fn export_without_library(
    s: &mut Session,
    id: lightcraft_engine::catalog::PhotoId,
    o: &lightcraft_engine::export::ExportOptions,
    temp: &Path,
) -> Result<(lightcraft_engine::export::Exported, bool), String> {
    let denoises = s.catalog.photo(id).is_some_and(|p| p.develop.denoise_amount() > 0.0) && o.format.is_rendered();
    // a photo that isn't a raw is never denoised, so it needs no folder
    let can_denoise = s.denoise_photo_state(id) != lightcraft_engine::denoise::PhotoState::NotApplicable;
    let scratch = (denoises && can_denoise).then(|| ScratchDir::new(temp)).transpose()?;
    if let Some(dir) = &scratch {
        s.set_denoise_scratch_dir(dir.0.clone())?;
    }
    let e = lightcraft_engine::export::export_photo(s, id, o, 1)?;
    // a photo the denoiser can't take is developed without it: it got no folder, or left it empty
    let left_out = denoises && scratch.as_ref().is_none_or(|d| std::fs::read_dir(&d.0).is_ok_and(|mut files| files.next().is_none()));
    Ok((e, left_out))
}

/// The export options that say where files go and what they are called: `render` has its `-o` for that.
const NAMING_PARAMS: &[&str] = &["naming", "startNumber", "destinationMode", "subfolder", "conflict"];

fn render(args: &[String]) -> Result<(), String> {
    let started = std::time::Instant::now();
    let mut input = None;
    let mut output = None;
    let mut values = serde_json::Map::new();
    let mut settings = None;
    let mut preset = None;
    let mut size: Option<u64> = None;
    let mut quality = 92u8;
    let mut opts = serde_json::Map::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--output" => output = Some(take_value(args, &mut i, "-o")?.to_string()),
            "--set" => {
                let kv = take_value(args, &mut i, "--set")?;
                let (k, v) = kv.split_once('=').ok_or_else(|| format!("--set expects control=value, got `{kv}`"))?;
                // `inf` / `NaN` parse as f64 but become JSON null, which the control would silently ignore.
                let v: f64 =
                    v.trim().parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| format!("--set {k}: `{v}` is not a finite number"))?;
                values.insert(k.trim().to_string(), json!(v));
            }
            "--settings" => settings = Some(read_settings(take_value(args, &mut i, "--settings")?)?),
            "--preset" => preset = Some(take_value(args, &mut i, "--preset")?.to_string()),
            "--size" => size = Some(take_value(args, &mut i, "--size")?.parse().map_err(|_| "--size expects a number")?),
            "--quality" => quality = take_value(args, &mut i, "--quality")?.parse().map_err(|_| "--quality expects 1..100")?,
            "--opt" => {
                let kv = take_value(args, &mut i, "--opt")?;
                let (k, v) = kv.split_once('=').ok_or_else(|| format!("--opt expects key=value, got `{kv}`"))?;
                let k = k.trim();
                if lightcraft_engine::export::TARGET_PARAMS.contains(&k) || NAMING_PARAMS.contains(&k) {
                    let command = if k == "background" { "run --connect" } else { "run" };
                    return Err(format!(
                        "--opt {k}: render writes one file, the one -o names, and can't use `{k}` (use `{command}` with app.export)"
                    ));
                }
                opts.insert(k.to_string(), serde_json::from_str(v).unwrap_or_else(|_| json!(v)));
            }
            a if a.starts_with('-') => return Err(format!("unknown option `{a}`")),
            f if input.is_none() => input = Some(f.to_string()),
            f => return Err(format!("unexpected argument `{f}`")),
        }
        i += 1;
    }
    let input = input.ok_or("render: missing input file")?;
    let output = output.ok_or("render: missing -o OUTPUT")?;
    if Path::new(&input).is_dir() {
        return Err(format!("render: `{input}` is a folder; render takes one photo file (to export several, use `run` with app.export)"));
    }
    start_pool()?;
    let mut s = file_session();
    let abs = expand_paths(std::slice::from_ref(&input));
    let r = s.execute("library.import", &json!({"paths": abs})).map_err(|e| e.to_string())?;
    let id = r["imported"][0].as_u64().ok_or_else(|| format!("{input}: not a readable photo"))?;
    let run = |s: &mut Session, cmd: &str, p: Value| s.execute(cmd, &p).map(|_| ()).map_err(|e| e.to_string());
    run(&mut s, "library.select", json!({"ids": [id], "active": id}))?;
    if let Some(p) = preset {
        run(&mut s, "preset.apply", json!({"id": p}))?;
    }
    match settings {
        Some(SettingsFile::Partial(st)) => run(&mut s, "develop.merge", json!({"settings": st}))?,
        Some(SettingsFile::Preset(mut p)) => {
            p.id = "cli.settings".into();
            s.presets.push(p);
            run(&mut s, "preset.apply", json!({"id": "cli.settings"}))?;
        }
        None => {}
    }
    if !values.is_empty() {
        run(&mut s, "develop.set", json!({"values": values}))?;
    }
    use lightcraft_engine::export::{ExportFormat, ExportOptions};
    let mut p = json!({"quality": quality});
    if let Some(n) = size {
        p["longEdge"] = json!(n);
    }
    for (k, v) in opts {
        p[k] = v;
    }
    if p.get("format").is_none() {
        let ext = Path::new(&output).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        ExportFormat::parse(&ext).ok_or_else(|| format!("{output}: unknown extension (use .jpg .png .tif .webp .avif .dng or --opt format=…)"))?;
        // given before validating, so `bitDepth` is checked against the format written (issue #1952)
        p["format"] = json!(ext);
    }
    let o = ExportOptions::from_params(&p).map_err(|e| e.to_string())?;
    // Add to Apple Photos: refused before anything is written when it can't be done
    let after = s.after_export(&o)?;
    let (e, not_denoised) = export_without_library(&mut s, lightcraft_engine::catalog::PhotoId(id), &o, &std::env::temp_dir())?;
    if not_denoised {
        eprintln!("lightcraft-cli: {input}: AI Denoise was not applied: it works on Bayer raw files, and with the Built-in denoiser on X-Trans ones");
    }
    // never over the input (or its sidecar), however it is spelled: `render IMG.jpg -o IMG.jpg`
    let sidecars: Vec<(String, &Vec<u8>)> =
        e.sidecars.iter().map(|(ext, bytes)| (Path::new(&output).with_extension(ext).to_string_lossy().to_string(), bytes)).collect();
    let guard = s.original_guard();
    for p in std::iter::once(&output).chain(sidecars.iter().map(|(p, _)| p)) {
        guard.check(Path::new(p)).map_err(|err| format!("render: {err}"))?;
    }
    lightcraft_engine::export::write_file(&output, &e.bytes)?;
    for (sc, bytes) in &sidecars {
        lightcraft_engine::export::write_file(sc, bytes)?;
        eprintln!("lightcraft-cli: wrote {sc}");
    }
    let limit =
        e.limit_quality.filter(|q| *q < o.quality).zip(o.limit_kb).map(|(q, kb)| format!(", JPEG quality {q} to fit {kb} KB")).unwrap_or_default();
    eprintln!("lightcraft-cli: wrote {output} ({}×{}{limit})", e.width, e.height);
    if let Some(photos) = after.run(&[json!({"path": output})], false) {
        if let Some(err) = photos.get("error").and_then(Value::as_str) {
            return Err(format!("render: {output} was written, but {err}"));
        }
        eprintln!("lightcraft-cli: added to Apple Photos: {photos}");
    }
    let paths: Vec<_> = sidecars.iter().map(|(path, _)| path).collect();
    println!("{}", json!({"path": output, "width": e.width, "height": e.height, "sidecars": paths, "ms": started.elapsed().as_millis()}));
    Ok(())
}

fn snapshot(args: &[String]) -> Result<(), String> {
    use lightcraft_ui_egui::headless::Headless;
    use std::time::{Duration, Instant};
    let mut demo = false;
    let mut library: Option<String> = None;
    let mut script: Option<String> = None;
    let mut output: Option<String> = None;
    let mut size = [1600.0f32, 1000.0];
    let mut scale = 1.0f32;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--demo" => demo = true,
            "--library" => library = Some(take_value(args, &mut i, "--library")?.to_string()),
            "--script" => script = Some(take_value(args, &mut i, "--script")?.to_string()),
            "-o" | "--output" => output = Some(take_value(args, &mut i, "-o")?.to_string()),
            "--size" => {
                let v = take_value(args, &mut i, "--size")?;
                let (w, h) = v.split_once(['x', 'X']).ok_or("--size expects WxH, e.g. 1600x1000")?;
                size = [w.trim().parse().map_err(|_| "--size: bad width")?, h.trim().parse().map_err(|_| "--size: bad height")?];
            }
            "--scale" => scale = take_value(args, &mut i, "--scale")?.parse().map_err(|_| "--scale expects a number")?,
            a if a.starts_with('-') => return Err(format!("unknown option `{a}`")),
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    if demo && (library.is_some() || !files.is_empty()) {
        return Err("snapshot: --demo cannot be combined with --library or input files".into());
    }
    if script.is_none() && output.is_none() {
        return Err("snapshot: give -o OUT.png and/or --script FILE".into());
    }
    lightcraft_ui_egui::headless::viewport_pixels(size, scale).map_err(|e| format!("snapshot: bad --size/--scale: {e}"))?;
    let t0 = Instant::now();
    start_pool()?;
    let mut session = if library.is_none() && files.is_empty() { Session::with_demo() } else { Session::new() }
        .with_fs()
        .with_default_denoise_models()
        .with_system_clock()
        .with_default_face_models()
        .with_default_lens_database()
        .with_default_slide_templates();
    if let Some(dir) = &library {
        session.open_library(dir, false).map_err(|e| library_error(dir, e))?;
    }
    session.load_immich();
    // Apply compute policy before imports or the first scripted query can discover an adapter.
    session.execute("app.gpu", &json!({"enabled": false})).map_err(|e| e.to_string())?;
    if !files.is_empty() {
        let ti = Instant::now();
        let r = session.execute("library.import", &json!({"paths": expand_paths(&files)})).map_err(|e| e.to_string())?;
        let n = r["imported"].as_array().map_or(0, Vec::len);
        eprintln!("lightcraft-cli snapshot: imported {n} files in {:.0} ms", ti.elapsed().as_secs_f64() * 1e3);
    }
    let services = lightcraft_ui_egui::Services {
        publish_new: lightcraft_engine::export::Disk::native().publish_new,
        write_shared: Some(std::sync::Arc::new(lightcraft_engine::export::write_file)),
        write: Some(Box::new(lightcraft_engine::export::write_file)),
        write_new: Some(Box::new(lightcraft_engine::export::write_file_new)),
        png: Some(Box::new(|img: &lightcraft_raster::Rgba8| {
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &lightcraft_codecs::EncodeMeta::default()).unwrap_or_default()
        })),
        ..Default::default()
    };
    let mut app = lightcraft_ui_egui::LightcraftApp::new(session, services);
    // Snapshot sessions promise no GPU: disable photo compute as well as the compositor
    // before the first frame can start background adapter discovery.
    // This UI state is session-local: the CLI neither loads nor saves desktop ui.json.
    app.ui.settings.gpu = false;
    // as the desktop app opens it: an empty library on the grid, where Import is offered
    lightcraft_ui_egui::panels::empty_library::open_on_empty_library(&mut app);
    let mut h = Headless::new(app, size, scale);
    let timeout = Duration::from_secs(60);
    let mut shots = 0usize;
    let next_path = |shots: &mut usize| -> Option<String> {
        let out = output.as_deref()?;
        *shots += 1;
        if *shots == 1 {
            return Some(out.to_string());
        }
        let p = Path::new(out);
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = p.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "png".into());
        Some(p.with_file_name(format!("{stem}-{shots}.{ext}")).to_string_lossy().to_string())
    };
    let mut wrote_output = false;
    // Issue #166: a scripted request that fails still gets its reply printed and the run carries
    // on (like `run --keep-going`), but the exit status reports it — CI judges by exit status.
    let mut failed = 0usize;
    if let Some(script) = &script {
        let text = read_script(script)?;
        let mut out = std::io::stdout().lock();
        for (n, line) in script_lines(&text) {
            let msg: Value = serde_json::from_str(line).map_err(|e| format!("{script}:{}: {e}", n + 1))?;
            let id = msg.get("id").cloned().unwrap_or(json!(n + 1));
            let method = msg.get("method").and_then(Value::as_str);
            let mut params = msg.get("params").cloned().unwrap_or(json!({}));
            let ts = Instant::now();
            let mut reply = match method {
                None => {
                    json!({"ok": false, "error": format!("{script}:{}: snapshot needs a control-protocol `method`; use `engine.execute` for a catalog command", n + 1)})
                }
                Some("ui.settle") => {
                    let ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(20_000);
                    json!({"ok": true, "result": {"settled": h.settle_with_file_checks(Duration::from_millis(ms))}})
                }
                Some(method @ "ui.screenshot") => {
                    if params.get("path").and_then(Value::as_str).is_none() {
                        match next_path(&mut shots) {
                            Some(p) => {
                                wrote_output = true;
                                // `params` is untrusted script JSON: `params["path"] = …` panics on
                                // an array or a string. Only an object (or null, like an absent
                                // `params`) may take the path.
                                if params.is_null() {
                                    params = json!({});
                                }
                                if let Some(o) = params.as_object_mut() {
                                    o.insert("path".into(), json!(p));
                                } else {
                                    return Err(format!("{script}:{}: ui.screenshot: `params` must be a JSON object", n + 1));
                                }
                            }
                            None => return Err(format!("{script}:{}: ui.screenshot needs a `path` (or give -o)", n + 1)),
                        }
                    }
                    h.request(method, params, timeout)
                }
                Some(method) => h.request(method, params, timeout),
            };
            if reply["ok"] != true || lightcraft_mcp::result_failed(&reply["result"]) {
                failed += 1;
            }
            if let Some(o) = reply.as_object_mut() {
                o.insert("id".into(), id);
                // wall time of the request (incl. the frames it ran), and since the start
                o.insert("ms".into(), json!((ts.elapsed().as_secs_f64() * 1e4).round() / 10.0));
                o.insert("t".into(), json!((t0.elapsed().as_secs_f64() * 1e4).round() / 10.0));
            }
            writeln!(out, "{reply}").map_err(|e| e.to_string())?;
            if method == Some("ui.screenshot") {
                eprintln!(
                    "lightcraft-cli snapshot: {} ({:.0} ms)",
                    reply["result"]["path"].as_str().unwrap_or("?"),
                    ts.elapsed().as_secs_f64() * 1000.0
                );
            }
            if h.quit_requested() {
                break;
            }
        }
    }
    if !wrote_output && let Some(path) = next_path(&mut shots) {
        let r = h.request("ui.screenshot", json!({"path": path}), timeout);
        if r["ok"] != true {
            return Err(format!("screenshot failed: {}", r["error"]));
        }
        eprintln!("lightcraft-cli snapshot: wrote {path} ({}×{})", r["result"]["width"], r["result"]["height"]);
    }
    // a background export started by the script finishes before we exit (its files would be cut off), and so do
    // the ones waiting their turn behind it
    if h.exporting() {
        eprintln!("lightcraft-cli snapshot: waiting for the background export");
        let te = std::time::Instant::now();
        while h.exporting() && te.elapsed() < std::time::Duration::from_secs(3600) {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    // A Smart Preview worker can finish after the last scripted command or frame.
    h.app.session.finish_headless_previews().map_err(|e| e.to_string())?;
    eprintln!("lightcraft-cli snapshot: done in {:.2} s ({} frames)", t0.elapsed().as_secs_f64(), h.frames());
    if failed > 0 { Err(format!("{failed} scripted request(s) failed")) } else { Ok(()) }
}

fn commands(args: &[String]) -> Result<(), String> {
    let mut h = Headless::demo();
    let mut cmds = h.call("engine.commands", json!({}))?;
    // Listed by id so each family (`photo.*`, `mask.*`, …) reads together; the registry keeps its own order.
    if let Some(list) = cmds.as_array_mut() {
        list.sort_by(|a, b| a["id"].as_str().unwrap_or("").cmp(b["id"].as_str().unwrap_or("")));
    }
    let mut out = std::io::stdout().lock();
    if args.iter().any(|a| a == "--json") {
        writeln!(out, "{}", serde_json::to_string_pretty(&cmds).unwrap_or_default()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    for c in cmds.as_array().into_iter().flatten() {
        let sc = c["shortcut"].as_str().map(|s| format!("  [{s}]")).unwrap_or_default();
        writeln!(
            out,
            "{:<28} {}{sc}\n{:<28} params: {}",
            c["id"].as_str().unwrap_or(""),
            c["label"].as_str().unwrap_or(""),
            "",
            c["params"].as_str().unwrap_or("")
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn controls(args: &[String]) -> Result<(), String> {
    let mut s = Session::new();
    let v = s.execute("develop.controls", &json!({})).map_err(|e| e.to_string())?;
    let mut out = std::io::stdout().lock();
    if args.iter().any(|a| a == "--json") {
        writeln!(out, "{}", serde_json::to_string_pretty(&v).unwrap_or_default()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    for c in v.as_array().into_iter().flatten() {
        writeln!(
            out,
            "{:<28} {:<22} {} .. {} (default {})",
            c["id"].as_str().unwrap_or(""),
            c["label"].as_str().unwrap_or(""),
            c["min"],
            c["max"],
            c["default"]
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `denoise-serve`: the remote half of AI Denoise (`lightcraft_denoise::remote`).
#[cfg(feature = "denoise")]
fn denoise_serve(args: &[String]) -> Result<(), String> {
    use lightcraft_denoise::remote::{DEFAULT_PORT, ServerOptions, serve};
    use lightcraft_engine::denoise::RunOn;
    let mut model: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut listen = format!("127.0.0.1:{DEFAULT_PORT}");
    let mut token_env = "LIGHTCRAFT_DENOISE_TOKEN".to_string();
    let mut run_on = RunOn::Auto;
    let mut max_connections = 8usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--model" => model = Some(take_value(args, &mut i, "--model")?.to_string()),
            "--models" => dir = Some(take_value(args, &mut i, "--models")?.to_string()),
            "--listen" => listen = take_value(args, &mut i, "--listen")?.to_string(),
            "--token-env" => token_env = take_value(args, &mut i, "--token-env")?.to_string(),
            "--run-on" => {
                let v = take_value(args, &mut i, "--run-on")?;
                run_on = RunOn::parse(v).ok_or_else(|| format!("--run-on expects auto, gpu or cpu, not `{v}`"))?;
            }
            "--max-connections" => {
                max_connections = take_value(args, &mut i, "--max-connections")?.parse().map_err(|_| "--max-connections expects a number")?
            }
            other => return Err(format!("denoise-serve: unknown option `{other}`")),
        }
        i += 1;
    }
    let token = std::env::var(&token_env).map_err(|_| format!("denoise-serve: set the shared token in ${token_env}"))?;
    start_pool()?;
    let s = lightcraft_engine::denoise::serving(dir.as_deref().map(Path::new), model.as_deref(), run_on)?;
    let listener = std::net::TcpListener::bind(&listen).map_err(|e| format!("denoise-serve: {listen}: {e}"))?;
    eprintln!("lightcraft-cli denoise-serve: {} {} ({}) on {listen} via {}", s.model.id, s.model.version, s.model.sha256, s.device);
    if listen.starts_with("0.0.0.0") || listen.starts_with("[::]") {
        eprintln!("lightcraft-cli denoise-serve: listening on every interface; firewall the port to your VPN/LAN (the protocol is not encrypted)");
    }
    let opts = ServerOptions { token, max_connections, ..Default::default() };
    serve(listener, s.model, s.tile, s.device, s.run, opts, std::sync::Arc::new(|m: &str| eprintln!("lightcraft-cli denoise-serve: {m}")))
}

#[cfg(not(feature = "denoise"))]
fn denoise_serve(_: &[String]) -> Result<(), String> {
    Err("denoise-serve: this build has no denoise support (build with the `denoise` feature)".into())
}

#[cfg(all(test, unix))]
mod raw_files_tests {
    use super::raw_files;

    /// Links back to their own folders are entered once, not once per path that reaches them: a
    /// handful of such links made the old walk list the same folders exponentially often.
    #[test]
    fn folder_links_back_up_are_walked_once() {
        let dir = std::env::temp_dir().join(format!("lightcraft-cli-raw-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a");
        std::fs::create_dir_all(a.join("@eaDir")).unwrap();
        std::fs::write(a.join("one.NEF"), b"").unwrap();
        std::fs::write(a.join("@eaDir").join("thumb.nef"), b"").unwrap();
        std::fs::write(a.join("notes.txt"), b"").unwrap();
        for i in 0..8 {
            std::os::unix::fs::symlink(&dir, a.join(format!("up{i}"))).unwrap();
        }
        // a named pipe with a raw extension: not a file, so never opened (a read would block)
        assert!(std::process::Command::new("mkfifo").arg(a.join("pipe.nef")).status().unwrap().success());
        let started = std::time::Instant::now();
        let mut files = Vec::new();
        raw_files(&dir, &mut files);
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "walk took {:?}", started.elapsed());
        assert_eq!(files, vec![a.join("one.NEF")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod launch_profile_tests {
    use super::launch_profile_refusal;

    fn refusal(args: &[&str]) -> Option<String> {
        launch_profile_refusal(args.iter().map(|a| (*a).to_string()))
    }

    #[test]
    fn the_desktop_launch_protocol_is_refused_before_it_can_be_read_as_a_folder() {
        for args in [
            vec!["--launch-profile", "nightly-v1", "--profile-root", "/p", "--"],
            vec!["run", "--profile-root=/p"],
            vec!["--launch-profile=nightly-v1"],
        ] {
            assert!(refusal(&args).is_some(), "{args:?}");
        }
        assert!(refusal(&["run", "--library", "a", "--", "/p"]).is_none(), "a file named like an option after -- is a file");
        assert!(refusal(&["run", "--demo"]).is_none());
    }
}

#[cfg(test)]
mod tests {
    /// `render` and `merge` read the lens database the desktop app downloaded, as the desktop does (the same raw
    /// gets the same profile everywhere), but never fetch it.
    #[test]
    fn render_reads_the_downloaded_lens_database() {
        let s = super::file_session();
        assert_eq!(lightcraft_engine::lens_profiles::host_dir(), lightcraft_engine::lensfun_download::default_dir());
        assert!(!s.lens_auto_download, "selecting it is not permission to download it");
    }
}

#[cfg(test)]
mod import_target_tests {
    use super::{import_and_select, import_targets, json};

    #[test]
    fn empty_reports_and_duplicates_without_ids_have_no_target() {
        assert!(import_targets(&json!({})).is_err());
        assert!(import_targets(&json!({"imported": [], "duplicates": [{"existing": null}]})).is_err());
    }

    #[test]
    fn restored_only_and_mixed_reports_keep_target_order() {
        assert_eq!(import_targets(&json!({"restored": [9]})).unwrap(), vec![json!(9)]);
        assert_eq!(
            import_targets(&json!({"imported": [1], "duplicates": [{"existing": null}, {"existing": 2}], "restored": [3]})).unwrap(),
            vec![json!(1), json!(2), json!(3)]
        );
    }

    #[test]
    fn repeated_targets_are_selected_once_in_first_occurrence_order() {
        let report = json!({"imported": [5, 7], "duplicates": [{"existing": 5}, {"existing": 8}, {"existing": 8}, {"existing": 7}, {"existing": null}], "restored": [8, 9, 5]});
        assert_eq!(import_targets(&report).unwrap(), vec![json!(5), json!(7), json!(8), json!(9)]);
    }

    #[test]
    fn failed_items_reject_even_when_targets_exist() {
        let error = import_targets(&json!({"imported": [1], "failed": [["broken.png", "invalid"]]})).unwrap_err();
        assert!(error.contains("1") && error.contains("broken.png") && error.contains("no commands were run"), "{error}");
    }

    #[test]
    fn failed_partial_import_restores_empty_selection() {
        let dir = std::env::temp_dir().join(format!("lightcraft-import-selection-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("valid.png");
        let broken = dir.join("broken.png");
        let img = lightcraft_raster::Rgba8::from_fn(2, 2, |_, _| [20, 40, 60, 255]);
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
        std::fs::write(&input, png).unwrap();
        std::fs::write(&broken, b"not a PNG").unwrap();
        let mut headless = lightcraft_mcp::Headless::default();
        let session = &mut headless.session;
        let selection = session.selection.clone();
        assert!(selection.ids.is_empty() && selection.active.is_none());
        assert!(import_and_select(session, &[input.to_string_lossy().into_owned(), broken.to_string_lossy().into_owned()]).is_err());
        assert_eq!(session.selection, selection);
        let _ = std::fs::remove_dir_all(dir);
    }
}
