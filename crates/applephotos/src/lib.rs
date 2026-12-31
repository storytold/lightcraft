//! The Mac's Photos library, through PhotoKit: the system framework apps use to add pictures to
//! Photos, change the ones they added and delete them. LightCraft uses it to keep a rendered copy
//! of a photo in Photos and to replace that copy when the photo is edited again, which Photos'
//! scripting interface (used by Export → Add to Apple Photos) cannot do: it only imports.
//!
//! - **Permission.** macOS asks the user once whether the app may use the Photos library
//!   ([`request_access`]); [`access`] reads the answer without asking. The app must carry the text
//!   macOS shows in that question (`NSPhotoLibraryUsageDescription` in its `Info.plist`): a program
//!   without it is ended by macOS when it asks, so every call here first checks for the text and
//!   returns [`Error::NotPackaged`] without it (a `cargo run` build, `lightcraft-cli`).
//! - **Adding** ([`add`]) copies a file into the library, optionally into an album ([`album`]), and
//!   returns the new picture's id (its PhotoKit local identifier, which stays the same for as long as
//!   the picture is in this library on this Mac).
//! - **Replacing** ([`replace`]) gives a picture new content as an edit, the way an editing app
//!   saves into Photos: the picture keeps its id, its albums and its place, and Photos keeps the
//!   content it had when it was added as its original.
//! - **Deleting** ([`delete`]) moves pictures to Photos' Recently Deleted. macOS asks the user
//!   to confirm each time; "Don't Allow" is [`Error::Refused`].
//! - **Elsewhere** (Windows, Linux, the web): every call returns [`Error::Unsupported`], so callers
//!   need no platform checks.
//!
//! Calls wait for Photos and can take long (the first one waits for the user's answer), so make them
//! from a worker thread. A caller that is the main thread is served too: its run loop runs while it
//! waits.
//!
//! One of LightCraft's crates allowed `unsafe` (with `crates/sysmem`, `crates/wincolor` and
//! `crates/cameras`, listed in AGENTS.md and exempt in `cargo xtask roots`): the system calls live in
//! the `kit` module (Objective-C), each block with a `// SAFETY:` note, behind the safe API below.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
mod kit;

/// Whether this app may use the Photos library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// The user has not been asked yet: [`request_access`] asks.
    NotAsked,
    Allowed,
    /// The user said no, or allowed only some pictures or only adding (replacing and deleting need the whole
    /// library). They can change it in System Settings → Privacy & Security → Photos.
    Denied,
    /// A policy on this Mac forbids it (parental controls, a device profile); the user can't change it.
    Restricted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a Mac.
    Unsupported,
    /// This program has no text for macOS's permission question, so it must not ask: it runs outside the
    /// packaged app.
    NotPackaged,
    /// The app may not use the Photos library.
    NoAccess(Access),
    /// The user answered "Don't Allow" when macOS asked to confirm a change.
    Refused,
    /// A picture named by its id is no longer in the library.
    Gone(String),
    /// A file to add couldn't be read.
    File(String),
    /// Photos did not answer in time.
    Timeout,
    /// Anything else, with Photos' own message.
    Photos(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unsupported => f.write_str("Apple Photos is only available on macOS"),
            Error::NotPackaged => f.write_str("Apple Photos can only be used from the LightCraft app (this program has no permission text for macOS to show)"),
            Error::NoAccess(Access::Restricted) => f.write_str("this Mac doesn't let apps use the Photos library (a restriction set on the Mac)"),
            Error::NoAccess(_) => {
                f.write_str("LightCraft isn't allowed to use your Photos library. Choose Full Access for LightCraft in System Settings → Privacy & Security → Photos, then try again.")
            }
            Error::Refused => f.write_str("the change was not allowed when macOS asked"),
            Error::Gone(id) => write!(f, "the picture is no longer in the Photos library ({id})"),
            Error::File(m) => write!(f, "{m}"),
            Error::Timeout => f.write_str("Photos didn't answer in time"),
            Error::Photos(m) => write!(f, "Photos: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// A picture to replace: its id in Photos and the file with its new content (JPEG or HEIC).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub id: String,
    pub file: PathBuf,
}

/// Whether this app may use the Photos library. Never asks the user.
pub fn access() -> Result<Access, Error> {
    #[cfg(target_os = "macos")]
    {
        kit::access()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(Error::Unsupported)
    }
}

/// Ask the user (macOS shows its question the first time only) and wait for the answer.
pub fn request_access() -> Result<Access, Error> {
    #[cfg(target_os = "macos")]
    {
        kit::request_access()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(Error::Unsupported)
    }
}

/// For each id, whether the picture is in the library (and not in Recently Deleted).
pub fn present(ids: &[String]) -> Result<Vec<bool>, Error> {
    #[cfg(target_os = "macos")]
    {
        kit::present(ids)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ids;
        Err(Error::Unsupported)
    }
}

/// The id of the album to add to: the album with id `known` when it still exists, else the first of
/// the user's albums named `title`, else a new one of that name.
pub fn album(known: Option<&str>, title: &str) -> Result<String, Error> {
    #[cfg(target_os = "macos")]
    {
        kit::album(known, title)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (known, title);
        Err(Error::Unsupported)
    }
}

/// Add the picture in `file` to the library, and to the album with id `album` when one is given.
/// Photos copies the file. Returns the new picture's id.
pub fn add(file: &Path, album: Option<&str>) -> Result<String, Error> {
    #[cfg(target_os = "macos")]
    {
        kit::add(file, album)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (file, album);
        Err(Error::Unsupported)
    }
}

/// Give each picture the content of its file, as one change: all of them or none. A picture that is
/// gone fails the whole call with [`Error::Gone`], before anything changes.
pub fn replace(items: &[Replacement]) -> Result<(), Error> {
    #[cfg(target_os = "macos")]
    {
        kit::replace(items)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = items;
        Err(Error::Unsupported)
    }
}

/// Whether [`replace`] takes a HEIC file: from macOS 14. JPEG works on every macOS, and [`add`] takes both.
pub fn takes_heic() -> bool {
    #[cfg(target_os = "macos")]
    {
        kit::takes_heic()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Move the pictures to Photos' Recently Deleted, as one change the user confirms. Ids that are
/// already gone are skipped.
pub fn delete(ids: &[String]) -> Result<(), Error> {
    #[cfg(target_os = "macos")]
    {
        kit::delete(ids)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ids;
        Err(Error::Unsupported)
    }
}
