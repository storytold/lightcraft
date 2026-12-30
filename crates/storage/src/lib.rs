//! Linked local copies of [Storage Craft](https://storage.craft.ing) files.
//!
//! Opening a file downloads it to a folder the app chooses and remembers which
//! version it came from. The app edits and saves that file like any other, then
//! calls [`Desktop::save`]. The save names the version it started from, so a
//! change someone else made in the meantime is never overwritten.
//!
//! Everything here blocks. Run it through [`Worker`] to keep a UI responsive.
#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod connect;
mod desktop;
mod http;
mod links;
mod worker;

pub use connect::{AnswerPage, Connect, Intent};
pub use desktop::{Desktop, Opened, Options, RemoteFile, Resolution, Resolved, Saved, SidecarSaved, sidecar_name};
pub use links::{Conflict, Link, PhotoRef, same_file};
pub use worker::{Event, Request, Snapshot, Worker};

/// Why a Storage Craft operation did not finish. `Display` is safe to show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Error {
    /// There is no usable sign-in. Connect again, then retry.
    SignIn,
    /// The person closed or refused the consent page, or it timed out.
    Cancelled,
    /// The file belongs to a different Craft ID from the connected one.
    OtherAccount,
    /// The path is not a linked copy.
    NotLinked,
    /// The stored file moved on, and this server cannot keep both versions.
    /// Nothing was uploaded.
    WouldOverwrite,
    /// The linked copy has changes that are not in Storage Craft yet.
    UnsavedChanges,
    /// The person may open this file but not change it. The save stays local.
    ViewOnly,
    /// Storage Craft answered with an error.
    Refused { status: u16, code: String, message: String },
    /// Storage Craft could not be reached.
    Offline(String),
    /// A local file could not be read or written.
    Disk(String),
    /// Storage Craft sent something this version does not understand.
    Protocol(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignIn => f.write_str("Connect to Storage Craft to continue."),
            Self::Cancelled => f.write_str("The connection was cancelled."),
            Self::OtherAccount => f.write_str("This file was opened with a different Craft ID."),
            Self::NotLinked => f.write_str("This file is not linked to Storage Craft."),
            Self::WouldOverwrite => {
                f.write_str("Someone else changed this file in Storage Craft. Your changes are saved on this computer and were not uploaded.")
            }
            Self::UnsavedChanges => f.write_str("This file has changes that are not in Storage Craft yet."),
            Self::ViewOnly => f.write_str("You can only view this file in Storage Craft. Your save is on this computer."),
            Self::Refused { message, .. } => f.write_str(message),
            Self::Offline(_) => f.write_str("Storage Craft could not be reached."),
            Self::Disk(why) => write!(f, "The local file could not be used: {why}"),
            Self::Protocol(why) => write!(f, "Storage Craft sent an unexpected response: {why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Disk(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
