//! Starting external editors for Photo ▸ Edit In: PhotoCraft, found where its installers put it,
//! or any other application the user named in Settings ▸ External Editing.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The name the UI asks for when it means PhotoCraft (`lightcraft_ui_egui::state::PHOTOCRAFT`).
const PHOTOCRAFT: &str = lightcraft_ui_egui::state::PHOTOCRAFT;
/// PhotoCraft's application id (Flatpak, desktop entry).
const PHOTOCRAFT_ID: &str = "ai.storyteller.photocraft";

/// How an editor is started.
#[derive(Debug, PartialEq)]
enum Launcher {
    /// The system's default application for the file.
    Default,
    /// A program file, given the photo as its argument.
    Program(PathBuf),
    /// macOS: `open -a <app>` (an application name or bundle path).
    MacApp(String),
    /// The PhotoCraft Flatpak, with the file forwarded into its sandbox.
    Flatpak,
    /// LightCraft runs as a Flatpak: a program on the computer outside its sandbox, started there
    /// with `flatpak-spawn --host` (an absolute host path, POSIX on every system: see [`host_join`]).
    HostProgram(String),
    /// LightCraft runs as a Flatpak: the PhotoCraft Flatpak, started from outside the sandbox with
    /// the file forwarded into PhotoCraft's.
    HostFlatpak,
}

/// Whether `app` can be started (Settings ▸ External Editing names it; "" = the system default):
/// for PhotoCraft, that it is installed. The error says what to do instead. What it found opens
/// the action's files, so one Edit In or Open Original looks for the editor once, however many
/// photos it opens (in a Flatpak each lookup asks the computer outside the sandbox); nothing is
/// kept after the action, so an editor installed later is found. In a Flatpak the lookup asks the
/// computer outside the sandbox, which can take seconds (a host disk that is slow to answer): it
/// is handed back to be run on a worker thread, so the window keeps answering meanwhile.
pub fn check(app: &str) -> Result<lightcraft_ui_egui::EditorCheck, String> {
    check_in(app, in_flatpak())
}

/// [`check`], told whether LightCraft runs in a Flatpak (`flatpak`).
fn check_in(app: &str, flatpak: bool) -> Result<lightcraft_ui_egui::EditorCheck, String> {
    let found = |launcher: Launcher| -> Option<Box<dyn lightcraft_ui_egui::FoundEditor>> { Some(Box::new(Found::new(launcher))) };
    if flatpak && !app.trim().is_empty() {
        let app = app.to_string();
        return Ok(lightcraft_ui_egui::EditorCheck::Lookup(Box::new(move || launcher(&app).map(found))));
    }
    launcher(app).map(found).map(lightcraft_ui_egui::EditorCheck::Found)
}

/// An editor [`check`] found, for one action.
struct Found {
    launcher: Launcher,
    /// Its starts outside the sandbox, not yet watched ([`Found::confirm`]).
    started: Vec<Started>,
    /// The command that starts a host launcher ([`host_command`]; tests start a stand-in).
    host: fn(&Launcher, &[String]) -> Result<Option<Command>, String>,
}

/// A start outside the sandbox: the files it was given, and its `flatpak-spawn`.
struct Started {
    paths: Vec<String>,
    child: Child,
}

impl Found {
    fn new(launcher: Launcher) -> Self {
        Found { launcher, started: Vec::new(), host: host_command }
    }

    /// Start a host launcher with `paths` and keep its `flatpak-spawn` to be watched; `false` for
    /// any other launcher.
    fn start_on_host(&mut self, paths: &[String]) -> Result<bool, String> {
        if !is_host(&self.launcher) {
            return Ok(false);
        }
        let mut c = (self.host)(&self.launcher, paths)?.ok_or(NOT_STARTED)?;
        crate::window_gpu::strip_relaunch_env(&mut c);
        let child = c.spawn().map_err(|e| e.to_string())?;
        self.started.push(Started { paths: paths.to_vec(), child });
        Ok(true)
    }
}

impl lightcraft_ui_egui::FoundEditor for Found {
    fn open(&mut self, path: &str) -> Result<(), String> {
        if self.start_on_host(&[path.to_string()])? {
            return Ok(());
        }
        open_in(&self.launcher, path)
    }

    fn open_all(&mut self, paths: &[String]) -> Result<(), String> {
        if self.start_on_host(paths)? {
            return Ok(());
        }
        open_all_in(&self.launcher, paths)
    }

    fn refuses(&self, path: &str) -> Option<String> {
        is_host(&self.launcher).then(|| refused_on_host(path)).flatten()
    }

    fn confirm(&mut self) -> Option<lightcraft_ui_egui::ConfirmStarts> {
        if self.started.is_empty() {
            return None;
        }
        let started = std::mem::take(&mut self.started);
        Some(Box::new(move || watch_starts(started, START_WATCH, spawn_reaper)))
    }
}

fn is_host(launcher: &Launcher) -> bool {
    matches!(launcher, Launcher::HostProgram(_) | Launcher::HostFlatpak)
}

const NOT_STARTED: &str = "the editor couldn't be started outside the Flatpak sandbox";

/// How long a start outside the sandbox is watched for a failure (a wrapper whose interpreter is
/// missing, a program for another processor, a Flatpak that won't run): `flatpak-spawn` ends with
/// the program's own status, so one that ends at once with an error didn't start.
const START_WATCH: Duration = Duration::from_secs(2);

/// Watch `started` (on a worker thread: this waits up to `window`) and say which failed and why:
/// those whose `flatpak-spawn` ended with an error within `window`. One still running then (an
/// editor at work) or that ended without an error (one that handed the files to a window already
/// open) counts as opened, and is left to run: never stopped, and reaped when it ends (on a
/// thread `reap` starts).
fn watch_starts(started: Vec<Started>, window: Duration, reap: SpawnThread) -> Vec<(Vec<String>, String)> {
    let deadline = Instant::now() + window;
    let mut failed = Vec::new();
    let mut running = started;
    loop {
        running.retain_mut(|s| match s.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                if !status.success() {
                    failed.push((std::mem::take(&mut s.paths), start_failed(&status.to_string())));
                }
                false
            }
            // its state can't be read: it was started, as a direct start would say
            Err(_) => false,
        });
        if running.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !running.is_empty() {
        // the editor runs on, its life its own: this only collects its helper's status at the end.
        // A reaper that can't be started changes nothing of what was found: the editor still runs,
        // its helper only stays unreaped until LightCraft exits
        let _ = reap(Box::new(move || {
            for mut s in running {
                let _ = s.child.wait();
            }
        }));
    }
    failed
}

/// Starts a thread for a job (reaping the helpers of editors still running, [`watch_starts`];
/// reading a host command's output, [`run_until`]); an error when the system can't start one.
type SpawnThread = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

fn spawn_reaper(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new().name("lc-editor-reaper".into()).spawn(job).map(|_| ())
}

fn start_failed(status: &str) -> String {
    format!("the editor stopped as soon as it was started {OUTSIDE} ({status}). Check that it runs on this computer.")
}

/// Open `path` in `app` (see [`check`]). Spawned, never waited for: the editor runs alongside.
pub fn open_with(path: &str, app: &str) -> Result<(), String> {
    open_in(&launcher(app)?, path)
}

