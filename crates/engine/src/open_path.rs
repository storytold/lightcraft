//! Whether a path the library holds may be handed to the operating system.
//!
//! A photo's `Source::File` path is not always something a user typed: it can come from an
//! imported Lightroom catalog, an `.lrcat` someone was sent, a relink or a synchronised folder.
//! Photo ▸ Edit In ▸ *Open Original in Other Editor* and the system default opener run whatever
//! the path names, so a record pointing at `payload.exe`, `thing.lnk`, `run.bat`, `page.hta`
//! (Windows) or `Evil.app`, `go.command` (macOS) would be executed on one click (issue #2135).
//!
//! [`openable`] is the one gate every such hand-over goes through: the path must be a regular
//! file whose extension is one LightCraft itself reads ([`crate::import::EXTENSIONS`], which
//! already covers the Edit In copy formats `tif`/`tiff`/`psd`), and what a link resolves to must
//! be one too, so a `photo.jpg` pointing at `/bin/sh` is refused as well. What comes back is the
//! resolved path to hand over (the file that was checked, in the form other programs accept); what
//! comes back on refusal is the sentence to show the user.
//!
//! Nothing here opens, stats-for-content or reads the file: it only decides whether the path may
//! leave LightCraft. Catalog import applies the same test ([`crate::lightroom_catalog`]), so a
//! refused original never becomes a library record in the first place.

use std::path::Path;

/// The resolved, absolute path to hand to an opener or external editor, or the reason it is refused.
///
/// `label` names the thing in the error (a file name, a photo's name); an empty `label` uses
/// the path's own file name.
pub fn openable(path: &str, label: &str) -> Result<String, String> {
    let p = Path::new(path);
    let name = match label.trim() {
        "" => p.file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned()),
        l => l.to_string(),
    };
    if !is_media(p) {
        return Err(format!("{name} isn't one of the file types LightCraft reads, so it isn't handed to another application"));
    }
    // Resolve first and check what was resolved: a link at `path` can be retargeted between two looks through
    // it, so every check below is made on the one target that is handed over.
    let target = p.canonicalize().map_err(|e| format!("the original is missing: {path} ({e})"))?;
    match std::fs::metadata(&target) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err(format!("{name} isn't a file, so it isn't handed to another application")),
        Err(e) => return Err(format!("the original is missing: {path} ({e})")),
    }
    // a link may name a photo and point at a program; what runs is what it points at
    if !is_media(&target) {
        return Err(format!("{name} points at {}, which isn't a file type LightCraft reads", target.display()));
    }
    // What is handed over is the file that was just checked, not the name it was reached by: a link at that name
    // that someone retargets after this check can no longer send the opener somewhere else. Replacing the resolved
    // file itself (or a folder above it) after the check stays open: the openers take a path, not a handle.
    // On Windows the resolved form is a `\\?\` path that other programs often can't open, so the prefix is stripped
    // when what remains is an ordinary path; a location with no such form is refused, never swapped for the link's
    // own name.
    #[cfg(not(windows))]
    let absolute = target;
    #[cfg(windows)]
    let absolute = target.to_str().and_then(plain_windows_path).map(std::path::PathBuf::from).ok_or_else(|| {
        format!("{name}: the photo's real location ({}) has a path that can't be passed to another application safely", target.display())
    })?;
    handoff_path(absolute, &name)
}

fn handoff_path(absolute: std::path::PathBuf, name: &str) -> Result<String, String> {
    absolute
        .into_os_string()
        .into_string()
        .map_err(|_| format!("{name}: the photo's real location has a name that can't be passed to another application"))
}

