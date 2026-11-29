//! Linux file reveal and URL opening (issues #4652, #4658): select files via
//! `org.freedesktop.FileManager1.ShowItems`, falling back to `xdg-open`.

/// `file://` URI for `org.freedesktop.FileManager1.ShowItems` (issue #4652). Percent-encodes
/// every byte outside the unreserved set, so spaces and non-ASCII names survive the D-Bus call.
/// Absolute paths (`/photos/a b.jpg`) become `file:///photos/a%20b.jpg`.
fn file_uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 7);
    out.push_str("file://");
    for byte in path.as_bytes() {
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

/// Reveal one path with the backends injected, so tests count `ShowItems` attempts without a
/// session bus. A folder opens as before; a file is selected once, then its parent opens.
pub(crate) fn reveal_one_with(
    path: &str,
    show_items: impl Fn(&[String]) -> Result<(), String>,
    open_dir: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    if std::path::Path::new(path).is_dir() {
        return open_dir(path);
    }
    let uri = file_uri(path);
    if show_items(std::slice::from_ref(&uri)).is_ok() {
        return Ok(());
    }
    open_dir(&parent_dir_for(path))
}

/// Reveal several files with the backends injected (see `reveal_one_with`): one `ShowItems`
/// call selects them in the same window; when that fails the first file's folder opens
/// directly. The fallback never retries `ShowItems` for the first file, so an unresponsive
/// file manager costs at most one reply timeout on one UI command.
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
    let uris: Vec<String> = paths.iter().map(|path| file_uri(path)).collect();
    if show_items(&uris).is_ok() {
        return Ok(());
    }
    if std::path::Path::new(&paths[0]).is_dir() {
        return open_dir(&paths[0]);
    }
    open_dir(&parent_dir_for(&paths[0]))
}

/// Reveal one path: a folder opens as before, a file is selected in the file manager and only
/// falls back to opening its parent folder (issue #4652).
pub(crate) fn reveal_one(path: &str) -> Result<(), String> {
    reveal_one_with(path, show_items, xdg_open_dir)
}

/// Reveal several files: one `ShowItems` call selects them in the same window; without the
/// service it opens the first file's folder, as a single reveal did before (issue #4652).
pub(crate) fn reveal_files(paths: &[String]) -> Result<(), String> {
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
    }
}
