//! Linux file reveal and URL opening (issues #4652, #4658): select files via
//! `org.freedesktop.FileManager1.ShowItems`, falling back to `xdg-open`.

/// `file://` URI for `org.freedesktop.FileManager1.ShowItems` (issue #4652). Percent-encodes
/// every byte outside the unreserved set, so spaces and non-ASCII names survive the D-Bus call.
/// Absolute paths (`/photos/a b.jpg`) become `file:///photos/a%20b.jpg`; a relative path is
/// resolved against the working directory first, so Help ▸ Open Log Folder with a relative
/// `LIGHTCRAFT_CONFIG_DIR` (`settings/logs/lightcraft.log`) never mints `file://settings/...`
/// with `settings` as the URI authority.
fn file_uri(path: &str) -> String {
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

/// `ShowItems` on the running file manager via D-Bus (`zbus` is a Linux dependency). Managers
/// without `FileManager1` answer with an error and the caller falls back to `xdg-open`.
fn show_items(uris: &[String]) -> Result<(), String> {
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

/// Reveal one path: a folder opens as before, a file is selected in the file manager and only
/// falls back to opening its parent folder (issue #4652). Blocking: the D-Bus round trip
/// (connect plus up to the 2 s `ShowItems` method timeout) runs on the UI thread only through
/// the background task in `show_in_finder`/`open_log_folder` (reviews on #4653 and #4661), so a
/// slowly starting file manager never stops the window. The `Result` is definitive again: a
/// worker failure reaches the UI as a toast instead of a discarded `let _`.
pub(crate) fn reveal_one(path: &str) -> Result<(), String> {
    reveal_one_with(path, show_items, xdg_open_dir)
}

/// Reveal several files: one `ShowItems` call selects them in the same window; without the
/// service it opens the first file's folder, as a single reveal did before (issue #4652).
/// Blocking like `reveal_one`, for the same background task to run: the command never waits on
/// D-Bus on the UI thread.
pub(crate) fn reveal_files(paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("no photo selected".into());
    }
    reveal_files_with(paths, show_items, xdg_open_dir)
}

/// Open a URL in the default browser.
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    std::process::Command::new("xdg-open").arg(url).status().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #4652: Linux reveal builds `file://` URIs for `FileManager1.ShowItems`, so the file
    /// manager selects the file instead of opening its folder.
    #[test]
    fn file_uris_encode_for_show_items() {
        assert_eq!(file_uri("/photos/IMG_0001.CR3"), "file:///photos/IMG_0001.CR3");
        assert_eq!(file_uri("/home/Me/My Photos/IMG 1.jpg"), "file:///home/Me/My%20Photos/IMG%201.jpg");
        assert_eq!(file_uri("/photos/café-étude.jpg"), "file:///photos/caf%C3%A9-%C3%A9tude.jpg");
        assert_eq!(file_uri("/photos/a#b%c.jpg"), "file:///photos/a%23b%25c.jpg");
    }

    /// Review on #4653: a relative path resolves against the working directory before encoding,
    /// so Help ▸ Open Log Folder with `LIGHTCRAFT_CONFIG_DIR=settings` never mints
    /// `file://settings/...` (`settings` as the URI authority). Absolute paths stay byte-identical,
    /// and a missing file still resolves (no `canonicalize`, no existence check).
    #[test]
    fn relative_paths_resolve_against_the_working_directory() {
        let uri = file_uri("settings/logs/lightcraft.log");
        assert!(uri.starts_with("file:///"), "relative path must not mint a URI authority, got {uri}");
        assert!(uri.ends_with("/settings/logs/lightcraft.log"), "suffix must survive, got {uri}");
        // a deleted file still resolves: nothing may require it to exist
        let missing = file_uri("nowhere-lightcraft-relative/a b.jpg");
        assert!(missing.starts_with("file:///"), "missing file must still resolve, got {missing}");
        assert!(missing.ends_with("/nowhere-lightcraft-relative/a%20b.jpg"), "got {missing}");
        assert_eq!(file_uri("/a/b.jpg"), "file:///a/b.jpg");
    }

    /// Review on #4653: revealing a deleted relative file falls back to its resolved parent, so the
    /// Open Log Folder fallback keeps working when the log is gone.
    #[test]
    fn deleted_relative_file_falls_back_to_its_resolved_parent() {
        use std::cell::RefCell;
        let failed = |_: &[String]| Err("no service".to_string());
        // single reveal opens the resolved parent, not the relative one
        let opened = RefCell::new(Vec::new());
        let ok = reveal_one_with("nowhere-lightcraft-relative/a.jpg", failed, |dir: &str| {
            opened.borrow_mut().push(dir.to_string());
            Ok(())
        });
        assert!(ok.is_ok());
        assert_eq!(opened.borrow().len(), 1);
        assert!(opened.borrow()[0].ends_with("nowhere-lightcraft-relative"), "got {}", opened.borrow()[0]);
        assert!(opened.borrow()[0].starts_with('/'), "fallback must be resolved, got {}", opened.borrow()[0]);
        // batch reveal does the same for the first file's folder
        let opened = RefCell::new(Vec::new());
        let paths = ["nowhere-lightcraft-relative/a.jpg", "nowhere-lightcraft-relative/b.jpg"].map(String::from);
        let ok = reveal_files_with(&paths, failed, |dir: &str| {
            opened.borrow_mut().push(dir.to_string());
            Ok(())
        });
        assert!(ok.is_ok());
        assert_eq!(opened.borrow().len(), 1);
        assert!(opened.borrow()[0].ends_with("nowhere-lightcraft-relative"), "got {}", opened.borrow()[0]);
        assert!(opened.borrow()[0].starts_with('/'), "fallback must be resolved, got {}", opened.borrow()[0]);
    }

    /// Review on #4653 (P2): a failed batch `ShowItems` opens the first file's folder directly —
    /// one D-Bus attempt, never a second `ShowItems` for `paths[0]` (an unresponsive file manager
    /// would otherwise cost two reply timeouts on one UI command).
    #[test]
    fn batch_reveal_falls_back_without_a_second_show_items() {
        use std::cell::{Cell, RefCell};
        let attempts = Cell::new(0);
        let opened = RefCell::new(Vec::new());
        let paths = ["/nowhere-lightcraft-batch/a.jpg", "/nowhere-lightcraft-batch/b.jpg"].map(String::from);
        let result = reveal_files_with(
            &paths,
            |_: &[String]| {
                attempts.set(attempts.get() + 1);
                Err("no service".to_string())
            },
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(attempts.get(), 1, "batch failure must cost one ShowItems, not two");
        assert_eq!(opened.borrow().as_slice(), [parent_dir_for(&paths[0])]);
        assert_eq!(opened.borrow().as_slice(), ["/nowhere-lightcraft-batch"]);
    }

    /// The single-file reveal is unchanged: `ShowItems` success selects, failure opens the parent.
    /// A still-pending activation timeout (a slowly starting file manager, review on #4653)
    /// counts as asked: no fallback, so the manager's own window is not doubled by the parent
    /// folder. A terminal `TimedOut` reply is a different failure: the bus dropped the request,
    /// so it falls back (see `terminal_activation_timeout_falls_back_to_the_folder`).
    #[test]
    fn single_reveal_selects_or_falls_back_to_its_parent() {
        use std::cell::{Cell, RefCell};
        // success: selected, no folder opened
        let attempts = Cell::new(0);
        let opened = RefCell::new(Vec::new());
        let ok = reveal_one_with(
            "/nowhere-lightcraft-single/a.jpg",
            |_: &[String]| {
                attempts.set(attempts.get() + 1);
                Ok(())
            },
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(ok.is_ok());
        assert_eq!(attempts.get(), 1);
        assert!(opened.borrow().is_empty());
        // failure: one attempt, then the parent opens
        let attempts = Cell::new(0);
        let opened = RefCell::new(Vec::new());
        let ok = reveal_one_with(
            "/nowhere-lightcraft-single/a.jpg",
            |_: &[String]| {
                attempts.set(attempts.get() + 1);
                Err("no service".to_string())
            },
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(ok.is_ok());
        assert_eq!(attempts.get(), 1);
        assert_eq!(opened.borrow().as_slice(), [parent_dir_for("/nowhere-lightcraft-single/a.jpg")]);
        // timeout while the manager starts: asked, no second window via the fallback
        let opened = RefCell::new(Vec::new());
        let ok = reveal_one_with(
            "/nowhere-lightcraft-single/a.jpg",
            |_: &[String]| Err("org.freedesktop.DBus.Error.Timeout: timed out".to_string()),
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(ok.is_ok());
        assert!(opened.borrow().is_empty());
        // batch timeout: likewise asked, the first folder is not opened as well
        let opened = RefCell::new(Vec::new());
        let paths = ["/nowhere-lightcraft-batch/a.jpg", "/nowhere-lightcraft-batch/b.jpg"].map(String::from);
        let ok = reveal_files_with(
            &paths,
            |_: &[String]| Err("method call timed out".to_string()),
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(ok.is_ok());
        assert!(opened.borrow().is_empty());
    }

    /// Review on #4661: a terminal `org.freedesktop.DBus.Error.TimedOut` reply means the bus
    /// dropped the queued `ShowItems` without delivering it, so no window opens — unlike a
    /// still-pending activation timeout, it falls back to the folder. The D-Bus error name (not
    /// only "timed out" text) decides.
    #[test]
    fn terminal_activation_timeout_falls_back_to_the_folder() {
        use std::cell::RefCell;
        // single reveal opens the parent, not nothing
        let opened = RefCell::new(Vec::new());
        let ok = reveal_one_with(
            "/nowhere-lightcraft-terminal/a.jpg",
            |_: &[String]| Err("org.freedesktop.DBus.Error.TimedOut: Activation of org.freedesktop.FileManager1 timed out".to_string()),
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(ok.is_ok());
        assert_eq!(opened.borrow().as_slice(), [parent_dir_for("/nowhere-lightcraft-terminal/a.jpg")]);
        // batch reveal opens the first file's folder
        let opened = RefCell::new(Vec::new());
        let paths = ["/nowhere-lightcraft-terminal/a.jpg", "/nowhere-lightcraft-terminal/b.jpg"].map(String::from);
        let ok = reveal_files_with(
            &paths,
            |_: &[String]| Err("org.freedesktop.DBus.Error.TimedOut: Activation of org.freedesktop.FileManager1 timed out".to_string()),
            |dir: &str| {
                opened.borrow_mut().push(dir.to_string());
                Ok(())
            },
        );
        assert!(ok.is_ok());
        assert_eq!(opened.borrow().as_slice(), ["/nowhere-lightcraft-terminal"]);
    }
}
