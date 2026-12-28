//! The Windows Recycle Bin: a file goes there with [`recycle`], which says where it is now, and
//! comes back with [`rename_no_replace`] and [`remove_note`].
//!
//! The shell does the move (`IFileOperation`), so Explorer lists the file and can restore it too.
//! What the shell does with a file the bin doesn't take is delete it for good, by itself or after a
//! question of its own. Here such a file is an error, and stays where it was:
//! - only fixed disks have a bin (not a network share, a memory card or a USB stick), and only while
//!   the person hasn't turned it off: elsewhere nothing is tried ([`Error::NoBin`]);
//! - a file larger than the bin is found by the size noted for the bin;
//! - whatever else would delete a file is stopped when the shell announces it, or by answering its
//!   question with No.
//!
//! The system calls are in the `shell` module, the only one here that allows `unsafe`. The crate is
//! empty on other systems.
#![cfg(windows)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod shell;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::mpsc;
use std::time::Duration;

/// Why a file did not go to the Recycle Bin. It is where it was, unless it is [`Error::Lost`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// There is no Recycle Bin for the disk: Windows could only delete its files for good.
    NoBin,
    /// Anything else, as a sentence for the person.
    Failed(String),
    /// The file is gone from its folder, and Windows did not say where it is: a sentence for the person.
    Lost(String),
}

/// (It is not [`Error::NoBin`], as the bin takes the disk's other files.)
const TOO_LARGE: &str = "the file is too large for the Recycle Bin of its disk";

/// How often to look for a question of the shell's (moving a file takes far less).
const QUESTION_CHECK: Duration = Duration::from_millis(200);

/// Moves the file (or link) at `path` to the Recycle Bin, and says where it is there. Without a
/// file there it is an error, whatever Windows says: it calls a file deleted for good a success too.
pub fn recycle(path: &Path) -> Result<PathBuf, Error> {
    let name = shell_name(path)?;
    let size = std::fs::symlink_metadata(verbatim(&name)).map_err(|e| Error::Failed(format!("{}: {e}", path.display())))?.len();
    let folder = real_folder(name.parent().unwrap_or(&name));
    if !shell::on_fixed_disk(&folder) {
        return Err(Error::NoBin);
    }
    match shell::limits(&folder) {
        Some(bin) if bin.off => return Err(Error::NoBin),
        Some(bin) if size > bin.largest => return Err(Error::Failed(format!("{}: {TOO_LARGE}", path.display()))),
        _ => {}
    }
    let failed = |why: &str| Err(Error::Failed(format!("{}: {why}", path.display())));
    let lost = |why: &str| Err(Error::Lost(format!("{}: {why}. Look for it in the Recycle Bin", path.display())));
    // (a folder that can't be read just then says nothing about the file)
    let gone = || std::fs::symlink_metadata(verbatim(&name)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    match on_its_thread(&name) {
        // (that another file has its old name by now changes nothing)
        Ok(Some(at)) if std::fs::symlink_metadata(&at).is_ok() => Ok(at),
        Ok(_) if std::fs::symlink_metadata(verbatim(&name)).is_ok() => {
            failed("Windows says the file is in the Recycle Bin, but it is still in its folder")
        }
        Ok(_) => lost("Windows took the file away without saying where it is"),
        Err(Error::Failed(why)) if gone() => lost(&why),
        Err(Error::Failed(why)) => failed(&why),
        Err(e) => Err(e),
    }
}

/// The shell's part, on a thread of its own: it wants a single-threaded apartment, and the caller's
/// thread may be in another one. Any question the shell asks there is answered with No.
fn on_its_thread(name: &Path) -> Result<Option<PathBuf>, Error> {
    let (say, said) = mpsc::channel();
    let name = name.to_path_buf();
    let work = move || {
        // (the receiver waits below until this is said)
        let _ = say.send(shell::recycle(&name));
    };
    let thread = std::thread::Builder::new().name("recycle".into()).spawn(work).map_err(|e| Error::Failed(e.to_string()))?;
    loop {
        match said.recv_timeout(QUESTION_CHECK) {
            Ok(done) => return done,
            Err(mpsc::RecvTimeoutError::Timeout) => shell::answer_no(&thread),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Failed("the move stopped unexpectedly".into())),
        }
    }
}

/// Whether the disk `folder` is on can have a Recycle Bin: only fixed disks do.
pub fn can_have_bin(folder: &Path) -> bool {
    shell::on_fixed_disk(&real_folder(folder))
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
