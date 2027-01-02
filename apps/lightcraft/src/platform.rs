use crate::dialog_filter::FileDialogExt as _;
use lightcraft_ui_egui::pick::PickKind;

/// The desktop `open_url` service: an `https://` link goes to the default browser through
/// [`open_url_command`], started by [`launch`] and not waited for.
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    open_url_with(url, open_url_command)
}

/// [`open_url`] with the opener command supplied per call, so a test can drive the whole handler
/// (the `https://` check, then [`launch`]) with a fake opener and no change to the process-wide `PATH`.
pub(crate) fn open_url_with(url: &str, opener: impl FnOnce(&str) -> std::process::Command) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("only https links are opened".into());
    }
    launch(opener(url))
}

/// The command that opens `url` in the default browser on this system.
pub(crate) fn open_url_command(url: &str) -> std::process::Command {
    let mut c = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(target_os = "windows") {
        windows_open_url_command(url)
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    crate::window_gpu::strip_relaunch_env(&mut c);
    c
}

/// Start `cmd` (a link opener: `open`, `xdg-open`, `rundll32`) and return without waiting for it.
/// One that can't start is an error, as before; its exit is waited for on a thread of its own, so
/// it is reaped, and a failure is logged. Waiting on the UI thread froze LightCraft for as long as
/// an opener that stays attached to the browser ran (some `xdg-open` set-ups do; review of #3694).
pub(crate) fn launch(mut cmd: std::process::Command) -> Result<(), String> {
    crate::window_gpu::strip_relaunch_env(&mut cmd);
    let program = cmd.get_program().to_string_lossy().to_string();
    let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    let waiter = std::thread::Builder::new().name("lc-open-url".into()).spawn(move || match child.wait() {
        Ok(s) if !s.success() => log::warn!("{program} exited with {s}"),
        Err(e) => log::warn!("{program}: {e}"),
        Ok(_) => {}
    });
    if let Err(e) = waiter {
        // the opener runs anyway; it is only not reaped until LightCraft exits
        log::warn!("open: no thread to wait for the opener ({e})");
    }
    Ok(())
}

/// The Windows command that opens `url` in the default browser. `explorer <url>` opened File
/// Explorer instead for links with a query or fragment, like the Map button's OpenStreetMap link
/// (issue #234). The URL protocol handler hands the URL to the browser as is; no shell runs, so
/// `?`, `&` and `#` need no escaping.
pub(crate) fn windows_open_url_command(url: &str) -> std::process::Command {
    let mut c = std::process::Command::new("rundll32");
    crate::window_gpu::strip_relaunch_env(&mut c);
    c.args(["url.dll,FileProtocolHandler", url]);
    c
}

/// Explorer's `/select,<path>` switch (issue #272). Explorer parses its own command line and only
/// selects the file when the path after the comma is quoted (`/select,"C:\My Photos\a.jpg"`),
/// spelled with backslashes and free of the verbatim prefix (`\\?\`, `\\?\UNC\`) that
/// `canonicalize` adds; given anything else it opens Documents. Windows file names can't contain
/// `"`; a path that does anyway (a hostile catalog) has them dropped, so the raw command line
/// always holds exactly this one argument.
pub(crate) fn explorer_select_arg(path: &str) -> String {
    let path = path.replace('/', "\\").replace('"', "");
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path.as_str()).to_string(),
    };
    format!("/select,\"{path}\"")
}

/// `explorer /select,"<path>"`. Rust's own argument quoting wraps the whole switch in quotes
/// (`"/select,C:\My Photos\a.jpg"`) whenever the path has a space, which Explorer doesn't
/// recognise, so on Windows the switch goes on the command line exactly as built.
pub(crate) fn explorer_select_command(path: &str) -> std::process::Command {
    let mut c = std::process::Command::new("explorer");
    crate::window_gpu::strip_relaunch_env(&mut c);
    let arg = explorer_select_arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(arg);
    }
    #[cfg(not(windows))]
    {
        c.arg(arg);
    }
    c
}