/// Open `path` with `launcher`.
fn open_in(launcher: &Launcher, path: &str) -> Result<(), String> {
    let mut c = match launcher {
        Launcher::Default if cfg!(target_os = "macos") => return run_open(&[path]),
        Launcher::Default if cfg!(target_os = "windows") => windows_default_command(path),
        Launcher::Default => {
            let mut c = Command::new("xdg-open");
            c.arg(path);
            c
        }
        Launcher::MacApp(app) => return run_open(&["-a", app, path]),
        Launcher::Program(p) => {
            let mut c = Command::new(p);
            c.arg(path);
            c
        }
        Launcher::Flatpak => {
            let mut c = Command::new("flatpak");
            c.args(["run", "--file-forwarding", PHOTOCRAFT_ID, "@@", path, "@@"]);
            c
        }
        l @ (Launcher::HostProgram(_) | Launcher::HostFlatpak) => host_command(l, &[path.to_string()])?.ok_or(NOT_STARTED)?,
    };
    crate::window_gpu::strip_relaunch_env(&mut c);
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// macOS: run `open` and wait for it (it returns as soon as LaunchServices has handed the file
/// over), so an application it can't find or start is reported instead of silently doing nothing.
fn run_open(args: &[&str]) -> Result<(), String> {
    let mut c = Command::new("open");
    crate::window_gpu::strip_relaunch_env(&mut c);
    let out = c.args(args).output().map_err(|e| e.to_string())?;
    open_result(out.status.success(), &String::from_utf8_lossy(&out.stderr))
}

/// What `open` said, as a result: its own message when it failed.
fn open_result(ok: bool, stderr: &str) -> Result<(), String> {
    if ok {
        return Ok(());
    }
    let msg = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("the application couldn't be started");
    Err(msg.to_string())
}

/// Open every file in `paths` with one start of `app`, as a file manager hands over a selection:
/// an editor that keeps a single window (DxO PhotoLab) loses the files that arrive while it is
/// still starting when it is started once per file. The system default opens them one by one
/// (Explorer and `xdg-open` take one file).
pub fn open_all_with(paths: &[String], app: &str) -> Result<(), String> {
    open_all_in(&launcher(app)?, paths)
}

/// Open every file in `paths` with `launcher` (see [`open_all_with`]).
fn open_all_in(launcher: &Launcher, paths: &[String]) -> Result<(), String> {
    if is_host(launcher) {
        let mut c = host_command(launcher, paths)?.ok_or(NOT_STARTED)?;
        crate::window_gpu::strip_relaunch_env(&mut c);
        return c.spawn().map(|_| ()).map_err(|e| e.to_string());
    }
    match all_command(launcher, paths) {
        Some(mut c) => c.spawn().map(|_| ()).map_err(|e| e.to_string()),
        None => paths.iter().try_for_each(|p| open_in(launcher, p)),
    }
}

/// The one command that opens all of `paths` in `launcher` (none for the system default).
fn all_command(launcher: &Launcher, paths: &[String]) -> Option<Command> {
    let mut c = match launcher {
        Launcher::Default => return None,
        Launcher::MacApp(app) => {
            let mut c = Command::new("open");
            c.args(["-a", app]).args(paths);
            c
        }
        Launcher::Program(p) => {
            let mut c = Command::new(p);
            c.args(paths);
            c
        }
        Launcher::Flatpak => {
            let mut c = Command::new("flatpak");
            c.args(["run", "--file-forwarding", PHOTOCRAFT_ID, "@@"]).args(paths).arg("@@");
            c
        }
        Launcher::HostProgram(_) | Launcher::HostFlatpak => return None,
    };
    crate::window_gpu::strip_relaunch_env(&mut c);
    Some(c)
}

/// Windows: open `path` in its default application through Explorer, given the path as its one
/// argument. Not `cmd /C start`: cmd.exe would read `&`, `^`, `%` or `|` in a file name as its own
/// syntax (running what follows an `&` as a command).
fn windows_default_command(path: &str) -> Command {
    let mut c = Command::new("explorer.exe");
    crate::window_gpu::strip_relaunch_env(&mut c);
    c.arg(path.replace('/', "\\"));
    c
}

const NOT_INSTALLED: &str =
    "PhotoCraft isn't installed. Get it from getartcraft.com/apps/photocraft, or give where it is in Settings → External Editing.";

fn launcher(app: &str) -> Result<Launcher, String> {
    let app = app.trim();
    if app.is_empty() {
        return Ok(Launcher::Default);
    }
    if in_flatpak() {
        // the sandbox has neither the editors nor `flatpak`, and can't see the computer's
        // desktop entries or AppImages: look for them outside it (#4609)
        let deadline = Instant::now() + HOST_LOOKUP_BUDGET;
        return host_launcher(app, &mut |argv: &[String]| run_on_host(argv, deadline));
    }
    if !app.eq_ignore_ascii_case(PHOTOCRAFT) {
        return Ok(if cfg!(target_os = "macos") { Launcher::MacApp(app.to_string()) } else { Launcher::Program(PathBuf::from(app)) });
    }
    find_photocraft().ok_or_else(|| NOT_INSTALLED.to_string())
}

/// Whether LightCraft runs inside a Flatpak sandbox (Flatpak writes this file into every one).
fn in_flatpak() -> bool {
    cfg!(any(target_os = "linux", target_os = "freebsd")) && Path::new("/.flatpak-info").is_file()
}

/// How long one lookup outside the sandbox may take in all, so a host that doesn't answer
/// can't hold up the window for longer.
const HOST_LOOKUP_BUDGET: Duration = Duration::from_secs(3);
/// The most a host command's output is read.
const HOST_OUTPUT_LIMIT: u64 = 1 << 20;

/// What a command run outside the sandbox gave: whether it succeeded, and what it printed.
struct HostOutput {
    ok: bool,
    stdout: String,
}

/// Runs `argv` (a host program and its arguments) outside the sandbox. `None` when it couldn't
/// be run or didn't finish in time.
type HostRunner<'a> = dyn FnMut(&[String]) -> Option<HostOutput> + 'a;

const OUTSIDE: &str = "outside LightCraft's Flatpak sandbox";

/// The launcher for `app` when LightCraft runs as a Flatpak: PhotoCraft or the editor set in
/// Settings, found on the computer outside the sandbox with `run`.
fn host_launcher(app: &str, run: &mut HostRunner) -> Result<Launcher, String> {
    let unreachable = || format!("the computer couldn't be asked for the editor {OUTSIDE}");
    if app.eq_ignore_ascii_case(PHOTOCRAFT) {
        return match find_photocraft_on_host(run) {
            Ok(OnHost::Found(l)) => Ok(l),
            Ok(OnHost::NotExecutable(p)) => Err(not_executable(&p)),
            Ok(OnHost::Missing) => Err(NOT_INSTALLED.to_string()),
            Err(()) => Err(format!("PhotoCraft couldn't be looked for: {}", unreachable())),
        };
    }
    let given_path = app.contains('/');
    let found = if given_path {
        // a path: only an absolute one means the same outside the sandbox
        if !app.starts_with('/') {
            return Err(format!("give the editor's full path in Settings → External Editing ({app} isn't one)"));
        }
        first_host_file(run, &[app.to_string()]).ok_or_else(unreachable)?
    } else {
        let env = host_env(run).ok_or_else(unreachable)?;
        first_host_file(run, &on_host_path(&env, app)).ok_or_else(unreachable)?
    };
    match found {
        OnHost::Found(p) => Ok(Launcher::HostProgram(p)),
        OnHost::NotExecutable(p) => Err(not_executable(&p)),
        // a full path was given already: it is that path that is wrong
        OnHost::Missing if given_path => {
            Err(format!("there is no program file {app} on this computer {OUTSIDE}: check the path in Settings → External Editing"))
        }
        OnHost::Missing => Err(format!("{app} wasn't found on this computer {OUTSIDE}: give its full path in Settings → External Editing")),
    }
}

/// What a lookup outside the sandbox found. A program there is started by `flatpak-spawn`, whose
/// own start says only that it asked; whether the program then started shows in how it ends, which
/// is watched for a moment afterwards ([`watch_starts`]). A file that isn't executable (a
/// downloaded AppImage not yet marked so) is told here already, with what to do about it.
#[derive(Debug, PartialEq)]
enum OnHost<T> {
    Found(T),
    /// The editor's file is there, but can't be run by the user.
    NotExecutable(String),
    Missing,
}

fn not_executable(p: &str) -> String {
    format!("{p} can't be started {OUTSIDE}: it isn't executable. Make it executable (chmod +x) and try again.")
}

/// PhotoCraft on the computer outside the sandbox: its Flatpak (user or system installation)
/// first, as the ArtCraft Launcher installs it, then as [`find_photocraft`] looks natively (the
/// PATH, a desktop entry, an AppImage). `Err` when the host couldn't be asked.
fn find_photocraft_on_host(run: &mut HostRunner) -> Result<OnHost<Launcher>, ()> {
    let info = run(&strings(&["flatpak", "info", PHOTOCRAFT_ID])).ok_or(())?;
    if info.ok {
        return Ok(OnHost::Found(Launcher::HostFlatpak));
    }
    let env = host_env(run).ok_or(())?;
    let lookup = |k: &str| env.get(k).cloned();
    // the PATH first, so the desktop entries are read only when it hasn't PhotoCraft
    let mut not_executable = match first_host_file(run, &on_host_path(&env, "photocraft")).ok_or(())? {
        OnHost::Found(p) => return Ok(OnHost::Found(Launcher::HostProgram(p))),
        OnHost::NotExecutable(p) => Some(p),
        OnHost::Missing => None,
    };
    // then the programs of PhotoCraft's desktop entries (one `head` for all of them: each file is
    // one `[Desktop Entry]` group). `head` fails for a missing file and prints the others, and a
    // failed `flatpak-spawn` fails and prints nothing: the header it prints for `/dev/null`, which
    // the host always has, marks an answer. Only absolute paths, so none can read as an option.
    let mut candidates = Vec::new();
    let entries = desktop_entry_dirs(lookup).into_iter().filter(|d| d.starts_with('/')).map(|d| host_join(&d, &format!("{PHOTOCRAFT_ID}.desktop")));
    let mut argv = strings(&["head", "-v", "-c", &HOST_OUTPUT_LIMIT.to_string(), ENTRIES_MARK_FILE]);
    argv.extend(entries);
    let out = run(&argv).ok_or(())?;
    if !out.stdout.lines().any(|l| l == ENTRIES_MARK) {
        return Err(());
    }
    for entry in out.stdout.split("[Desktop Entry]") {
        // a wrapper (`Exec=env VAR=1 …`) would be started with the photo only, as natively
        let Some(p) = desktop_exec(entry).map(|p| p.to_string_lossy().into_owned()) else {
            continue;
        };
        if host_file_name(&p).is_some_and(|n| n.to_lowercase().contains("photocraft")) {
            candidates.extend(on_host_path(&env, &p));
        }
    }
    match first_host_file(run, &candidates).ok_or(())? {
        OnHost::Found(p) => return Ok(OnHost::Found(Launcher::HostProgram(p))),
        OnHost::NotExecutable(p) => not_executable = not_executable.or(Some(p)),
        OnHost::Missing => {}
    }
    let missing = |not_executable: Option<String>| not_executable.map_or(OnHost::Missing, OnHost::NotExecutable);
    // an AppImage where people keep them, the newest version by name
    let Some(home) = lookup("HOME").filter(|h| h.starts_with('/')) else {
        return Ok(missing(not_executable));
    };
    let dirs = [host_join(&home, "Applications"), host_join(&home, ".local/bin")];
    // `/` (not looked into) marks an answer, as in `first_host_file`: `find` fails for a missing
    // folder and lists the other's files, and a failed `flatpak-spawn` fails and lists nothing
    let mut argv = strings(&["find", "-L", "/"]);
    argv.extend(dirs.iter().cloned());
    argv.extend(strings(&["-maxdepth", "1", "(", "-path", "/", "-prune", "-o", "-type", "f", "-iname", "*photocraft*.appimage", ")"]));
    argv.extend(strings(LIST_TWICE_IF_NOT_EXECUTABLE));
    let out = run(&argv).ok_or(())?;
    let listed: Vec<&str> = out.stdout.lines().collect();
    if !listed.contains(&"/") {
        return Err(());
    }
    let (mut runnable, mut blocked): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    for &p in &listed {
        // `find` prints each match as its folder operand, `/`, its name
        let in_dirs = p.rsplit_once('/').is_some_and(|(dir, _)| dirs.iter().any(|d| d == dir));
        if !host_file_name(p).is_some_and(is_photocraft_appimage_name) || !in_dirs || runnable.contains(&p) || blocked.contains(&p) {
            continue;
        }
        if listed.iter().filter(|l| **l == p).count() == 1 { runnable.push(p) } else { blocked.push(p) }
    }
    for found in [&mut runnable, &mut blocked] {
        found.sort_by_key(|p| version_key(&host_file_name(p).unwrap_or_default().to_lowercase()));
    }
    Ok(match runnable.pop() {
        Some(p) => OnHost::Found(Launcher::HostProgram(p.to_string())),
        None => missing(not_executable.or_else(|| blocked.pop().map(str::to_string))),
    })
}

/// A file every host has, read first with the desktop entries to mark an answer, and the header
/// `head -v` prints for it.
const ENTRIES_MARK_FILE: &str = "/dev/null";
const ENTRIES_MARK: &str = "==> /dev/null <==";

/// The end of a `find` expression that lists each match it reaches once, and again when the
/// user can't execute it (`-executable` asks the system, so a `noexec` mount counts too).
const LIST_TWICE_IF_NOT_EXECUTABLE: &[&str] = &["-print", "!", "-executable", "-print"];

/// `dir`/`name` on the computer outside the sandbox, always with `/`: that is Linux, whatever
/// system this code is built for (`Path::join` would use `\` on Windows, where the tests run).
fn host_join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// The last part of a host path (`None` for `/`, a trailing `/`, `.` or `..`), split at `/` only.
fn host_file_name(p: &str) -> Option<&str> {
    p.rsplit('/').next().filter(|n| !n.is_empty() && *n != "." && *n != "..")
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_string()).collect()
}

