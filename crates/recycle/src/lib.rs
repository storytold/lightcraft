//! The Windows Recycle Bin: a file goes there with [`recycle`], which says where it is now, and
//! comes back with [`rename_no_replace`], [`inherit_rights`] and [`remove_note`].
//!
//! The shell does the move (`IFileOperation`), so Explorer lists the file and can restore it too.
//! What the shell does with a file the bin doesn't take is delete it for good, by itself or after a
//! question of its own. These checks guard against an unapproved permanent deletion:
//! - only fixed disks have a bin (not a network share, a memory card or a USB stick), and only while
//!   the person hasn't turned it off. An unsupported disk or a disabled bin returns [`Error::NoBin`].
//!   An indeterminate drive lookup fails without offering permanent deletion;
//! - a file larger than the bin is found by the size noted for the bin. Files that each fit can be too much
//!   together, and Windows then erases the oldest in the bin: the caller adds them up, see [`capacity`];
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

/// Why a file could not be confirmed in the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// There is no Recycle Bin for the disk: Windows could only delete its files for good.
    NoBin,
    /// Anything else, as a sentence for the person.
    Failed(String),
    /// The original is gone from its folder or Windows reported a move whose destination could not be verified.
    Lost(String),
    /// The move was stopped because the source could not be verified. The original may still be there.
    Replaced(String),
}

/// (It is not [`Error::NoBin`], as the bin takes the disk's other files.)
const TOO_LARGE: &str = "the file is too large for the Recycle Bin of its disk";

/// How often to look for a question of the shell's (moving a file takes far less).
const QUESTION_CHECK: Duration = Duration::from_millis(200);

/// A volume serial number and a file ID that can be compared across a move on that volume.
pub type FileNumber = (u64, [u8; 16]);

/// Metadata and identity read from the same open entry. A filesystem may supply no file number.
pub struct FileEntry {
    pub metadata: std::fs::Metadata,
    pub number: Option<FileNumber>,
}

/// Read the entry itself, including when it is a link. Resolve the path and normalize its separators before opening it.
/// An ordinary path with a file or folder name that Windows would shorten is rejected before opening.
pub fn file_entry(path: &Path) -> std::io::Result<FileEntry> {
    shell::file_entry(&verbatim(path)?)
}

/// What the drive type and the current Recycle Bin settings establish.
#[doc(hidden)]
pub enum BinStatus {
    Unknown,
    Unavailable,
    Available { largest: Option<u64> },
}

/// Moves the file (or link) at `path` to the Recycle Bin and verifies the returned location.
#[doc(hidden)]
pub fn recycle(path: &Path) -> Result<PathBuf, Error> {
    recycle_checked(path, None).map(|(at, _)| at)
}

/// Require the caller's file number when available and return the verified destination entry for Undo.
pub fn recycle_checked(path: &Path, expected: Option<FileNumber>) -> Result<(PathBuf, FileEntry), Error> {
    recycle_with(path, expected, shell::bin_status, on_its_thread, file_entry)
}

/// [`recycle`], with the shell operation supplied by a test.
#[doc(hidden)]
pub fn recycle_through(path: &Path, ask: impl FnOnce(&Path, Option<FileNumber>) -> Result<Option<PathBuf>, Error>) -> Result<PathBuf, Error> {
    recycle_with(path, None, shell::bin_status, ask, file_entry).map(|(at, _)| at)
}

/// Test seam for the Recycle Bin probe, shell operation and destination lookup.
#[doc(hidden)]
pub fn recycle_with(
    path: &Path,
    expected: Option<FileNumber>,
    probe: impl FnOnce(&Path) -> BinStatus,
    ask: impl FnOnce(&Path, Option<FileNumber>) -> Result<Option<PathBuf>, Error>,
    destination: impl FnOnce(&Path) -> std::io::Result<FileEntry>,
) -> Result<(PathBuf, FileEntry), Error> {
    let name = shell_name(path)?;
    let entry = match file_entry(&name) {
        Ok(entry) => entry,
        Err(e) if expected.is_none() => return Err(Error::Failed(format!("{}: {e}", path.display()))),
        Err(_) => return outcome(path, Err(source_changed()), expected, || still_there(&name, expected), destination),
    };
    if expected.is_some() && expected != entry.number {
        return outcome(path, Err(source_changed()), expected, || still_there(&name, expected), destination);
    }
    if entry.metadata.is_dir() {
        return Err(Error::Failed(format!("{}: only files go to the Recycle Bin", path.display())));
    }
    let before = entry.number;
    let bin = real_folder(name.parent().unwrap_or(&name)).map_or(BinStatus::Unknown, |folder| probe(&folder));
    let said = if !is_the_file(&name, before) {
        Err(source_changed())
    } else {
        match bin {
            BinStatus::Unknown => return Err(Error::Failed(format!("{}: Windows could not identify the drive for the Recycle Bin", path.display()))),
            BinStatus::Unavailable => return Err(Error::NoBin),
            BinStatus::Available { largest: Some(largest) } if entry.metadata.len() > largest => {
                return Err(Error::Failed(format!("{}: {TOO_LARGE}", path.display())));
            }
            BinStatus::Available { .. } => ask(&name, before),
        }
    };
    outcome(path, said, before, || still_there(&name, before), destination)
}