/// `file://` URI for `org.freedesktop.FileManager1.ShowItems` (issue #4652). Percent-encodes
/// every byte outside the unreserved set, so spaces and non-ASCII names survive the D-Bus call.
/// Absolute paths (`/photos/a b.jpg`) become `file:///photos/a%20b.jpg`; a relative path is
/// resolved against the working directory first, so Help ▸ Open Log Folder with a relative
/// `LIGHTCRAFT_CONFIG_DIR` (`settings/logs/lightcraft.log`) never mints `file://settings/...`
/// with `settings` as the URI authority. A non-absolute path is never passed in by the reveal
/// helpers: when the working directory can't be read they open a folder instead.
pub(crate) fn file_uri(path: impl AsRef<std::path::Path>) -> String {
    encode_file_uri(&absolute_for_reveal(path.as_ref()))
}

/// `file_uri` with an explicit base directory for relative paths, so tests need not change the
/// process working directory.
#[cfg(all(test, unix))]
pub(crate) fn file_uri_in(path: &std::path::Path, base: &std::path::Path) -> String {
    encode_file_uri(&absolute_in(path, base))
}

/// The native bytes of `path`: exact on Unix (a non-UTF-8 name keeps its bytes), lossy elsewhere.
fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn encode_file_uri(absolute: &std::path::Path) -> String {
    let bytes = path_bytes(absolute);
    let mut out = String::with_capacity(bytes.len() + 7);
    out.push_str("file://");
    for byte in &bytes {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(*byte as char),
            _ => {
                out.push('%');
                out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0').to_ascii_uppercase());
                out.push(char::from_digit(u32::from(byte & 0xF), 16).unwrap_or('0').to_ascii_uppercase());
            }
        }
    }
    out
}

/// The path a reveal works with (review on #4653): a relative path joined onto the working
/// directory, so the `file://` URI's authority is never a directory name. No `canonicalize`
/// and no existence check, so a deleted file still reveals its parent folder; the working
/// directory is read fresh on every call (no cache). Absolute paths pass through untouched.
fn absolute_for_reveal(path: &std::path::Path) -> std::path::PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir().map(|cwd| absolute_in(path, &cwd)).unwrap_or_else(|_| path.to_path_buf())
}

fn absolute_in(path: &std::path::Path, base: &std::path::Path) -> std::path::PathBuf {
    if path.is_absolute() { path.to_path_buf() } else { base.join(path) }
}

/// How long a reveal waits for `ShowItems`, connecting to the session bus included.
#[cfg(target_os = "linux")]
const SHOW_ITEMS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// `ShowItems` on the running file manager via D-Bus (Linux only: `zbus` is a Linux dependency).
/// When no installed file manager provides `org.freedesktop.FileManager1`, or the call fails or
/// times out, this returns an error and the caller falls back to `xdg-open`. The call runs on its
/// own thread because zbus's method timeout does not cover the connect and handshake; a thread
/// still stuck there at the deadline is left behind.
#[cfg(target_os = "linux")]
pub(crate) fn linux_show_items(uris: &[String]) -> Result<(), String> {
    let uris = uris.to_vec();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lc-reveal-dbus".into())
        .spawn(move || {
            let _ = tx.send(show_items_on_bus(uris));
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(SHOW_ITEMS_DEADLINE).map_err(|_| "the session bus did not answer".to_string())?
}

#[cfg(target_os = "linux")]
fn show_items_on_bus(uris: Vec<String>) -> Result<(), String> {
    let connection = zbus::blocking::connection::Builder::session()
        .map_err(|e| e.to_string())?
        .method_timeout(std::time::Duration::from_secs(2))
        .build()
        .map_err(|e| e.to_string())?;
    let proxy =
        zbus::blocking::Proxy::new(&connection, "org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1")
            .map_err(|e| e.to_string())?;
    let startup_id = "";
    proxy.call::<_, _, ()>("ShowItems", &(uris, startup_id)).map_err(|e| e.to_string())?;
    Ok(())
}

/// Open `dir` with the default handler (`xdg-open`), as the reveal fallback did before #4652.
/// Only called on Linux/FreeBSD (see `linux_reveal_one`); kept unconditional so the Windows and
/// macOS builds still reference the reveal helpers (runtime `cfg!` dispatch in `session`).
/// Waits only briefly for the opener (`REVEAL_OPEN_GRACE`): a failure that shows up in that time is
/// reported (review on #4653), but an opener that stays up until the file manager closes counts as
/// started, so the task's activity row ends and a later failure is not reported. Safe because the
/// reveal runs on a worker thread (`Services::reveal_many`), never the UI thread (issue #4658).
fn xdg_open_dir(dir: &std::path::Path) -> Result<(), String> {
    let mut c = std::process::Command::new("xdg-open");
    crate::window_gpu::strip_relaunch_env(&mut c);
    let child = c.arg(dir).spawn().map_err(|e| e.to_string())?;
    wait_briefly(child, REVEAL_OPEN_GRACE)
}

/// How long a reveal waits for `xdg-open` to fail before treating it as started.
const REVEAL_OPEN_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Poll `child` for up to `grace`: a non-zero exit in that time is an error, a zero exit or a
/// child still running is `Ok`. A child still running, or one that can't be polled, is reaped on
/// a helper thread.
fn wait_briefly(mut child: std::process::Child, grace: std::time::Duration) -> Result<(), String> {
    let deadline = std::time::Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("opening the folder failed: {status}")),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(25)),
            Ok(None) => {
                reap_in_background(child);
                return Ok(());
            }
            Err(e) => {
                reap_in_background(child);
                return Err(e.to_string());
            }
        }
    }
}