/// The host's environment (`printenv`), which the sandbox's own differs from.
fn host_env(run: &mut HostRunner) -> Option<std::collections::HashMap<String, String>> {
    let out = run(&strings(&["printenv"])).filter(|o| o.ok)?;
    Some(out.stdout.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

/// Where `name` may be on the host: itself if it is a path, else in each folder of the host's
/// PATH. Only absolute paths, so none can be read as an option by the program given them.
fn on_host_path(env: &std::collections::HashMap<String, String>, name: &str) -> Vec<String> {
    if name.starts_with('/') {
        return vec![name.to_string()];
    }
    if host_file_name(name) != Some(name) {
        return Vec::new();
    }
    let path = env.get("PATH").map_or("/usr/local/bin:/usr/bin:/bin", String::as_str);
    path.split(':').filter(|d| d.starts_with('/')).map(|d| host_join(d, name)).collect()
}

/// The first of `candidates` (absolute paths) that is an executable file on the host, in their
/// order, as a PATH search takes it; else the first that is a file the user can't execute.
/// `None` = the host couldn't be asked.
fn first_host_file(run: &mut HostRunner, candidates: &[String]) -> Option<OnHost<String>> {
    // `/` is the answer's mark below, never an editor
    // each once, in order: `find` lists a repeated operand again, as if it weren't executable
    let mut unique: Vec<&String> = Vec::new();
    for p in candidates.iter().filter(|p| p.starts_with('/') && host_file_name(p).is_some()) {
        if !unique.contains(&p) {
            unique.push(p);
        }
    }
    let candidates = unique;
    if candidates.is_empty() {
        return Some(OnHost::Missing);
    }
    // `find` lists those that exist, and fails for the rest, so its status can't tell a missing
    // editor from a `flatpak-spawn` that failed: it also lists `/`, which the host always has, so
    // an answer without it is no answer
    let mut argv = strings(&["find", "-L", "/"]);
    argv.extend(candidates.iter().map(|p| (*p).clone()));
    argv.extend(strings(&["-maxdepth", "0", "(", "-type", "f", "-o", "-path", "/", ")"]));
    argv.extend(strings(LIST_TWICE_IF_NOT_EXECUTABLE));
    let out = run(&argv)?;
    let listed: Vec<&str> = out.stdout.lines().collect();
    if !listed.contains(&"/") {
        return None;
    }
    let times = |p: &String| listed.iter().filter(|l| **l == p.as_str()).count();
    if let Some(p) = candidates.iter().find(|p| times(p) == 1) {
        return Some(OnHost::Found((*p).clone()));
    }
    Some(candidates.into_iter().find(|p| times(p) > 1).cloned().map_or(OnHost::Missing, OnHost::NotExecutable))
}

/// Run `argv` outside the sandbox with `flatpak-spawn --host` (LightCraft's Flatpak may talk to
/// `org.freedesktop.Flatpak`), giving up at `deadline`.
fn run_on_host(argv: &[String], deadline: Instant) -> Option<HostOutput> {
    let mut c = Command::new("flatpak-spawn");
    // `/` exists on the host, whatever the sandbox's working folder is. `--watch-bus`: the
    // program outside ends when `flatpak-spawn` does, so one killed at the deadline (a `find` on
    // a mount that doesn't answer) doesn't run on, holding its output open
    c.args(["--host", "--watch-bus", "--directory=/"]).args(argv);
    crate::window_gpu::strip_relaunch_env(&mut c);
    run_until(c, deadline)
}

/// Run `c` and collect its output, killing it at `deadline`.
fn run_until(c: Command, deadline: Instant) -> Option<HostOutput> {
    run_until_with(c, deadline, spawn_helper)
}

/// [`run_until`], its reader and reaper threads started by `spawn`. A thread that can't be
/// started is no answer, as a command that didn't finish: the command is stopped, never left
/// holding its output, and nothing panics.
fn run_until_with(mut c: Command, deadline: Instant, spawn: SpawnThread) -> Option<HostOutput> {
    use std::io::Read;
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = c.spawn().ok()?;
    let stdout = child.stdout.take();
    let (tx, rx) = std::sync::mpsc::channel();
    let read = spawn(Box::new(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(HOST_OUTPUT_LIMIT).read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    }));
    if read.is_err() {
        let _ = child.kill();
        let _ = child.try_wait();
        return None;
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                // reaped when it ends; one that can't be is left until LightCraft exits
                let _ = spawn(Box::new(move || {
                    let _ = child.wait();
                }));
                return None;
            }
        }
    };
    let stdout = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok()?;
    Some(HostOutput { ok: status.success(), stdout: String::from_utf8_lossy(&stdout).into_owned() })
}