/// A resolved Windows path (`\\?\C:\…`, `\\?\UNC\server\share\…`) as the ordinary path other programs accept
/// (`C:\…`, `\\server\share\…`), or `None` when it has no such form: it is longer than the classic limit, a part of
/// it is a reserved device name, ends in a dot or a space or holds a character Windows does not allow in a name,
/// or it is not a verbatim disk or UNC path.
#[cfg(any(windows, test))]
fn plain_windows_path(resolved: &str) -> Option<String> {
    let (prefix, rest) = if let Some(unc) = resolved.strip_prefix(r"\\?\UNC\") {
        (r"\\", unc)
    } else {
        let disk = resolved.strip_prefix(r"\\?\")?;
        let b = disk.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
            return None;
        }
        ("", disk)
    };
    let plain = format!("{prefix}{rest}");
    // the classic limit is 260 including the terminating NUL
    if plain.chars().count() >= 260 {
        return None;
    }
    let names = if prefix.is_empty() { &rest[3..] } else { rest };
    // a file is at least a name; on a share also the server and the share
    let least = if prefix.is_empty() { 1 } else { 3 };
    if names.split('\\').count() < least || !names.split('\\').all(plain_windows_name) {
        return None;
    }
    Some(plain)
}

#[cfg(any(windows, test))]
fn plain_windows_name(name: &str) -> bool {
    if name.is_empty() || name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    if name.chars().any(|c| c.is_control() || "<>:\"/|?*".contains(c)) {
        return false;
    }
    const RESERVED: [&str; 7] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"];
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    let numbered =
        |p: &str| stem.strip_prefix(p).is_some_and(|n| ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "\u{b9}", "\u{b2}", "\u{b3}"].contains(&n));
    !(RESERVED.contains(&stem.as_str()) || numbered("COM") || numbered("LPT"))
}

