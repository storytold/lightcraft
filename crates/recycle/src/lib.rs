//! The Windows Recycle Bin: a file goes there with [`recycle`], which says where it is now, and
//! comes back with [`rename_no_replace`] and [`remove_note`].
//!
//! The shell does the move (`IFileOperation`), so Explorer lists the file and can restore it too.
//! What the shell does with a file the bin doesn't take is delete it for good: on a network share,
//! with the bin turned off for the disk, or when the file is larger than the bin. Here such a file is
//! an error, and stays where it was.
//!
//! The system calls are in the `shell` module, the only one here that allows `unsafe`. The crate is
//! empty on other systems.
#![cfg(windows)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod shell;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};

/// Why a file did not go to the Recycle Bin (it is where it was).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// There is no Recycle Bin for the disk: Windows could only delete its files for good.
    NoBin,
    /// Anything else, as a sentence for the person.
    Failed(String),
}

/// (It is not [`Error::NoBin`], as the bin takes the disk's other files.)
const TOO_LARGE: &str = "the file is too large for the Recycle Bin of its disk";

/// Moves the file (or link) at `path` to the Recycle Bin, and says where it is there. `None`:
/// Windows did not say where. That is also the answer when Windows asked about deleting a file for
/// good, as it does for one it finds too large when the size of the bin can't be read here, and the
/// person agreed.
pub fn recycle(path: &Path) -> Result<Option<PathBuf>, Error> {
    let name = shell_name(path)?;
    let size = std::fs::symlink_metadata(verbatim(&name)).map_err(|e| Error::Failed(format!("{}: {e}", path.display())))?.len();
    match name.parent().and_then(|folder| shell::limits(&real_folder(folder))) {
        Some(bin) if bin.off => return Err(Error::NoBin),
        Some(bin) if size > bin.largest => return Err(Error::Failed(format!("{}: {TOO_LARGE}", path.display()))),
        _ => {}
    }
    // the shell wants a single-threaded apartment, and the caller's thread may be in another one
    let done = std::thread::scope(|s| match std::thread::Builder::new().name("recycle".into()).spawn_scoped(s, || shell::recycle(&name)) {
        Ok(thread) => thread.join().unwrap_or_else(|_| Err(Error::Failed("the move stopped unexpectedly".into()))),
        Err(e) => Err(Error::Failed(e.to_string())),
    });
    match done {
        Ok(at) => match std::fs::symlink_metadata(verbatim(&name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(at.filter(|at| std::fs::symlink_metadata(at).is_ok())),
            _ => Err(Error::Failed(format!("{}: Windows says the file is in the Recycle Bin, but it is still in its folder", path.display()))),
        },
        Err(Error::Failed(why)) => Err(Error::Failed(format!("{}: {why}", path.display()))),
        Err(e) => Err(e),
    }
}

/// Whether the folder is on a network share: those have no Recycle Bin.
pub fn on_network(folder: &Path) -> bool {
    shell::on_network(&real_folder(folder))
}

/// The folder on the disk it is really on: a link may lead to another one.
fn real_folder(folder: &Path) -> PathBuf {
    folder.canonicalize().unwrap_or_else(|_| verbatim(folder))
}

/// Renames a file on its own disk, never replacing what is at `to`.
pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    shell::rename_no_replace(&verbatim(&std::path::absolute(from)?), &verbatim(&std::path::absolute(to)?))
}

/// Removes the Recycle Bin's note about a file that was at `at` and was put back. Without it,
/// Explorer would list a file that is no longer there. Does nothing when there is no such note.
pub fn remove_note(at: &Path) -> std::io::Result<()> {
    match note_of(at).map(std::fs::remove_file) {
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `$Recycle.Bin\<user>\$R1A2B3C.nef` has its note beside it, as `$I1A2B3C.nef`.
fn note_of(at: &Path) -> Option<PathBuf> {
    let bin = at.parent()?.parent()?.file_name()?;
    if !bin.eq_ignore_ascii_case("$Recycle.Bin") {
        return None;
    }
    let name: Vec<u16> = at.file_name()?.encode_wide().collect();
    let rest = name.strip_prefix(&[u16::from(b'$'), u16::from(b'R')])?;
    let mut note = OsString::from("$I");
    note.push(OsString::from_wide(rest));
    Some(at.with_file_name(note))
}

/// The path as the shell takes it: absolute and without `\\?\`. A name only `\\?\` can reach (one
/// that ends in a dot or a space, for example) is refused, because the shell would take the file
/// with the shortened name instead.
fn shell_name(path: &Path) -> Result<PathBuf, Error> {
    let failed = |why: String| Error::Failed(format!("{}: {why}", path.display()));
    let whole = std::path::absolute(path).map_err(|e| failed(e.to_string()))?;
    let plain = without_verbatim(&whole).ok_or_else(|| failed("Windows can't move a file at such a path to the Recycle Bin".into()))?;
    if std::path::absolute(&plain).map_err(|e| failed(e.to_string()))?.as_os_str() != plain.as_os_str() {
        return Err(failed("Windows can't move a file with such a name to the Recycle Bin".into()));
    }
    Ok(plain)
}

/// An absolute path without its `\\?\`. `None`: it has no other form.
fn without_verbatim(path: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else { return None };
    let root = match prefix.kind() {
        Prefix::Disk(_) | Prefix::UNC(..) => return Some(path.to_path_buf()),
        Prefix::VerbatimDisk(letter) => OsString::from(format!("{}:", char::from(letter))),
        Prefix::VerbatimUNC(server, share) => [OsStr::new(r"\\"), server, OsStr::new(r"\"), share].into_iter().collect(),
        _ => return None,
    };
    let mut plain = PathBuf::from(root);
    plain.push(parts.as_path());
    Some(plain)
}

/// An absolute path with `\\?\`, so that a long one works as well.
fn verbatim(path: &Path) -> PathBuf {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return path.to_path_buf() };
    let (start, skip) = match prefix.kind() {
        Prefix::Disk(_) => (r"\\?\", 0),
        Prefix::UNC(..) => (r"\\?\UNC\", 2),
        _ => return path.to_path_buf(),
    };
    let rest: Vec<u16> = path.as_os_str().encode_wide().skip(skip).collect();
    let mut long = OsString::from(start);
    long.push(OsString::from_wide(&rest));
    PathBuf::from(long)
}