/// Wait for `child` on its own thread, so it doesn't stay a zombie.
fn reap_in_background(mut child: std::process::Child) {
    let reaper = std::thread::Builder::new().name("lc-reap-child".into()).spawn(move || {
        let _ = child.wait();
    });
    if let Err(e) = reaper {
        // the child is only not reaped until LightCraft exits
        log::warn!("no thread to wait for a child process ({e})");
    }
}

/// The folder a reveal falls back to opening when selection fails (issue #4652): the file's
/// parent, or `"."` when the path has none (a bare `a.jpg` has the empty parent). Extracted so the batch fallback opens it directly
/// instead of retrying `ShowItems` for the first file.
pub(crate) fn parent_dir_for(path: impl AsRef<std::path::Path>) -> std::path::PathBuf {
    path.as_ref().parent().filter(|parent| !parent.as_os_str().is_empty()).map(std::path::Path::to_path_buf).unwrap_or_else(|| ".".into())
}

/// Reveal one path with the backends injected, so tests count `ShowItems` attempts without a
/// session bus. A folder opens itself (before #4652 its parent opened); a file is selected once,
/// and when that fails its parent opens. A path that stays relative (no working directory) has
/// no `file://` URI, so its parent opens without a `ShowItems` call.
pub(crate) fn reveal_one_with(
    path: &str,
    show_items: impl Fn(&[String]) -> Result<(), String>,
    open_dir: impl Fn(&std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    let resolved = absolute_for_reveal(std::path::Path::new(path));
    if !resolved.is_absolute() {
        return open_dir(&parent_dir_for(&resolved));
    }
    if resolved.is_dir() {
        return open_dir(&resolved);
    }
    let uri = file_uri(&resolved);
    if show_items(std::slice::from_ref(&uri)).is_ok() {
        return Ok(());
    }
    open_dir(&parent_dir_for(&resolved))
}

/// Reveal several files with the backends injected (see `reveal_one_with`): one `ShowItems`
/// call selects them in the same window; when that fails the first file's folder opens
/// directly (callers put the folder to prefer first, see `show_in_finder`), and the result
/// counts the files in other folders, which that window does not show. The fallback never
/// retries `ShowItems` for the first file, so an unresponsive file manager costs at most one
/// reply timeout per reveal.
pub(crate) fn reveal_files_with(
    paths: &[String],
    show_items: impl Fn(&[String]) -> Result<(), String>,
    open_dir: impl Fn(&std::path::Path) -> Result<(), String>,
) -> Result<lightcraft_ui_egui::Revealed, String> {
    use lightcraft_ui_egui::Revealed;
    if paths.is_empty() {
        return Err("no photo selected".into());
    }
    if paths.len() == 1 {
        return reveal_one_with(&paths[0], show_items, open_dir).map(|()| Revealed::All);
    }
    let resolved: Vec<std::path::PathBuf> = paths.iter().map(|path| absolute_for_reveal(std::path::Path::new(path))).collect();
    // a path that stays relative (no working directory) has no `file://` URI
    if resolved.iter().all(|path| path.is_absolute()) {
        let uris: Vec<String> = resolved.iter().map(file_uri).collect();
        if show_items(&uris).is_ok() {
            return Ok(Revealed::All);
        }
    }
    let folder = if resolved[0].is_dir() { resolved[0].clone() } else { parent_dir_for(&resolved[0]) };
    open_dir(&folder)?;
    let missed = resolved.iter().filter(|path| **path != folder && parent_dir_for(path) != folder).count();
    if missed == 0 {
        return Ok(Revealed::All);
    }
    Ok(Revealed::OneFolder { folder: folder.to_string_lossy().into_owned(), missed })
}

/// Reveal one path on Linux/FreeBSD (issue #4652): a folder opens itself, a file is selected in
/// the file manager and only falls back to opening its parent folder. Unconditional (with the
/// D-Bus attempt Linux-only) so every platform build references it via `session`'s runtime `cfg!`.
pub(crate) fn linux_reveal_one(path: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return reveal_one_with(path, linux_show_items, xdg_open_dir);
    #[cfg(not(target_os = "linux"))]
    return reveal_one_with(path, |_: &[String]| Err("unsupported".into()), xdg_open_dir);
}

/// Reveal several files on Linux (issue #4652): one `ShowItems` call selects them in the same
/// window; when that fails it opens the first file's folder and says how many files are in
/// other folders. Unconditional (D-Bus attempt Linux-only) so every platform build references it.
pub(crate) fn linux_reveal_files(paths: &[String]) -> Result<lightcraft_ui_egui::Revealed, String> {
    #[cfg(target_os = "linux")]
    return reveal_files_with(paths, linux_show_items, xdg_open_dir);
    #[cfg(not(target_os = "linux"))]
    return reveal_files_with(paths, |_: &[String]| Err("unsupported".into()), xdg_open_dir);
}
/// The file dialogs' parent, set once the window exists (`services`). A dialog with a parent is
/// a child of the app's window; without one, the xdg-desktop-portal picker on Wayland is a stray
/// top-level ("Failed to associate portal window with parent window" in the portal's log): a
/// tiling compositor puts it beside the app, and a fullscreen window hides it entirely, so
/// Import Photos… looks like a hang. rfd exports the Wayland surface through xdg_foreign itself;
/// `FileDialog` is `Clone` and `Send`, so one parented template serves every picker, including
/// the one on its own thread (#191). On Windows a dialog without an owner, opened from that
/// thread, could open behind a maximized window: Import from Folder… then seemed to do nothing,
/// and as its dialog was still waiting, clicking it again did nothing either. Owned, it opens in
/// front of the window, modal to it as Windows' own dialogs are. Not set on macOS, where a
/// parented dialog becomes a sheet.
static DIALOG_PARENT: std::sync::OnceLock<rfd::FileDialog> = std::sync::OnceLock::new();

/// Makes the app's window the parent of the file dialogs.
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
pub(crate) fn set_dialog_parent(cc: &eframe::CreationContext<'_>) {
    let _ = DIALOG_PARENT.set(rfd::FileDialog::new().set_parent(cc));
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        if let Ok(RawWindowHandle::Win32(window)) = cc.window_handle().map(|window| window.as_raw()) {
            let _ = WINDOW.set(window.hwnd.get());
        }
    }
}