fn source_changed() -> Error {
    Error::Replaced("the source file could not be verified, so nothing was moved".into())
}

/// A directory or a read error cannot pass this check. A known file number requires a matching number.
fn is_the_file(path: &Path, before: Option<FileNumber>) -> bool {
    file_entry(path).is_ok_and(|entry| matches_entry(&entry, before))
}

fn matches_entry(entry: &FileEntry, before: Option<FileNumber>) -> bool {
    !entry.metadata.is_dir() && before.is_none_or(|id| entry.number == Some(id))
}

/// Whether the original is still at `name`. `None` means the path or its identity could not be verified.
fn still_there(name: &Path, before: Option<FileNumber>) -> Option<bool> {
    match file_entry(name) {
        Ok(entry) if entry.metadata.is_dir() => Some(false),
        Ok(entry) => before.zip(entry.number).map(|(was, is)| was == is),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// What became of the original, from the shell's answer and whether it is still in its folder.
fn outcome(
    path: &Path,
    said: Result<Option<PathBuf>, Error>,
    before: Option<FileNumber>,
    still_there: impl FnOnce() -> Option<bool>,
    destination: impl FnOnce(&Path) -> std::io::Result<FileEntry>,
) -> Result<(PathBuf, FileEntry), Error> {
    let failed = |why: &str| Err(Error::Failed(format!("{}: {why}", path.display())));
    let lost = |why: &str| Err(Error::Lost(format!("{}: {why}. Look for it in the Recycle Bin", path.display())));
    match said {
        Ok(at) => {
            if let Some(at) = at {
                match destination(&at) {
                    Ok(entry) if matches_entry(&entry, before) => return Ok((at, entry)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    _ => return lost("Windows reported a Recycle Bin location that could not be verified as the original file"),
                }
            }
            match still_there() {
                Some(true) => failed("Windows says the file is in the Recycle Bin, but it is still in its folder"),
                Some(false) => lost("Windows took the file away without saying where it is"),
                None => lost("Windows says it took the file away, but not where to, and the file in its folder may be another one"),
            }
        }
        Err(Error::Failed(why)) => {
            if still_there() == Some(false) {
                lost(&why)
            } else {
                failed(&why)
            }
        }
        Err(Error::Replaced(why)) => match still_there() {
            Some(false) => Err(Error::Lost(format!("{}: {why}. The original is no longer at its path", path.display()))),
            Some(true) => failed(&why),
            None => Err(Error::Replaced(format!("{}: {why}. The original may no longer be at its path", path.display()))),
        },
        Err(e) => Err(e),
    }
}

/// The shell's part, on a thread of its own: it wants a single-threaded apartment, and the caller's
/// thread may be in another one. Any question the shell asks there is answered with No. Another file than the one with the
/// number `before` is left where it is.
#[doc(hidden)]
pub fn on_its_thread(name: &Path, before: Option<FileNumber>) -> Result<Option<PathBuf>, Error> {
    let (say, said) = mpsc::channel();
    let name = name.to_path_buf();
    let work = move || {
        // (the receiver waits below until this is said)
        let _ = say.send(shell::recycle(&name, before));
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

/// Whether the disk can have a Recycle Bin. `None` means the drive lookup was indeterminate.
pub fn can_have_bin(folder: &Path) -> Option<bool> {
    shell::on_fixed_disk(&real_folder(folder).ok()?)
}

/// Which Recycle Bin takes the files of `folder`, and how many bytes it holds. `None` when there is no bin or no size is noted.
pub fn capacity(folder: &Path) -> Option<(String, u64)> {
    shell::capacity(&real_folder(folder).ok()?)
}

/// The folder on the disk it is really on: a link may lead to another one.
fn real_folder(folder: &Path) -> std::io::Result<PathBuf> {
    let folder = verbatim(folder)?;
    Ok(folder.canonicalize().unwrap_or(folder))
}

/// Renames a file on its own disk, never replacing what is at `to`.
pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    shell::rename_no_replace(&verbatim(from)?, &verbatim(to)?)
}

/// Gives the file at `path` the access rights that its folder passes on, and keeps those given to the file itself. In the
/// Recycle Bin it got the bin's, which keep the other people on the computer out, and a rename leaves them as they are.
/// A file that takes none from its folder stays so.
pub fn inherit_rights(path: &Path) -> std::io::Result<()> {
    shell::inherit_rights(&verbatim(path)?)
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

/// The path as the shell takes it: absolute and without `\\?\`. Reject names that would change
/// when the shell normalizes them, including names supplied with a verbatim prefix.
fn shell_name(path: &Path) -> Result<PathBuf, Error> {
    let failed = |why: String| Error::Failed(format!("{}: {why}", path.display()));
    let whole = absolute_preserving_name(path).map_err(|e| failed(e.to_string()))?;
    let plain = without_verbatim(&whole).ok_or_else(|| failed("Windows can't move a file at such a path to the Recycle Bin".into()))?;
    if absolute_preserving_name(&plain).map_err(|e| failed(e.to_string()))?.as_os_str() != plain.as_os_str() {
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

/// Reject ordinary paths with a file or folder name that Win32 could shorten.
/// Check before resolving the path, so an ambiguous spelling cannot select another entry.
pub fn check_path_spelling(path: &Path) -> std::io::Result<()> {
    let verbatim = matches!(path.components().next(), Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim());
    if verbatim {
        return Ok(());
    }
    let could_shorten = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::UNC(_, share) => Some(share),
                _ => None,
            },
            _ => None,
        })
        .any(|name| matches!(name.as_encoded_bytes().last(), Some(b'.' | b' ')));
    if could_shorten {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Windows would shorten a file or folder name in this path"));
    }
    Ok(())
}

fn absolute_preserving_name(path: &Path) -> std::io::Result<PathBuf> {
    check_path_spelling(path)?;
    std::path::absolute(path)
}

/// Resolve a catalog owner's spelling using ordinary Win32 rules for the whole path.
/// The verbatim prefix preserves the resulting folder spelling when the caller looks up its parent.
/// For paths used to move files, use the checked spelling instead.
pub fn owner_path(path: &Path) -> std::io::Result<PathBuf> {
    std::path::absolute(path).map(with_verbatim_prefix)
}

/// Normalize the path before adding `\\?\`, under which Windows no longer treats `/` as a separator.
fn verbatim(path: &Path) -> std::io::Result<PathBuf> {
    absolute_preserving_name(path).map(with_verbatim_prefix)
}

fn with_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return path };
    let (start, skip) = match prefix.kind() {
        Prefix::Disk(_) => (r"\\?\", 0),
        Prefix::UNC(..) => (r"\\?\UNC\", 2),
        _ => return path,
    };
    let rest: Vec<u16> = path.as_os_str().encode_wide().skip(skip).collect();
    let mut long = OsString::from(start);
    long.push(OsString::from_wide(&rest));
    PathBuf::from(long)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell answers without a place in the Recycle Bin. The file counts as still in its folder only while it is the
    /// very same one: not when a sync program has put another file there by then, nor when nobody can tell.
    #[test]
    fn a_file_moved_without_a_place_is_lost_though_another_has_its_name() {
        let dir = std::env::temp_dir().join(format!("lc-recycle-outcome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (file, other) = (dir.join("a.nef"), dir.join("b.nef"));
        std::fs::write(&file, b"photo").unwrap();
        std::fs::write(&other, b"photo").unwrap();
        let before = file_entry(&file).unwrap().number;
        assert!(before.is_some(), "the disk of {} tells files apart", dir.display());
        let answers = [Ok(None), Ok(Some(dir.join("nowhere"))), Err(Error::Failed("the shell's reason".into()))];
        let lost = |before: Option<FileNumber>| -> Vec<bool> {
            answers
                .iter()
                .map(|said| matches!(outcome(&file, said.clone(), before, || still_there(&file, before), file_entry), Err(Error::Lost(_))))
                .collect()
        };
        assert_eq!(lost(before), [false; 3], "it is still there");
        assert_eq!(lost(None), [true, true, false], "it can't be told");
        std::fs::rename(&other, &file).unwrap();
        assert_eq!(lost(before), [true; 3], "another file has its name");
        std::fs::remove_file(&file).unwrap();
        assert_eq!(lost(before), [true; 3], "nothing is there");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_aborted_move_reports_only_what_the_source_check_establishes() {
        let path = Path::new("photo.nef");
        let check = |there| outcome(path, Err(source_changed()), None, || there, file_entry);
        assert!(matches!(check(Some(true)), Err(Error::Failed(_))));
        assert!(matches!(check(None), Err(Error::Replaced(why)) if why.contains("may no longer be at its path")));
        assert!(matches!(check(Some(false)), Err(Error::Lost(why)) if why.contains("no longer at its path") && !why.contains("Recycle Bin")));
    }

    #[test]
    fn failed_drive_lookups_are_distinct_from_a_known_unsupported_drive() {
        for answer in [None, Some(0), Some(1), Some(u32::MAX)] {
            assert_eq!(shell::fixed_drive_type(answer), None);
        }
        for answer in [2, 4, 5, 6] {
            assert_eq!(shell::fixed_drive_type(Some(answer)), Some(false));
        }
        assert_eq!(shell::fixed_drive_type(Some(3)), Some(true));
    }
}
