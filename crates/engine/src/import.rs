//! Import: files and folders (recursive) → photos.
//!
//! 1. Expand folders recursively into supported files (hidden entries and the library's own
//!    folder are skipped), sorted for a stable order.
//! 2. Skip paths already in the catalog.
//! 3. Probe the rest — dimensions, metadata, and the **content hash** of the bytes — in parallel
//!    on native targets.
//! 4. Skip **duplicates by content** (same bytes already in the library, or twice in this batch).
//!    If a Copy or Move batch cannot find a matching photo at commit, report the file for retry.
//!    A duplicate (by path or content) of a photo in Recently Deleted is restored instead, with
//!    its edits, unless the import says otherwise ([`OnDeleted`]).
//! 5. *Add* in place, or *Copy* or *Move* into the chosen layout, including sources in nested
//!    folders under the destination or library. Photos promoted from Local keep their existing
//!    folder and name. Transfers verify files already at their target during preparation and
//!    check their file stamp again at commit. New names must be free on disk and in the catalog.
//!    Move keeps originals used by other catalog photos. A moved original and its XMP sidecars
//!    are removed only after the new record is committed and saved (see [`crate::import_move`]
//!    for the safety rules). On the desktop, a worker checks catalog links again after saving.
//! 6. Apply each photo's XMP sidecar (or a raw/DNG file's embedded XMP): the sidecar wins for
//!    metadata and develop settings are restored (see [`crate::sidecar`]). Its capture time fills
//!    in when the file has none (read before step 5, so it also files and names the copy).
//! 7. Optionally apply a preset, then a batch-edit recipe (one more History step), and add
//!    keywords (the import dialog's options).
//! 8. Commit all new photos as one undoable op. (Undoing a move removes the catalog records;
//!    the files stay at the destination — undo never moves files back over a card.)
//! 9. Copy and Move rename sequences use checked platform-sized numbers: the last number is usable once, and any
//!    further renamed files are reported as failed without losing earlier completed transfers.
//!
//! The import dialog first calls [`scan`] (`library.importPreview`): the same expansion, probing
//! and duplicate detection without adding anything, so the user can review the candidates. The
//! probes are kept and reused by the import that follows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde::{Deserialize, Serialize};

use crate::Session;
use crate::media::ProbeInfo;

mod auto_read;
pub(crate) mod claims;
mod commit;
mod defaults;
mod files;
mod filter;
mod job;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod leftovers;
mod naming;
mod negative_read;
mod paths;
mod reads;
mod scan;
mod types;
mod watch;

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use auto_read::read_pool as auto_read_pool;
pub use watch::WatchBatch;
pub(crate) use watch::WatchedCopies;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use commit::workers;
pub use commit::{ImportCleanup, RefusedBatch, batch_size, civil, commit_batch, commit_prepared, local_civil, local_instant, system_clock};
pub(crate) use commit::{OwnAuto, start_from_file};
pub(crate) use defaults::LookDefaults;
pub use defaults::{CameraDefault, ImportDefaults, apply_import_defaults, apply_import_look, has_import_look, import_defaults};
#[cfg(test)]
use files::expand_knowing;
pub use files::{
    EXTENSIONS, Expansion, LAUNCH_PROBE_LIMIT, LaunchPath, accept_list, expand, expand_report, expand_within, is_supported, launch_deadline,
    launch_path, launch_path_until,
};
pub(crate) use files::{expand_noting, probe_all, probe_paths, probe_with};
pub use filter::ReviewFilter;
pub(crate) use filter::is_locked;
#[cfg(test)]
use job::PreparedItem;
pub(crate) use job::{CopyOutput, RestoreCheck, RestoreStamp, check_dng_redo, copy_path_stamp, needs_newer_format, needs_upgrade, restore_stamp};
pub use job::{ImportJob, Prepared, backup_folder_error, backup_refusal, candidate_thumb_key, import, import_with};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use job::{with_verified_source, with_verified_source_or};
pub use naming::{IMPORT_TOKENS, file_name, folder_substitutes_event, import_tag, substitutes_event, uses_event};
pub use reads::{MAX_SKIPPED, MAX_STUCK_READERS, ReadWatch, STALL_AFTER, StalledRead, StuckReaders};
pub(crate) use scan::scan_files;
pub use scan::{
    ScanInput, ScanOutput, ScanProgress, browse_files, browse_order, browse_path, browse_queue, browse_queue_until, browse_report, browse_spelling,
    scan, scan_report, scan_with,
};
#[cfg(test)]
use scan::{library_files, library_hashes};
pub use types::{
    BackupCopy, Duplicate, FileFacts, FileMarks, ImportCandidate, ImportMode, ImportOptions, ImportReport, ImportUprightMode, ImportWarning,
    ImportWarningCode, Kept, MissingDate, Moved, NotMeasured, OnDeleted, Organize, Skipped,
};

mod listed_folders;
pub use listed_folders::ListedFolders;

#[cfg(test)]
#[path = "import/tests_listed_folders.rs"]
pub(crate) mod tests_listed_folders;

#[cfg(test)]
#[path = "import/tests_known.rs"]
mod tests_known;

#[cfg(test)]
#[path = "import/tests_pool.rs"]
mod tests_pool;