/// [`DIALOG_PARENT`]'s window, for [`FileDialog::open`].
#[cfg(windows)]
static WINDOW: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

/// A file dialog owned by the app's window, or a plain one before the window exists. On macOS the
/// menu bar makes way for the panel's editing keys from here until the dialog has closed
/// ([`crate::panel_menu`]), so call it on the main thread; the dialog may then run on another.
pub(crate) fn file_dialog() -> FileDialog {
    FileDialog {
        dialog: DIALOG_PARENT.get().cloned().unwrap_or_default(),
        #[cfg(windows)]
        own: lightcraft_cameras::open_dialog::OpenDialog { parent: WINDOW.get().copied(), ..Default::default() },
        #[cfg(target_os = "macos")]
        _menu: crate::panel_menu::enter(),
    }
}

/// `rfd`'s file dialog for this app: every dialog is one of these (a test checks it), so none
/// misses the parent window, the any-case filters or the panel's editing keys.
pub(crate) struct FileDialog {
    dialog: rfd::FileDialog,
    /// The same dialog for [`Self::open`].
    #[cfg(windows)]
    own: lightcraft_cameras::open_dialog::OpenDialog,
    /// Dropped once the dialog has closed.
    #[cfg(target_os = "macos")]
    _menu: Option<crate::panel_menu::PanelOpen>,
}