/// Whether `path`'s extension is one LightCraft reads (the Edit In copy formats included).
pub fn is_media(path: &Path) -> bool {
    crate::import::is_supported(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, b"x").unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn only_file_types_lightcraft_reads_are_handed_over() {
        let dir = std::env::temp_dir().join(format!("lc-openable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for good in ["DSC_1.NEF", "a.jpg", "copy-Edit.tif", "copy-Edit.psd"] {
            let path = write(&dir, good);
            let resolved = std::fs::canonicalize(&path).unwrap();
            let handed = std::path::PathBuf::from(openable(&path, "").unwrap());
            assert_eq!(std::fs::canonicalize(&handed).unwrap(), resolved, "{good} is a photo LightCraft reads");
        }
        for bad in ["payload.exe", "shortcut.lnk", "run.bat", "page.hta", "go.command", "no-extension"] {
            let path = write(&dir, bad);
            let e = openable(&path, "").unwrap_err();
            assert!(e.contains(bad) && e.contains("file types LightCraft reads"), "{bad}: {e}");
        }
        // a bundle (macOS `.app`) and any other folder are not files
        let bundle = dir.join("Evil.app");
        std::fs::create_dir_all(&bundle).unwrap();
        let e = openable(&bundle.to_string_lossy(), "").unwrap_err();
        assert!(e.contains("isn't one of the file types") || e.contains("isn't a file"), "{e}");
        let e = openable(&dir.join("gone.jpg").to_string_lossy(), "").unwrap_err();
        assert!(e.contains("missing"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A relative path is made absolute: the opener runs with its own working directory.
    #[test]
    fn the_path_handed_over_is_absolute() {
        let dir = std::env::temp_dir().join(format!("lc-openable-abs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = write(&dir, "a.jpg");
        let dotted = Path::new(&path).parent().unwrap().join(".").join("a.jpg");
        let out = openable(&dotted.to_string_lossy(), "").unwrap();
        assert!(Path::new(&out).is_absolute(), "{out}");
        assert!(out.ends_with("a.jpg"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link named like a photo that points at a program is refused: what the opener runs is
    /// the target, not the name.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_program_is_refused() {
        let dir = std::env::temp_dir().join(format!("lc-openable-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = write(&dir, "payload.command");
        let link = dir.join("holiday.jpg");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let e = openable(&link.to_string_lossy(), "").unwrap_err();
        assert!(e.contains("points at") && e.contains("payload.command"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link to a photo is handed over as the photo it points at: retargeting the link afterwards (to a program,
    /// say) doesn't change what the opener is given.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_photo_is_handed_over_as_the_photo_itself() {
        let dir = std::env::temp_dir().join(format!("lc-openable-resolved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let photo = write(&dir, "real.jpg");
        let link = dir.join("holiday.jpg");
        std::os::unix::fs::symlink(&photo, &link).unwrap();
        let handed = openable(&link.to_string_lossy(), "").unwrap();
        std::fs::remove_file(&link).unwrap();
        let program = write(&dir, "payload.command");
        std::os::unix::fs::symlink(&program, &link).unwrap();
        assert_eq!(std::fs::canonicalize(&handed).unwrap(), std::fs::canonicalize(&photo).unwrap(), "{handed}");
        assert_eq!(Path::new(&handed).file_name().unwrap(), "real.jpg");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `\\?\` paths are handed over in the ordinary form when they have one, and refused when they have none.
    #[test]
    fn a_resolved_windows_path_is_handed_over_without_its_verbatim_prefix() {
        assert_eq!(plain_windows_path(r"\\?\C:\Photos\2026\a.jpg").as_deref(), Some(r"C:\Photos\2026\a.jpg"));
        assert_eq!(plain_windows_path(r"\\?\UNC\nas\photos\a.jpg").as_deref(), Some(r"\\nas\photos\a.jpg"));
        assert_eq!(plain_windows_path(r"\\?\C:\Photos\console.jpg").as_deref(), Some(r"C:\Photos\console.jpg"));
        for refused in [
            r"C:\Photos\a.jpg",
            r"\\?\Volume{1234}\a.jpg",
            r"\\?\C:\",
            r"\\?\C:\Photos\NUL.jpg",
            r"\\?\C:\Photos\com1.jpg",
            r"\\?\C:\Photos\Lpt9",
            r"\\?\C:\Photos \a.jpg",
            r"\\?\C:\Photos.\a.jpg",
            r"\\?\C:\Photos\a.jpg ",
            r"\\?\C:\Photos\a?.jpg",
            r"\\?\C:\Photos\\a.jpg",
            r"\\?\UNC\nas",
        ] {
            assert_eq!(plain_windows_path(refused), None, "{refused}");
        }
        let long = format!(r"\\?\C:\{}\a.jpg", "d".repeat(260));
        assert_eq!(plain_windows_path(&long), None, "longer than the classic limit");
        let at_limit = format!(r"C:\{}.jpg", "d".repeat(260 - 3 - 4 - 1));
        assert_eq!(at_limit.len(), 259);
        assert_eq!(plain_windows_path(&format!(r"\\?\{at_limit}")).as_deref(), Some(at_limit.as_str()));
        assert_eq!(plain_windows_path(&format!(r"\\?\{at_limit}x")), None, "260 characters leave no room for the NUL");
    }

    #[cfg(windows)]
    fn file_link(target: &str, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    #[cfg(unix)]
    fn file_link(target: &str, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(not(any(windows, unix)))]
    fn file_link(_target: &str, _link: &Path) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// A link retargeted after the hand-over does not change the path given to the opener, which is an ordinary
    /// path (no `\\?\` on Windows). Creating a link needs a privilege some Windows accounts lack; then there is
    /// nothing to test.
    #[test]
    fn a_retargeted_link_does_not_change_the_path_handed_over() {
        let dir = std::env::temp_dir().join(format!("lc-openable-win-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let photo = write(&dir, "real.jpg");
        let link = dir.join("holiday.jpg");
        if file_link(&photo, &link).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let handed = openable(&link.to_string_lossy(), "").unwrap();
        assert!(!handed.starts_with(r"\\?\"), "{handed}");
        std::fs::remove_file(&link).unwrap();
        let program = write(&dir, "payload.bat");
        file_link(&program, &link).unwrap();
        assert_eq!(std::fs::canonicalize(&handed).unwrap(), std::fs::canonicalize(&photo).unwrap(), "{handed}");
        assert_eq!(Path::new(&handed).file_name().unwrap(), "real.jpg");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_target_is_never_replaced_with_another_name() {
        use std::os::unix::ffi::OsStrExt;
        // Some filesystems reject non-UTF-8 entries at creation time.
        let path = Path::new("/photos").join(std::ffi::OsStr::from_bytes(b"real\xff.jpg"));
        assert!(handoff_path(path, "holiday.jpg").is_err());
    }
}
