//! Library sync: merging the changes of two copies of a library, edited apart.
//!
//! Each library that takes part keeps, beside its catalog, when each field of each photo and album last
//! changed and where ([`state`]): the catalog itself, its format and its ids are unchanged, and a library
//! that never syncs carries nothing of this. Changes travel in changes files ([`changes`]), merged field by
//! field: the newer change wins, the same way on every computer, whatever order changes arrive in, and a
//! develop setting that gives way stays in the photo's History.
//!
//! Sources: hybrid logical clocks, Kulkarni, Demirbas, Madeppa, Avva and Leone, *Logical Physical Clocks
//! and Consistent Snapshots in Globally Distributed Databases* (2014); state-based replicated data types
//! with per-field last-writer-wins registers and version vectors, Shapiro, Preguiça, Baquero and
//! Zawirski, *Conflict-free Replicated Data Types* (2011), and Almeida, Shoker and Baquero, *Delta State
//! Replicated Data Types* (2018). JSON pointers: RFC 6901.

pub mod changes;
pub mod fields;
pub mod hlc;
pub mod scope;
pub mod state;

pub use changes::{ExportSummary, Header, ImportSummary, Merger, Token, Vv, check_changes, object_lines};
pub use hlc::{Clock, Hlc};
pub use scope::Scope;
pub use state::{Before, Entry, Kind, Peer, SyncState, Version};

/// The library's sync data: a snapshot, and what changed since, line by line.
pub const SNAPSHOT: &str = "sync.json";
pub const LOG: &str = "sync.log";