fn spawn_helper(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new().name("lc-editor-lookup".into()).spawn(job).map(|_| ())
}

/// The command that starts a host launcher with `paths`, from inside the sandbox: `None` for
/// any other launcher. A path only the sandbox has (its own `/tmp`, `/var/tmp`, `/app`) is
/// refused: the editor outside couldn't open it. LightCraft's other folders (home, Pictures,
/// its `~/.var/app` folder, a document-portal folder) have the same path outside.
fn host_command(launcher: &Launcher, paths: &[String]) -> Result<Option<Command>, String> {
    if let Some(why) = paths.iter().find_map(|p| refused_on_host(p)) {
        return Err(why);
    }
    let mut c = Command::new("flatpak-spawn");
    c.args(["--host", "--directory=/"]);
    match launcher {
        Launcher::HostProgram(p) => c.arg(p).args(paths),
        Launcher::HostFlatpak => c.args(["flatpak", "run", "--file-forwarding", PHOTOCRAFT_ID, "@@"]).args(paths).arg("@@"),
        _ => return Ok(None),
    };
    Ok(Some(c))
}

/// Why an editor outside the sandbox can't be given `path` (`None`: it can).
fn refused_on_host(path: &str) -> Option<String> {
    sandbox_only(path, |q| std::fs::canonicalize(q).ok())
        .then(|| format!("{path} is inside LightCraft's Flatpak sandbox, where the editor can't open it"))
}

/// Whether `path` names a file only the sandbox has: by itself, or through a link whose target
/// (`resolve`, in the sandbox) is there, which the computer outside would resolve to its own
/// folder. A link to a folder both have is forwarded as given.
fn sandbox_only(path: &str, resolve: impl Fn(&Path) -> Option<PathBuf>) -> bool {
    let inside = |p: &Path| ["/tmp", "/var/tmp", "/app"].iter().any(|d| p.starts_with(d));
    let path = Path::new(path);
    inside(path) || resolve(path).is_some_and(|target| inside(&target))
}

fn find_photocraft() -> Option<Launcher> {
    let env = |k: &str| std::env::var_os(k).map(|v| v.to_string_lossy().to_string());
    if cfg!(target_os = "macos") {
        // the usual places, then wherever Spotlight knows it (by bundle id or bundle name)
        let home = env("HOME").map(|h| Path::new(&h).join("Applications/PhotoCraft.app"));
        let usual = [Some(PathBuf::from("/Applications/PhotoCraft.app")), home].into_iter().flatten().find(|p| p.is_dir());
        let spotlight = || {
            let query = format!("kMDItemCFBundleIdentifier == '{PHOTOCRAFT_ID}' || kMDItemFSName == 'PhotoCraft.app'");
            let mut c = Command::new("mdfind");
            c.arg(query);
            crate::window_gpu::strip_relaunch_env(&mut c);
            let out = c.output().ok().filter(|o| o.status.success())?;
            mdfind_app(&String::from_utf8_lossy(&out.stdout))
        };
        return usual.or_else(spotlight).map(|p| Launcher::MacApp(p.to_string_lossy().to_string()));
    }
    if cfg!(target_os = "windows") {
        let install_dir = reg_query(r"HKLM\Software\PhotoCraft", Some("InstallDir"));
        let app_path = reg_query(r"HKLM\Software\Microsoft\Windows\CurrentVersion\App Paths\photocraft.exe", None);
        return windows_candidates(install_dir, app_path, env).into_iter().find(|p| p.is_file()).map(Launcher::Program);
    }
    // Linux, FreeBSD: on the PATH (.deb, .rpm, tarball), a desktop entry (AppImage, which
    // registers one on first run; its Exec a path or a name on the PATH), an AppImage where people
    // keep them, else the Flatpak
    let path_dirs: Vec<PathBuf> = env("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).collect();
    let on_path = |name: &Path| resolve_program(name, &path_dirs);
    let from_entry = || {
        desktop_entry_dirs(env).into_iter().find_map(|d| {
            let text = std::fs::read_to_string(Path::new(&d).join(format!("{PHOTOCRAFT_ID}.desktop"))).ok()?;
            desktop_exec(&text)
                // a wrapper (`Exec=env VAR=1 /opt/PhotoCraft/photocraft %F`) would be started with the photo only:
                // skip it and look further
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("photocraft")))
                .and_then(|p| on_path(&p))
        })
    };
    let appimage = || {
        let home = env("HOME")?;
        let dirs = [Path::new(&home).join("Applications"), Path::new(&home).join(".local/bin")];
        // both folders, so the newest version wins whichever it is in
        let mut found: Vec<PathBuf> = dirs
            .iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flat_map(|rd| rd.flatten().map(|e| e.path()).filter(|p| is_photocraft_appimage(p) && p.is_file()).collect::<Vec<_>>())
            .collect();
        // the newest version by name (1.10 after 1.9)
        found.sort_by_key(|p| version_key(&p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()));
        found.pop()
    };
    if let Some(p) = on_path(Path::new("photocraft")).or_else(from_entry).or_else(appimage) {
        return Some(Launcher::Program(p));
    }
    let mut probe = Command::new("flatpak");
    probe.args(["info", PHOTOCRAFT_ID]);
    crate::window_gpu::strip_relaunch_env(&mut probe);
    let flatpak = probe.output().is_ok_and(|o| o.status.success());
    flatpak.then_some(Launcher::Flatpak)
}

/// Where the Windows installers put `photocraft.exe`, most specific first: the folder the MSI
/// recorded (`HKLM\Software\PhotoCraft\InstallDir`), its App Paths entry, then the default
/// folders (per machine, then per user).
fn windows_candidates(install_dir: Option<String>, app_path: Option<String>, env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    out.extend(install_dir.map(|d| Path::new(&d).join("photocraft.exe")));
    out.extend(app_path.map(|p| PathBuf::from(p.trim_matches('"'))));
    for var in ["ProgramW6432", "ProgramFiles"] {
        out.extend(env(var).map(|d| Path::new(&d).join("PhotoCraft").join("photocraft.exe")));
    }
    out.extend(env("LOCALAPPDATA").map(|d| Path::new(&d).join("Programs").join("PhotoCraft").join("photocraft.exe")));
    out
}

/// A string value from the Windows registry (`reg query`; `None` = the key's default value).
fn reg_query(key: &str, name: Option<&str>) -> Option<String> {
    let mut c = Command::new("reg");
    c.args(["query", key]);
    match name {
        Some(n) => c.args(["/v", n]),
        None => c.arg("/ve"),
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    crate::window_gpu::strip_relaunch_env(&mut c);
    let out = c.output().ok().filter(|o| o.status.success())?;
    reg_value(&String::from_utf8_lossy(&out.stdout))
}

/// The value in `reg query` output: the text after `REG_SZ` (or `REG_EXPAND_SZ`) on its line.
fn reg_value(output: &str) -> Option<String> {
    output.lines().find_map(|l| {
        let (_, v) = l.split_once("REG_EXPAND_SZ").or_else(|| l.split_once("REG_SZ"))?;
        Some(v.trim().to_string()).filter(|v| !v.is_empty())
    })
}

/// The folders desktop entries live in (XDG base directories, POSIX paths: also asked of the
/// computer outside the Flatpak sandbox).
fn desktop_entry_dirs(env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut dirs = Vec::new();
    match env("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => dirs.push(d),
        _ => dirs.extend(env("HOME").map(|h| host_join(&h, ".local/share"))),
    }
    let system = env("XDG_DATA_DIRS").filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(system.split(':').filter(|d| !d.is_empty()).map(str::to_string));
    dirs.into_iter().map(|d| host_join(&d, "applications")).collect()
}

/// The program a desktop entry's `Exec=` line starts (quoted or not, its field codes dropped).
fn desktop_exec(entry: &str) -> Option<PathBuf> {
    let exec = entry.lines().find_map(|l| l.strip_prefix("Exec="))?.trim();
    let program = match exec.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => exec.split_whitespace().next()?,
    };
    // a path, or a bare name (`photocraft %F`) the caller looks for on the PATH
    (!program.is_empty()).then(|| PathBuf::from(program))
}

