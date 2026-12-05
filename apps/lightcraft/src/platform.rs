/// The Windows command that opens `url` in the default browser. `explorer <url>` opened File
/// Explorer instead for links with a query or fragment, like the Map button's OpenStreetMap link
/// (issue #234). The URL protocol handler hands the URL to the browser as is; no shell runs, so
/// `?`, `&` and `#` need no escaping.
pub(crate) fn windows_open_url_command(url: &str) -> std::process::Command {
    let mut c = std::process::Command::new("rundll32");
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
/// with `settings` as the URI authority.
pub(crate) fn file_uri(path: &str) -> String {
    let absolute = absolute_for_reveal(path);
    let mut out = String::with_capacity(absolute.len() + 7);
    out.push_str("file://");
    for byte in absolute.as_bytes() {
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
fn absolute_for_reveal(path: &str) -> String {
    let candidate = std::path::Path::new(path);
    if candidate.is_absolute() {
        return path.to_string();
    }
    std::env::current_dir().map(|cwd| cwd.join(candidate).to_string_lossy().to_string()).unwrap_or_else(|_| path.to_string())
}

/// `ShowItems` on the running file manager via D-Bus (Linux only: `zbus` is a Linux dependency).
/// Thunar and other managers without `FileManager1` answer with an error and the caller falls
/// back to `xdg-open`.
#[cfg(target_os = "linux")]
pub(crate) fn linux_show_items(uris: &[String]) -> Result<(), String> {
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
/// Never waits for the file manager (issue #4658): the old `.status()` blocked the command until
/// its window closed. The child is reaped on a thread so no zombie is left behind.
fn xdg_open_dir(dir: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("xdg-open").arg(dir).spawn().map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The folder a reveal falls back to opening when selection fails (issue #4652): the file's
/// parent, or `"."` when the path has none. Extracted so the batch fallback opens it directly
/// instead of retrying `ShowItems` for the first file.
pub(crate) fn parent_dir_for(path: &str) -> String {
    std::path::Path::new(path).parent().map(|parent| parent.to_string_lossy().to_string()).unwrap_or_else(|| ".".into())
}

/// A `ShowItems` failure that means the file manager is still starting (D-Bus activation on a
/// cold start) rather than missing: the manager may yet show the files, so the caller treats
/// the request as asked and skips the `xdg-open` fallback, which would otherwise open a second
/// window next to the manager's own (review on #4653).
///
/// A terminal `org.freedesktop.DBus.Error.TimedOut` reply is different: the bus dropped the
/// queued `ShowItems` without delivering it, so no window opens (review on #4661). That failure
/// carries its D-Bus error name, so match on the name, not only on "timed out" text: only a
/// timeout without the terminal name counts as still pending.
fn is_activation_timeout(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if !(lower.contains("timeout") || lower.contains("timed out")) {
        return false;
    }
    !error.contains("org.freedesktop.DBus.Error.TimedOut")
}

/// Reveal one path with the backends injected, so tests count `ShowItems` attempts without a
/// session bus. A folder opens as before; a file is selected once, then its parent opens.
/// A still-pending activation timeout counts as asked (no fallback): the manager is starting
/// and may yet show the file, and opening the parent as well would leave two windows. A terminal
/// `TimedOut` reply falls back to the parent instead: the bus dropped the request, so no window
/// opens (review on #4661).
pub(crate) fn reveal_one_with(
    path: &str,
    show_items: impl Fn(&[String]) -> Result<(), String>,
    open_dir: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    let resolved = absolute_for_reveal(path);
    if std::path::Path::new(&resolved).is_dir() {
        return open_dir(&resolved);
    }
    let uri = file_uri(&resolved);
    match show_items(std::slice::from_ref(&uri)) {
        Ok(()) => Ok(()),
        Err(error) if is_activation_timeout(&error) => Ok(()),
        Err(_) => open_dir(&parent_dir_for(&resolved)),
    }
}

/// Reveal several files with the backends injected (see `reveal_one_with`): one `ShowItems`
/// call selects them in the same window; when that fails the first file's folder opens
/// directly. The fallback never retries `ShowItems` for the first file, so an unresponsive
/// file manager costs at most one reply timeout on one UI command. A still-pending activation
/// timeout counts as asked (see `is_activation_timeout`): no fallback, no second window; a
/// terminal `TimedOut` reply falls back like any other failure.
pub(crate) fn reveal_files_with(
    paths: &[String],
    show_items: impl Fn(&[String]) -> Result<(), String>,
    open_dir: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("no photo selected".into());
    }
    if paths.len() == 1 {
        return reveal_one_with(&paths[0], show_items, open_dir);
    }
    let resolved: Vec<String> = paths.iter().map(|path| absolute_for_reveal(path)).collect();
    let uris: Vec<String> = resolved.iter().map(|path| file_uri(path)).collect();
    match show_items(&uris) {
        Ok(()) => Ok(()),
        Err(error) if is_activation_timeout(&error) => Ok(()),
        Err(_) => {
            if std::path::Path::new(&resolved[0]).is_dir() {
                return open_dir(&resolved[0]);
            }
            open_dir(&parent_dir_for(&resolved[0]))
        }
    }
}

/// Reveal one path on Linux/FreeBSD (issue #4652): a folder opens as before, a file is selected
/// in the file manager and only falls back to opening its parent folder. Blocking: the D-Bus
/// round trip (connect plus up to the 2 s `ShowItems` method timeout) runs on the UI thread only
/// through the background task in `show_in_finder`/`open_log_folder` (reviews on #4653 and
/// #4661), so a slowly starting file manager never stops the window. The `Result` is definitive
/// again: a worker failure reaches the UI as a toast instead of a discarded `let _`.
/// Unconditional (with the D-Bus attempt Linux-only) so every platform build references it via
/// `session`'s runtime `cfg!`.
pub(crate) fn linux_reveal_one(path: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        reveal_one_with(path, linux_show_items, xdg_open_dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        reveal_one_with(path, |_: &[String]| Err("unsupported".into()), xdg_open_dir)
    }
}

/// Reveal several files on Linux (issue #4652): one `ShowItems` call selects them in the same
/// window; without the service it opens the first file's folder, as a single reveal did before.
/// Blocking like `linux_reveal_one`, for the same background task to run: the command never waits
/// on D-Bus on the UI thread. Unconditional (D-Bus attempt Linux-only) so every platform build
/// references it.
pub(crate) fn linux_reveal_files(paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("no photo selected".into());
    }
    #[cfg(target_os = "linux")]
    {
        reveal_files_with(paths, linux_show_items, xdg_open_dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        reveal_files_with(paths, |_: &[String]| Err("unsupported".into()), xdg_open_dir)
    }
}
/// The file dialogs' parent, set once the window exists (`services`). A dialog with a parent is
/// a child of the app's window; without one, the xdg-desktop-portal picker on Wayland is a stray
/// top-level ("Failed to associate portal window with parent window" in the portal's log): a
/// tiling compositor puts it beside the app, and a fullscreen window hides it entirely, so
/// Import Photos… looks like a hang. rfd exports the Wayland surface through xdg_foreign itself;
/// `FileDialog` is `Clone` and `Send`, so one parented template serves every picker, including
/// the one on its own thread (#191). Only set on Linux and FreeBSD: on macOS a parented dialog
/// becomes a sheet and on Windows a modal, a behaviour change this does not make.
pub(crate) static DIALOG_PARENT: std::sync::OnceLock<rfd::FileDialog> = std::sync::OnceLock::new();

/// A file dialog owned by the app's window, or a plain one before the window exists.
pub(crate) fn file_dialog() -> rfd::FileDialog {
    DIALOG_PARENT.get().cloned().unwrap_or_default()
}