impl FileDialog {
    fn with(mut self, change: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog) -> Self {
        self.dialog = change(self.dialog);
        self
    }
    pub(crate) fn set_title(self, title: impl Into<String>) -> Self {
        let title = title.into();
        #[cfg(windows)]
        let own = lightcraft_cameras::open_dialog::OpenDialog { title: Some(title.clone()), ..self.own };
        #[cfg(windows)]
        let this = Self { own, ..self };
        #[cfg(not(windows))]
        let this = self;
        this.with(|d| d.set_title(title))
    }
    pub(crate) fn add_filter_nocase(self, name: impl Into<String>, exts: &[&str]) -> Self {
        let name = name.into();
        #[cfg(windows)]
        let filter = Some((name.clone(), exts.iter().map(|e| (*e).to_owned()).collect()));
        #[cfg(windows)]
        let this = Self { own: lightcraft_cameras::open_dialog::OpenDialog { filter, ..self.own }, ..self };
        #[cfg(not(windows))]
        let this = self;
        this.with(|d| d.add_filter_nocase(name, exts))
    }
    pub(crate) fn set_file_name(self, name: impl Into<String>) -> Self {
        self.with(|d| d.set_file_name(name))
    }
    pub(crate) fn set_directory(self, dir: impl AsRef<std::path::Path>) -> Self {
        #[cfg(windows)]
        let own = lightcraft_cameras::open_dialog::OpenDialog { folder: Some(dir.as_ref().to_path_buf()), ..self.own };
        #[cfg(windows)]
        let this = Self { own, ..self };
        #[cfg(not(windows))]
        let this = self;
        this.with(|d| d.set_directory(dir))
    }
    // (cloned: `self`, and with it `_menu`, lives until the dialog has closed)
    fn pick_file(self) -> Option<std::path::PathBuf> {
        self.dialog.clone().pick_file()
    }
    fn pick_files(self) -> Option<Vec<std::path::PathBuf>> {
        self.dialog.clone().pick_files()
    }
    fn pick_folder(self) -> Option<std::path::PathBuf> {
        self.dialog.clone().pick_folder()
    }
    /// Choose what `kind` says to open: nothing when cancelled, and why not when what was chosen can't be opened. On
    /// Windows that is LightCraft's own dialog: `rfd` takes files on a camera or phone, which have no path, for a
    /// cancelled one.
    pub(crate) fn open(self, kind: PickKind) -> Result<Vec<std::path::PathBuf>, lightcraft_ui_egui::pick::Unusable> {
        #[cfg(windows)]
        {
            use lightcraft_cameras::open_dialog::{OpenKind, Opened};
            use lightcraft_ui_egui::pick::Unusable;
            let mut own = self.own.clone();
            own.kind = match kind {
                PickKind::Files => OpenKind::Files,
                PickKind::Folder => OpenKind::Folder,
                PickKind::File | PickKind::Save => OpenKind::File,
            };
            match own.show() {
                Ok(Opened::Paths(paths)) => return Ok(paths),
                Ok(Opened::Cancelled) => return Ok(Vec::new()),
                Ok(Opened::NoPath) => return Err(Unusable::NoPath),
                Ok(Opened::Failed(e)) => return Err(Unusable::Failed(e)),
                Err(e) => log::warn!("the Open dialog couldn't be shown ({e}); trying another"),
            }
        }
        Ok(match kind {
            PickKind::Files => self.pick_files().unwrap_or_default(),
            PickKind::Folder => self.pick_folder().into_iter().collect(),
            PickKind::File | PickKind::Save => self.pick_file().into_iter().collect(),
        })
    }
    pub(crate) fn save_file(self) -> Option<std::path::PathBuf> {
        self.dialog.clone().save_file()
    }
}