/// A program from a desktop entry or the PATH: a path as it is (if it is a file), a bare name
/// looked for in `dirs`. A leading `/` counts as absolute on every platform (desktop entries are
/// a POSIX format; `Path::is_absolute` wants a drive letter on Windows, where the tests run too).
fn resolve_program(name: &Path, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_absolute() || name.starts_with("/") {
        return Some(name.to_path_buf()).filter(|p| p.is_file());
    }
    dirs.iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// A sort key that orders the digit runs in a name by value (`1.9` before `1.10`).
fn version_key(name: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut rest = name;
    while !rest.is_empty() {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (num, tail) = rest.split_at(digits);
        let text_len = tail.find(|c: char| c.is_ascii_digit()).unwrap_or(tail.len());
        let (text, next) = tail.split_at(text_len);
        out.push((num.parse().unwrap_or(u64::MAX), text.to_string()));
        rest = next;
    }
    out
}

/// An AppImage of PhotoCraft by its file name (`PhotoCraft-1.2-x86_64.AppImage`, any case).
fn is_photocraft_appimage(p: &Path) -> bool {
    p.file_name().is_some_and(|n| is_photocraft_appimage_name(&n.to_string_lossy()))
}

/// [`is_photocraft_appimage`] for a file name.
fn is_photocraft_appimage_name(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("photocraft") && name.ends_with(".appimage")
}

/// The first application bundle in `mdfind` output (one path per line).
fn mdfind_app(output: &str) -> Option<PathBuf> {
    output.lines().map(str::trim).find(|l| l.ends_with(".app")).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file name with cmd.exe syntax in it goes to Explorer as one plain argument, not
    /// through a shell.
    #[test]
    fn windows_default_open_goes_through_explorer_not_cmd() {
        let path = r"C:/Edits/a & b ^c %PATH% | d.psd";
        let c = windows_default_command(path);
        assert_eq!(c.get_program(), "explorer.exe");
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, [r"C:\Edits\a & b ^c %PATH% | d.psd"]);
    }

    /// Open Original with several photos: one start of the editor with every file, which a
    /// single-window editor (DxO PhotoLab) needs to get them all.
    #[test]
    fn several_files_go_to_one_start_of_the_editor() {
        let paths = [r"D:\Pictures\a.dng".to_string(), r"D:\Pictures\b c.dng".to_string()];
        let args = |c: &Command| c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        let c = all_command(&Launcher::Program(PathBuf::from(r"C:\DxO\DxO.PhotoLab.exe")), &paths).unwrap();
        assert_eq!(c.get_program(), r"C:\DxO\DxO.PhotoLab.exe");
        assert_eq!(args(&c), paths);
        let c = all_command(&Launcher::MacApp("DxO PhotoLab 8".into()), &paths).unwrap();
        assert_eq!(
            (c.get_program().to_string_lossy().into_owned(), args(&c)),
            ("open".into(), vec!["-a".into(), "DxO PhotoLab 8".into(), paths[0].clone(), paths[1].clone()])
        );
        let c = all_command(&Launcher::Flatpak, &paths).unwrap();
        assert_eq!(args(&c), ["run", "--file-forwarding", PHOTOCRAFT_ID, "@@", &paths[0], &paths[1], "@@"]);
        assert!(all_command(&Launcher::Default, &paths).is_none(), "the system default opens them one by one");
    }

    #[test]
    fn windows_lookup_prefers_the_recorded_install_folder() {
        let env = |k: &str| match k {
            "ProgramFiles" => Some(r"C:\Program Files".to_string()),
            "LOCALAPPDATA" => Some(r"C:\Users\Simon\AppData\Local".to_string()),
            _ => None,
        };
        let c = windows_candidates(Some(r"D:\Apps\PhotoCraft\".into()), Some(r#""C:\Program Files\PhotoCraft\photocraft.exe""#.into()), env);
        let c: Vec<String> = c.iter().map(|p| p.to_string_lossy().replace('/', "\\")).collect();
        assert!(c[0].starts_with(r"D:\Apps\PhotoCraft") && c[0].ends_with("photocraft.exe"), "{c:?}");
        assert_eq!(c[1], r"C:\Program Files\PhotoCraft\photocraft.exe", "App Paths, quotes dropped");
        assert!(c[2].starts_with(r"C:\Program Files") && c[2].ends_with("photocraft.exe"), "{c:?}");
        assert!(c[3].contains("Programs") && c[3].ends_with("photocraft.exe"), "{c:?}");
        assert_eq!(c.len(), 4);
    }

    #[test]
    fn reg_query_output_is_read() {
        let out = "\r\nHKEY_LOCAL_MACHINE\\Software\\PhotoCraft\r\n    InstallDir    REG_SZ    C:\\Program Files\\PhotoCraft\\\r\n\r\n";
        assert_eq!(reg_value(out).as_deref(), Some(r"C:\Program Files\PhotoCraft\"));
        let default = "\r\nHKEY_LOCAL_MACHINE\\...\\photocraft.exe\r\n    (Default)    REG_SZ    C:\\Program Files\\PhotoCraft\\photocraft.exe\r\n";
        assert_eq!(reg_value(default).as_deref(), Some(r"C:\Program Files\PhotoCraft\photocraft.exe"));
        assert_eq!(reg_value("ERROR: The system was unable to find the specified registry key or value."), None);
    }

    #[test]
    fn desktop_entries_give_their_program() {
        let appimage = "[Desktop Entry]\nName=PhotoCraft\nExec=\"/home/simon/Apps/photocraft-1.2-linux-x86_64.AppImage\" %F\n";
        assert_eq!(desktop_exec(appimage), Some(PathBuf::from("/home/simon/Apps/photocraft-1.2-linux-x86_64.AppImage")));
        assert_eq!(desktop_exec("Exec=/opt/photocraft/photocraft %F\n"), Some(PathBuf::from("/opt/photocraft/photocraft")));
        assert_eq!(desktop_exec("Exec=photocraft %F\nTryExec=photocraft\n"), Some(PathBuf::from("photocraft")), "a bare name, for a PATH lookup");
        assert_eq!(desktop_exec("[Desktop Entry]\n"), None);
        let dirs = desktop_entry_dirs(|k| (k == "HOME").then(|| "/home/simon/".to_string()));
        assert_eq!(dirs[0], "/home/simon/.local/share/applications", "POSIX on every system");
        assert!(dirs.contains(&"/usr/share/applications".to_string()));
    }

    #[test]
    fn a_bare_exec_name_is_found_on_the_path() {
        let a = std::env::temp_dir().join(format!("lc-editors-a-{}", std::process::id()));
        let b = std::env::temp_dir().join(format!("lc-editors-b-{}", std::process::id()));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("photocraft"), b"").unwrap();
        let dirs = vec![a.clone(), b.clone()];
        assert_eq!(resolve_program(Path::new("photocraft"), &dirs), Some(b.join("photocraft")));
        assert_eq!(resolve_program(Path::new("nothere"), &dirs), None);
        let abs = b.join("photocraft");
        assert_eq!(resolve_program(&abs, &[]), Some(abs.clone()), "a path needs no PATH");
        assert_eq!(resolve_program(&b.join("missing"), &dirs), None);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn appimage_versions_sort_numerically() {
        let mut names = ["photocraft-1.10-x86_64.appimage", "photocraft-1.9-x86_64.appimage", "photocraft-1.2-x86_64.appimage"];
        names.sort_by_key(|n| version_key(n));
        assert_eq!(names[2], "photocraft-1.10-x86_64.appimage");
        assert_eq!(names[0], "photocraft-1.2-x86_64.appimage");
    }

    #[test]
    fn a_failed_open_is_an_error() {
        assert!(open_result(true, "").is_ok());
        assert!(open_result(false, "Unable to find application\n").is_err());
        assert!(open_result(false, "").is_err(), "even when it says nothing");
    }

    #[test]
    fn odd_detection_input_does_not_panic() {
        for text in ["", "Exec=", "Exec=\"", "Exec=\"\"", "\u{0}\u{fffd}", "Exec= %F", "[Desktop Entry]\nExec=\u{e9}\u{301}"] {
            let _ = desktop_exec(text);
            let _ = mdfind_app(text);
            let _ = reg_value(text);
        }
        for p in ["", "/", ".AppImage", "\u{e9}.appimage", "a/../b"] {
            let _ = is_photocraft_appimage(Path::new(p));
        }
        let _ = desktop_entry_dirs(|_| None);
        let _ = windows_candidates(None, Some("\"".into()), |_| None);
    }

    /// A computer outside the sandbox: its files and environment, answering the few commands the
    /// lookup runs, and recording them.
    struct FakeHost {
        files: Vec<&'static str>,
        /// Files the user can't execute.
        noexec: Vec<&'static str>,
        entries: Vec<(&'static str, &'static str)>,
        photocraft_flatpak: bool,
        /// What `printenv` prints.
        env: &'static str,
        calls: Vec<Vec<String>>,
    }

    impl FakeHost {
        fn new(files: &[&'static str]) -> Self {
            FakeHost {
                files: files.to_vec(),
                noexec: Vec::new(),
                entries: Vec::new(),
                photocraft_flatpak: false,
                env: "HOME=/home/sam\nPATH=/home/sam/bin:/usr/bin:relative\nXDG_DATA_DIRS=/usr/share:/home/sam/.local/share/flatpak/exports/share\n",
                calls: Vec::new(),
            }
        }

        fn run(&mut self, argv: &[String]) -> Option<HostOutput> {
            self.calls.push(argv.to_vec());
            // the host is Linux whatever this test runs on: a `\` here is a Windows join
            assert!(argv.iter().all(|a| !a.contains('\\')), "host paths are POSIX: {argv:?}");
            let out = |ok: bool, stdout: String| Some(HostOutput { ok, stdout });
            let args: Vec<&str> = argv.iter().map(String::as_str).collect();
            match args.as_slice() {
                ["flatpak", "info", id] => out(self.photocraft_flatpak && *id == PHOTOCRAFT_ID, String::new()),
                ["printenv"] => out(true, self.env.into()),
                ["head", "-v", "-c", _, files @ ..] => {
                    assert!(files.iter().all(|f| f.starts_with('/')), "no operand may read as an option: {files:?}");
                    // a header and the text of each file there; `/dev/null` is always there, empty
                    let read = |f: &&str| if *f == "/dev/null" { Some("") } else { self.entries.iter().find(|(p, _)| p == f).map(|(_, t)| *t) };
                    let text: String = files.iter().filter_map(|f| read(f).map(|t| format!("==> {f} <==\n{t}\n"))).collect();
                    out(files.iter().all(|f| read(f).is_some()), text)
                }
                ["find", "-L", rest @ ..] => {
                    let at = rest.iter().position(|a| *a == "-maxdepth")?;
                    let (operands, expr) = rest.split_at(at);
                    assert!(operands.iter().all(|o| o.starts_with('/')), "no operand may read as an option: {operands:?}");
                    // `/` as asked (never looked into), then the files
                    let mut found: Vec<&str> = operands.iter().copied().filter(|o| *o == "/" && expr.contains(&"/")).collect();
                    let missing =
                        operands.iter().filter(|o| **o != "/" && !self.files.iter().any(|f| f == *o || f.starts_with(&format!("{o}/")))).count();
                    if expr[1] == "0" {
                        found.extend(operands.iter().copied().filter(|o| self.files.contains(o)));
                    } else {
                        assert!(expr.contains(&"*photocraft*.appimage"), "{expr:?}");
                        // POSIX paths on every system, as on the host: split at `/` only
                        let inside = |f: &&str| operands.iter().any(|d| *d != "/" && f.rsplit_once('/').is_some_and(|(p, _)| p == *d));
                        found
                            .extend(self.files.iter().copied().filter(inside).filter(|f| host_file_name(f).is_some_and(is_photocraft_appimage_name)));
                    }
                    // listed again when not executable, if asked
                    let twice = expr.ends_with(&["-print", "!", "-executable", "-print"]);
                    let listing =
                        found.iter().map(|f| if twice && self.noexec.contains(f) { format!("{f}\n{f}\n") } else { format!("{f}\n") }).collect();
                    out(missing == 0, listing)
                }
                _ => None,
            }
        }

        fn launcher(&mut self, app: &str) -> Result<Launcher, String> {
            host_launcher(app, &mut |argv: &[String]| self.run(argv))
        }
    }

    /// LightCraft in a Flatpak finds PhotoCraft's Flatpak outside its sandbox and starts it there,
    /// the photo forwarded into PhotoCraft's sandbox (#4609).
    #[test]
    fn in_a_flatpak_photocraft_is_found_outside_the_sandbox() {
        let mut host = FakeHost::new(&[]);
        host.photocraft_flatpak = true;
        assert_eq!(host.launcher("PhotoCraft").unwrap(), Launcher::HostFlatpak);
        assert_eq!(host.calls.len(), 1, "the common case costs one question to the host");
        let path = "/home/sam/Pictures/a & b.psd".to_string();
        let c = host_command(&Launcher::HostFlatpak, std::slice::from_ref(&path)).unwrap().unwrap();
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(c.get_program(), "flatpak-spawn");
        assert_eq!(args[0], "--host");
        let rest = &args[args.iter().position(|a| a == "flatpak").unwrap()..];
        assert_eq!(rest, ["flatpak", "run", "--file-forwarding", PHOTOCRAFT_ID, "@@", &path, "@@"]);
    }

    /// Without its Flatpak, PhotoCraft is looked for outside the sandbox as natively: the host's
    /// PATH, then its desktop entries, then an AppImage, never in the sandbox's own folders.
    #[test]
    fn in_a_flatpak_the_other_installs_are_found_on_the_host() {
        let mut on_path = FakeHost::new(&["/usr/bin/photocraft"]);
        assert_eq!(on_path.launcher("photocraft").unwrap(), Launcher::HostProgram("/usr/bin/photocraft".into()));

        let mut by_entry = FakeHost::new(&["/home/sam/Apps/PhotoCraft-2.AppImage"]);
        by_entry.entries.push((
            "/home/sam/.local/share/applications/ai.storyteller.photocraft.desktop",
            "[Desktop Entry]\nExec=\"/home/sam/Apps/PhotoCraft-2.AppImage\" %F\n",
        ));
        assert_eq!(by_entry.launcher("PhotoCraft").unwrap(), Launcher::HostProgram("/home/sam/Apps/PhotoCraft-2.AppImage".into()));

        let mut appimage = FakeHost::new(&["/home/sam/Applications/PhotoCraft-1.9.AppImage", "/home/sam/.local/bin/photocraft-1.10-x86_64.AppImage"]);
        assert_eq!(
            appimage.launcher("PhotoCraft").unwrap(),
            Launcher::HostProgram("/home/sam/.local/bin/photocraft-1.10-x86_64.AppImage".into()),
            "the newest of both folders"
        );

        let mut none = FakeHost::new(&["/home/sam/Pictures/photocraft.AppImage"]);
        assert!(none.launcher("PhotoCraft").unwrap_err().contains("isn't installed"));
    }

    /// PhotoCraft on the host's PATH is found without reading desktop entries, which may be on a
    /// folder that doesn't answer and would use up the lookup's time.
    #[test]
    fn in_a_flatpak_the_path_is_asked_before_desktop_entries() {
        let mut host = FakeHost::new(&["/usr/bin/photocraft"]);
        assert_eq!(host.launcher("PhotoCraft").unwrap(), Launcher::HostProgram("/usr/bin/photocraft".into()));
        assert!(host.calls.iter().all(|c| c[0] != "head"), "{:?}", host.calls);
    }

    /// `flatpak-spawn` returns once it has asked, before the host starts the program, so a file
    /// there the user can't execute (a downloaded AppImage) would read as opened when nothing
    /// opens: it is told at the lookup, while an executable one further on is still used.
    #[test]
    fn in_a_flatpak_a_file_that_is_not_executable_is_told() {
        let mut appimage = FakeHost::new(&["/home/sam/Applications/PhotoCraft-2.AppImage"]);
        appimage.noexec = appimage.files.clone();
        let e = appimage.launcher("PhotoCraft").unwrap_err();
        assert!(e.contains("PhotoCraft-2.AppImage") && e.contains("isn't executable"), "{e}");

        let mut older = FakeHost::new(&["/home/sam/Applications/PhotoCraft-2.AppImage", "/home/sam/Applications/PhotoCraft-1.AppImage"]);
        older.noexec = vec!["/home/sam/Applications/PhotoCraft-2.AppImage"];
        assert_eq!(older.launcher("PhotoCraft").unwrap(), Launcher::HostProgram("/home/sam/Applications/PhotoCraft-1.AppImage".into()));

        let mut named = FakeHost::new(&["/opt/studio/retoucher", "/home/sam/bin/pixeltool", "/usr/bin/pixeltool"]);
        named.noexec = vec!["/opt/studio/retoucher", "/home/sam/bin/pixeltool"];
        assert!(named.launcher("/opt/studio/retoucher").unwrap_err().contains("isn't executable"));
        assert_eq!(named.launcher("pixeltool").unwrap(), Launcher::HostProgram("/usr/bin/pixeltool".into()), "a PATH search skips it");

        let mut on_path = FakeHost::new(&["/usr/bin/photocraft"]);
        on_path.noexec = on_path.files.clone();
        assert!(on_path.launcher("PhotoCraft").unwrap_err().contains("/usr/bin/photocraft"));
    }

    /// The AppImage search is the lookup's last question: a `flatpak-spawn` that fails there
    /// (nothing printed) is a host that couldn't be asked, not a missing PhotoCraft.
    #[test]
    fn in_a_flatpak_a_failed_appimage_search_is_not_a_missing_editor() {
        let mut host = FakeHost::new(&[]);
        let e = host_launcher("PhotoCraft", &mut |argv: &[String]| {
            if argv[0] == "find" && argv.iter().any(|a| a == "1") {
                return Some(HostOutput { ok: false, stdout: String::new() });
            }
            host.run(argv)
        })
        .unwrap_err();
        assert!(e.contains("couldn't be asked"), "{e}");
        // while a missing folder, with the other's files listed, is an answer
        let mut one_folder = FakeHost::new(&["/home/sam/.local/bin/photocraft.AppImage"]);
        assert_eq!(one_folder.launcher("PhotoCraft").unwrap(), Launcher::HostProgram("/home/sam/.local/bin/photocraft.AppImage".into()));
    }

    /// A desktop-entry read that gets no answer (no time left, a `flatpak-spawn` that fails and
    /// prints nothing) is a host that couldn't be asked: never read as no entry, which would end
    /// in "isn't installed" when an entry not read names PhotoCraft.
    #[test]
    fn in_a_flatpak_an_unanswered_desktop_entry_read_is_not_a_missing_editor() {
        // no answer in time, then a `flatpak-spawn` that fails and prints nothing
        for timed_out in [true, false] {
            let mut host = FakeHost::new(&[]);
            let mut appimage_asked = false;
            let e = host_launcher("PhotoCraft", &mut |argv: &[String]| {
                if argv[0] == "head" {
                    return if timed_out { None } else { Some(HostOutput { ok: false, stdout: String::new() }) };
                }
                appimage_asked |= argv[0] == "find" && argv.iter().any(|a| a == "1");
                host.run(argv)
            })
            .unwrap_err();
            assert!(e.contains("couldn't be asked"), "{e}");
            assert!(!appimage_asked, "it stops at the unanswered question");
        }
        // while missing entries, with the others read, are an answer
        let mut host = FakeHost::new(&["/opt/pc/photocraft"]);
        host.entries.push(("/usr/share/applications/ai.storyteller.photocraft.desktop", "[Desktop Entry]\nExec=/opt/pc/photocraft %F"));
        assert_eq!(host.launcher("PhotoCraft").unwrap(), Launcher::HostProgram("/opt/pc/photocraft".into()));
        let mut none = FakeHost::new(&[]);
        assert!(none.launcher("PhotoCraft").unwrap_err().contains("isn't installed"));
    }

    /// A folder twice on the host's PATH, or two desktop entries with the same program, name an
    /// executable file twice: `find` lists it once per operand, which must not read as a file
    /// that can't be executed.
    #[test]
    fn in_a_flatpak_a_program_named_twice_is_still_executable() {
        let mut path = FakeHost::new(&["/opt/studio/pixeltool"]);
        path.env = "HOME=/home/sam\nPATH=/opt/studio:/opt/studio/\n";
        assert_eq!(path.launcher("pixeltool").unwrap(), Launcher::HostProgram("/opt/studio/pixeltool".into()));

        let mut entries = FakeHost::new(&["/opt/pc/photocraft"]);
        let entry = "[Desktop Entry]\nExec=/opt/pc/photocraft %F\n";
        entries.entries.push(("/usr/share/applications/ai.storyteller.photocraft.desktop", entry));
        entries.entries.push(("/home/sam/.local/share/flatpak/exports/share/applications/ai.storyteller.photocraft.desktop", entry));
        assert_eq!(entries.launcher("PhotoCraft").unwrap(), Launcher::HostProgram("/opt/pc/photocraft".into()));

        // a file named twice that can't be executed is still told as such
        let mut blocked = FakeHost::new(&["/opt/studio/pixeltool"]);
        blocked.env = "PATH=/opt/studio:/opt/studio\n";
        blocked.noexec = blocked.files.clone();
        assert!(blocked.launcher("pixeltool").unwrap_err().contains("isn't executable"));
    }

    /// A host that can't be asked (no `flatpak-spawn`, no answer in time) is said, and the lookup
    /// stops at the first unanswered question instead of waiting on each.
    #[test]
    fn an_unreachable_host_is_reported_not_waited_on() {
        let mut calls = 0;
        let e = host_launcher("PhotoCraft", &mut |_: &[String]| {
            calls += 1;
            None
        })
        .unwrap_err();
        assert!(e.contains("Flatpak sandbox"), "{e}");
        assert_eq!(calls, 1);
    }

    /// The editor set in Settings is also started outside the sandbox, found there by name or
    /// path; one missing there is an error, not a silent no-op.
    #[test]
    fn in_a_flatpak_other_editors_are_found_on_the_host() {
        let mut host = FakeHost::new(&["/usr/bin/pixeltool", "/opt/studio/retoucher"]);
        assert_eq!(host.launcher("pixeltool").unwrap(), Launcher::HostProgram("/usr/bin/pixeltool".into()));
        assert_eq!(host.launcher("/opt/studio/retoucher").unwrap(), Launcher::HostProgram("/opt/studio/retoucher".into()));
        // a wrong full path is told as one: advice to give the full path would be no help
        let missing = host.launcher("/opt/missing/editor").unwrap_err();
        assert!(
            missing.contains("/opt/missing/editor") && missing.contains("check the path") && !missing.contains("give its full path"),
            "{missing}"
        );
        let unnamed = host.launcher("nosuchedit").unwrap_err();
        assert!(unnamed.contains("give its full path"), "{unnamed}");
        assert!(host.launcher("bin/pixeltool").is_err(), "a relative path means nothing outside the sandbox");
        assert!(host.launcher("-rf").is_err());
        assert!(host.launcher("/").is_err(), "the root folder is no editor");

        let paths = ["/home/sam/Pictures/a b.tif".to_string(), "/run/user/1000/doc/1a2b/c;d.tif".to_string()];
        let c = host_command(&Launcher::HostProgram("/usr/bin/pixeltool".into()), &paths).unwrap().unwrap();
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[args.len() - 3..], ["/usr/bin/pixeltool", &paths[0], &paths[1]], "each file one argument, no shell");
        assert!(all_command(&Launcher::HostProgram("/usr/bin/pixeltool".into()), &paths).is_none(), "only host_command starts it");
    }

    /// A `flatpak-spawn` that runs but fails outright (the permission taken away by an override)
    /// prints nothing and fails, as `find` does for a missing file: that is reported as a host
    /// that couldn't be asked, never as an editor that isn't there, whichever way it is named.
    #[test]
    fn a_failed_flatpak_spawn_is_not_a_missing_editor() {
        for app in ["/opt/studio/retoucher", "pixeltool", "PhotoCraft"] {
            let mut calls = 0;
            let e = host_launcher(app, &mut |_: &[String]| {
                calls += 1;
                Some(HostOutput { ok: false, stdout: String::new() })
            })
            .unwrap_err();
            assert!(e.contains("couldn't be asked"), "{app}: {e}");
            assert!(calls <= 2, "{app}: it stops at the first unanswered question");
        }
    }

    /// A file only the sandbox has can't reach an editor outside it: refused with why.
    #[test]
    fn a_file_inside_the_sandbox_is_not_handed_out() {
        for p in ["/tmp/edit.tif", "/var/tmp/x/edit.tif", "/app/share/x.tif"] {
            let e = host_command(&Launcher::HostFlatpak, &[p.to_string()]).unwrap_err();
            assert!(e.contains(p), "{e}");
        }
        assert!(host_command(&Launcher::HostFlatpak, &["/home/sam/.var/app/ai.storyteller.lightcraft/data/x.tif".to_string()]).is_ok());
        assert!(host_command(&Launcher::Flatpak, &["/home/sam/x.tif".to_string()]).unwrap().is_none());
    }

    /// A link to the sandbox's own `/tmp` is resolved outside to the computer's `/tmp`, another
    /// folder: refused too, while a link to a folder both have is forwarded as given.
    #[test]
    fn a_link_into_the_sandbox_is_not_handed_out() {
        let resolve = |p: &Path| {
            let p = p.to_str()?;
            Some(PathBuf::from(p.strip_prefix("/home/sam/Pictures/temp").map_or(p.to_string(), |rest| format!("/tmp{rest}"))))
        };
        assert!(sandbox_only("/home/sam/Pictures/temp/a.tif", resolve));
        assert!(!sandbox_only("/home/sam/Pictures/b.tif", resolve));
        let to_home = |_: &Path| Some(PathBuf::from("/var/home/sam/Pictures/b.tif"));
        assert!(!sandbox_only("/home/sam/Pictures/b.tif", to_home));
        assert!(sandbox_only("/tmp/a.tif", |_| None), "a path that can't be resolved is judged as given");
    }

    /// An editor that is found outside the sandbox but stops at once when started (a wrapper whose
    /// interpreter is missing) is reported with the files it was given, not counted as opened.
    #[cfg(unix)]
    #[test]
    fn in_a_flatpak_an_editor_that_fails_at_once_is_not_opened() {
        use lightcraft_ui_egui::FoundEditor;
        let mut host = FakeHost::new(&["/opt/studio/retoucher"]);
        let launcher = host.launcher("/opt/studio/retoucher").unwrap();
        assert_eq!(launcher, Launcher::HostProgram("/opt/studio/retoucher".into()), "the lookup finds it");
        // `flatpak-spawn` ends with the host program's status: here it can't start it
        let fails = |_: &Launcher, _: &[String]| -> Result<Option<Command>, String> {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 127"]);
            Ok(Some(c))
        };
        let mut found = Found { launcher, started: Vec::new(), host: fails };
        let paths = ["/home/sam/Pictures/a.tif".to_string(), "/home/sam/Pictures/b.tif".to_string()];
        found.open_all(&paths).unwrap();
        found.open("/home/sam/Pictures/c.tif").unwrap();
        let confirm = found.confirm().expect("the starts are watched");
        let failed = confirm();
        assert_eq!(failed.len(), 2, "both starts failed: {failed:?}");
        assert!(failed.iter().any(|(p, _)| p[..] == paths[..]), "{failed:?}");
        assert!(failed.iter().any(|(p, _)| p[..] == ["/home/sam/Pictures/c.tif".to_string()]), "{failed:?}");
        assert!(failed.iter().all(|(_, why)| why.contains("stopped as soon as it was started")), "{failed:?}");
        assert!(found.confirm().is_none(), "each start is watched once");

        // one that ends without an error (it handed the file to a window already open) opened
        let hands_over = |_: &Launcher, _: &[String]| -> Result<Option<Command>, String> {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 0"]);
            Ok(Some(c))
        };
        let mut found = Found { launcher: Launcher::HostFlatpak, started: Vec::new(), host: hands_over };
        found.open("/home/sam/Pictures/a.tif").unwrap();
        assert!(found.confirm().map(|confirm| confirm()).is_some_and(|failed| failed.is_empty()));
    }

    /// An editor still running when the watch ends opened: it is left to run, not stopped.
    #[cfg(unix)]
    #[test]
    fn an_editor_still_running_after_the_watch_runs_on() {
        let dir = std::env::temp_dir().join(format!("lc-editor-runs-on-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("still-ran");
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 0.5; echo done > \"$0\""]).arg(&mark);
        let started = vec![Started { paths: vec!["/home/sam/a.tif".into()], child: c.spawn().unwrap() }];
        assert!(watch_starts(started, Duration::from_millis(50), spawn_reaper).is_empty(), "a running editor counts as opened");
        let until = Instant::now() + Duration::from_secs(20);
        while !mark.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(mark.exists(), "the editor ran on after the watch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The system can't start a thread to reap an editor still running when the watch ends: what
    /// the watch found is still told (a start that failed stays failed), and the editor runs on.
    #[cfg(unix)]
    #[test]
    fn a_reaper_that_cant_start_loses_nothing_the_watch_found() {
        let no_thread = |_: Box<dyn FnOnce() + Send>| -> std::io::Result<()> { Err(std::io::Error::other("no more threads")) };
        let start = |script: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c.spawn().unwrap()
        };
        let started = vec![
            Started { paths: vec!["/home/sam/a.tif".into()], child: start("exit 127") },
            Started { paths: vec!["/home/sam/b.tif".into()], child: start("sleep 2") },
        ];
        let failed = watch_starts(started, Duration::from_millis(500), no_thread);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].0, vec!["/home/sam/a.tif".to_string()], "{failed:?}");
    }

    /// A computer that can't start another thread makes a host question no answer, at once: the
    /// question is stopped (it doesn't go on to do what it was asked), nothing panics, and the
    /// lookup says the host couldn't be asked.
    #[cfg(unix)]
    #[test]
    fn a_host_question_without_a_thread_is_no_answer() {
        let no_thread = |_: Box<dyn FnOnce() + Send>| -> std::io::Result<()> { Err(std::io::Error::other("no more threads")) };
        let dir = std::env::temp_dir().join(format!("lc-no-thread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("went-on");
        let _ = std::fs::remove_file(&marker);
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 1; echo / > \"$0\"; echo /"]).arg(&marker);
        let budget = Duration::from_secs(20);
        let start = Instant::now();
        assert!(run_until_with(c, start + budget, no_thread).is_none());
        assert!(start.elapsed() < budget / 2, "no answer at once, not at the deadline");
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "the question was stopped");
        let e = host_launcher("/opt/studio/retoucher", &mut |argv: &[String]| {
            let mut c = Command::new("printf");
            c.arg(argv.join("\n"));
            run_until_with(c, Instant::now() + budget, no_thread)
        })
        .unwrap_err();
        assert!(e.contains("couldn't be asked"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// In a Flatpak an editor is looked for outside the sandbox, which can take seconds: the check
    /// hands that lookup back to be run off the interface thread. The system default (nothing to
    /// look for) and an editor outside a Flatpak are known at once.
    #[test]
    fn in_a_flatpak_the_editor_is_looked_for_later() {
        use lightcraft_ui_egui::EditorCheck;
        assert!(matches!(check_in("/opt/studio/retoucher", true), Ok(EditorCheck::Lookup(_))));
        assert!(matches!(check_in("PhotoCraft", true), Ok(EditorCheck::Lookup(_))));
        assert!(matches!(check_in(" ", true), Ok(EditorCheck::Found(Some(_)))));
        assert!(matches!(check_in("/opt/studio/retoucher", false), Ok(EditorCheck::Found(Some(_)))));
    }

    /// An editor outside the sandbox refuses only the files the sandbox alone has, one by one, so
    /// the others of a selection still open; an editor started directly refuses none.
    #[test]
    fn only_files_inside_the_sandbox_are_refused() {
        use lightcraft_ui_egui::FoundEditor;
        let outside = Found::new(Launcher::HostProgram("/usr/bin/pixeltool".into()));
        assert!(outside.refuses("/tmp/edit.tif").is_some_and(|why| why.contains("/tmp/edit.tif")));
        assert!(outside.refuses("/home/sam/Pictures/b.tif").is_none());
        assert!(Found::new(Launcher::Program("/usr/bin/pixeltool".into())).refuses("/tmp/edit.tif").is_none());
    }

    /// A host command that doesn't finish is given up at the deadline.
    #[cfg(unix)]
    #[test]
    fn a_host_command_that_hangs_is_given_up() {
        let mut c = Command::new("sleep");
        c.arg("30");
        let start = Instant::now();
        assert!(run_until(c, start + Duration::from_millis(200)).is_none());
        assert!(start.elapsed() < Duration::from_secs(30));
        let mut c = Command::new("printf");
        c.arg("a\nb");
        let out = run_until(c, Instant::now() + Duration::from_secs(20)).unwrap();
        assert!(out.ok && out.stdout.contains('b'));
    }

    #[test]
    fn other_editors_are_used_as_named() {
        assert_eq!(launcher("").unwrap(), Launcher::Default);
        assert_eq!(launcher("  ").unwrap(), Launcher::Default);
        let named = launcher("/usr/bin/gimp").unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(named, Launcher::MacApp("/usr/bin/gimp".into()));
        } else {
            assert_eq!(named, Launcher::Program("/usr/bin/gimp".into()));
        }
    }
}
