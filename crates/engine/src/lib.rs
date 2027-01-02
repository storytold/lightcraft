//! The LightCraft engine façade.
//!
//! Every user-visible action is a command with a stable id (`photo.rate`, `develop.set`,
//! `album.create`, `mask.add`…) and JSON parameters. The egui UI, the CLI, the control channel and
//! the MCP server all go through [`Session::execute`].
//!
//! State: a [`Catalog`] (mutated only by ops, so every change is undoable and journaled), the
//! library view (filter/sort/source), the selection, the develop clipboard, presets, and caches
//! of decoded source proxies. Rendering is done by [`RenderJob`]s that are `Send` so frontends can
//! run them off the UI thread.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

// Model/cache types remain available without linking the optional inference crate.
#[cfg(not(feature = "denoise"))]
extern crate lightcraft_denoise_core as lightcraft_denoise;

pub mod activity;
#[cfg(not(target_arch = "wasm32"))]
pub mod agent_settings;
pub mod aidefringe;
#[cfg(not(target_arch = "wasm32"))]
pub mod apple_photos;
pub mod availability;
pub mod camera_detail;
pub mod camera_import;
pub mod camera_looks;
pub(crate) mod camera_preview;
pub mod camera_profiles;
pub mod cloud_files;
pub mod cmd;
pub mod config;
pub mod contact_sheet;
pub mod crop_suggest;
pub mod crs;
pub mod crs_masks;
pub mod demo;
pub mod denoise;
pub mod devices;
pub mod disk_space;
pub mod display;
pub mod doc_path;
mod errors;
pub mod export;
pub mod face_download;
pub mod face_tiles;
#[cfg(not(target_arch = "wasm32"))]
mod faces_arrange;
#[cfg(not(target_arch = "wasm32"))]
mod faces_index;
#[cfg(not(target_arch = "wasm32"))]
mod faces_worker;
pub mod files;
#[cfg(not(target_arch = "wasm32"))]
mod focus_scan;
pub mod fonts;
pub mod guard;
pub mod host_fonts;
pub mod import;
mod import_move;
pub mod lens_profiles;
pub mod lensfun_download;
pub mod library;
mod lightroom_archive;
pub mod lightroom_backup;
pub mod lightroom_catalog;
pub mod lightroom_folder;
pub mod lightroom_job;
mod lightroom_sqlite;
pub mod locations;
pub mod logging;
pub mod look_profiles;
pub mod map;
pub mod media;
pub mod memory;
pub mod merge;
mod model_download;
pub mod open_path;
pub mod originals;
mod pdf;
#[cfg(not(target_arch = "wasm32"))]
mod person_suggestions;
pub mod prep;
pub mod preset_import;
pub mod preset_luminar;
pub mod presets;
pub mod print;
pub mod print_color;
pub mod print_pdf;
pub mod profile_refs;
pub mod proof;
pub(crate) mod read_file;
pub mod relocate;
pub mod rename;
pub mod scope;
pub mod segment;
pub mod sidecar;
pub mod slide;
pub mod slide_overlay;
pub mod slide_template;
pub mod slide_title;
pub mod slideshow;
pub mod slideshow_export;
pub mod smart;
pub mod sync;
mod sync_same;
pub mod text;
pub mod threads;
pub mod tracklog;
pub mod trash;
pub mod trash_job;
pub mod upright_transfer;
mod view;
pub mod walk;
pub mod wb_sample;

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

pub use cmd::{CommandInfo, CommandSpec, command_specs, find_command};
pub use errors::{AiModel, ErrorKind};
pub use fonts::{CRAFT_FONTS, CraftFont, SERVED_FONTS, ServedFace};
use lightcraft_catalog::{Catalog, CatalogError, Filter, Op, Photo, PhotoId, Sort};
use lightcraft_develop::DevelopSettings;
pub use media::{OriginalKeys, RenderJob, SourceLevel};
use serde_json::Value;
pub use view::{Browse, FilterChip, LibrarySource, Selection, SelectionState, filter_chips};
pub use {lightcraft_catalog as catalog, lightcraft_develop as develop, lightcraft_gpu as gpu, lightcraft_pipeline as pipeline};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("command `{0}` is not available right now: {1}")]
    Disabled(String, String),
    #[error("invalid parameters for `{cmd}`: {msg}")]
    BadParams { cmd: String, msg: String },
    #[error("{0}")]
    Catalog(#[from] lightcraft_catalog::CatalogError),
    /// The command's change is applied (in memory, undoable) but its journal records could not
    /// be written. They stay queued and are written by the next successful save.
    #[error("saved in memory but not written to disk: {0}; LightCraft will retry")]
    NotSaved(String),
    /// Another process (the app, `lightcraft-cli`, another computer) has the library open.
    #[error("{0}")]
    LibraryInUse(String),
    /// The folder (or file) asked for is a Lightroom Classic catalog or part of one, not a
    /// LightCraft library (issue #891): nothing was created or opened. `catalog`: the `.lrcat`
    /// to import with `library.importLightroom`, when one was found.
    #[error("{} is a Lightroom Classic catalog, not a LightCraft library; import it into a LightCraft library with File → Import Lightroom Catalog…{}", path.display(), catalog.as_ref().map_or(String::new(), |c| format!(" ({})", c.display())))]
    LightroomCatalog { path: std::path::PathBuf, catalog: Option<std::path::PathBuf> },
    /// The work was cancelled (by the person, an agent or a newer request): not a failure.
    #[error("{0}")]
    Cancelled(String),
    /// The feature needs `model`, which is not installed (or still downloading): a frontend
    /// offers its download (terms first) on [`ErrorKind::ModelMissing`], not on the message.
    #[error("{msg}")]
    ModelMissing { model: AiModel, msg: String },
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Internal `edit.redo` parameter set by automation frontends that may not remove files.
pub const REDO_WITHOUT_TRASH: &str = "_withoutTrash";

/// The most undo steps the history keeps; a commit past it drops the oldest.
const UNDO_LIMIT: usize = 1000;

/// [`Session::before_step`]: the commit count, the length of the queue of ops not yet written to the library's log, and
/// the history the step's commit would drop, set aside until the step is kept ([`Session::step_kept`]) or taken back
/// ([`Session::take_back`]).
#[derive(Debug)]
pub(crate) struct BeforeStep {
    commits: u64,
    log: usize,
    /// The redo history, taken out of the session (a commit clears it).
    redo: Vec<UndoEntry>,
    /// The oldest undo steps the reserved commits would push out of the history.
    oldest: Vec<UndoEntry>,
}

/// The corrections an edit supplied (a paste, sync, Auto Sync, preset, version restore or sidecar), which stay in the
/// frame they came in when the edit also changes the photo's orientation, also when they equal the photo's own. The
/// default supplies none: masks, spots, red eyes and Lens Blur geometry the photo already has turn with it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Supplied {
    pub(crate) masks: bool,
    pub(crate) spots: bool,
    pub(crate) red_eye: bool,
    pub(crate) area: bool,
    pub(crate) shape: bool,
    pub(crate) focus_strokes: bool,
    pub(crate) blur_strokes: bool,
}

impl Supplied {
    /// Whole settings: nothing of the photo's own is left.
    pub(crate) const ALL: Self = Self { masks: true, spots: true, red_eye: true, area: true, shape: true, focus_strokes: true, blur_strokes: true };

    /// What the partial settings `partial` name, for an edit that puts them on the photo in place of its own.
    pub(crate) fn of_partial(partial: &Value) -> Self {
        let names = |key: &str| partial.get(key).is_some();
        let lens_blur = partial.get("lens_blur");
        let has = |key: &str| lens_blur.is_some_and(|l| l.get(key).is_some());
        Self {
            masks: names("masks"),
            spots: names("spots"),
            red_eye: names("red_eye"),
            area: has("area"),
            shape: has("shape"),
            focus_strokes: has("focus_strokes"),
            blur_strokes: has("blur_strokes"),
        }
    }

    /// What `preset` supplies at `amount` (1.0 = 100 %, [`lightcraft_develop::Preset::apply_on`]): its masks join the
    /// photo's own, which stay the photo's, and its spots and red eyes replace the photo's from half amount up. A
    /// Lens Blur shape and strokes the preset names come with its orientation, whole, from the preset from half amount
    /// up and from the photo's import state below it, so they are supplied at every amount. So is a Lens Blur area
    /// below half amount when the preset clears it (the import state's is taken whole) or the import state has one
    /// (`import_has_area`, a custom area in the photo's import look: the numbers blend from it); when the import state
    /// has none, a preset's area is not applied below half amount and the photo's own stays, to turn with it.
    pub(crate) fn of_preset(preset: &lightcraft_develop::Preset, amount: f64, import_has_area: impl FnOnce() -> bool) -> Self {
        let named = Self::of_partial(&preset.settings);
        let applies = amount >= 0.5;
        let clears_area = preset.settings.pointer("/lens_blur/area").is_some_and(Value::is_null);
        let area = named.area && (applies || clears_area || import_has_area());
        Self { masks: false, spots: named.spots && applies, red_eye: named.red_eye && applies, area, ..named }
    }
}

/// One step a command has just committed ([`Session::committed_step`]), to take back if the command then fails.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CommittedStep {
    /// [`Session::commits`] with the step committed.
    commits: u64,
    /// The undo stack's length with the step on top.
    undo_len: usize,
    /// Where the step's op waits in the queue for the library's log, while it hasn't been written.
    pending: Option<usize>,
}

/// The verified output is independent of whether the original was safe to
/// reuse for face results.
#[derive(Clone, Debug)]
pub(crate) struct ConversionProof {
    raw: String,
    before: Option<import::RestoreStamp>,
    after: import::RestoreStamp,
    image: Arc<cmd::convert::DngImage>,
    hash: String,
    /// The raw's camera has an exposure offset that the DNG doesn't get ([`cmd::convert::camera_has_offset`]).
    has_offset: bool,
}

type ConversionHashes = HashMap<PhotoId, ConversionProof>;

/// A desktop Redo that needed a fresh DNG read. The file guards on Windows
/// stay alive through replay. A stale completion cannot redo a different step.
pub struct CheckedDngRedo {
    step: Arc<ConversionHashes>,
    checked: Vec<(PhotoId, import::RestoreStamp, import::RestoreCheck, String)>,
}

impl CheckedDngRedo {
    fn apply(self, session: &mut Session, fs: &dyn rename::MoveFs) -> Result<String> {
        session.refuse_while_trashing("edit.redo")?;
        let Some(UndoEntry { preserve_faces: Some(proofs), op: Op::Batch { ops }, .. }) = session.redo.last_mut() else {
            return Err(EngineError::Other("The redo step changed while the DNG was being checked.".into()));
        };
        if !Arc::ptr_eq(proofs, &self.step) {
            return Err(EngineError::Other("The redo step changed while the DNG was being checked.".into()));
        }
        let updated = Arc::make_mut(proofs);
        for (id, stamp, _, hash) in &self.checked {
            if let Some(proof) = updated.get_mut(id) {
                if proof.hash != *hash {
                    if let Some(meta) = ops.iter_mut().find_map(|op| match op {
                        Op::SetMeta { id: target, meta } if *target == *id => Some(meta),
                        _ => None,
                    }) {
                        cmd::convert::forget_fuji_recipe(meta);
                    } else if let Some(photo) = session.catalog.photo(*id) {
                        ops.extend(cmd::convert::forget_fuji_recipe_op(photo));
                    }
                }
                proof.after = *stamp;
                proof.hash.clone_from(hash);
            }
        }
        // Keep duplicate detection and subsequent Undo/Redo in sync with the bytes
        // we verified, including all virtual copies relinked by this batch.
        for op in ops {
            match op {
                Op::SetContent { id, file_size, content_hash, .. } => {
                    if let Some(proof) = updated.get(id) {
                        *file_size = proof.after.len;
                        *content_hash = Some(proof.hash.clone());
                    }
                }
                Op::SetDngOrigin { id, origin: Some(origin) } => {
                    if let Some(proof) = updated.get(id) {
                        origin.1.clone_from(&proof.hash);
                    }
                }
                _ => {}
            }
        }
        session.redo_checked_step(fs)
    }

    pub fn finish(self, session: &mut Session) -> Result<Value> {
        session.execute_fn("edit.redo", |s| Ok(serde_json::json!({"redone": self.apply(s, &rename::RealFs)?})))
    }
}

/// What an Auto Import appends to the label of each undo step it commits (and strips when it folds them into one), so its
/// own steps can be told from those of other callers in between. Invisible; nothing that reports a label shows it
/// ([`undo_label_text`]).
const AUTO_IMPORT_UNDO_TAG: &str = "\u{200b}lightcraft-auto-import:";

/// The tag that marks the undo steps of the Auto Import `group`.
pub fn auto_import_undo_tag(group: u64) -> String {
    format!("{AUTO_IMPORT_UNDO_TAG}{group}\u{200b}")
}

/// The label without Auto Import's in-progress tag: what the Edit menu, the state and the results of an undo or redo show.
pub fn undo_label_text(label: &str) -> &str {
    label.find(AUTO_IMPORT_UNDO_TAG).map_or(label, |at| &label[..at])
}

/// Remove Auto Import's tag from `label`, in place.
pub fn strip_auto_import_undo_tag(label: &mut String) {
    if let Some(at) = label.find(AUTO_IMPORT_UNDO_TAG) {
        label.truncate(at);
    }
}

/// One undo step: the inverse op and a label.
#[derive(Clone, Debug)]
pub struct UndoEntry {
    pub label: String,
    pub op: Op,
    /// A folder to rename on disk (`from` → `to`) before `op` is applied: Rename / Move Folder
    /// (whose `op` relinks the photos inside; a located folder, `on_disk: false`, renames nothing
    /// and only follows). Never overwrites; refused when `to` exists. An
    /// empty `to` removes the (empty) folder `from`, an empty `from` creates `to` (Create Folder).
    pub folder: Option<FolderMove>,
    /// Inverses of logged path corrections from a partially failed history step.
    pub(crate) retry_inverse: Vec<Op>,
    /// Sidecars still separated from their photo after a failed move or rollback.
    pub(crate) retry_sidecars: Vec<rename::SidecarMove>,
    /// How the step's file moves treated each stem sidecar ([`rename::StemShares`]), reused by
    /// its undo and redo (issue #4713).
    pub(crate) stem_shares: rename::StemShares,
    /// Session-only selection displaced by removing photos from the displayed album.
    album_selection: Option<Box<(lightcraft_catalog::AlbumId, Selection)>>,
    /// Files to put back from the Trash (undo), or to move there again (redo), once `op` is
    /// applied: a step of `photo.trashFiles`.
    pub(crate) trash: Option<trash::TrashStep>,
    /// The session's sort the step changed along with the catalog ([`SortSwap`]): a drag in another sort
    /// switches the view to Custom Order, and undoing it brings the sort shown before back (issue #6373).
    pub(crate) sort: Option<SortSwap>,
    /// The file bytes changed in a verified lossless DNG conversion, but its sensor data was kept.
    pub(crate) preserve_faces: Option<Arc<ConversionHashes>>,
    /// The step brought in what a photo's file says beside a sidecar that was never read (Locate Missing File):
    /// undoing or redoing it writes no sidecar either ([`Session::skip_auto_write`]).
    pub(crate) leave_sidecars: bool,
    /// The photo whose masks every edit in the step changed in place: each was made by a mask command or a mask's
    /// background fill ([`Session::set_develop_of_masks`]), and taking it back or doing it again changes them where they
    /// are. Told by what made the step, never by its label, which a caller can choose (issue #6954). Only that photo:
    /// the masks Auto Sync carried to the other selected photos in the same step took the place of theirs.
    pub(crate) masks_in_place: Option<PhotoId>,
}

impl UndoEntry {
    /// The step edits the masks of `photo` that are there, in place ([`UndoEntry::masks_in_place`]).
    pub fn edits_masks_in_place(&self, photo: PhotoId) -> bool {
        self.masks_in_place == Some(photo)
    }
}

/// An undo or redo step's label, with what could not be done about its files.
fn noted(label: String, note: Option<String>) -> String {
    match note {
        Some(note) => format!("{label} ({note})"),
        None => label,
    }
}

/// A sort an undo or redo step puts back: `to`, while the session is still in the `from` the step left it in
/// (a sort chosen since is the person's, and stays). It goes by the sort's value: a sort chosen since that is
/// that same `from` again (Custom Order chosen again after a move switched to it) is put back too, so undoing
/// the move shows the album as before it rather than in a Custom Order with no saved order. The sort is one
/// value for the whole session, so it is put back only while `album`, the one the move was made in, is still
/// the one shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SortSwap {
    pub(crate) album: lightcraft_catalog::AlbumId,
    pub(crate) from: lightcraft_catalog::Sort,
    pub(crate) to: lightcraft_catalog::Sort,
}

/// The one photo an undo step changes, when it changes exactly one through its edit, rating, flag,
/// label, metadata or versions (`depth` bounds nested batches).
fn single_photo(op: &Op, depth: usize) -> Option<PhotoId> {
    match op {
        Op::SetDevelop { id, .. }
        | Op::SetRating { id, .. }
        | Op::SetFlag { id, .. }
        | Op::SetLabel { id, .. }
        | Op::SetMeta { id, .. }
        | Op::SetCountryCode { id, .. }
        | Op::SetVersions { id, .. }
        | Op::SetHistory { id, .. }
        | Op::PushHistory { id, .. }
        | Op::SetHistoryCursor { id, .. } => Some(*id),
        Op::Batch { ops } if depth < 8 => {
            let mut ids = ops.iter().map(|o| single_photo(o, depth + 1));
            let first = ids.next()??;
            ids.all(|id| id == Some(first)).then_some(first)
        }
        _ => None,
    }
}

/// [`Session::mask_frame`] of photo `p` as given.
fn mask_frame_of(p: &Photo, d: &DevelopSettings) -> lightcraft_pipeline::geometry::Frame {
    lightcraft_pipeline::geometry::Frame::with_lens(
        p.width.max(1) as usize,
        p.height.max(1) as usize,
        &d.effective(),
        false,
        p.embedded_lens.as_deref(),
    )
}

/// Every photo whose record `op` adds, removes or changes: two steps with none in common can be undone in either
/// order, as far as the photos go (albums, stacks and lists only name photos).
fn changed_photos(op: &Op) -> HashSet<PhotoId> {
    let mut ids = HashSet::new();
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::AddPhoto { photo } => {
                ids.insert(photo.id);
            }
            Op::RemovePhoto { id }
            | Op::SetRating { id, .. }
            | Op::SetFlag { id, .. }
            | Op::SetLabel { id, .. }
            | Op::SetDevelop { id, .. }
            | Op::SetMeta { id, .. }
            | Op::SetCountryCode { id, .. }
            | Op::SetDeleted { id, .. }
            | Op::SetLocal { id, .. }
            | Op::SetVersions { id, .. }
            | Op::SetHistory { id, .. }
            | Op::PushHistory { id, .. }
            | Op::SetHistoryCursor { id, .. }
            | Op::SetHistoryExports { id, .. }
            | Op::SetCopy { id, .. }
            | Op::SetCaptured { id, .. }
            | Op::SetAnalysis { id, .. }
            | Op::SetFile { id, .. }
            | Op::Relink { id, .. }
            | Op::SetContent { id, .. }
            | Op::SetDngOrigin { id, .. }
            | Op::SetEmbeddedLens { id, .. }
            | Op::SetLensChecked { id, .. }
            | Op::SetSidecarReadProfile { id, .. }
            | Op::SetAsShotWb { id, .. }
            | Op::SetSourceWb { id, .. } => {
                ids.insert(*id);
            }
            Op::Batch { ops } => pending.extend(ops),
            Op::AddAlbum { .. }
            | Op::RemoveAlbum { .. }
            | Op::RenameAlbum { .. }
            | Op::MoveAlbum { .. }
            | Op::SetAlbumOrder { .. }
            | Op::SetAlbumPhotos { .. }
            | Op::SetAlbumPhotoOrder { .. }
            | Op::SetAlbumCover { .. }
            | Op::SetAlbumRules { .. }
            | Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. }
            | Op::SetLabelName { .. }
            | Op::SetBrowsed { .. }
            | Op::SetKeyword { .. }
            | Op::SetFolderRecord { .. } => {}
        }
    }
    ids
}

/// Every album `op` adds, removes or changes.
fn changed_albums(op: &Op) -> HashSet<lightcraft_catalog::AlbumId> {
    let mut ids = HashSet::new();
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::AddAlbum { album } => {
                ids.insert(album.id);
            }
            Op::RemoveAlbum { id }
            | Op::RenameAlbum { id, .. }
            | Op::MoveAlbum { id, .. }
            | Op::SetAlbumOrder { id, .. }
            | Op::SetAlbumPhotos { id, .. }
            | Op::SetAlbumPhotoOrder { id, .. }
            | Op::SetAlbumCover { id, .. }
            | Op::SetAlbumRules { id, .. } => {
                ids.insert(*id);
            }
            Op::Batch { ops } => pending.extend(ops),
            Op::AddPhoto { .. }
            | Op::RemovePhoto { .. }
            | Op::SetRating { .. }
            | Op::SetFlag { .. }
            | Op::SetLabel { .. }
            | Op::SetDevelop { .. }
            | Op::SetMeta { .. }
            | Op::SetCountryCode { .. }
            | Op::SetDeleted { .. }
            | Op::SetLocal { .. }
            | Op::SetVersions { .. }
            | Op::SetHistory { .. }
            | Op::PushHistory { .. }
            | Op::SetHistoryCursor { .. }
            | Op::SetHistoryExports { .. }
            | Op::SetCopy { .. }
            | Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. }
            | Op::SetCaptured { .. }
            | Op::SetAnalysis { .. }
            | Op::SetFile { .. }
            | Op::Relink { .. }
            | Op::SetContent { .. }
            | Op::SetDngOrigin { .. }
            | Op::SetEmbeddedLens { .. }
            | Op::SetLensChecked { .. }
            | Op::SetSidecarReadProfile { .. }
            | Op::SetAsShotWb { .. }
            | Op::SetSourceWb { .. }
            | Op::SetLabelName { .. }
            | Op::SetBrowsed { .. }
            | Op::SetKeyword { .. }
            | Op::SetFolderRecord { .. } => {}
        }
    }
    ids
}

/// The photos and albums an undo op touches, collected once so that many ops can be compared in pairs
/// ([`UndoTouch::overlaps`]) without collecting them again for each pair.
#[derive(Clone, Debug, Default)]
pub struct UndoTouch {
    photos: HashSet<PhotoId>,
    albums: HashSet<lightcraft_catalog::AlbumId>,
}

impl UndoTouch {
    pub fn of(op: &Op) -> Self {
        Self { photos: changed_photos(op), albums: changed_albums(op) }
    }

    /// Whether the two ops touch any of the same photos or albums, so reordering one past the other
    /// can restore stale state on Undo (see #7211).
    pub fn overlaps(&self, other: &Self) -> bool {
        !self.photos.is_disjoint(&other.photos) || !self.albums.is_disjoint(&other.albums)
    }
}

/// Whether two undo ops touch any of the same photos or albums, so reordering one past the other
/// can restore stale state on Undo (see #7211). To compare many ops in pairs, collect each op's
/// [`UndoTouch`] once instead.
pub fn undo_ops_overlap(a: &Op, b: &Op) -> bool {
    UndoTouch::of(a).overlaps(&UndoTouch::of(b))
}

/// Whether an undo op edits a stack or which photos an album holds. Undoing or redoing such a step can need photos
/// the op doesn't name (it records only what was there before), so a step that added photos must not be moved after
/// it, whatever [`undo_ops_overlap`] says (see #7211).
pub fn undo_op_may_need_unnamed_photos(op: &Op) -> bool {
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::AddAlbum { .. }
            | Op::RemoveAlbum { .. }
            | Op::SetAlbumPhotos { .. }
            | Op::SetAlbumPhotoOrder { .. }
            | Op::SetAlbumCover { .. }
            | Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. } => return true,
            Op::Batch { ops } => pending.extend(ops),
            _ => {}
        }
    }
    false
}

/// A folder renamed or moved on disk as part of an undo step, or (`on_disk: false`) a folder
/// located where it already is, which moves no file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderMove {
    pub from: String,
    pub to: String,
    /// The step renames the folder on disk. `false` for a folder located where it already is
    /// (`folder.updateLocation`): only the photos and the view follow, no file is touched.
    pub on_disk: bool,
}

impl FolderMove {
    fn reversed(&self) -> Self {
        Self { from: self.to.clone(), to: self.from.clone(), on_disk: self.on_disk }
    }
}

/// An in-progress slider drag / brush stroke: one undo step when it ends.
#[derive(Clone, Debug)]
pub struct Interaction {
    /// Which interaction this is: each begun one gets a new number, so a client that holds one
    /// can tell that another began over it ([`Session::interaction_serial`]).
    pub serial: u64,
    pub label: String,
    /// No preview yet, or the control shared by every preview (`None` for a mixed edit).
    history_control: Option<Option<String>>,
    pub photo: PhotoId,
    pub original: Arc<DevelopSettings>,
    /// The timestamp paired with the original settings, including an originally unedited photo.
    pub original_edited: Option<String>,
    /// A committed edit to this photo needs XMP once its live preview is gone.
    pub deferred_sidecar: bool,
    /// Whether an edit during the interaction changed the crop itself. If none did, the crop the
    /// photo shows was fitted by Constrain Crop, and the final commit starts again from the original
    /// crop, so Auto Sync carries the edit and not the active photo's fitted crop.
    pub crop_edited: bool,
    /// What an edit committed to this photo during the interaction left (its settings and its
    /// timestamp: Reset Edits, say), when there was one. It is newer than `original`, which stays
    /// untouched — the interaction is still told apart by it — so ending or cancelling the
    /// interaction comes back to this state, not to the settings from before the drag.
    /// Set only by [`Interaction::rebase`], with `masks_changed`.
    superseded: Option<(Arc<DevelopSettings>, Option<String>)>,
    /// The white balance the edits of the interaction ask for. The previews show another one when they work an Auto
    /// out on the positive they draw, or keep the last one for a photo that doesn't load: only what is shown changes
    /// then, and the end commits this one against the start.
    pub requested_wb: lightcraft_develop::WhiteBalance,
    /// `requested_wb` is an Auto that no preview worked out (its reads failed, or none was made) while the preview
    /// shows another white balance: the end works it out on the final positive, whether or not the conversion changed.
    pub auto_unresolved: bool,
    /// `requested_wb` holds Auto numbers an edit worked out or a merge set ([`AutoWb::Numbers`]): the end stores them
    /// as they are, where an Auto request is worked out on the pixels.
    pub numbers_wb: bool,
    /// Every edit previewed in the interaction was a mask edit ([`Session::set_develop_of_masks`]) of its photo, and at
    /// most one of them added or deleted a mask or a component: its step is one too. A second can put another in the
    /// place of one, under the same id or at the same index ([`mask_layout`]).
    pub masks_in_place: bool,
    /// A preview of the interaction changed the photo's masks since its base was last taken from the history (its start,
    /// or a step committed or done again during it): what they hold is then no step's, even if it looks like one, so an
    /// undo or redo in the interaction does not keep the in-place mark ([`Session::replayed_masks_in_place`]).
    masks_changed: bool,
    /// When a preview last failed to read the photo for `requested_wb`: the pending Auto is tried again only after
    /// [`presets::AUTO_WB_RETRY`], not on every step.
    pub auto_failed_at: Option<web_time::Instant>,
    /// Mask IDs added or deleted during this interaction, or replaced by another one under the same ID (a settings
    /// merge that gives a mask other components, or a step that changes its components in a way
    /// [`track_component_slots`] cannot follow), so cancelling it may restore a different range under the same ID (see #7165).
    pub replaced_masks: Vec<u32>,
    /// For each mask whose components were added, duplicated or removed during this interaction, where each of its
    /// components now is at the start of the interaction (`None`: one that was added since). A mask that is not listed
    /// has the components it started with, in their places. Cleared with [`Self::replaced_masks`], both when a committed
    /// edit, an undo or a redo of the photo gives the interaction other settings to come back to ([`Self::superseded`]).
    pub component_slots: Vec<(u32, Vec<Option<usize>>)>,
}

impl Interaction {
    /// Mask `id` is no longer the one the interaction started with.
    fn mark_replaced(&mut self, id: u32) {
        if !self.replaced_masks.contains(&id) {
            self.replaced_masks.push(id);
        }
        self.component_slots.retain(|(m, _)| *m != id);
    }

    /// The edit that took the masks from `before` to `after`: masks that were added or deleted are replaced, and the
    /// components of those that gained or lost one are followed.
    /// `placed`: the mask and the place of the component that a command inserted (a copy) or removed, which tells it among
    /// components that are the same.
    fn follow_mask_edit(&mut self, before: &[lightcraft_develop::Mask], after: &[lightcraft_develop::Mask], placed: Option<(u32, usize)>) {
        for m in before {
            let Some(n) = after.iter().find(|n| n.id == m.id) else {
                self.mark_replaced(m.id);
                continue;
            };
            if n.components.len() == m.components.len() || self.replaced_masks.contains(&m.id) {
                continue;
            }
            let at = self.component_slots.iter().position(|(id, _)| *id == m.id);
            let slots = at.map_or_else(|| (0..m.components.len()).map(Some).collect(), |k| self.component_slots[k].1.clone());
            let placed = placed.filter(|(mask, _)| *mask == m.id).map(|(_, at)| at);
            match track_component_slots(&m.components, &n.components, &slots, placed) {
                Some(slots) => match at {
                    Some(k) => self.component_slots[k].1 = slots,
                    None => self.component_slots.push((m.id, slots)),
                },
                None => self.mark_replaced(m.id),
            }
        }
        for n in after {
            if !before.iter().any(|m| m.id == n.id) {
                self.mark_replaced(n.id);
            }
        }
    }

    /// A settings merge that named `masks` put `after` in place of the masks `before`: the ones it gave other components
    /// are replaced, also when they have as many as before.
    fn follow_mask_merge(&mut self, before: &[lightcraft_develop::Mask], after: &[lightcraft_develop::Mask]) {
        for m in before {
            if after.iter().any(|n| n.id == m.id && n.components != m.components) {
                self.mark_replaced(m.id);
            }
        }
    }
}

/// Where the components `after` of a mask are at the start of the interaction, given where `before` were (`slots`, one
/// for each): one component added (also a copy of one) or removed leaves the others where they were. `None`: the step
/// did something else (two came or went, or the others changed or moved), which cannot be followed. `placed`: where the
/// command put the one that came or took the one that went, when it says (among components that are the same, the first
/// that fits would be the last of them); it is used when it fits what the step did.
fn track_component_slots<T: PartialEq>(before: &[T], after: &[T], slots: &[Option<usize>], placed: Option<usize>) -> Option<Vec<Option<usize>>> {
    if slots.len() != before.len() {
        return None;
    }
    let mut out = slots.to_vec();
    if after.len() == before.len() + 1 {
        let fits = |at: &usize| *at <= before.len() && before[..*at] == after[..*at] && before[*at..] == after[*at + 1..];
        let first = before.iter().zip(after).take_while(|(a, b)| a == b).count();
        let at = placed.filter(fits).or(Some(first).filter(fits))?;
        out.insert(at, None);
    } else if before.len() == after.len() + 1 {
        let fits = |at: &usize| *at < before.len() && after[..*at] == before[..*at] && after[*at..] == before[*at + 1..];
        let first = after.iter().zip(before).take_while(|(a, b)| a == b).count();
        let at = placed.filter(fits).or(Some(first).filter(fits))?;
        out.remove(at);
    } else {
        return None;
    }
    Some(out)
}

impl Interaction {
    /// The photo's settings without the drag's preview, and their timestamp: those from before the drag, or what an
    /// edit committed during it left.
    pub(crate) fn committed(&self) -> (&Arc<DevelopSettings>, &Option<String>) {
        self.superseded.as_ref().map_or((&self.original, &self.original_edited), |(settings, edited)| (settings, edited))
    }

    /// What the interaction's step goes back to: the settings it started from, or the edit committed over it since.
    pub fn base(&self) -> &Arc<DevelopSettings> {
        self.superseded.as_ref().map_or(&self.original, |(settings, _)| settings)
    }

    /// An edit committed during the interaction left `settings` (and `edited`): the step goes back to them from now on.
    /// The one place the base moves. A step of the history (`from_history`: committed, taken back or done again) is what
    /// the masks shown hold from now on; any other edit (LightCraft's own bookkeeping) is no step, so masks it changed
    /// count as changed by the interaction.
    fn rebase(&mut self, settings: Arc<DevelopSettings>, edited: Option<String>, from_history: bool) {
        self.masks_changed = !from_history && (self.masks_changed || self.base().masks != settings.masks);
        self.superseded = Some((settings, edited));
        // (these settings are what a cancel now comes back to: the masks shown are its masks, each in its place)
        self.replaced_masks.clear();
        self.component_slots.clear();
    }
}

/// The ids of the masks and how many components each has, whatever their order: what adding or deleting a mask or a
/// component changes, and moving a mask up or down doesn't.
fn mask_layout(d: &DevelopSettings) -> Vec<(u32, usize)> {
    let mut layout: Vec<(u32, usize)> = d.masks.iter().map(|m| (m.id, m.components.len())).collect();
    layout.sort_unstable();
    layout
}

/// How many additions and deletions of a mask or a component lead from layout `a` to layout `b` ([`mask_layout`]).
fn layout_steps(a: &[(u32, usize)], b: &[(u32, usize)]) -> usize {
    let in_other = |id: u32, other: &[(u32, usize)]| other.iter().find(|m| m.0 == id).map(|m| m.1);
    let left: usize = a.iter().map(|(id, n)| in_other(*id, b).map_or(1, |m| n.abs_diff(m))).sum();
    left + b.iter().filter(|(id, _)| in_other(*id, a).is_none()).count()
}

/// Clears the marks ([`UndoEntry::masks_in_place`]) of `photo`'s steps in `stack`: the step about to join them brings
/// back masks no step made ([`Session::displaced_masks`]), so the masks those steps went back to are no longer the ones
/// shown when they are replayed, and they may be another range under the same id.
fn forget_mask_marks(stack: &mut [UndoEntry], photo: Option<PhotoId>) {
    if let Some(photo) = photo {
        stack.iter_mut().filter(|e| e.masks_in_place == Some(photo)).for_each(|e| e.masks_in_place = None);
    }
}

/// Whether `op` sets photo `id`'s develop settings, itself or inside a batch.
fn sets_develop(op: &Op, id: PhotoId) -> bool {
    match op {
        Op::SetDevelop { id: target, .. } => *target == id,
        Op::Batch { ops } => ops.iter().any(|op| sets_develop(op, id)),
        _ => false,
    }
}

/// The most photos an edit may touch for the view to follow it photo by photo; a larger edit is worked out whole.
const MAX_FOLLOWED: usize = 256;

/// The established clock precision for relative-date views and sidebar counts.
fn clock_minute(now: &str) -> &str {
    now.get(..16).unwrap_or(now)
}

/// Source of [`Session::visible_shared`] generations (process-wide, so two sessions never share one).
static VISIBLE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static LIBRARY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Work out the Auto white balance of the positive `d` draws from `src` (decoded with `info`) and store it in `d`.
pub(crate) fn work_out_auto_wb(src: &lightcraft_raster::Rgb32f, info: &lightcraft_pipeline::SourceInfo, d: &mut DevelopSettings) {
    let measured = lightcraft_pipeline::auto::auto_wb(&lightcraft_pipeline::negative::positive(src, d), info);
    store_auto_wb(measured, info, d);
}

/// Store in `d` the Auto white balance `(temp, tint)` measured on the positive of a photo decoded with `info`.
pub(crate) fn store_auto_wb((t, tint): (f64, f64), info: &lightcraft_pipeline::SourceInfo, d: &mut DevelopSettings) {
    lightcraft_pipeline::local::normalize_wb(d, info);
    d.wb.mode = lightcraft_develop::WbMode::Auto;
    d.wb.temp = t.clamp(2000.0, 50000.0);
    d.wb.tint = tint.clamp(-150.0, 150.0);
}

/// Whether `d` is on Auto and changes the infrared decode, the negative conversion, or the white balance from
/// `before`. Auto needs numbers measured on the resulting pixels. A preset, paste or sync may bring another
/// photo's numbers.
fn needs_own_auto(before: &DevelopSettings, d: &DevelopSettings) -> bool {
    d.wb.mode == lightcraft_develop::WbMode::Auto && (d.wb != before.wb || d.infrared != before.infrared || !cmd::converts_alike(before, d))
}

/// `d` keeps the white balance the photo had before the edit, whatever its mode: what the edit brought for Auto
/// was not worked out on this photo's pixels.
fn keep_wb(before: &DevelopSettings, d: &mut DevelopSettings) {
    d.wb = before.wb;
}

/// Call `f` on every `SetDevelop` of `op`, through nested batches, in order.
fn visit_set_develop(op: &Op, f: &mut impl FnMut(&Op)) {
    match op {
        Op::Batch { ops } => ops.iter().for_each(|o| visit_set_develop(o, f)),
        Op::SetDevelop { .. } => f(op),
        _ => {}
    }
}

/// Put `changed` (the settings of the `SetDevelop` ops by their order in [`visit_set_develop`]) into `op`. The History
/// step a batch pushes after a changed `SetDevelop` for the settings it set takes the new ones too.
fn write_refreshed(op: &mut Op, at: &mut usize, changed: &HashMap<usize, Arc<DevelopSettings>>) {
    match op {
        Op::Batch { ops } => {
            // per photo: (index of the op, settings before, settings after)
            let mut set: HashMap<PhotoId, Vec<(usize, Arc<DevelopSettings>, Arc<DevelopSettings>)>> = HashMap::new();
            for (i, o) in ops.iter_mut().enumerate() {
                match o {
                    Op::SetDevelop { id, settings, .. } => {
                        if let Some(next) = changed.get(at) {
                            set.entry(*id).or_default().push((i, std::mem::replace(settings, next.clone()), next.clone()));
                        }
                        *at += 1;
                    }
                    Op::Batch { .. } => write_refreshed(o, at, changed),
                    _ => {}
                }
            }
            if set.is_empty() {
                return;
            }
            for (j, o) in ops.iter_mut().enumerate() {
                if let Op::PushHistory { id, step } = o
                    && let Some(sets) = set.get(id)
                    && let Some((_, _, next)) = sets.iter().find(|(i, old, _)| *i < j && *step.settings == **old)
                {
                    step.settings = next.clone();
                }
            }
        }
        Op::SetDevelop { settings, .. } => {
            if let Some(next) = changed.get(at) {
                *settings = next.clone();
            }
            *at += 1;
        }
        _ => {}
    }
}

/// The lock of a running Discard Smart Previews, taken by a caller that makes several edits which each need it (none
/// where it needs none, and on the web, which has no discard).
#[cfg(not(target_arch = "wasm32"))]
type Held<'a> = Option<std::sync::MutexGuard<'a, cmd::previews::DiscardRetention>>;
#[cfg(target_arch = "wasm32")]
type Held<'a> = Option<&'a ()>;

/// What [`Session::commit_op`] takes besides the edit: what only some commits bring.
#[derive(Default)]
struct CommitExtras<'a, 'b> {
    /// The faces a verified conversion keeps.
    preserve_faces: Option<Arc<ConversionHashes>>,
    /// The discard lock the caller holds ([`Session::apply_through_held`]).
    held: Option<&'a mut Held<'b>>,
}

/// What an edit does with an Auto white balance when it converts a negative differently.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoWb {
    /// Work it out again on the new positive.
    Refresh,
    /// Keep the one the edit carries (a restore brings its own).
    Keep,
    /// Store the white balance numbers the edit names on a photo already on Auto, as they are: in a drag they stay a
    /// preview inside it.
    Numbers,
}

/// Copied develop settings (Copy Edit Settings). The copied photo's settings are kept whole, so
/// Paste Selected Settings can paste any group, also one the copy left out (crop, Remove, …; issue
/// #3056); a plain Paste applies [`Session::copy_groups`].
///
/// Made once per Copy, so it carries a hash of its contents made then: the bottom bar hashes the
/// clipboard every frame, and must not serialize the whole settings (masks, strokes, …) to do it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SettingsClipboard {
    /// The copied photo's settings, every group.
    settings: Arc<DevelopSettings>,
    /// The copied photo's size as oriented, to refit a pasted crop to a photo of another shape;
    /// `None` when unknown (the crop is then pasted as it is).
    dims: Option<(f64, f64)>,
    /// FNV-1a over the settings' JSON ([`DevelopSettings::hash64`]) and then over `dims`' bits:
    /// the same contents give the same hash in any session, unlike a counter.
    #[serde(skip)]
    hash: u64,
}

impl SettingsClipboard {
    pub fn new(settings: Arc<DevelopSettings>, dims: Option<(f64, f64)>) -> Self {
        // continue the settings' FNV-1a over the size: a tag byte for `None` / `Some`, then both bits
        let size = dims.map_or([0u8; 17], |(w, h)| {
            let mut b = [1u8; 17];
            b[1..9].copy_from_slice(&w.to_bits().to_le_bytes());
            b[9..].copy_from_slice(&h.to_bits().to_le_bytes());
            b
        });
        let hash = size.iter().fold(settings.hash64(), |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
        Self { settings, dims, hash }
    }

    /// The copied photo's settings, every group.
    pub fn settings(&self) -> &Arc<DevelopSettings> {
        &self.settings
    }

    /// The copied photo's size as oriented; `None` when unknown.
    pub fn dims(&self) -> Option<(f64, f64)> {
        self.dims
    }
}

/// Equal contents: the same hash (so equal clipboards hash alike, as [`Hash`] needs), then the
/// same settings and size.
impl PartialEq for SettingsClipboard {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.dims == other.dims && self.settings == other.settings
    }
}

/// Hashes the hash made at Copy: O(1), however large the copied settings are.
impl std::hash::Hash for SettingsClipboard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

pub struct Session {
    library_generation: u64,
    history_serial: u64,
    pending_history_exports: Vec<std::sync::Weak<export::PreparedHistoryExport>>,
    export_record: export::ExportRecord,
    /// Opaque crop choices can outlive the process, whose library counter restarts.
    crop_session: u64,
    /// Auto Sync: edits to the active photo also change the other selected photos (the settings
    /// that changed, nothing else).
    pub auto_sync: bool,
    /// The photos the running command left on their own profile because the profile it carried to them is made for
    /// another camera ([`Session::carried_onto`], [`Session::develop_op`]): Sync, Paste, Auto Sync and presets on a
    /// mixed-camera selection. [`Session::run_command`] reports how many as the command's `keptOwnProfile`: photos,
    /// not events, so a photo named twice (or reached by two steps of one command) counts once
    /// ([`Session::note_kept_own_profile`]).
    pub(crate) kept_own_profile: std::sync::Mutex<std::collections::BTreeSet<PhotoId>>,
    /// By content hash, how the decoder turns the stored pixels of each file this session imported or read a
    /// sidecar with ([`Session::note_orientation`]). The content decides it, so an entry never goes stale.
    decoded_orientations: std::sync::Mutex<HashMap<String, lightcraft_geom::Orientation>>,
    /// Set by `cmd::develop::edit_naming_wb` and `develop.merge` right before `set_develop`: the edit names its white
    /// balance, so an interaction preview records it as requested even when it equals the one shown.
    names_wb: bool,
    /// Set by `mask.component` right before `set_develop` (and cleared after it): the mask and the place of the component
    /// that the edit inserted or removed, which an interaction cannot tell from its neighbours when they are the same.
    pub(crate) component_edit: Option<(u32, usize)>,
    pub catalog: Catalog,
    pub source: LibrarySource,
    pub filter: Filter,
    /// The filter `library.toggleFilters` put aside (Library > Enable Filters off); not persisted.
    pub(crate) shelved_filter: Option<Filter>,
    /// The photos `photo.hide` keeps out of every view; not persisted.
    pub(crate) hidden: std::collections::HashSet<PhotoId>,
    /// Those of them the source and filter would show.
    pub(crate) hidden_here: Vec<PhotoId>,
    /// How many of those [`Session::narrow`] would show too.
    pub(crate) hidden_narrowed: usize,
    pub sort: Sort,
    /// Recently Deleted's own sort, so that looking there leaves the library's order as it was (its
    /// date grouping is not used). See [`Session::chosen_sort`].
    pub deleted_sort: Sort,
    pub selection: Selection,
    /// The grid order for the current source/filter/sort (cached by catalog revision, and kept through an edit
    /// that changed nothing the view reads: see [`Session::visible`]).
    /// Shared, so frontends can hold it across frames without copying ([`Session::visible_shared`]).
    visible: Arc<[PhotoId]>,
    visible_key: Option<ViewKey>,
    /// The minute used for a cached view whose rules depend on the session clock.
    visible_clock_minute: Option<String>,
    /// A view holds the photos it shows until it is refreshed (`library.holdView`): an edit that makes a photo stop
    /// matching a smart album's rules, Picks or the filter bar leaves it where it is. Off: the photo goes at once.
    pub hold_view: bool,
    /// The view last worked out, the catalog's revision then, and the photos in it before stacks are arranged.
    /// A small edit is followed from it: only the photos the edit touched are asked about again and put at their
    /// place in the order ([`Session::visible`]). It is also what a held view holds ([`Session::hold_view`]).
    /// Another source, filter or sort is another view, and so is a smart album whose rules were changed.
    base: Option<(String, u64, Vec<PhotoId>)>,
    /// How many times the view followed an edit from the list it had, and how many times it was worked out from
    /// every photo (`ui.inspect` → `perf`): what tells a slow library from a slow edit.
    pub view_followed: u64,
    pub view_worked_out: u64,
    /// How many times an edit changed nothing the view reads (a slider tick in a view that reads no develop state),
    /// so the list was kept as it was.
    pub view_kept: u64,
    /// Tests: work the view out whole every time (what following has to equal).
    #[cfg(test)]
    never_follow: bool,
    /// Identifies the current `visible` list: a new value (unique in the process) every time it
    /// is recomputed, so frontends can key their per-view caches on it instead of hashing the ids.
    visible_gen: u64,
    /// The last photo located in a visible list: (generation, photo, position).
    visible_position: Option<(u64, PhotoId, Option<usize>)>,
    #[cfg(test)]
    visible_position_scans: usize,
    /// A view's own narrowing over the library's filter (the Map view's location filter: Tagged,
    /// Untagged, Visible on Map): [`Session::visible`] keeps only the photos these rules match.
    /// It is not part of `filter` (never saved, not shown as filter chips, not in smart albums made
    /// from the view); the view that sets it clears it when it is left. Ported from PR #819.
    pub narrow: Option<lightcraft_catalog::RuleSet>,
    /// The narrowed list, its generation, and what it was narrowed from (base generation, the catalog's revision
    /// and minute when the rules need them, and the rules themselves).
    narrowed: Arc<[PhotoId]>,
    narrowed_gen: u64,
    narrow_key: Option<(u64, Option<u64>, Option<String>, String)>,
    visible_copies: u64,
    /// Photos in the current source with no filter on (cached like `visible`).
    total: Option<(ViewKey, usize, Option<String>)>,
    pub undo: Vec<UndoEntry>,
    /// Undo steps committed in this session, ever (the history drops its oldest past 1000, so
    /// its length can't tell how many steps a command just made; see [`Session::commits`]).
    commits: u64,
    pub redo: Vec<UndoEntry>,
    /// Exact filesystem repairs from discarded history; catalog inverses stay discarded.
    pub(crate) pending_sidecar_repairs: Vec<rename::SidecarMove>,
    /// File restores that no longer have a matching undo or redo step.
    pending_trash_restores: Arc<std::sync::Mutex<Vec<trash_job::TrashRecovery>>>,
    /// What the last search for missing photos saw of their sidecars, for the relink of what it found.
    compared_sidecars: Arc<std::sync::Mutex<cmd::missing::ComparedSidecars>>,
    /// The sidecars that photos were relinked to by a search (Find Missing Photos, Locate Folder, Synchronize Folder) and that
    /// were not saved or read again since ([`Session::note_found_sidecars`]).
    found_sidecars: std::sync::Mutex<std::collections::HashMap<PhotoId, Vec<sidecar::FoundSidecar>>>,
    /// Irreversible outcomes of the most recent rejected Trash commit in this session.
    last_failed_trash_commit: Vec<Value>,
    /// Reports and original-file evidence for files awaiting erase consent in this library.
    trash_retry_survey: Option<trash_job::TrashRetryReports>,
    pub interaction: Option<Interaction>,
    /// The number the last begun interaction was given ([`Interaction::serial`]).
    interaction_serial: u64,
    /// Mask IDs whose slots were replaced during the last cancelled interaction (#7165).
    pub last_cancel_replaced_masks: Vec<u32>,
    /// [`Interaction::component_slots`] of the last cancelled interaction.
    last_cancel_component_slots: Vec<(u32, Vec<Option<usize>>)>,
    /// The photo of the last cancelled interaction (`None`: there was none).
    last_cancel_photo: Option<PhotoId>,
    /// Set by a command whose change must not rewrite the photo's XMP sidecar even with auto-write on
    /// (a catalog-only edit of data the sidecar writer does not emit); consumed when the command ends.
    pub(crate) skip_auto_write: bool,
    /// Set by a command that takes the active photo out of the view and must not write to the library: the edits of that
    /// photo get no automatic version then ([`Session::auto_version`]); consumed when the command ends.
    pub(crate) skip_auto_version: bool,
    /// Set by a command with file results a caller must learn of even when the catalog can't be saved: the
    /// save's error is then `notSaved` in its result, in place of [`EngineError::NotSaved`]; consumed when the command ends.
    pub(crate) not_saved_in_result: bool,
    /// The running command published files whose History boundaries are still queued, perhaps from an earlier export:
    /// a failed save is that command's too, though it added no record of its own. Consumed when the command ends.
    pub(crate) boundary_to_save: bool,
    /// The queued changes hold what an export has to see saved: the History boundaries of files written, or the drag
    /// preparing an export committed. Cleared when the queue is written or dropped.
    pub(crate) boundary_unsaved: bool,
    /// The running command's result says, as `notSaved`, that the preferences could not be written: taken out again
    /// when the save at its end writes them.
    pub(crate) prefs_not_saved_told: bool,
    /// The folder metadata save or read waiting for `folder.metadataPump` ([`cmd::folder_metadata`]); dropped when another library opens.
    pub(crate) folder_metadata: Option<cmd::folder_metadata::FolderMetadataJob>,
    /// The photos whose Auto white balance a command left as it was because their pixels didn't load
    /// ([`Session::refresh_auto_wb_in`]); the command's result names them (`autoWbKept`).
    pub(crate) auto_wb_kept: Vec<PhotoId>,
    /// Auto white balances [`Session::preset_applied`] worked out lately, as (photo, settings asked,
    /// settings with the white balance, when its pixels didn't load, whether the scan is measured again), newest
    /// last: a preset panel asks for the same ones every frame. A failed one is tried again after
    /// [`presets::AUTO_WB_RETRY`] (a file can come back without any catalog change).
    pub(crate) auto_wb_memo: Vec<(PhotoId, DevelopSettings, DevelopSettings, Option<web_time::Instant>, bool)>,
    /// The catalog revision [`Session::auto_wb_memo`] was worked out at: a change of any kind (a commit, a source
    /// re-read that changes the catalog) drops it.
    pub(crate) auto_wb_memo_at: u64,
    /// [`media::MediaCache::camera_profiles_stamp`] when [`Session::auto_wb_memo`] was worked out: a profile that
    /// changed under the same id, with the catalog as it was, drops it too.
    pub(crate) auto_wb_memo_profiles: u64,
    /// [`denoise::State::generation`] when [`Session::auto_wb_memo`] was worked out: a denoised picture that replaced a
    /// source (no catalog change) drops it too.
    pub(crate) auto_wb_memo_denoise: u64,
    /// The order of Reload from Disk runs, so an older one finishing late is dropped ([`cmd::reload`]).
    pub(crate) reload_tickets: cmd::reload::Tickets,
    /// Photos whose automatic XMP sidecar write failed (their folder offline, read-only or full), written again by
    /// [`Session::retry_unsaved_sidecars`] once their file is reachable.
    pub(crate) unsaved_sidecars: std::collections::BTreeSet<PhotoId>,
    copy_sidecars: sidecar::CopySidecars,
    /// AI denoise: the model in use, the photos that have their picture and the work in progress.
    pub(crate) denoise: denoise::State,
    /// AI Defringe: the installed model, the corrections in memory and the one being made.
    pub(crate) aidefringe: aidefringe::State,
    /// Where the host keeps face models (one folder each); `None` where there is no file system (the web).
    pub face_models_dir: Option<std::path::PathBuf>,
    /// Face model downloads started this session (the staged files wait in `<face_models_dir>/.downloads`).
    pub face_downloads: face_download::Downloads,
    /// The lens database download ([`lensfun_download`]).
    pub lensfun: lensfun_download::Download,
    /// The host may offer the lens database at its start, and fetch it after the user's yes
    /// ([`Session::with_lens_auto_download`]; when: [`lensfun_download::fetch_on_start`]).
    pub lens_auto_download: bool,
    /// Reverse geocoding: the parsed place names and their download (`metadata.*PlaceNames`).
    pub place_names: cmd::geocode::PlaceNames,
    /// The user's own list of models to download (`catalog.json` in the models folder), as last read.
    pub(crate) face_catalog: lightcraft_faces::catalog::Catalog,
    /// The loaded recognition model and the face embeddings made with it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) faces: faces_index::FacesState,
    /// Reading focus points for photos imported before they were read (`photo.readFocusPoints`, `focus.pump`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) focus_scan: focus_scan::FocusScan,
    /// Copied develop settings for Paste (Copy Edit Settings).
    pub clipboard: Option<SettingsClipboard>,
    /// The photo the clipboard was copied from (an Upright correction moves only between entries of
    /// the same file: [`crate::upright_transfer`]). It follows that file when a step moves, renames
    /// or converts it ([`Session::follow_copied_file`]).
    pub clipboard_source: Option<crate::upright_transfer::UprightSource>,
    /// The folder on disk the [`LibrarySource::Folder`] view browses.
    pub browse: Option<Browse>,
    /// The folder the [`LibrarySource::LibraryFolder`] view shows: the library's photos imported
    /// from it and from the folders inside it.
    pub library_folder: Option<String>,
    /// Copied metadata (`photo.copyMetadata`): photo.setMeta params.
    pub meta_clipboard: Option<Value>,
    /// The copied Color Grading wheel (`grading.copyWheel`), apart from [`Session::clipboard`], so copying a wheel
    /// doesn't replace copied develop settings.
    grading_clipboard: Option<lightcraft_develop::Wheel>,
    /// The photo that was active before the current one (Paste Settings from Previous).
    pub previous_active: Option<PhotoId>,
    /// Groups last used for Copy (Lightroom remembers them): what a plain Paste applies.
    pub copy_groups: Vec<lightcraft_develop::SettingsGroup>,
    /// Built-in then user presets; its generation tells savers and caches when it changed.
    pub presets: presets::PresetList,
    /// Favourite profile ids (persisted with the library, like preset favourites).
    pub profile_favorites: Vec<String>,
    /// Recently applied profile ids, newest first (at most [`presets::RECENT_PROFILES`]).
    pub profile_recent: Vec<String>,
    /// Executed commands (actions / debugging / replay).
    pub journal: Vec<(String, Value)>,
    /// Ops applied since the last `drain_log` (for persistence).
    pending_log: Vec<Op>,
    pub media: media::MediaCache,
    /// Current time provider (ISO 8601); injectable for tests and wasm.
    pub clock: Box<dyn Fn() -> String + Send>,
    /// The Trash `photo.trashFiles` moves files to (the system's; tests use one of their own).
    pub trash: std::sync::Arc<dyn trash::Bin>,
    /// Held by a Move Files to Trash at work ([`trash_job::TrashPlan`]): another one, and the
    /// commands that move files, wait for it ([`Session::refuse_while_trashing`]).
    pub(crate) trash_busy: Arc<std::sync::atomic::AtomicBool>,
    /// Only the session owns this token. Unlike library_identity, it expires even if a
    /// background job still holds the old library's identity for recovery.
    trash_library: Arc<()>,
    /// Set while [`Session::execute_trash_history_apart`] runs an Undo or Redo.
    trash_history_apart: bool,
    /// The file work of a Trash step that Undo or Redo left to the caller.
    trash_history_files: Option<trash_job::HistoryFiles>,
    depth: u32,
    /// Set while [`Session::set_develop_of_masks`] commits: the photo whose masks the step it makes edits in place.
    editing_masks: Option<PhotoId>,
    /// [`Session::start_waiting`] is starting tasks (the commands it runs don't start more themselves).
    starting_waiting: bool,
    /// Selected mask (Masking panel), by mask id.
    pub active_mask: Option<u32>,
    /// AI masks (SAM 3): the model and the last photo prepared for it.
    pub segmenter: segment::Segmenter,
    /// Selected spot (Remove panel), by index into the active photo's spots.
    pub active_spot: Option<usize>,
    /// The persistent library this session writes to (`None` = in-memory only).
    pub library: Option<library::Library>,
    /// Identity of current library opening; refreshed only after a successful open.
    pub(crate) library_identity: Arc<()>,
    /// XMP sidecar preferences (persisted with the library).
    pub xmp: sidecar::XmpPrefs,
    /// Parameters of the last export (`app.export` params, minus targets), persisted in prefs.json.
    pub last_export: Option<serde_json::Value>,
    /// The options of the last Photo Merge started, per command (`merge.hdr`, `merge.panorama`,
    /// `merge.hdrPanorama`): the merge dialog opens with them and "… with Last Settings" uses
    /// them. Persisted in prefs.json.
    pub last_merge: std::collections::BTreeMap<String, serde_json::Value>,
    /// The user's export presets (built-ins: [`export::builtin_presets`]), persisted in prefs.json.
    pub export_presets: Vec<export::ExportPreset>,
    /// The Print module's current layout, image settings, page, guides and job (`print.*`). Lives
    /// with the session, so the app, CLI, control channel and MCP all see the same print.
    pub print: print::template::PrintSettings,
    /// Saved print templates (`print.template.*`), persisted in prefs.json.
    pub print_templates: Vec<print::template::PrintTemplate>,
    /// Saved locations read from an older `prefs.json` (`savedLocations`) and not yet confirmed
    /// in `locations.json`: written back to `prefs.json` until they are, never dropped before
    /// (see [`crate::locations`]).
    pub(crate) legacy_locations: Vec<serde_json::Value>,
    /// [`Session::legacy_locations`] were taken into the active list, so writing `locations.json`
    /// confirms them. `false` when `locations.json` was damaged: the list written then doesn't hold
    /// them, and they stay in `prefs.json`.
    pub(crate) legacy_in_locations: bool,
    /// The map's tile source (persisted in prefs.json), tile cache folder and tile service.
    pub map: map::MapState,
    /// The Template Browser's folders besides [`print::template::DEFAULT_FOLDER`], sorted by name
    /// (`print.template.folder.*`), persisted in prefs.json.
    pub print_template_folders: Vec<String>,
    /// Metadata presets (`metadata.*`), persisted in prefs.json.
    pub metadata_presets: Vec<cmd::metadata::MetadataPreset>,
    /// Saved filter-bar settings (`filter.*`), persisted in prefs.json.
    pub filter_presets: Vec<cmd::filters::FilterPreset>,
    /// The user's point-curve presets (`curve.*`; built-ins: [`cmd::curves::builtin_presets`]),
    /// persisted in prefs.json.
    pub curve_presets: Vec<cmd::curves::CurvePreset>,
    /// The crop tool's saved and hidden aspect ratios (`crop.customAspect.save`…). App-wide, not the library's: the
    /// host keeps them (the app in `ui.json`) and hands them to the session; opening a library leaves them as they are.
    pub crop_aspects: cmd::crop_aspects::CropAspects,
    /// Imported camera profiles (`.dcp`).
    pub dcp_profiles: Vec<cmd::dcp_profiles::DcpEntry>,
    /// Mask effect presets (the Masking panel's Effect menu).
    pub mask_effects: Vec<cmd::mask_effects::MaskEffect>,
    /// The effect a new mask of each kind (`brush`, `linear`…) starts with: the one last applied
    /// to a mask of that kind.
    pub mask_tool_effects: std::collections::BTreeMap<String, String>,
    /// Saved colour-label name sets.
    pub label_sets: Vec<cmd::manage::LabelSet>,
    /// Look-alike signatures by content key (Find Similar).
    pub signatures: std::collections::HashMap<String, [f32; 64]>,
    /// Imported `.cube` LUT profiles.
    pub lut_profiles: Vec<cmd::lut_profiles::LutProfile>,
    /// The target album B adds to (`None` = the Quick Collection).
    pub target_album: Option<lightcraft_catalog::AlbumId>,
    /// Photos whose GPS position was set or cleared by a command in this session (map drops, pins
    /// moved, Remove GPS Coordinates, the Info panel's GPS field): their sidecars take LightCraft's
    /// position as it is ([`sidecar::GPS_OWNED`]), so a cleared one (or an undone geotag) is removed
    /// from the sidecar too. Other photos' sidecar GPS is never removed (LightCraft doesn't read GPS
    /// from sidecars). Kept with the library's preferences (`prefs.json` `gpsOwned`), so it
    /// survives a reopen; another library brings its own (photo ids are per library).
    pub gps_edited: std::collections::HashSet<PhotoId>,
    /// Of [`Session::gps_edited`], the photos whose GPS change isn't on disk yet: left out of
    /// `prefs.json` until it is ([`Session::own_gps`]).
    pub(crate) gps_unconfirmed: std::collections::HashSet<PhotoId>,
    /// Photos whose capture time was edited by a command in this library (Edit Capture Time): as
    /// [`Session::gps_edited`] for the position, their sidecars take LightCraft's capture time as
    /// it is ([`sidecar::CAPTURED_OWNED`]), so an edit undone back to no capture time is removed
    /// from the sidecar too. Kept with the library's preferences (`prefs.json` `capturedOwned`).
    pub captured_edited: std::collections::HashSet<PhotoId>,
    /// Of [`Session::captured_edited`], the photos whose change isn't on disk yet
    /// ([`Session::own_captured`]).
    pub(crate) captured_unconfirmed: std::collections::HashSet<PhotoId>,
    /// Auto import: files seen in the watched folder and their size then (a file is imported once
    /// its size held between two scans).
    pub auto_import_seen: std::collections::HashMap<String, u64>,
    /// Copies handed to an importer and placements awaiting a catalog retry.
    pub(crate) watched_copies: import::WatchedCopies,
    /// Keyword sets (⌥1–⌥9 apply the current set's keywords), the one in use (`None` = Recent
    /// Keywords) and the recently added keywords, newest first.
    pub keyword_sets: Vec<cmd::keywords::KeywordSet>,
    pub keyword_set: Option<String>,
    pub recent_keywords: Vec<String>,
    /// Before/After: the "before" settings chosen per photo (this session; default: the photo's
    /// import state). See `cmd/before.rs`.
    pub before: HashMap<PhotoId, Arc<DevelopSettings>>,
    /// File probes from the last import review (`library.importPreview`), reused by the import.
    pub import_probes: std::collections::HashMap<String, media::ProbeInfo>,
    /// Paths prepared imports have readied but not committed yet. Cleanup of an abandoned
    /// background import consults this so it cannot unlink a file another import is about to use.
    pub(crate) import_claims: import::claims::ImportClaims,
    /// Serialize duplicate claims with ownership changes. Workers resolve any new paths off the UI thread.
    cleanup_identity: Arc<std::sync::Mutex<()>>,
    cleanup_changes: Vec<std::sync::mpsc::Sender<(PhotoId, Option<String>)>>,
    /// The last Synchronize Folder scan, which `folder.synchronize` acts on while it is current
    /// (see [`Session::take_folder_changes`]).
    pub folder_changes: Option<sync::FolderChanges>,
    pub(crate) sync_frames: sync::FrameProbes,
    folder_scans: sync::FolderScans,
    /// For each photo, how many times a change that went through the undo history (an edit, an undo or a redo) altered
    /// its detector-made regions ([`cmd::face_detect::detector_made`]); photos never so changed are absent. Background
    /// detection is not one of them. A saved folder scan ignores a photo's detector-made regions only while its count
    /// stays as it was when the scan began.
    pub(crate) detector_region_edits: HashMap<PhotoId, u64>,
    /// Background tasks in flight (imports, exports, preview builds…), for the activity stack and
    /// `activity.list` / `activity.cancel`.
    pub activity: activity::Activity,
    /// The last (or running) slideshow export (`slideshow.export`).
    pub slideshow_export: Option<std::sync::Arc<slideshow_export::ExportRun>>,
    /// The last (or running) Build Previews.
    pub preview_build: Option<std::sync::Arc<cmd::previews::PreviewBuild>>,
    /// Configured Immich servers (persisted per user in the config folder, never in the library).
    pub immich_servers: Vec<cmd::immich::ImmichServer>,
    /// Where the Immich settings file lives; `None` = the default in the per-user config folder.
    /// Tests point it at a scratch path so they never touch the real one.
    pub immich_store: Option<std::path::PathBuf>,
    /// A background `immich.import` run (the dialog's path): the engine's worker downloads, this
    /// session commits. Poll with [`Session::poll_immich_import`].
    #[cfg(not(target_arch = "wasm32"))]
    pub immich_import: Option<cmd::immich::ImmichImportJob>,
    /// Commit workers of abandoned Immich imports. The session drains them on its own thread,
    /// where cleanup can check the live catalog before removing a prepared copy.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) retired_immich: Vec<cmd::immich::RetiredImmich>,
    /// What dropped imports wrote, until it is removed. A worker reads the files; the removals happen on the session's
    /// thread, against the live catalog.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) import_leftovers: import::leftovers::ImportLeftovers,
    #[cfg(not(target_arch = "wasm32"))]
    smart_whites: cmd::previews::SmartWhites,
    /// Preparing photos in the background: settings (app-wide and this library's) and the build
    /// it runs ([`prep`]).
    pub prep: prep::PrepState,
    /// The long edge (px) the loupe renders at on this screen, as the frontend last said
    /// (0: not known). Standard previews are built at least this big, so the loupe can use them.
    pub loupe_edge: usize,
    /// Builds that were replaced before a frontend announced them, including builds still draining
    /// ([`Session::take_unreported_builds`]).
    unreported_builds: Vec<std::sync::Arc<cmd::previews::PreviewBuild>>,
    /// The builds of the open library that run on a worker, for the photos they set aside.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) follow_ups: Vec<cmd::previews::FollowUp>,
    /// The builds whose follow-up waits in line, each with the id of its waiting task, so that taking that task out of
    /// the line also says that nothing follows ([`Session::cancel_follow_up`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) queued_follow_ups: Vec<(u64, std::sync::Arc<cmd::previews::PreviewBuild>)>,
    /// Develop defaults applied on import (persisted in prefs.json).
    pub import_defaults: import::ImportDefaults,
    /// Disk budget of the library's thumbnail cache in MB (0 = default; persisted in prefs.json).
    pub cache_mb: u32,
    /// The once-per-session alert for a drive running low under the preview cache ([`disk_space`]).
    pub(crate) disk_alert: disk_space::DiskAlertState,
    /// Slideshow playback settings (`slideshow.playback`; persisted in prefs.json).
    pub slideshow: slideshow::PlaybackSettings,
    /// Slideshow slide layout: Layout, Options and Backdrop (`slideshow.layout`; persisted in
    /// prefs.json).
    pub slide_layout: slide::SlideSettings,
    /// Slideshow overlays (identity plate, rating stars, text overlays, watermark).
    pub slide_overlays: slide_overlay::OverlaySettings,
    /// Slideshow intro and ending screens (`slideshow.titles`; persisted in prefs.json).
    pub slide_titles: slide_title::TitleSettings,
    /// Where user slideshow templates are kept (`<config>/slideshow-templates`;
    /// [`Session::with_default_slide_templates`]). `None`: the built-in templates only.
    pub slide_templates_dir: Option<std::path::PathBuf>,
    /// The slideshow settings before the last template was applied ("Previous settings"; this
    /// session only: library preferences have no undo).
    pub slide_templates_previous: Option<slide_template::SlideLook>,
    /// The templates as last listed.
    pub(crate) slide_templates_cache: slide_template::Cache,
    /// The background image the slides last rendered (shared by slide jobs: rendered once).
    pub slide_backdrop: std::sync::Arc<slide::BackdropCache>,
    /// Where smart previews are kept when not in the library folder (persisted in prefs.json).
    pub smart_previews_dir: Option<std::path::PathBuf>,
    /// Untouched Local records of folders not browsed for this many days are forgotten when the
    /// library opens (0 = never; persisted in prefs.json). See `cmd/browse.rs`.
    pub forget_local_days: u32,
    /// Adds exported files to Apple Photos ([`apple_photos`]): `/usr/bin/osascript`, installed by
    /// [`Session::with_fs`] on macOS; `None` elsewhere and in sessions without a file system. Tests
    /// put a fake here.
    #[cfg(not(target_arch = "wasm32"))]
    pub apple_photos: Option<apple_photos::Runner>,
    /// This session's Apple Photos imports, running or finished (`export.photosImports`).
    #[cfg(not(target_arch = "wasm32"))]
    pub apple_photos_imports: apple_photos::Imports,
    /// Apple Photos imports run on a worker by default (`export.addToPhotos` without `wait`,
    /// `app.export` without `background`): set by the desktop app, which answers control requests
    /// on its UI thread. Off (the default), they wait for Photos, so a one-shot process
    /// (lightcraft-cli, a script) never ends in the middle of one.
    #[cfg(not(target_arch = "wasm32"))]
    pub apple_photos_background: bool,
}

impl Default for Session {
    fn default() -> Self {
        Session::new()
    }
}

impl Session {
    /// Commands that move files or undo a step wait while Move Files to Trash is at work: a path
    /// it planned must not come to name another photo's file before it is moved or erased.
    pub(crate) fn refuse_while_trashing(&self, c: &str) -> Result<()> {
        if self.trash_busy() {
            return Err(cmd::bad(c, "files are being moved to the Trash: try again when that has finished"));
        }
        Ok(())
    }

    /// Whether files are being moved to the Trash, or put back from it: a Move Files to Trash,
    /// or the file work of an Undo or Redo of one, is at work.
    pub fn trash_busy(&self) -> bool {
        self.trash_busy.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn library_generation(&self) -> u64 {
        self.library_generation
    }

    pub fn new() -> Session {
        Session {
            library_generation: LIBRARY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            history_serial: 0,
            pending_history_exports: Vec::new(),
            export_record: Default::default(),
            crop_session: RandomState::new().hash_one(web_time::SystemTime::now()),
            auto_sync: false,
            kept_own_profile: Default::default(),
            decoded_orientations: Default::default(),
            names_wb: false,
            component_edit: None,
            catalog: Catalog::new(),
            source: LibrarySource::All,
            filter: Filter::default(),
            shelved_filter: None,
            hidden: Default::default(),
            hidden_here: Vec::new(),
            hidden_narrowed: 0,
            sort: Sort::default(),
            deleted_sort: view::recently_deleted_sort(),
            selection: Selection::default(),
            visible: Vec::new().into(),
            visible_key: None,
            visible_clock_minute: None,
            hold_view: false,
            base: None,
            view_followed: 0,
            view_worked_out: 0,
            view_kept: 0,
            #[cfg(test)]
            never_follow: false,
            visible_gen: 0,
            visible_position: None,
            #[cfg(test)]
            visible_position_scans: 0,
            narrow: None,
            narrowed: Vec::new().into(),
            narrowed_gen: 0,
            narrow_key: None,
            visible_copies: 0,
            total: None,
            undo: Vec::new(),
            commits: 0,
            redo: Vec::new(),
            pending_sidecar_repairs: Vec::new(),
            pending_trash_restores: Arc::default(),
            compared_sidecars: Arc::default(),
            found_sidecars: Default::default(),
            last_failed_trash_commit: Vec::new(),
            trash_retry_survey: None,
            interaction: None,
            interaction_serial: 0,
            last_cancel_replaced_masks: Vec::new(),
            last_cancel_component_slots: Vec::new(),
            last_cancel_photo: None,
            skip_auto_write: false,
            skip_auto_version: false,
            not_saved_in_result: false,
            boundary_to_save: false,
            boundary_unsaved: false,
            prefs_not_saved_told: false,
            folder_metadata: None,
            auto_wb_kept: Vec::new(),
            auto_wb_memo: Vec::new(),
            auto_wb_memo_at: 0,
            auto_wb_memo_profiles: 0,
            auto_wb_memo_denoise: 0,
            reload_tickets: Default::default(),
            unsaved_sidecars: Default::default(),
            copy_sidecars: Default::default(),
            denoise: Default::default(),
            aidefringe: Default::default(),
            face_models_dir: None,
            face_downloads: Default::default(),
            lensfun: Default::default(),
            lens_auto_download: false,
            place_names: Default::default(),
            face_catalog: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            faces: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            focus_scan: Default::default(),
            clipboard: None,
            clipboard_source: None,
            meta_clipboard: None,
            grading_clipboard: None,
            browse: None,
            library_folder: None,
            previous_active: None,
            copy_groups: lightcraft_develop::SettingsGroup::default_copy(),
            presets: presets::PresetList::new(presets::builtin()),
            profile_favorites: Vec::new(),
            profile_recent: Vec::new(),
            journal: Vec::new(),
            pending_log: Vec::new(),
            media: media::MediaCache::default(),
            clock: Box::new(|| "2026-09-30T12:00:00".to_string()),
            trash: std::sync::Arc::new(trash::SystemBin),
            depth: 0,
            editing_masks: None,
            starting_waiting: false,
            active_mask: None,
            segmenter: segment::Segmenter::default(),
            active_spot: None,
            library: None,
            library_identity: Arc::new(()),
            trash_busy: Arc::default(),
            trash_library: Arc::default(),
            trash_history_apart: false,
            trash_history_files: None,
            xmp: sidecar::XmpPrefs::default(),
            last_export: None,
            last_merge: Default::default(),
            export_presets: Vec::new(),
            print: Default::default(),
            print_templates: Vec::new(),
            legacy_locations: Vec::new(),
            legacy_in_locations: false,
            map: map::MapState::default(),
            print_template_folders: Vec::new(),
            metadata_presets: Vec::new(),
            filter_presets: Vec::new(),
            curve_presets: Vec::new(),
            crop_aspects: Default::default(),
            dcp_profiles: Vec::new(),
            mask_effects: Vec::new(),
            mask_tool_effects: Default::default(),
            label_sets: Vec::new(),
            signatures: Default::default(),
            lut_profiles: Vec::new(),
            target_album: None,
            gps_edited: Default::default(),
            gps_unconfirmed: Default::default(),
            captured_edited: Default::default(),
            captured_unconfirmed: Default::default(),
            auto_import_seen: Default::default(),
            watched_copies: Default::default(),
            keyword_sets: Vec::new(),
            keyword_set: None,
            recent_keywords: Vec::new(),
            before: Default::default(),
            import_probes: Default::default(),
            import_claims: Default::default(),
            cleanup_identity: Arc::default(),
            cleanup_changes: Vec::new(),
            folder_changes: None,
            sync_frames: Default::default(),
            folder_scans: Default::default(),
            detector_region_edits: Default::default(),
            activity: Default::default(),
            preview_build: None,
            immich_servers: Vec::new(),
            immich_store: None,
            #[cfg(not(target_arch = "wasm32"))]
            immich_import: None,
            #[cfg(not(target_arch = "wasm32"))]
            retired_immich: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            import_leftovers: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            smart_whites: Default::default(),
            prep: Default::default(),
            loupe_edge: 0,
            unreported_builds: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            follow_ups: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            queued_follow_ups: Vec::new(),
            slideshow_export: None,
            import_defaults: import::ImportDefaults::default(),
            cache_mb: 0,
            disk_alert: Default::default(),
            slideshow: slideshow::PlaybackSettings::default(),
            slide_layout: slide::SlideSettings::default(),
            slide_overlays: slide_overlay::OverlaySettings::default(),
            slide_titles: slide_title::TitleSettings::default(),
            slide_templates_dir: None,
            slide_templates_previous: None,
            slide_templates_cache: None,
            slide_backdrop: Default::default(),
            smart_previews_dir: None,
            forget_local_days: lightcraft_catalog::DEFAULT_FORGET_DAYS,
            #[cfg(not(target_arch = "wasm32"))]
            apple_photos: None,
            #[cfg(not(target_arch = "wasm32"))]
            apple_photos_imports: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            apple_photos_background: false,
        }
    }

    /// A session with the procedurally generated demo library loaded.
    pub fn with_demo() -> Session {
        let mut s = Session::new();
        demo::load(&mut s);
        s
    }

    /// Run a command by id. THE entry point for every frontend.
    pub fn execute(&mut self, id: &str, params: &Value) -> Result<Value> {
        // (what a build found since the last command)
        self.learn_built_shapes();
        let r = self.dispatch(id, params, true);
        // a task this command freed the lane of starts now, not at the next frame
        self.start_waiting();
        r
    }

    /// [`Session::execute`] without starting waiting tasks; `journal`: record the call when the command is journaled
    /// (not for a task that waited: the call that asked for it is recorded already).
    fn dispatch(&mut self, id: &str, params: &Value, journal: bool) -> Result<Value> {
        let spec = find_command(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
        // a command that validates the photos a call names isn't held back by the selection
        if !(spec.explicit_targets && cmd::names_photos(id, params)) {
            (spec.enabled)(self).map_err(|why| EngineError::Disabled(id.to_string(), why))?;
        }
        let empty = Value::Object(Default::default());
        let params = if params.is_null() { &empty } else { params };
        // the serial is the check's, not the command's: a command that refuses unknown keys never sees it, and a
        // journaled call doesn't carry a serial that a replay would find ended
        let stripped;
        let params = if id != "develop.beginInteraction" && params.get("interaction").is_some() {
            self.check_interaction_param(id, params)?;
            stripped = {
                let mut p = params.clone();
                if let Some(o) = p.as_object_mut() {
                    o.remove("interaction");
                }
                p
            };
            &stripped
        } else {
            params
        };
        self.run_command(id, (journal && spec.journal).then_some(params), |s| (spec.run)(s, params)).map_err(|e| match e {
            // a shared parameter check ([`Session::targets`]) names the command it ran for
            EngineError::BadParams { cmd, msg } if cmd.is_empty() => EngineError::BadParams { cmd: id.to_string(), msg },
            e => e,
        })
    }

    /// Reject a command that names an `interaction` serial when that interaction is not the live
    /// one. Calls that omit `interaction` (or pass `null`) keep the legacy behaviour. [`Session::execute`] checks it; a
    /// frontend that carries a command out itself, on a worker thread, asks first.
    pub fn check_interaction_param(&self, cmd: &str, params: &Value) -> Result<()> {
        let Some(v) = params.get("interaction").filter(|v| !v.is_null()) else {
            return Ok(());
        };
        let serial =
            v.as_u64().ok_or_else(|| EngineError::BadParams { cmd: cmd.to_string(), msg: "`interaction` must be a non-negative integer".into() })?;
        // serials count up from 1: 0 and anything past the last one issued never named an interaction
        if serial == 0 || serial > self.interaction_serial {
            return Err(EngineError::BadParams { cmd: cmd.to_string(), msg: format!("unknown interaction {serial}") });
        }
        match self.interaction_serial() {
            Some(current) if current == serial => Ok(()),
            Some(current) => {
                Err(EngineError::BadParams { cmd: cmd.to_string(), msg: format!("interaction {serial} was replaced by interaction {current}") })
            }
            None => Err(EngineError::BadParams { cmd: cmd.to_string(), msg: format!("interaction {serial} has ended") }),
        }
    }

    /// Keep the 16 newest displaced builds in each state, finished and draining.
    pub(crate) fn keep_unreported_build(&mut self, build: std::sync::Arc<cmd::previews::PreviewBuild>) {
        const KEEP: usize = 16;
        self.unreported_builds.push(build);
        let mut finished_slots = KEEP;
        let mut draining_slots = KEEP;
        for index in (0..self.unreported_builds.len()).rev() {
            let finished = self.unreported_builds[index].finished.load(std::sync::atomic::Ordering::Acquire);
            let remaining = if finished { &mut finished_slots } else { &mut draining_slots };
            if *remaining == 0 {
                self.unreported_builds.remove(index);
            } else {
                *remaining -= 1;
            }
        }
    }

    /// Take finished displaced builds once, in queue order. Builds still draining stay queued. The frontend announces
    /// each (and sets its `reported`) like the current build's end.
    pub fn take_unreported_builds(&mut self) -> Vec<std::sync::Arc<cmd::previews::PreviewBuild>> {
        self.unreported_builds.extract_if(.., |build| build.finished.load(std::sync::atomic::Ordering::Acquire)).collect()
    }

    /// Start the tasks waiting in line whose lane is free ([`crate::activity`]), each by running the command it was
    /// asked with. One that can't start is logged and the next in line goes on. Every frontend gets this after each
    /// command; the app also calls it every frame, and the MCP server while [`Session::has_waiting`], for a lane that
    /// frees while nothing is asked.
    pub fn start_waiting(&mut self) {
        self.learn_built_shapes();
        if self.depth > 0 || self.starting_waiting {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        cmd::previews::line_up_follow_ups(self);
        #[cfg(not(target_arch = "wasm32"))]
        self.apply_smart_whites();
        self.starting_waiting = true;
        // (bounded: each turn takes one task out of a line that is at most this long)
        for _ in 0..activity::MAX_WAITING {
            #[cfg(not(target_arch = "wasm32"))]
            let next = self.activity.take_ready_if(|r| !cmd::previews::held_back(self, r));
            #[cfg(target_arch = "wasm32")]
            let next = self.activity.take_ready();
            let Some(w) = next else { break };
            // (it starts now: it is no longer a waiting follow-up that can be cancelled)
            #[cfg(not(target_arch = "wasm32"))]
            let follow_up = self.queued_follow_ups.iter().position(|(id, _)| *id == w.id).map(|at| self.queued_follow_ups.remove(at).1);
            let r = self.dispatch(&w.request.command, &w.request.params, false);
            self.activity.started();
            if let Err(e) = r {
                log::warn!("{}: a task that waited could not start: {e}", w.request.command);
                // (a follow-up that can't start is not coming: the build it follows stops saying that it does)
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(build) = follow_up {
                    build.nothing_follows.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        self.starting_waiting = false;
    }

    /// Whether [`Session::start_waiting`] has something to start once a running task ends: a task in line, or the
    /// follow-up of a preview build.
    pub fn has_waiting(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.follow_ups.is_empty() {
            return true;
        }
        !self.activity.waiting().is_empty()
    }

    /// Run `f` as command `id` with what [`Session::execute`] does around every command: the
    /// panic guard, auto versions, XMP sidecar auto-write and the durable save (a failed save is
    /// `NotSaved`, or `notSaved` in the result of a command that asks for that: `not_saved_in_result`).
    /// Not journaled ([`Session::record_call`]). The app's import task commits its batches this way.
    pub fn execute_fn(&mut self, id: &str, f: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
        self.run_command(id, None, f)
    }

    /// Put a call into the command journal (`journal.list`). [`Session::execute`] does; a frontend that carried a
    /// command out itself, in steps, does it when the command is done.
    pub fn record_call(&mut self, id: &str, params: Value) {
        self.journal.push((id.to_string(), params));
        if self.journal.len() > 10_000 {
            self.journal.drain(..1000);
        }
    }

    fn run_command(&mut self, id: &str, journal: Option<&Value>, f: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
        let sequence = |s: &Session| s.library.as_ref().map(|lib| lib.journal().seq());
        let before = sequence(self);
        let log_start = self.pending_log.len();
        let was_active = self.active();
        if self.depth == 0 {
            self.auto_wb_kept.clear();
        }
        self.depth += 1;
        // (a command run by another counts for both: the outer one's photos are put back after it, with the inner one's
        // when it succeeded; a command that failed changed none of its photos, so they kept nothing)
        let outer = self.take_kept_own_profile();
        // last-resort guard: a panic in a command is that command's error, not a crash
        let mut r = guard::catch(&format!("`{id}`"), || f(self)).unwrap_or_else(|e| Err(EngineError::Other(e)));
        let inner = self.take_kept_own_profile();
        let kept = inner.len();
        // (the outermost command's photos are counted and dropped: none are kept past it, so the set never grows over a
        // session, nor holds photo ids of a library closed since)
        if self.depth > 1 {
            let mut held = self.kept_own_profile.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *held = outer;
            if r.is_ok() {
                held.extend(inner);
            }
        }
        // photos an edit carried to that kept their own profile (made for another camera than theirs): a partial
        // result, said so in the result rather than counted as changed like the rest
        if kept > 0 {
            match &mut r {
                Ok(Value::Object(o)) => {
                    o.insert("keptOwnProfile".into(), Value::from(kept));
                }
                Ok(v @ Value::Null) => *v = serde_json::json!({"keptOwnProfile": kept}),
                _ => {}
            }
        }
        self.depth -= 1;
        // (a command that removed a waiting Subject / Background mask or component, Reset Edits or a paste
        // included, must not leave its request to fill a later mask that takes the same id)
        if self.depth == 0 {
            self.forget_stale_subject_requests();
        }
        // an Auto white balance that stayed as it was (its photo's pixels didn't load) is told, not only logged
        if self.depth == 0 && !self.auto_wb_kept.is_empty() {
            let mut kept: Vec<u64> = std::mem::take(&mut self.auto_wb_kept).iter().map(|p| p.0).collect();
            kept.sort_unstable();
            kept.dedup();
            r = r.map(|v| match v {
                Value::Null => serde_json::json!({"autoWbKept": kept}),
                Value::Object(mut o) => {
                    o.insert("autoWbKept".into(), serde_json::json!(kept));
                    Value::Object(o)
                }
                other => other,
            });
        }
        let skip_auto_version = self.depth == 0 && std::mem::take(&mut self.skip_auto_version);
        if self.depth == 0 && was_active.is_some() && self.active() != was_active {
            self.previous_active = was_active;
            if let Some(left) = was_active.filter(|_| !skip_auto_version) {
                self.auto_version(left);
            }
        }
        if r.is_ok()
            && let Some(params) = journal
            && self.depth == 0
        {
            self.record_call(id, params.clone());
        }
        // Preparing a newer filter can flush the old queue before the command adds its
        // own operation. After a flush all remaining entries belong to this command.
        let log_start = if sequence(self) == before { log_start } else { 0 };
        if self.depth == 0 {
            let skip = std::mem::take(&mut self.skip_auto_write);
            if r.is_ok() && !skip && self.xmp.auto_write && self.pending_log.len() > log_start {
                self.auto_write_sidecars_since(log_start);
            }
        }
        if self.depth == 0 {
            // whatever the command changed, and however it ended: the view points at what is there
            self.reconcile_view();
        }
        let in_result = self.depth == 0 && std::mem::take(&mut self.not_saved_in_result);
        let prefs_told = self.depth == 0 && std::mem::take(&mut self.prefs_not_saved_told);
        let boundary_to_save = self.depth == 0 && std::mem::take(&mut self.boundary_to_save);
        if self.depth == 0 && self.library.is_some() {
            // Make the command durable before reporting success (natively: handed to the catalog
            // log's own thread, which syncs it right after and holds it until it can). When the command's own records
            // can't be appended, it fails with `NotSaved`, except that a command which set `not_saved_in_result`
            // and answers with an object succeeds with the save's error as `notSaved` in its result. Either way the
            // change stays applied in memory and queued, and the next save (any later command, or the frame loop)
            // retries it. Other persistence trouble (a failed compaction, an older queued change still unwritten by
            // a command that changed nothing) doesn't fail the command; `library.info` reports it. When this command
            // published files, a History boundary still unsaved (this export's or an earlier one's) counts as its own
            // record.
            let produced = boundary_to_save || self.pending_log.len() > log_start;
            let saved = self.persist();
            if prefs_told
                && self.library.as_ref().is_some_and(|l| l.prefs_error.is_none())
                && let Ok(Value::Object(o)) = &mut r
            {
                o.remove("notSaved");
            }
            if let Err(e @ EngineError::NotSaved(_)) = saved
                && produced
                && let Ok(v) = &mut r
            {
                match v {
                    Value::Object(o) if in_result => {
                        o.insert("notSaved".into(), Value::from(e.to_string()));
                    }
                    _ => return Err(e),
                }
            }
        }
        if self.depth == 0 && self.library.is_none() {
            self.finish_copy_sidecars();
        }
        r
    }

    pub fn commands(&self) -> Vec<CommandInfo> {
        command_specs().iter().map(|c| c.info(self)).collect()
    }

    // ---------------------------------------------------------------- ops, undo

    /// Apply an op as one undoable step. A new edit: one that would make a smart album include
    /// itself is refused here, whichever command, task or caller asked ([`Catalog::apply_new`]);
    /// undo, redo and opening a library bring back what was and are not held to that.
    ///
    /// A batch that fails and cannot be rolled back whole ([`CatalogError::PartlyApplied`]) did change the catalog, so
    /// it is journaled all the same (replaying it leaves the same changes), and what is left of its rollback is the
    /// undo step: undoing it finishes the rollback. The error still reaches the caller.
    pub fn commit(&mut self, label: &str, op: Op) -> Result<()> {
        self.commit_with_read_invalidation(label, op, true)
    }

    /// [`Session::commit`] for an op that brings its own white balance (a History step or version
    /// restore, a read of a sidecar): an Auto one is kept as it comes, not worked out again.
    pub(crate) fn commit_keeping_wb(&mut self, label: &str, op: Op) -> Result<()> {
        self.commit_op(label, op, true, AutoWb::Keep, &[], CommitExtras::default())
    }

    /// [`Session::commit`] for a batch in which the photos `kept` bring white balance numbers on an Auto photo that
    /// are stored as they are (a preset that names numbers and no mode): the other photos of the batch get their own
    /// Auto as with `commit`.
    pub(crate) fn commit_keeping_wb_of(&mut self, label: &str, op: Op, kept: &[PhotoId]) -> Result<()> {
        self.commit_op(label, op, true, AutoWb::Refresh, kept, CommitExtras::default())
    }

    /// [`Session::commit_keeping_wb`] for a batch that can land while a slider is dragged on one of its photos. Undo goes
    /// back to what the catalog held, so that photo first gets back the settings from before the drag: its preview was
    /// never committed. A batch that fails leaves the drag as it was. When the preview decodes the photo differently
    /// from the committed settings, the swap and the putting back need the lock of a running Discard Smart Previews: it
    /// is taken once, before the catalog is touched, and held through them and the batch, so a discard that holds it
    /// refuses the batch with the catalog and the preview as they were, and cannot take it between the swap and the
    /// putting back. Else neither needs it, and the batch takes it only if its own edits do, as outside a drag.
    pub(crate) fn commit_keeping_wb_in_a_drag(&mut self, label: &str, op: Op) -> Result<()> {
        let dragged = self.interaction.as_ref().filter(|i| sets_develop(&op, i.photo) && self.catalog.photo(i.photo).is_some());
        let committed = dragged.map(|i| {
            let (settings, edited) = i.committed();
            Op::SetDevelop { id: i.photo, settings: settings.clone(), label: i.label.clone(), edited: edited.clone() }
        });
        let Some(committed) = committed else { return self.commit_keeping_wb(label, op) };
        #[cfg(not(target_arch = "wasm32"))]
        let retention = {
            // (the putting back changes what the photo decodes from exactly when the swap does)
            let mut invalidated = Vec::new();
            if let Op::SetDevelop { id, settings, .. } = &committed
                && let Some(p) = self.catalog.photo(*id)
            {
                self.track_decode_change(p, settings, &mut invalidated, &mut Vec::new());
            }
            self.preview_build.as_ref().filter(|b| b.running() && !invalidated.is_empty()).and_then(|b| b.discard_retention.clone())
        };
        #[cfg(not(target_arch = "wasm32"))]
        let mut held: Held<'_> = retention.as_deref().map(cmd::previews::DiscardRetention::for_edit).transpose()?;
        #[cfg(target_arch = "wasm32")]
        let mut held: Held<'_> = None;
        let preview = self.apply_through_held(committed, Catalog::apply, true, None, &mut held)?;
        let result = self.commit_op(label, op, true, AutoWb::Keep, &[], CommitExtras { held: Some(&mut held), ..Default::default() });
        if let Err(e) = &result
            && !matches!(e, EngineError::Catalog(CatalogError::PartlyApplied { .. }))
            && let Err(e) = self.apply_through_held(preview, Catalog::apply, true, None, &mut held)
        {
            log::warn!("{label}: the preview of the drag was not put back: {e}");
        }
        result
    }

    /// A completed source read must leave newer pending reads usable.
    pub(crate) fn commit_with_read_invalidation(&mut self, label: &str, op: Op, invalidate_reads: bool) -> Result<()> {
        self.commit_op(label, op, invalidate_reads, AutoWb::Refresh, &[], CommitExtras::default())
    }

    /// A committed edit (or a redone one) of the photo a drag is previewing comes after the drag's snapshot: what
    /// it leaves is where the interaction comes back to, and the drag's own previews from then on are drawn on top
    /// of it (CodeRabbit #4750). `changed` is the op that was applied.
    fn follow_edit_in_interaction(&mut self, changed: &Op) {
        if let Some(id) = self.interaction.as_ref().filter(|i| sets_develop(changed, i.photo)).map(|i| i.photo) {
            let after = self.develop_of(id);
            let edited = self.catalog.photo(id).and_then(|photo| photo.edited.clone());
            if let (Some(after), Some(i)) = (after, self.interaction.as_mut()) {
                i.requested_wb = after.wb;
                // this commit resolved the white balance: a Keep one brought its own, a Refresh one worked Auto out
                i.auto_unresolved = false;
                i.numbers_wb = false;
                i.rebase(after, edited, true);
            }
        }
    }

    /// Convert verified equivalent sensor samples without discarding face results or the scan record.
    pub(crate) fn commit_lossless_conversion(&mut self, label: &str, op: Op, verified: ConversionHashes) -> Result<()> {
        self.commit_op(label, op, true, AutoWb::Refresh, &[], CommitExtras { preserve_faces: Some(Arc::new(verified)), ..Default::default() })
    }

    fn commit_op(
        &mut self,
        label: &str,
        mut op: Op,
        invalidate_reads: bool,
        auto_wb: AutoWb,
        kept_wb: &[PhotoId],
        extras: CommitExtras<'_, '_>,
    ) -> Result<()> {
        let CommitExtras { preserve_faces, held } = extras;
        let mut not_held: Held<'_> = None;
        let held = held.unwrap_or(&mut not_held);
        // a running Fill view sees each place field typed while it runs (cmd::geocode)
        self.place_names.note_edit(&op);
        // an edit that converts a negative differently takes its Auto white balance along, in its own undo step
        // (what was worked out for the preset panel stands across an edit that changes only develop settings and goes
        // with any other: `Session::preset_applied` decides when it reads the memo)
        if auto_wb == AutoWb::Refresh {
            self.refresh_auto_wb_in(&mut op, kept_wb);
        }
        let album_order = self.album_removal_order(&op);
        if album_order.is_some() {
            self.end_interaction()?;
        }
        let fwd = op.clone();
        // (a relink can point at another picture: what was copied stays the old file's)
        let copied = (label != cmd::missing::RELINK_LABEL).then(|| self.copied_file_moved_by(&op)).flatten();
        let (inv, failure) = match self.apply_through_held(op, Catalog::apply_new, invalidate_reads, preserve_faces.as_deref(), held) {
            Ok(inv) => (inv, None),
            Err(EngineError::Catalog(CatalogError::PartlyApplied { cause, remaining })) => {
                let remaining = *remaining;
                (remaining.clone(), Some(EngineError::Catalog(CatalogError::PartlyApplied { cause, remaining: Box::new(remaining) })))
            }
            Err(e) => return Err(e),
        };
        self.follow_copied_file(copied);
        let adopted = self.displaced_masks(if failure.is_some() { &inv } else { &fwd });
        self.follow_edit_in_interaction(if failure.is_some() { &inv } else { &fwd });
        let album_selection = if failure.is_none() { self.follow_album_change(album_order, None) } else { None };
        self.pending_log.push(fwd);
        forget_mask_marks(&mut self.undo, adopted);
        self.undo.push(UndoEntry {
            label: label.to_string(),
            op: inv,
            folder: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            trash: None,
            stem_shares: rename::StemShares::new(),
            album_selection,
            sort: None,
            preserve_faces,
            leave_sidecars: false,
            masks_in_place: self.editing_masks,
        });
        self.commits = self.commits.wrapping_add(1);
        if self.undo.len() > UNDO_LIMIT {
            let mut dropped = self.undo.remove(0);
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
        }
        let redo = std::mem::take(&mut self.redo);
        self.discard_redo(redo);
        failure.map_or(Ok(()), Err)
    }

    /// Keep the latest committed settings as the base for any later previews during the drag: `from_history` as
    /// [`Interaction::rebase`] says.
    fn remember_committed_develop(&mut self, op: &Op, from_history: bool) {
        if let Some(interaction) = self.interaction.as_mut().filter(|i| sets_develop(op, i.photo))
            && let Some(photo) = self.catalog.photo(interaction.photo)
        {
            interaction.rebase(photo.develop.clone(), photo.edited.clone(), from_history);
        }
    }

    /// The photo `op` moves with the file the copied settings came from
    /// ([`upright_transfer::UprightSource::moved_by`]). Ask before applying `op`.
    pub(crate) fn copied_file_moved_by(&self, op: &Op) -> Option<PhotoId> {
        self.clipboard_source.as_ref().filter(|from| from.taken_in(&self.library_identity))?.moved_by(&self.catalog, op)
    }

    /// Keep the copied settings' source at its file, once the step that moves `photo`
    /// ([`Session::copied_file_moved_by`]) was applied, whole, in part or not at all.
    pub(crate) fn follow_copied_file(&mut self, photo: Option<PhotoId>) {
        if let Some(p) = photo.and_then(|id| self.catalog.photo(id))
            && let Some(from) = self.clipboard_source.as_mut()
        {
            from.follow(p);
        }
    }

    /// [`Catalog::apply`] for what brings back what was (an undo or a redo).
    fn apply_catalog(&mut self, op: Op) -> Result<Op> {
        self.apply_through(op, Catalog::apply, true, None)
    }

    /// Track paths that can gain or lose an owner during duplicate cleanup.
    fn track_cleanup_ownership(&self, op: &Op, ownership: &mut Vec<PhotoId>) {
        if !self.cleanup_changes.is_empty() {
            match op {
                Op::SetContent { id, .. }
                | Op::Relink { id, .. }
                | Op::SetFile { id, .. }
                | Op::RemovePhoto { id }
                | Op::SetLocal { id, .. }
                | Op::SetDeleted { id, .. } => ownership.push(*id),
                Op::AddPhoto { photo } => ownership.push(photo.id),
                _ => {}
            }
        }
    }

    /// Track which cached pixels and negative measurements an edit supersedes.
    fn track_decode_change(
        &self,
        p: &lightcraft_catalog::Photo,
        settings: &DevelopSettings,
        invalidated: &mut Vec<(PhotoId, bool)>,
        forget_measurements: &mut Vec<PhotoId>,
    ) {
        // A different fit also selects a different smart preview. Forgetting the source
        // clears its failed measurements too.
        if media::uses_infrared(p, &p.develop) != media::uses_infrared(p, settings) {
            invalidated.push((p.id, true));
            return;
        }
        // Only imported camera profiles affect decoding. Creative profiles apply afterwards.
        let camera_salt = |id: &str| if cmd::dcp_profiles::is_dcp_id(id) { self.media.camera_profile_salt(p, id) } else { 0 };
        let profile_changed = p.develop.profile.id != settings.profile.id && camera_salt(&p.develop.profile.id) != camera_salt(&settings.profile.id);
        let raw_changed = p.develops_raw() && (profile_changed || p.develop.removes_hot_pixels() != settings.removes_hot_pixels());
        // A batch can leave a failed measurement without a preview to check against the next decode.
        if raw_changed || lightcraft_pipeline::negative::enabled(&p.develop) != lightcraft_pipeline::negative::enabled(settings) {
            forget_measurements.push(p.id);
        }
    }

    /// Apply `op` with `apply` (the catalog's way in for a new edit or for bringing back what
    /// was), then forget what the session cached of the photos it replaced.
    fn apply_through(
        &mut self,
        op: Op,
        apply: fn(&mut Catalog, Op) -> std::result::Result<Op, CatalogError>,
        invalidate_reads: bool,
        preserve_faces: Option<&ConversionHashes>,
    ) -> Result<Op> {
        self.apply_through_held(op, apply, invalidate_reads, preserve_faces, &mut None)
    }

    /// [`Session::apply_through`] for a caller that already holds the lock of a running Discard Smart Previews
    /// (`held`): the edit uses it, where it would else take the lock without waiting and be refused while a discard
    /// holds it.
    fn apply_through_held(
        &mut self,
        op: Op,
        apply: fn(&mut Catalog, Op) -> std::result::Result<Op, CatalogError>,
        invalidate_reads: bool,
        preserve_faces: Option<&ConversionHashes>,
        held: &mut Held<'_>,
    ) -> Result<Op> {
        // Retain only the affected IDs while the catalog consumes the operation. Cloning an
        // import batch here would clone every photo, although commit already keeps the journal copy.
        let mut invalidated = Vec::new();
        // those among them whose file may be another now: what its decodes told of it goes too
        let mut refiled = Vec::new();
        let mut ownership = Vec::new();
        let mut copy_handoffs = Vec::new();
        if !self.cleanup_changes.is_empty() && Arc::weak_count(&self.cleanup_identity) == 0 {
            self.cleanup_changes.clear();
        }
        let mut denoise_changed = Vec::new();
        // photos whose Convert Negative goes on or off (the eye, Undo, a paste)
        let mut forget_measurements = Vec::new();
        let mut reads_only = Vec::new();
        // photos pointed at a file (also at the same one, by a new edit or an undo: it is looked at again), with the one they had
        let mut relinked = Vec::new();
        let relinks = |id: PhotoId, source: &lightcraft_catalog::Source| {
            let p = self.catalog.photo(id).filter(|p| invalidate_reads || p.source != *source)?;
            Some((id, cmd::reload::file_of(p)?))
        };
        // photos that get another size or content, or are pointed at a file: a queued job was made for what they had
        let mut new_facts = Vec::new();
        // photos whose file was replaced: the faces made from the old pixels go too (issue #1524)
        let mut replaced = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        let mut requeue_faces = false;
        // photos an edit may turn (Rotate Left/Right, Undo, a paste), with the turn before it: their faces were read
        // from the picture as it was turned then (issue #6620)
        #[cfg(not(target_arch = "wasm32"))]
        let mut turned = Vec::new();
        // whether a photo's detector-made regions are replaced by different ones (they are not compared again after the apply)
        let mut detector_regions_changed = Vec::new();
        let mut pending = vec![&op];
        while let Some(op) = pending.pop() {
            self.track_cleanup_ownership(op, &mut ownership);
            // A rename keeps the content hash but invalidates a queued decoder's path.
            #[cfg(not(target_arch = "wasm32"))]
            if let Op::SetFile { id, .. } | Op::Relink { id, .. } | Op::SetDeleted { id, .. } | Op::SetLocal { id, .. } | Op::RemovePhoto { id } = op
            {
                requeue_faces |= self.faces.in_flight.contains(id);
            }
            match op {
                Op::SetContent { id, width, height, file_size, content_hash, preview_only, .. } => {
                    invalidated.push((*id, true));
                    // (a recheck that only notes which version looked, or words the reason for the preview anew, changes none of
                    // them: what is known of the file stays shared with the jobs that go on, `MediaCache::forget_read`)
                    let changes = |p: &&Arc<Photo>| {
                        (p.width, p.height, p.file_size) != (*width, *height, *file_size)
                            || p.content_hash != *content_hash
                            || p.preview_only.is_some() != preview_only.is_some()
                    };
                    let changed = self.catalog.photo(*id).filter(changes).map(|p| p.id);
                    refiled.extend(changed);
                    new_facts.extend(changed);
                    // A change to file facts alone leaves the faces from the same bytes usable.
                    if self.catalog.photo(*id).is_none_or(|p| p.content_hash != *content_hash) {
                        replaced.push(*id);
                    }
                }
                // (Remove Hot Pixels changes which denoised picture the photo has: #5650)
                Op::SetDevelop { id, settings, .. } => {
                    if let Some(p) = self.catalog.photo(*id) {
                        #[cfg(not(target_arch = "wasm32"))]
                        turned.extend((p.develop.orientation != settings.orientation).then_some((*id, p.develop.orientation)));
                        let model_changed = p.develop.enhance.denoise_model != settings.enhance.denoise_model;
                        if model_changed || p.develop.removes_hot_pixels() != settings.removes_hot_pixels() {
                            // (once for a photo a batch changes twice: a model change among them counts for all)
                            match denoise_changed.iter_mut().find(|(changed, _)| changed == id) {
                                Some((_, model)) => *model |= model_changed,
                                None => denoise_changed.push((*id, model_changed)),
                            }
                        }
                        self.track_decode_change(p, settings, &mut invalidated, &mut forget_measurements);
                    }
                }
                Op::Relink { id, source, kind, .. } => {
                    invalidated.push((*id, true));
                    refiled.push(*id);
                    new_facts.push(*id);
                    relinked.extend(relinks(*id, source));
                    if let Some(kind) = kind
                        && self.catalog.photo(*id).is_some_and(|p| p.kind != *kind)
                    {
                        replaced.push(*id);
                    }
                }
                Op::SetFile { id, source, .. } => {
                    invalidated.push((*id, true));
                    refiled.push(*id);
                    new_facts.push(*id);
                    relinked.extend(relinks(*id, source));
                }
                Op::SetEmbeddedLens { id, .. } => invalidated.push((*id, true)),
                // Removing or restoring a photo does not change its file. Pending reads re-check
                // membership at completion, so a restored same-file copy can use the result.
                Op::RemovePhoto { id } => invalidated.push((*id, false)),
                Op::AddPhoto { photo } => invalidated.push((photo.id, false)),
                Op::SetCopy { id, copy_of, .. } => copy_handoffs.extend(self.copy_sidecar_change(*id, *copy_of)),
                // Original decodes supply their own WB. User edits and Undo still supersede pending probes.
                Op::SetAsShotWb { id, .. } | Op::SetSourceWb { id, .. } if invalidate_reads => reads_only.push(*id),
                Op::SetMeta { id, meta } => {
                    if let Some(photo) = self.catalog.photo(*id) {
                        use cmd::face_detect::detector_made;
                        // (the background scan's own regions, applied by `apply_system`, are not counted)
                        if invalidate_reads
                            && !photo.meta.regions.iter().filter(|r| detector_made(r)).eq(meta.regions.iter().filter(|r| detector_made(r)))
                        {
                            detector_regions_changed.push(*id);
                        }
                        if cmd::convert::decoded_metadata_changed(&photo.meta, meta) {
                            invalidated.push((*id, true));
                        } else if invalidate_reads && (cmd::convert::render_metadata_changed(&photo.meta, meta) || photo.meta.gps != meta.gps) {
                            // (fields the decode does not read: they cancel pending reads, the cached decode stays)
                            reads_only.push(*id);
                        }
                    }
                }
                Op::SetCaptured { id, captured } if invalidate_reads && self.catalog.photo(*id).is_some_and(|p| p.captured != *captured) => {
                    reads_only.push(*id);
                }
                Op::Batch { ops } => pending.extend(ops),
                _ => {}
            }
        }
        // Never block the command thread on a worker doing file I/O. Only publish
        // new references after the operation has actually changed the catalog.
        let claim = if ownership.is_empty() {
            None
        } else {
            Some(
                self.cleanup_identity
                    .try_lock()
                    .map_err(|_| EngineError::Other("Duplicate cleanup is in progress. Try again when it finishes.".into()))?,
            )
        };
        let applied = {
            // Hold the discard lock through the catalog change and its retention updates.
            #[cfg(not(target_arch = "wasm32"))]
            let mut taken;
            #[cfg(not(target_arch = "wasm32"))]
            let discard = match held.as_deref_mut() {
                Some(retention) => Some(retention),
                None => {
                    let retention = self.preview_build.as_ref().filter(|b| b.running()).and_then(|b| b.discard_retention.as_ref());
                    taken = retention.filter(|_| !invalidated.is_empty()).map(|r| cmd::previews::DiscardRetention::for_edit(r)).transpose()?;
                    taken.as_deref_mut()
                }
            };
            #[cfg(target_arch = "wasm32")]
            let _ = &held;
            let applied = apply(&mut self.catalog, op);
            // A partially applied batch changed the catalog, so refresh its retention and caches too.
            if applied.is_err() && !matches!(applied, Err(CatalogError::PartlyApplied { .. })) {
                return applied.map_err(Into::into);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(retention) = discard {
                retention.refresh(&self.catalog, invalidated.iter().map(|&(id, _)| id));
            }
            applied
        };
        for id in ownership {
            let path = self.catalog.photo(id).and_then(|p| match &p.source {
                lightcraft_catalog::Source::File { path } => Some(path.to_owned()),
                _ => None,
            });
            self.cleanup_changes.retain(|tx| tx.send((id, path.clone())).is_ok());
        }
        drop(claim);
        self.queue_copy_sidecar_handoffs(copy_handoffs);

        #[cfg(not(target_arch = "wasm32"))]
        if requeue_faces {
            self.faces.requeue_reserve();
        }
        for id in detector_regions_changed {
            *self.detector_region_edits.entry(id).or_default() += 1;
        }
        for (id, model_changed) in denoise_changed {
            self.denoise_photo_changed(id, model_changed);
        }
        for id in forget_measurements {
            self.media.forget_unmeasurable(id);
        }
        self.reload_tickets.new_facts(new_facts);
        cmd::reload::relinked(self, relinked);
        for id in reads_only {
            self.reload_tickets.invalidate(id);
        }
        for (id, source_changed) in invalidated {
            if source_changed && invalidate_reads {
                self.reload_tickets.invalidate(id);
            }
            self.media.forget_pixels(id);
        }
        refiled.into_iter().for_each(|id| self.media.forget(id));
        #[cfg(not(target_arch = "wasm32"))]
        for id in replaced {
            if preserve_faces.and_then(|verified| verified.get(&id)?.before).is_none() {
                self.faces.content_replaced(id);
            }
        }
        // (looked at again now: a batch may turn a photo and turn it back, or stop before it got there)
        #[cfg(not(target_arch = "wasm32"))]
        {
            let still = |(id, before): (PhotoId, _)| self.catalog.photo(id).is_some_and(|p| p.develop.orientation != before).then_some(id.0);
            let turned: std::collections::HashSet<u64> = turned.into_iter().filter_map(still).collect();
            self.faces.turned(&turned);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (replaced, preserve_faces);
        Ok(applied?)
    }

    /// [`Session::commit`] for an op that goes with a folder already renamed on disk; the undo
    /// step renames it back (`folder` is the undo direction: current place → old place).
    pub(crate) fn commit_with_folder(&mut self, label: &str, op: Op, folder: FolderMove) -> Result<()> {
        let result = self.commit(label, op);
        // (a batch only partly taken back is journaled and has its undo step too: that step moves the folder back)
        if (result.is_ok() || matches!(result, Err(EngineError::Catalog(CatalogError::PartlyApplied { .. }))))
            && let Some(e) = self.undo.last_mut()
        {
            e.folder = Some(folder);
        }
        result
    }

    /// The last face result is waiting for the UI. Collect it even before the next progress tick.
    pub fn face_scan_drained(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.faces.queue.is_empty() && !self.faces.in_flight.is_empty() && self.faces.worker.as_ref().is_some_and(faces_worker::Worker::drained)
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Changes when face embeddings or their display boxes are inserted, replaced, or cleared.
    pub fn face_index_generation(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.faces.index.generation
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    /// The box to cut a face's picture from: the detector's, when the scan has looked at the face (every face is then shown
    /// equally close, however loosely or tightly its own region was drawn), else the region's own box.
    pub fn face_view(&self, id: PhotoId, rect: lightcraft_geom::Rect) -> lightcraft_geom::Rect {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(v) = self.faces.index.view(id.0, &rect) {
            return v;
        }
        let _ = id;
        rect
    }

    /// Apply an op that is LightCraft's own bookkeeping rather than something the user did (faces found by the background
    /// scan, a raw's as-shot white read by a decode, raws rechecked after an update): journaled like any op, but not
    /// an undo step, and it leaves the redo stack alone.
    pub(crate) fn apply_system(&mut self, op: Op) -> Result<()> {
        let fwd = op.clone();
        let applied = self.apply_through(op, Catalog::apply, false, None);
        let changed = match &applied {
            Ok(_) => &fwd,
            Err(EngineError::Catalog(CatalogError::PartlyApplied { remaining, .. })) => remaining,
            Err(_) => return applied.map(|_| ()),
        };
        // A batch only partly taken back changed the catalog all the same.
        self.remember_committed_develop(changed, false);
        self.pending_log.push(fwd);
        applied.map(|_| ())
    }

    /// Leaving photo `id` after editing it: keep its settings as an automatic version (when they
    /// differ from its latest version; at most [`AUTO_VERSIONS`] auto versions, oldest dropped).
    /// Saved with the library but not an undo step.
    pub fn auto_version(&mut self, id: PhotoId) {
        let Some(p) = self.catalog.photo(id) else { return };
        if !p.is_edited() || p.versions.last().is_some_and(|v| *v.settings == *p.develop) || self.interaction.is_some() {
            return;
        }
        let mut versions = p.versions.clone();
        let created = (self.clock)();
        let name = lightcraft_catalog::dates::display_time(&created);
        versions.push(lightcraft_catalog::Version { name, created, settings: p.develop.clone(), auto: true });
        let autos = versions.iter().filter(|v| v.auto).count();
        if autos > AUTO_VERSIONS
            && let Some(i) = versions.iter().position(|v| v.auto)
        {
            versions.remove(i);
        }
        let op = Op::SetVersions { id, versions };
        if self.catalog.apply(op.clone()).is_ok() {
            self.pending_log.push(op);
        }
    }

    /// How many undo steps were committed in this session so far: what a command that commits
    /// several steps compares before and after to merge them ([`Session::merge_undo`]).
    pub fn commits(&self) -> u64 {
        self.commits
    }

    /// Fold the last `n` undo steps into one, labelled `label` (commands that commit step by step because each op
    /// depends on the state the previous one left). They stay apart when one of them moved a folder or was applied in
    /// part, or when the files they moved can't each be moved back by one move as undoing them one by one would
    /// ([`Session::merged_stem_shares`]).
    ///
    /// A step that switched the sort ([`UndoEntry::sort`]: a merged step has no one sort to put back) stays a step of
    /// its own, and so do those that leave the sidecars alone ([`UndoEntry::leave_sidecars`]) when only some do; the
    /// others are folded. The ones apart keep their order and go below the folded step, or else above it, moving only
    /// past steps that change none of the same photos and albums; when neither can be done, all stay apart.
    /// The folded step edits masks in place ([`UndoEntry::masks_in_place`]) only when it is one mask step: two folded can
    /// be a mask deleted and another made in its place.
    pub fn merge_undo(&mut self, n: usize, label: &str) {
        self.merge_undo_steps(n, label, false);
    }

    /// Fold a contiguous Lightroom import without nesting its growing undo batch on each commit.
    pub(crate) fn merge_lightroom_undo(&mut self, n: usize, continuing: bool) {
        self.merge_undo_steps(n, "Import Lightroom Catalog", continuing);
    }

    fn merge_undo_steps(&mut self, n: usize, label: &str, flatten_oldest: bool) {
        if n < 2 || n > self.undo.len() {
            return;
        }
        let Some(entries) = self.undo.get(self.undo.len() - n..) else { return };
        // Trash steps, folder moves, partially applied file steps and lossless conversions stay on their own.
        if entries.iter().any(|e| {
            e.folder.is_some() || !e.retry_inverse.is_empty() || !e.retry_sidecars.is_empty() || e.trash.is_some() || e.preserve_faces.is_some()
        }) {
            return;
        }
        // Steps that leave the sidecars alone are not folded with steps that don't: undoing the folded step would
        // either rewrite a sidecar never read, or leave the others' sidecars behind.
        let leave_sidecars = entries.iter().filter(|e| e.sort.is_none()).all(|e| e.leave_sidecars);
        let apart = |e: &UndoEntry| e.sort.is_some() || (!leave_sidecars && e.leave_sidecars);
        // whether each step kept apart can move past the folded ones on that side of it
        let (mut below, mut above) = (true, true);
        for (i, e) in entries.iter().enumerate().filter(|(_, e)| apart(e)) {
            let (photos, albums) = (changed_photos(&e.op), changed_albums(&e.op));
            let clear = |others: &[UndoEntry]| {
                let mut folded = others.iter().filter(|o| !apart(o));
                folded.all(|o| changed_photos(&o.op).is_disjoint(&photos) && changed_albums(&o.op).is_disjoint(&albums))
            };
            below &= entries.get(..i).is_some_and(clear);
            above &= entries.get(i + 1..).is_some_and(clear);
        }
        if !below && !above {
            return;
        }
        let folded: Vec<&UndoEntry> = entries.iter().filter(|e| !apart(e)).collect();
        if folded.is_empty() {
            return;
        }
        // (two mask steps folded can be a mask deleted and another made under its id: only one step keeps the mark)
        let masks_in_place =
            folded.first().and_then(|e| e.masks_in_place).filter(|p| folded.len() == 1 && folded.iter().all(|e| e.masks_in_place == Some(*p)));
        let Some(stem_shares) = self.merged_stem_shares(&rename::RealFs, &folded) else { return };
        let flatten_oldest = flatten_oldest && entries.first().is_some_and(|entry| !apart(entry));
        let tail = self.undo.split_off(self.undo.len() - n);
        let (kept, folded): (Vec<_>, Vec<_>) = tail.into_iter().partition(apart);
        let mut folded = folded.into_iter();
        let previous = flatten_oldest.then(|| folded.next()).flatten().map(|entry| entry.op);
        let newest_first = folded.rev().map(|entry| entry.op);
        let ops = match previous {
            Some(Op::Batch { mut ops }) => {
                // Reuse the previous batch's allocation. The inverses from the current batch
                // must run first, before the older inverses already in this vector.
                drop(ops.splice(..0, newest_first));
                ops
            }
            previous => newest_first.chain(previous).collect(),
        };
        let merged = UndoEntry {
            label: label.to_string(),
            op: Op::Batch { ops },
            folder: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            trash: None,
            stem_shares,
            album_selection: None,
            sort: None,
            preserve_faces: None,
            leave_sidecars,
            masks_in_place,
        };
        if below {
            self.undo.extend(kept);
            self.undo.push(merged);
        } else {
            self.undo.push(merged);
            self.undo.extend(kept);
        }
    }

    /// The stem shares of the undo steps `steps` (oldest first) merged into one (issue #4713), or `None` when one step
    /// can't stand for them. The merged step moves each photo once, between its path now and its path before the first
    /// of the steps that moved it. That move must treat the photo's sidecars as the steps did one after the other, each
    /// with the decision it took for that photo (read from that step alone: another photo's step can have moved between
    /// the same two paths): which packet it owned where it started, and where each went ([`rename::chain_share`], which
    /// also looks at the sidecars on `fs` now). A photo whose moves no single move can stand for, or whose moves were
    /// decided by some of the steps and not by others, keeps the steps apart. A photo none of the steps decided for
    /// is decided by the library when the merged step is undone, as before.
    fn merged_stem_shares(&self, fs: &dyn rename::MoveFs, steps: &[&UndoEntry]) -> Option<rename::StemShares> {
        // With no recorded decisions, no file chain can carry one forward or conflict.
        if steps.iter().all(|step| step.stem_shares.is_empty()) {
            return Some(rename::StemShares::new());
        }
        // per photo: its path before each step that sets it, in order
        let mut paths: HashMap<PhotoId, Vec<(usize, String)>> = std::collections::HashMap::new();
        for (i, step) in steps.iter().enumerate() {
            for (id, before, _) in rename::file_sources(&step.op) {
                paths.entry(id).or_default().push((i, before));
            }
        }
        let mut shares = rename::StemShares::new();
        for (id, befores) in paths {
            let Some(lightcraft_catalog::Source::File { path: now }) = self.catalog.photo(id).map(|p| p.source.clone()) else { continue };
            let Some((_, start)) = befores.first() else { continue };
            // The moves of the photo, in order, each with where it took the photo and its decision (a step that left the
            // photo where it was, a merged a → b → a, moved nothing).
            let afters = befores.iter().skip(1).map(|(_, path)| path).chain(std::iter::once(&now));
            let mut chain: Vec<(String, rename::StemShare)> = Vec::new();
            let mut undecided = false;
            for ((i, before), after) in befores.iter().zip(afters) {
                if before == after {
                    continue;
                }
                match steps.get(*i).and_then(|step| rename::share_of(&step.stem_shares, before, after)) {
                    Some(share) => chain.push((after.clone(), share)),
                    None => undecided = true,
                }
            }
            if undecided {
                if chain.is_empty() {
                    continue;
                }
                return None;
            }
            if let Some(share) = rename::chain_share(fs, start, &chain)? {
                // (the merged step's move is the first rename's: from where the photo started to where it is now)
                shares.insert((start.clone(), now), share);
            }
        }
        Some(shares)
    }

    /// Where things stand before a command commits a step it may have to take back if it then fails
    /// ([`Session::committed_step`]). It sets aside what that commit would drop: the redo history, and the oldest undo
    /// step when the history is full. The caller MUST hand the value back through [`Session::take_back`] or
    /// [`Session::step_kept`], or that history is lost.
    #[must_use]
    pub(crate) fn before_step(&mut self) -> BeforeStep {
        self.before_steps(1)
    }

    /// Reserve room for several temporary steps before folding them. Restore the history after the fold.
    #[must_use]
    pub(crate) fn before_steps(&mut self, count: usize) -> BeforeStep {
        let redo = std::mem::take(&mut self.redo);
        let reserve = self.undo.len().saturating_sub(UNDO_LIMIT.saturating_sub(count));
        let oldest = self.undo.drain(..reserve).collect();
        BeforeStep { commits: self.commits, log: self.pending_log.len(), redo, oldest }
    }

    /// The one step committed since `before`, for [`Session::take_back`]; `None` when no step, or more than one, was
    /// committed since.
    pub(crate) fn committed_step(&self, before: &BeforeStep) -> Option<CommittedStep> {
        (self.commits == before.commits.wrapping_add(1) && !self.undo.is_empty()).then(|| CommittedStep {
            commits: self.commits,
            undo_len: self.undo.len(),
            pending: (self.pending_log.len() == before.log.saturating_add(1)).then_some(before.log),
        })
    }

    /// The command keeps what it committed since `before`: the oldest undo steps go back (and the history is cut to
    /// [`UNDO_LIMIT`] again, as a commit does), and so does the redo history when nothing was committed to clear it;
    /// otherwise it is dropped as a commit drops it.
    pub(crate) fn step_kept(&mut self, before: BeforeStep) {
        let BeforeStep { commits, redo, oldest, .. } = before;
        drop(self.undo.splice(..0, oldest));
        let overflow = self.undo.len().saturating_sub(UNDO_LIMIT);
        for mut dropped in self.undo.drain(..overflow) {
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
        }
        if self.commits == commits {
            self.restore_redo(redo);
        } else {
            self.discard_redo(redo);
        }
    }

    fn discard_redo(&mut self, redo: Vec<UndoEntry>) {
        let mut groups = Vec::new();
        for mut dropped in redo {
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
            if let Some(step) = dropped.trash {
                groups.extend(step.into_recovery_groups());
            }
        }
        self.retain_trash_restores(groups);
    }

    fn retain_trash_restores(&mut self, groups: Vec<trash::Returned>) {
        if groups.is_empty() {
            return;
        }
        self.keep_trash_recovery(trash_job::TrashRecovery::from_history(self, groups));
    }

    fn trash_restores(&self) -> std::sync::MutexGuard<'_, Vec<trash_job::TrashRecovery>> {
        self.pending_trash_restores.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn keep_trash_recovery(&mut self, recovery: trash_job::TrashRecovery) {
        if recovery.pending() > 0 {
            self.trash_restores().push(recovery);
        }
    }

    /// Files with a known Trash location whose history can no longer restore them.
    pub fn pending_trash_restores(&self) -> usize {
        self.trash_restores().iter().map(trash_job::TrashRecovery::pending).sum()
    }

    /// Retry those copies from the Trash without replaying catalog history.
    /// Returns a message if some files still could not be put back. Refused, as an error of its
    /// own, while Move Files to Trash is at work ([`Session::refuse_while_trashing`]).
    pub fn retry_trash_restores(&mut self) -> Result<Option<String>> {
        self.refuse_while_trashing("library.retryTrashRestores")?;
        let mut recovery = std::mem::take(&mut *self.trash_restores());
        let notes: Vec<_> = recovery.iter_mut().filter_map(|batch| batch.retry(self)).collect();
        recovery.retain(|batch| batch.pending() > 0);
        self.trash_restores().extend(recovery);
        Ok((!notes.is_empty()).then(|| notes.join("; ")))
    }

    /// Put `redo`, set aside by [`Session::before_step`], in front of what the redo history holds now.
    fn restore_redo(&mut self, mut redo: Vec<UndoEntry>) {
        redo.append(&mut self.redo);
        self.redo = redo;
    }

    /// Take back `step`, the step a command committed before it failed, as an undo would, as if it had never been
    /// committed: the redo history and an undo step the commit pushed out at the cap come back from `before`. Only
    /// that step: when anything was committed, undone or merged ([`Session::merge_undo`]) since it, the top of the
    /// undo stack may be a step that isn't the command's, and this refuses instead. When the step isn't written to the
    /// library's log yet, it leaves the queue, so neither it nor its reversal reaches the disk; otherwise the reversal
    /// is logged like an undo. A step that can't be taken back stays on the undo stack, and the error says why; when
    /// its reversal fails part-way, what is left of it goes to the redo stack, as an undo's does.
    /// Steps with Trash file work require normal undo.
    pub(crate) fn take_back(&mut self, step: CommittedStep, before: BeforeStep) -> Result<()> {
        // A later commit changes the count; an undo, a redo or a merge changes the stack's length (at the cap a commit
        // leaves the length as it was, but changes the count). Undos and redos that bring the length back, with no commit
        // between them, bring back the same steps: the top is the command's step again (its reversal is then logged, as
        // the queue has moved on), so taking it back is still right.
        if self.commits != step.commits || self.undo.len() != step.undo_len {
            self.step_kept(before);
            return Err(EngineError::Other("the step to take back is no longer the last one".into()));
        }
        if self.undo.last().is_some_and(|e| e.trash.is_some()) {
            self.step_kept(before);
            return Err(EngineError::Other("Use Undo to take back a step that moved files to the Trash.".into()));
        }
        let Some(mut e) = self.undo.pop() else {
            self.step_kept(before);
            return Err(EngineError::Other("nothing to take back".into()));
        };
        if let Err(err) = self.apply_with_files(&mut e, &rename::RealFs) {
            match self.rest_of_partial_step(&mut e, &err) {
                Some(rest) => self.redo.push(rest),
                None => self.undo.push(e),
            }
            self.step_kept(before);
            return Err(err);
        }
        // Dropping the queued step, rather than logging its reversal after it, keeps a write cut short (a crash, a full
        // disk) from saving the step without its reversal: each op is its own record in the log.
        match step.pending.filter(|at| at.saturating_add(1) == self.pending_log.len()) {
            Some(at) => self.pending_log.truncate(at),
            None => self.pending_log.push(e.op),
        }
        // The step is gone, so what it displaced comes back.
        drop(self.undo.splice(..0, before.oldest));
        self.restore_redo(before.redo);
        Ok(())
    }

    /// Apply without recording undo (interactive previews).
    fn apply_silent(&mut self, op: Op) -> Result<()> {
        self.apply_catalog(op)?;
        Ok(())
    }

    /// The file work of a `photo.trashFiles` step being undone or redone, once its catalog op is
    /// applied: files come back from the Trash, or go there again. Returns the step that
    /// reverses it and what could not be done (the catalog step stands either way: a photo
    /// whose file did not come back shows as missing).
    ///
    /// Under [`Session::execute_trash_history_apart`] the work is not done here: it is kept for
    /// the caller, and the step is [`trash::TrashStep::Pending`] until that is finished.
    /// `on_undo`: the step's entry goes on the undo stack (a redo).
    fn trash_step(&mut self, step: Option<&trash::TrashStep>, on_undo: bool, label: &str) -> (Option<trash::TrashStep>, Option<String>) {
        let Some(step) = step else { return (None, None) };
        if self.trash_history_apart
            && let Some(files) = trash_job::HistoryFiles::begin(self, step, on_undo, label)
        {
            self.trash_history_files = Some(files);
            // no sidecar is written where one is about to be put back
            self.skip_auto_write = true;
            return (Some(trash::TrashStep::Pending), None);
        }
        let bin = self.trash.clone();
        let ran = step.run(bin.as_ref(), trash_job::library_holds(self));
        // (a file that did not come back is left alone: it is checked again as any other)
        self.files_found(&ran.back);
        // what a redo took to the Trash is not there now, whatever was cached about it (an undo that
        // finds the Trash item gone must not leave the photo showing as present)
        for path in ran.left.iter().filter_map(|p| p.to_str()) {
            self.media.availability.invalidate(path);
        }
        self.not_saved_in_result |= self.depth > 0 && ran.reported_loss;
        (Some(ran.next), ran.note)
    }

    /// Files put back where they were: they are there now, whatever was cached about them (a
    /// photo whose file the sweep found gone is not missing any more).
    pub(crate) fn files_found(&self, paths: &[std::path::PathBuf]) {
        // Restoring a symlink succeeds even if its target disappeared while it was in the Trash.
        for path in paths.iter().filter(|p| p.is_file()).filter_map(|p| p.to_str()) {
            self.media.availability.found(path);
        }
    }

    /// Run `id` (Undo or Redo) as [`Session::execute`] does, but leave the file work of a
    /// `photo.trashFiles` step to the caller: run the second answer on any thread
    /// ([`trash_job::HistoryFiles::run`]), then finish it here
    /// ([`trash_job::HistoryDone::finish`]). Until then the Trash lease is held, so the commands
    /// that move files wait. The second answer can come with an error: it must be run all the same.
    pub fn execute_trash_history_apart(&mut self, id: &str, params: &Value) -> (Result<Value>, Option<trash_job::HistoryFiles>) {
        self.trash_history_apart = true;
        let r = self.execute(id, params);
        self.trash_history_apart = false;
        (r, self.trash_history_files.take())
    }

    pub fn undo_step(&mut self) -> Result<String> {
        self.undo_step_with(&rename::RealFs)
    }

    pub(crate) fn undo_step_with(&mut self, fs: &dyn rename::MoveFs) -> Result<String> {
        self.refuse_while_trashing("edit.undo")?;
        let mut e = self.undo.pop().ok_or_else(|| EngineError::Other("nothing to undo".into()))?;
        let album_order = self.album_removal_order(&e.op);
        let masks_in_place = self.replayed_masks_in_place(e.masks_in_place);
        let displaced = self.displaced_masks(&e.op);
        let redo = match self.apply_with_files(&mut e, fs) {
            Ok(r) => r,
            Err(err) => {
                // (a step that was only partly applied cannot be tried again: what is left of it goes to the other
                // stack, where taking it back returns the catalog to where it was before the attempt)
                match self.rest_of_partial_step(&mut e, &err) {
                    Some(rest) => self.redo.push(rest),
                    None => self.undo.push(e),
                }
                return Err(err);
            }
        };
        let (trash, note) = self.trash_step(e.trash.as_ref(), false, undo_label_text(&e.label));
        let album_selection = self.follow_album_change(album_order, e.album_selection);
        let sort = self.put_back_sort(e.sort);
        self.show_undone(&e.op);
        self.reconcile_view();
        self.forget_stale_subject_requests();
        // (consumed when the command ends: a call outside one must not hold back a later command's write)
        self.skip_auto_write |= e.leave_sidecars && self.depth > 0;
        self.pending_log.push(e.op);
        forget_mask_marks(&mut self.redo, displaced);
        self.redo.push(UndoEntry {
            label: e.label.clone(),
            op: redo,
            folder: e.folder.as_ref().map(FolderMove::reversed),
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            trash,
            stem_shares: std::mem::take(&mut e.stem_shares),
            album_selection,
            sort,
            preserve_faces: e.preserve_faces.clone(),
            leave_sidecars: e.leave_sidecars,
            masks_in_place,
        });
        Ok(noted(undo_label_text(&e.label).to_string(), note))
    }

    /// The step that takes back what an undo or redo step (`e`) left in the catalog when it failed part-way
    /// ([`CatalogError::PartlyApplied`]); `None` when it failed without changing anything. The step itself cannot be
    /// tried again from where the catalog now is, so any pending file repairs are handed on.
    fn rest_of_partial_step(&mut self, e: &mut UndoEntry, err: &EngineError) -> Option<UndoEntry> {
        let EngineError::Catalog(CatalogError::PartlyApplied { remaining, .. }) = err else { return None };
        self.pending_sidecar_repairs.append(&mut e.retry_sidecars);
        if let Some(step) = e.trash.take() {
            self.retain_trash_restores(step.into_recovery_groups());
        }
        // (the inverses of path corrections it kept come after what is left, as when a step succeeds)
        let op = match (**remaining).clone() {
            op if e.retry_inverse.is_empty() => op,
            Op::Batch { mut ops } => {
                ops.append(&mut e.retry_inverse);
                Op::Batch { ops }
            }
            op => Op::Batch { ops: std::iter::once(op).chain(std::mem::take(&mut e.retry_inverse)).collect() },
        };
        Some(UndoEntry {
            label: e.label.clone(),
            op,
            folder: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            stem_shares: e.stem_shares.clone(),
            album_selection: None,
            // The catalog reversal leaves the Trash files where they are.
            trash: None,
            sort: None,
            preserve_faces: e.preserve_faces.clone(),
            leave_sidecars: e.leave_sidecars,
            masks_in_place: e.masks_in_place,
        })
    }

    /// Whether the next Redo restores paths from Relink or Find Missing without a new probe.
    pub fn redo_is_relink(&self) -> bool {
        self.redo.last().is_some_and(|entry| matches!(entry.label.as_str(), cmd::missing::RELINK_LABEL | cmd::missing::FIND_LABEL))
    }

    pub fn redo_step(&mut self) -> Result<String> {
        self.redo_step_with(&rename::RealFs)
    }

    /// [`Session::redo_step`] for a caller that may not remove files: a Trash step is refused.
    pub(crate) fn redo_step_without_trash(&mut self) -> Result<String> {
        if self.redo.last().is_some_and(|entry| entry.trash.is_some()) {
            return Err(EngineError::Disabled("edit.redo".into(), "Redoing a Trash operation requires --allow-trash-files".into()));
        }
        self.redo_step()
    }

    /// Unchanged Unix files have a change time. On Windows the exposed
    /// timestamps can survive an in-place edit, so verify every online output.
    pub fn dng_redo_job(&self) -> Option<impl FnOnce() -> Result<CheckedDngRedo> + Send + use<>> {
        let entry = self.redo.last()?;
        let step = entry.preserve_faces.clone()?;
        let Op::Batch { ops } = &entry.op else { return None };
        let mut files = Vec::new();
        for op in ops {
            let Op::Relink { id, source: lightcraft_catalog::Source::File { path }, .. } = op else { continue };
            let Some(proof) = step.get(id) else { continue };
            if path != &proof.raw && (cfg!(windows) || import::copy_path_stamp(path) != Some(proof.after)) && std::fs::symlink_metadata(path).is_ok()
            {
                files.push((*id, path.clone(), proof.hash.clone(), proof.image.clone()));
            }
        }
        if files.is_empty() {
            return None;
        }
        Some(move || {
            let mut checked = Vec::new();
            for (id, path, hash, image) in files {
                let (stamp, guard, actual) = import::check_dng_redo(path, hash, &image)
                    .ok_or_else(|| EngineError::Other("The converted DNG changed. Convert the original again.".into()))?;
                checked.push((id, stamp, guard, actual));
            }
            Ok(CheckedDngRedo { step, checked })
        })
    }

    pub(crate) fn redo_step_with(&mut self, fs: &dyn rename::MoveFs) -> Result<String> {
        self.refuse_while_trashing("edit.redo")?;
        if let Some(job) = self.dng_redo_job() {
            return job()?.apply(self, fs);
        }
        self.redo_checked_step(fs)
    }

    fn redo_checked_step(&mut self, fs: &dyn rename::MoveFs) -> Result<String> {
        let mut e = self.redo.pop().ok_or_else(|| EngineError::Other("nothing to redo".into()))?;
        match e.label.as_str() {
            cmd::missing::RELINK_LABEL => e.op = cmd::missing::redo_relink(&self.catalog, e.op),
            cmd::missing::FIND_LABEL => cmd::missing::redo_find(&self.catalog, &mut e.op),
            _ => {}
        }
        let album_order = self.album_removal_order(&e.op);
        // Finish the drag with its original Auto Sync selection. A new edit
        // clears redo, so hold this entry out of the stack until it commits.
        if (album_order.is_some() || e.album_selection.is_some())
            && let Err(err) = self.end_interaction()
        {
            self.redo.push(e);
            return Err(err);
        }
        let masks_in_place = self.replayed_masks_in_place(e.masks_in_place);
        let displaced = self.displaced_masks(&e.op);
        let undo = match self.apply_with_files(&mut e, fs) {
            Ok(r) => r,
            Err(err) => {
                match self.rest_of_partial_step(&mut e, &err) {
                    Some(rest) => self.undo.push(rest),
                    None => self.redo.push(e),
                }
                return Err(err);
            }
        };
        let (trash, note) = self.trash_step(e.trash.as_ref(), true, undo_label_text(&e.label));
        let album_selection = self.follow_album_change(album_order, e.album_selection);
        let sort = self.put_back_sort(e.sort);
        // (a drag still open takes the redone edit as its start, as a committed one: its end must not put the
        // white balance from before the redo back)
        self.follow_edit_in_interaction(&e.op);
        self.show_undone(&e.op);
        self.reconcile_view();
        self.forget_stale_subject_requests();
        // (consumed when the command ends: a call outside one must not hold back a later command's write)
        self.skip_auto_write |= e.leave_sidecars && self.depth > 0;
        self.pending_log.push(e.op);
        forget_mask_marks(&mut self.undo, displaced);
        self.undo.push(UndoEntry {
            label: e.label.clone(),
            op: undo,
            folder: e.folder.as_ref().map(FolderMove::reversed),
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            trash,
            stem_shares: std::mem::take(&mut e.stem_shares),
            album_selection,
            sort,
            preserve_faces: e.preserve_faces.clone(),
            leave_sidecars: e.leave_sidecars,
            masks_in_place,
        });
        // a folder made again (redo of New Folder): its record is written before this returns, as for
        // the command, so a stop right after leaves no folder without its row. A failure stays queued
        // for the next save, which reports it.
        if let Some(f) = e.folder.as_ref().filter(|f| f.on_disk && f.from.is_empty())
            && let Err(err) = self.persist_and_flush()
        {
            log::warn!("library: the folder {} was made again, but its record is not on disk yet: {err}", f.to);
        }
        Ok(noted(undo_label_text(&e.label).to_string(), note))
    }

    /// The mark ([`UndoEntry::masks_in_place`]) of a step about to be taken back or done again, for the step that does
    /// the opposite: only while its photo shows what the last commit left. The opposite step goes back to what is shown,
    /// and a drag's preview that the replay puts aside is no end of the step: it can hold another mask under the same id.
    /// Only its masks count: a preview of other settings (an Exposure drag) leaves them as the last commit did. A drag
    /// whose previews changed them is told by who changed them ([`Interaction::masks_changed`]), never by how they look:
    /// masks put back just like the last commit's can hold another range.
    fn replayed_masks_in_place(&self, mark: Option<PhotoId>) -> Option<PhotoId> {
        mark.filter(|p| self.interaction.as_ref().filter(|i| i.photo == *p).is_none_or(|i| !i.masks_changed))
    }

    /// The photo whose masks a drag's previews changed, when `op` (a step done, taken back or done again) sets that
    /// photo's settings over them: what the step's inverse brings back are masks no step of the history made.
    fn displaced_masks(&self, op: &Op) -> Option<PhotoId> {
        self.interaction.as_ref().filter(|i| i.masks_changed && sets_develop(op, i.photo)).map(|i| i.photo)
    }

    /// Puts back the sort an undo or redo step `swap` carries, if the session is still in the one the step left
    /// it in and the album the step was made in is still the one shown; returns what the opposite step puts back.
    fn put_back_sort(&mut self, swap: Option<SortSwap>) -> Option<SortSwap> {
        let swap = swap.filter(|w| self.sort == w.from && self.custom_order_album() == Some(w.album))?;
        self.sort = swap.to;
        Some(SortSwap { album: swap.album, from: swap.to, to: swap.from })
    }

    /// After an undo or redo that changed one photo (its edit, rating, flag, label, metadata or
    /// versions), that photo becomes the active one, as in Lightroom Classic, so the change is on
    /// screen (issue #293). It joins the selection if it isn't in it; nothing changes for steps
    /// that touch several photos or files, or for a photo not in the current view. Album
    /// membership changes handle their own selection in `follow_album_change`.
    fn show_undone(&mut self, op: &Op) {
        let Some(id) = single_photo(op, 0) else { return };
        if self.selection.active == Some(id) || !self.visible().contains(&id) {
            return;
        }
        if !self.selection.contains(id) {
            self.selection = Selection { ids: vec![id], active: Some(id) };
        } else {
            self.selection.active = Some(id);
        }
        self.active_mask = None;
        self.active_spot = None;
    }

    /// An offline destination remains undoable. Never replay a verified DNG's
    /// facts onto a file known to have replaced it.
    fn conversion_history(&self, entry: &UndoEntry) -> Result<Option<ConversionHashes>> {
        let Some(verified) = &entry.preserve_faces else { return Ok(None) };
        let Op::Batch { ops } = &entry.op else { return Ok(None) };
        let mut unchanged = HashMap::new();
        for step in ops {
            let Op::Relink { id, source: lightcraft_catalog::Source::File { path }, .. } = step else { continue };
            let Some(proof @ ConversionProof { raw, before, after, has_offset, .. }) = verified.get(id) else { continue };
            let Some(current) = self.catalog.photo(*id) else { continue };
            let lightcraft_catalog::Source::File { path: from } = &current.source else { continue };
            let undo = path == raw;
            // (a camera profile imported again since can have given the photo the offset the conversion found unused)
            if !undo
                && *has_offset
                && let Some(look) = cmd::convert::offset_look(self, current)
            {
                return Err(EngineError::Other(format!(
                    "{} stays on its original: its {look} now gets an exposure offset that a DNG cannot preserve.",
                    current.file_name
                )));
            }
            let (original, output) = if undo { (path, from) } else { (from, path) };
            let stamp = import::copy_path_stamp(output);
            if !undo && stamp != Some(*after) && std::fs::symlink_metadata(output).is_ok() {
                return Err(EngineError::Other("The converted DNG changed. Convert the original again.".into()));
            }
            if stamp == Some(*after) && original == raw && before.is_some() && import::restore_stamp(original) == *before {
                unchanged.insert(*id, proof.clone());
            }
        }
        Ok(Some(unchanged))
    }

    /// Apply an undo/redo op, first renaming the step's folder and moving the files its renames
    /// imply (all or nothing). Files that can't be moved back after a failure are reported and the
    /// library follows them (a logged change outside the undo history), so none goes missing; the
    /// folder is only moved back when no file was left behind at its new path.
    fn apply_with_files(&mut self, entry: &mut UndoEntry, fs: &dyn rename::MoveFs) -> Result<Op> {
        self.reconcile_copy_history(entry);
        let copied = (entry.label != cmd::missing::RELINK_LABEL).then(|| self.copied_file_moved_by(&entry.op)).flatten();
        let result = self.apply_step_with_files(entry, fs);
        // (also after a failure: the library follows the files that could not be moved back)
        self.follow_copied_file(copied);
        result
    }

    fn apply_step_with_files(&mut self, entry: &mut UndoEntry, fs: &dyn rename::MoveFs) -> Result<Op> {
        let verified = self.conversion_history(entry)?;
        // The entry is detached from self.undo/self.redo: include it before any global
        // repair can retire, then retry revalidates it before moving its own packets.
        rename::validate_sidecars(fs, &entry.retry_sidecars).map_err(|e| EngineError::Other(format!("can't move the files back: {e}")))?;
        // Repair discarded file steps before another path change can stale their exact paths.
        // Unrelated metadata history must remain usable while a sidecar is still unwritable.
        // the folder to rename on disk, if the step has one
        let on_disk = entry.folder.as_ref().filter(|f| f.on_disk);
        if on_disk.is_some() || !entry.retry_sidecars.is_empty() || !self.file_moves(&entry.op).is_empty() {
            self.repair_sidecars_with(fs).map_err(|e| EngineError::Other(format!("can't move the files back: {e}")))?;
        }
        let mut landed = Vec::new();
        let retried = rename::retry_sidecars(fs, &mut entry.retry_sidecars, &mut landed);
        self.restore_packet_reads(&landed);
        retried.map_err(|e| EngineError::Other(format!("can't move the files back: {e}")))?;
        let op = &entry.op;
        let folder = entry.folder.as_ref();
        if let Some(f) = on_disk {
            cmd::browse::folder_on_disk(&f.from, &f.to).map_err(|e| EngineError::Other(format!("can't move the folder back: {e}")))?;
        }
        let undo_folder = || {
            if let Some(f) = on_disk {
                let _ = cmd::browse::folder_on_disk(&f.to, &f.from);
            }
        };
        let moves = self.file_moves(op);
        // The step's own decisions first; a move it has none for (an older step, or one merged
        // from several renames of a photo) is decided by the library as it is now.
        let (mut shares, displaces, arrives_owning) = self.stem_shares(fs, &moves);
        // (a file recorded as owner of a stem it had no packet at yet stays the owner only while the library still ranks
        // it first there: a file that ranks higher now owns the packet, and it is not this photo's to take)
        let decided: rename::StemShares = entry
            .stem_shares
            .iter()
            .filter(|((a, b), share)| !(**share == rename::StemShare::Owner && rename::share_of(&shares, a, b) == Some(rename::StemShare::Sibling)))
            .map(|(k, s)| (k.clone(), *s))
            .collect();
        rename::overlay_shares(&mut shares, &decided);
        let reads = self.sidecar_reads_for_moves(fs, &moves);
        let completed = match rename::move_all_guarded(
            fs,
            &moves,
            &shares,
            &displaces,
            &arrives_owning,
            rename::OccupiedPackets::RefuseUnlessCopied(self.xmp.naming),
        ) {
            Ok(completed) => completed,
            Err(mut e) => {
                self.keep_packet_reads(&reads, &mut e);
                entry.retry_sidecars.append(&mut e.pending_sidecars);
                if e.stuck.is_empty() {
                    undo_folder();
                }
                let (message, mut inverses) = self.follow_stuck(op, e, false, reads);
                // A later successful retry observes the corrected paths. Retain their old paths
                // now, so the opposite history direction still restores the entire original step.
                inverses.append(&mut entry.retry_inverse);
                entry.retry_inverse = inverses;
                return Err(EngineError::Other(format!("can't move the files back: {message}")));
            }
        };
        let records = self.moved_sidecar_records(reads, &rename::completed_destinations(&completed), Some(op));
        let adjusted = (!records.is_empty()).then(|| {
            let mut ops = match op.clone() {
                Op::Batch { ops } => ops,
                op => vec![op],
            };
            ops.extend(records);
            Op::Batch { ops }
        });
        let op = adjusted.as_ref().unwrap_or(op);
        match self.apply_through(op.clone(), Catalog::apply, true, verified.as_ref()) {
            Ok(mut inv) => {
                self.remember_committed_develop(op, true);
                if let Some(adjusted) = adjusted {
                    entry.op = adjusted;
                }
                if !completed.is_empty() {
                    rename::repair_inverse_names(&mut inv);
                }
                match folder {
                    Some(f) if f.on_disk => cmd::browse::follow_folder(self, &f.from, &f.to),
                    Some(f) => relocate::follow_located(self, &f.from, &f.to),
                    None => {}
                }
                if entry.retry_inverse.is_empty() {
                    Ok(inv)
                } else {
                    let mut ops = match inv {
                        Op::Batch { ops } => ops,
                        op => vec![op],
                    };
                    ops.append(&mut entry.retry_inverse);
                    Ok(Op::Batch { ops })
                }
            }
            Err(e) => {
                if let EngineError::Catalog(CatalogError::PartlyApplied { remaining, .. }) = &e {
                    // the step changed the catalog in part: the journal has to say so
                    self.remember_committed_develop(remaining, true);
                    self.pending_log.push(op.clone());
                }
                let (moved_back, mut corrections) =
                    self.move_back_after_rejection(fs, completed, rename::file_sources(op), &rename::sidecar_records(op), false);
                // (what is left of a rollback that failed part-way must follow the files as far as they went back,
                // not move them again)
                let e = match e {
                    EngineError::Catalog(CatalogError::PartlyApplied { cause, remaining }) => EngineError::Catalog(CatalogError::PartlyApplied {
                        cause,
                        remaining: Box::new(rename::rest_after_move_back(*remaining, &moved_back, corrections)),
                    }),
                    // A rejected history op cannot be retried to undo its
                    // own corrections. Give those changes to the opposite stack.
                    EngineError::Catalog(cause) if !corrections.is_empty() => EngineError::Catalog(CatalogError::PartlyApplied {
                        cause: Box::new(cause),
                        remaining: Box::new(Op::Batch { ops: corrections }),
                    }),
                    e => {
                        corrections.append(&mut entry.retry_inverse);
                        entry.retry_inverse = corrections;
                        e
                    }
                };
                if let Err(mut be) = moved_back {
                    entry.retry_sidecars.append(&mut be.pending_sidecars);
                    let moved = if be.files_back { be.message } else { format!("the files could not all be moved back: {}", be.message) };
                    return Err(match e {
                        // (what is left of the rollback must reach the undo and redo stacks all the same)
                        EngineError::Catalog(CatalogError::PartlyApplied { cause, remaining }) => EngineError::Catalog(CatalogError::PartlyApplied {
                            cause: Box::new(CatalogError::Invalid(format!("{cause}; {moved}"))),
                            remaining,
                        }),
                        e => EngineError::Other(format!("{e}; {moved}")),
                    });
                }
                undo_folder();
                Err(e)
            }
        }
    }

    /// Ops applied since the last call, for the op-log store.
    pub fn drain_log(&mut self) -> Vec<Op> {
        self.boundary_unsaved = false;
        std::mem::take(&mut self.pending_log)
    }

    // ---------------------------------------------------------------- develop edits

    /// The photo being edited (the active photo).
    pub fn active(&self) -> Option<PhotoId> {
        self.selection.active.filter(|id| self.catalog.photo(*id).is_some())
    }

    pub fn develop_of(&self, id: PhotoId) -> Option<Arc<DevelopSettings>> {
        self.catalog.photo(id).map(|p| p.develop.clone())
    }

    /// The most masks whose adjustments a photo's full-size export applies, and its previews with it (`None`: its size is
    /// unknown). The adjustments of a mask past it are left out ([`Self::masks_past_limit`]); Lens Blur can still keep
    /// what it selects in focus. An export enlarged past the photo's size can apply fewer; a demo photo, drawn afresh at
    /// each size, can show more in a preview than its export has.
    pub fn max_masks(&self, id: PhotoId) -> Option<usize> {
        let p = self.catalog.photo(id).filter(|p| p.width > 0 && p.height > 0)?;
        Some(lightcraft_pipeline::masks::cap_for(p.width as usize, p.height as usize))
    }

    /// The photo's masks whose adjustments its renders leave out because [`Self::max_masks`] others come before them, in
    /// order. A hidden mask, or one without components, is never one.
    pub fn masks_past_limit(&self, id: PhotoId) -> Vec<u32> {
        let (Some(p), Some(max)) = (self.catalog.photo(id), self.max_masks(id)) else { return Vec::new() };
        lightcraft_pipeline::masks::past_limit(&p.develop.masks, max).map(|m| m.id).collect()
    }

    /// Where component `component` of mask `mask` of photo `photo` is in the photo that the last cancelled interaction
    /// brought back (`None`: it was added during the interaction, or its mask was replaced, so what comes back there is
    /// another). Another photo than the interaction's was not touched: its components stay where they are.
    pub fn cancelled_component_slot(&self, photo: PhotoId, mask: u32, component: usize) -> Option<usize> {
        if self.last_cancel_photo != Some(photo) {
            return Some(component);
        }
        if self.last_cancel_replaced_masks.contains(&mask) {
            return None;
        }
        match self.last_cancel_component_slots.iter().find(|(m, _)| *m == mask) {
            Some((_, slots)) => slots.get(component).copied().flatten(),
            None => Some(component),
        }
    }

    /// A settings merge that named `masks` has put `after` in place of the masks `before` of photo `id`: when an
    /// interaction is previewing that photo, the masks it gave other components are replaced (also when they have as many
    /// as before), so cancelling it does not bring back the same ones.
    pub(crate) fn note_masks_merged(&mut self, id: PhotoId, before: &[lightcraft_develop::Mask], after: &[lightcraft_develop::Mask]) {
        if let Some(i) = self.interaction.as_mut().filter(|i| i.photo == id) {
            i.follow_mask_merge(before, after);
        }
    }

    /// Change a photo's develop settings. During an interaction the change is previewed without an
    /// undo step; otherwise it is committed with a history entry.
    pub fn set_develop(&mut self, id: PhotoId, settings: DevelopSettings, label: &str) -> Result<()> {
        self.set_develop_with(id, settings, label, AutoWb::Refresh, None)
    }

    fn set_develop_control(&mut self, id: PhotoId, settings: DevelopSettings, label: &str, control: Option<String>) -> Result<()> {
        self.set_develop_with(id, settings, label, AutoWb::Refresh, control)
    }

    fn note_history_control(&mut self, op: &mut Op, control: Option<String>) {
        let Some(control) = control else { return };
        let Op::Batch { ops } = op else { return };
        let Some(Op::PushHistory { id, step }) = ops.last_mut() else { return };
        let Some(photo) = self.catalog.photo(*id) else { return };
        let last = photo.history.iter().filter_map(|step| step.control.as_ref().map(|c| c.serial)).chain(photo.history_exports.iter().copied()).max();
        // A reopened library can contain older serials. During a session the counter also covers edits in undo/redo.
        let Some(serial) = last.unwrap_or(0).max(self.history_serial).checked_add(1) else { return };
        self.history_serial = serial;
        step.control = Some(lightcraft_catalog::HistoryControl { id: control, serial });
    }

    /// [`Session::set_develop`] for an edit of the photo's masks by a mask command or a mask's background fill: its undo
    /// step, or the interaction it is a preview in, edits the masks in place ([`UndoEntry::masks_in_place`]).
    pub(crate) fn set_develop_of_masks(&mut self, id: PhotoId, settings: DevelopSettings, label: &str) -> Result<()> {
        self.editing_masks_of(id, |s| s.set_develop(id, settings, label))
    }

    /// Runs `f`, whose edits change photo `id`'s masks in place (see [`Session::set_develop_of_masks`]); any edits it
    /// makes of other photos (Auto Sync) do not count as in place.
    pub(crate) fn editing_masks_of<T>(&mut self, id: PhotoId, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.marking_masks(Some(id), f)
    }

    /// Runs `f` with the photo whose masks its edits change in place set to `photo` (`None`: no photo), and puts the
    /// one before back when `f` returns and when it panics (the command guard keeps the session after a panic, and a
    /// mark left set would mark the next step).
    fn marking_masks<T>(&mut self, photo: Option<PhotoId>, f: impl FnOnce(&mut Self) -> T) -> T {
        let before = std::mem::replace(&mut self.editing_masks, photo);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.editing_masks = before;
        r.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// [`Session::set_develop`] for settings that bring their own white balance (a version restore).
    pub(crate) fn set_develop_keeping_wb(&mut self, id: PhotoId, settings: DevelopSettings, label: &str) -> Result<()> {
        self.set_develop_with(id, settings, label, AutoWb::Keep, None)
    }

    /// [`Session::set_develop`] for white balance numbers set on a photo already on Auto (a merge naming numbers and
    /// no mode). They are stored as they are while the infrared decode stays the same. During a drag this is one
    /// more preview.
    pub(crate) fn set_develop_with_wb_numbers(&mut self, id: PhotoId, settings: DevelopSettings, label: &str) -> Result<()> {
        if self.develop_of(id).is_some_and(|before| before.infrared != settings.infrared) {
            return self.set_develop(id, settings, label);
        }
        self.set_develop_with(id, settings, label, AutoWb::Numbers, None)
    }

    fn set_develop_with(&mut self, id: PhotoId, mut settings: DevelopSettings, label: &str, auto_wb: AutoWb, control: Option<String>) -> Result<()> {
        // taken first, so no path leaves the marker for a later edit
        let names_wb = std::mem::take(&mut self.names_wb);
        let component_edit = self.component_edit.take();
        // settings that bring their own white balance are a step of their own: after the drag's, not a preview in it
        // (the drag's end would work the Auto of its start out again over them)
        if auto_wb == AutoWb::Keep && self.interaction.as_ref().is_some_and(|i| i.photo == id) {
            self.end_interaction()?;
        }
        self.pin_denoiser(id, &mut settings);
        let now = (self.clock)();
        // Auto Sync carries the edit as asked; each photo then fits its own crop (review of #1990)
        let requested = settings;
        let settings = self.fit_constrained_crop(id, requested.clone());
        let crop_edited = self.develop_of(id).is_some_and(|d| d.crop.geometry != requested.crop.geometry);
        if self.interaction.as_ref().is_some_and(|i| i.photo == id) {
            // a preview shows the Auto white balance of the positive it draws (about 2 ms on a thumbnail, so on every step);
            // it is compared with the preview shown now, whose stored white balance is the one `settings` carries
            let shown_now = self.develop_of(id).unwrap_or_default();
            if let Some(i) = &mut self.interaction {
                i.follow_mask_edit(&shown_now.masks, &requested.masks, component_edit);
            }
            // an edit that leaves the white balance shown as it is doesn't ask for another one, unless it names it
            if let Some(i) = &mut self.interaction
                && (names_wb || requested.wb != shown_now.wb)
            {
                let numbers = auto_wb == AutoWb::Numbers && requested.wb.mode == lightcraft_develop::WbMode::Auto;
                i.requested_wb = requested.wb;
                i.numbers_wb = numbers;
                i.auto_unresolved = requested.wb.mode == lightcraft_develop::WbMode::Auto && !numbers;
                i.auto_failed_at = None;
            }
            let mut shown = settings;
            if let Some(photo) = self.catalog.photo(id)
                && presets::fit_profile(&self.lut_profiles, photo.as_ref(), &photo.develop.profile, &mut shown)
            {
                self.note_kept_own_profile(id);
            }
            // a photo that could not be read is read again only once the failure is old enough, not on every step: until
            // then a step that brings no white balance keeps the shown one
            let failed_at = self.interaction.as_ref().and_then(|i| i.auto_failed_at);
            let waiting = !names_wb && requested.wb == shown_now.wb && failed_at.is_some_and(|at| at.elapsed() < presets::AUTO_WB_RETRY);
            if auto_wb == AutoWb::Refresh && !waiting {
                // an edit that carries the shown white balance (a Custom fallback after a failed Auto) leaves the
                // pending Auto request standing while it is unresolved: this preview tries it again, and keeps the shown
                // one if it fails
                let pending = self
                    .interaction
                    .as_ref()
                    .filter(|i| i.auto_unresolved)
                    .map(|i| i.requested_wb)
                    .filter(|w| !names_wb && requested.wb == shown_now.wb && w.mode == lightcraft_develop::WbMode::Auto && *w != shown_now.wb);
                let mut wanted = shown.clone();
                if let Some(w) = pending {
                    wanted.wb = w;
                }
                // (the refresh reads the photo when `needs_own_auto` says so: the same condition tells whether it did)
                let read = pending.is_none() || needs_own_auto(&shown_now, &wanted);
                match self.refresh_auto_wb(id, &shown_now, &mut wanted) {
                    Ok(()) if read => {
                        shown = wanted;
                        if let Some(i) = &mut self.interaction {
                            i.auto_unresolved = false;
                            i.auto_failed_at = None;
                        }
                    }
                    Ok(()) => {}
                    // without a pending request the white balance kept is the shown one, which `wanted` carries
                    Err(e) => {
                        log::warn!("Auto white balance on photo {}: {e}", id.0);
                        if let Some(i) = &mut self.interaction {
                            i.auto_failed_at = Some(web_time::Instant::now());
                        }
                        if pending.is_none() {
                            shown = wanted;
                        }
                    }
                }
            }
            let settings = Arc::new(shown);
            if let Some(i) = &mut self.interaction {
                let previous = i.history_control.get_or_insert_with(|| control.clone());
                if *previous != control {
                    *previous = None;
                }
                i.crop_edited |= crop_edited;
                // (a change of the masks' layout is the first of the drag when the one shown is still its start's)
                let (shown, new) = (mask_layout(&shown_now), mask_layout(&settings));
                let one_step = || layout_steps(&shown, &new) <= 1 && shown == mask_layout(i.base());
                i.masks_in_place &= self.editing_masks == Some(id) && (shown == new || one_step());
                i.masks_changed |= shown_now.masks != settings.masks;
                // an Auto request that the preview shows as itself has nothing left to work out
                i.auto_unresolved &= settings.wb != i.requested_wb;
            }
            return self.apply_silent(Op::SetDevelop { id, settings, label: label.into(), edited: Some(now) });
        }
        let own_auto = self.own_auto_wb(id, &requested, label);
        // settings that bring their own white balance are whole ones (a version restore, Copy Before to After)
        let supplied = if auto_wb == AutoWb::Keep { Supplied::ALL } else { Supplied::default() };
        let mut ops = vec![self.develop_op_supplied(id, settings, label, supplied).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?];
        ops.extend(self.auto_sync_ops(id, &requested, label, &own_auto, supplied));
        // Carrying a change to other photos makes it a boundary for the source as well as the recipients.
        if ops.len() == 1 {
            self.note_history_control(&mut ops[0], control);
        }
        let op = if ops.len() == 1 { ops.remove(0) } else { Op::Batch { ops } };
        match auto_wb {
            AutoWb::Refresh => self.commit(label, op),
            // (the Auto numbers are the active photo's own; the photos Auto Sync carried the edit to get theirs, as a
            // `set_develop` would give them)
            AutoWb::Keep => self.commit_keeping_wb_of(label, op, &[id]),
            AutoWb::Numbers => self.commit_keeping_wb(label, op),
        }
    }

    /// Refresh Auto white balance on the photo's positive when the edit changes its infrared decode, negative
    /// conversion, or white balance ([`needs_own_auto`]).
    /// The photo is read as `d` would have it (its camera profile too). When its pixels don't load, `d` gets the
    /// white balance `before` had, in any mode, along with the error.
    pub(crate) fn refresh_auto_wb(&mut self, id: PhotoId, before: &DevelopSettings, d: &mut DevelopSettings) -> Result<()> {
        if !needs_own_auto(before, d) {
            return Ok(());
        }
        // the pixels with the facts the decoder gave, read before the cache can evict the entry
        // (a header's facts alone lack a raw's camera colour, and Auto would take the fallback calculation)
        let read = self
            .sources_with(&[(id, Some(Arc::new(d.clone())))], crate::media::SourceLevel::Thumb)
            .into_iter()
            .next()
            .ok_or_else(|| EngineError::Other("no such photo".into()))?
            .1;
        match read {
            Ok((src, info)) => {
                work_out_auto_wb(&src, &info, d);
                Ok(())
            }
            Err(e) => {
                keep_wb(before, d);
                Err(EngineError::Other(e))
            }
        }
    }

    /// [`Session::refresh_auto_wb`] for every photo `op` sets, through nested batches: each
    /// against the photo as it is now. Only the ops that need it are read: their photos are decoded
    /// in parallel, as their new settings leave them, and the History steps a batch pushes for
    /// them carry the refreshed settings too. A photo whose pixels don't load keeps its white
    /// balance and is noted in [`Session::auto_wb_kept`]. (The edits that bring their own white
    /// balance don't come here: [`AutoWb::Keep`]; nor do the photos `kept`, whose Auto numbers are stored as they are.)
    fn refresh_auto_wb_in(&mut self, op: &mut Op, kept: &[PhotoId]) {
        use lightcraft_develop::WbMode;
        let mut needy: Vec<(usize, PhotoId, Arc<DevelopSettings>, Arc<DevelopSettings>)> = Vec::new();
        let mut at = 0;
        visit_set_develop(op, &mut |o| {
            if let Op::SetDevelop { id, settings, .. } = o {
                if settings.wb.mode == WbMode::Auto
                    && !kept.contains(id)
                    && let Some(before) = self.develop_of(*id)
                    && needs_own_auto(&before, settings)
                {
                    needy.push((at, *id, settings.clone(), before));
                }
                at += 1;
            }
        });
        if needy.is_empty() {
            return;
        }
        // a core's worth of thumbnails at a time (as [`Session::own_auto_wb`])
        let batch = rayon::current_num_threads().clamp(1, 16);
        let mut changed: HashMap<usize, Arc<DevelopSettings>> = HashMap::new();
        for chunk in needy.chunks(batch) {
            let asked: Vec<(PhotoId, Option<Arc<DevelopSettings>>)> = chunk.iter().map(|(_, id, d, _)| (*id, Some(d.clone()))).collect();
            for ((at, id, d, before), (_, src)) in chunk.iter().zip(self.sources_with(&asked, crate::media::SourceLevel::Thumb)) {
                match src {
                    Ok((src, info)) => {
                        // (a photo an Auto Sync read named as kept, read again here: it has its Auto after all)
                        self.auto_wb_kept.retain(|kept| kept != id);
                        let mut next = (**d).clone();
                        work_out_auto_wb(&src, &info, &mut next);
                        if next != **d {
                            changed.insert(*at, Arc::new(next));
                        }
                    }
                    Err(e) => {
                        log::warn!("Auto white balance on photo {}: {e}", id.0);
                        self.auto_wb_kept.push(*id);
                        // what the edit brought is not this photo's Auto (the result says it was kept)
                        let mut next = (**d).clone();
                        keep_wb(before, &mut next);
                        if next != **d {
                            changed.insert(*at, Arc::new(next));
                        }
                    }
                }
            }
        }
        if !changed.is_empty() {
            write_refreshed(op, &mut 0, &changed);
        }
    }

    /// "Constrain Crop" keeps the stored crop inside the warped photo, as Lightroom does (issue
    /// #1927): turning it on, or an edit that changes where the warp puts the photo's pixels (Geometry, Upright, lens
    /// corrections that move them, their sections' eyes) while it is on, shrinks the crop about its centre until no
    /// blank corner is left, so the Crop tool shows what the render keeps. Where no such shrink does (the warp takes the
    /// crop's centre off the photo), the crop moves to a part of itself that is on it, and stays as asked where none is
    /// found ([`lightcraft_pipeline::geometry::Frame::stored_crop`]). An edit of the crop itself is left as drawn (the
    /// render still constrains it).
    pub(crate) fn fit_constrained_crop(&self, id: PhotoId, d: DevelopSettings) -> DevelopSettings {
        self.fit_carried_crop(id, d, &Value::Null)
    }

    /// [`Session::fit_constrained_crop`] for settings `partial` brought from another photo: a crop among them is an
    /// edit of the crop, also where it is the one the photo has.
    pub(crate) fn fit_carried_crop(&self, id: PhotoId, mut d: DevelopSettings, partial: &Value) -> DevelopSettings {
        if !d.geometry.constrain_crop {
            return d;
        }
        let Some(photo) = self.catalog.photo(id) else { return d };
        let before = &photo.develop;
        let turned_on = !before.geometry.constrain_crop;
        let crop_edited = before.crop.geometry != d.crop.geometry || partial.pointer("/crop/geometry").is_some();
        if crop_edited && !turned_on {
            return d;
        }
        let (w, h) = (photo.width.max(1) as usize, photo.height.max(1) as usize);
        // uncropped frames: comparing where they put the pixels needs no crop fit, and most edits need none either
        let frame_of = |s: &DevelopSettings| lightcraft_pipeline::geometry::Frame::with_lens(w, h, s, false, photo.embedded_lens.as_deref());
        let frame = frame_of(&d);
        if !turned_on && frame.same_mapping(&frame_of(before)) {
            return d;
        }
        // where no part of the crop is found to show only the photo, it stays as asked (the render constrains it)
        if let Some(rect) = frame.stored_crop(&d.crop.geometry) {
            d.crop.geometry.rect = rect;
        }
        d
    }

    /// What an edit of the active photo (`old` to `new`, as asked) hands the other selected photos
    /// under Auto Sync: only the settings that changed, less what stays with each photo. `None`
    /// when nothing is left to carry.
    pub(crate) fn auto_sync_delta(old: &DevelopSettings, new: &DevelopSettings) -> Option<Value> {
        // (Remove Hot Pixels, omitted when off, and an identity channel mixer, omitted from stored
        // JSON, are stated on both sides as `hdr` below: switching either back is a change the synced
        // photos receive, not a key the delta silently drops)
        let mut old_json = old.to_json_for_merge();
        let mut new_json = new.to_json_for_merge();
        // False is omitted from stored profile JSON. Keep it explicit for this comparison so
        // switching camera local tone mapping off is a change without copying untouched values.
        old_json["profile"]["camera_local_tone"] = Value::Bool(old.profile.camera_local_tone);
        new_json["profile"]["camera_local_tone"] = Value::Bool(new.profile.camera_local_tone);
        // Compare actual HDR leaves even when persisted defaults omit the whole HDR object.
        old_json["hdr"] = serde_json::json!(old.hdr);
        new_json["hdr"] = serde_json::json!(new.hdr);
        // Lens Blur is compared as stored, defaults left out, as on main: to_json_for_merge states them for copying only (issue #5190)
        old_json["lens_blur"] = serde_json::json!(old.lens_blur);
        new_json["lens_blur"] = serde_json::json!(new.lens_blur);
        // except a Circle bokeh, which stored JSON leaves out: going back to it is a change Auto Sync carries
        old_json["lens_blur"]["bokeh"] = serde_json::json!(old.lens_blur.bokeh);
        new_json["lens_blur"]["bokeh"] = serde_json::json!(new.lens_blur.bokeh);
        let mut delta = json_delta(&old_json, &new_json)?;
        if let Some(o) = delta.as_object_mut() {
            // A selection can mix converted and ordinary cameras, even of the same model.
            for k in ["spots", "red_eye", "version", "process", "infrared"] {
                o.remove(k);
            }
            // Automatic assignment follows each photo's own choice. Explicit Detail copy/paste can carry it.
            if let Some(enhance) = o.get_mut("enhance").and_then(Value::as_object_mut) {
                enhance.remove("denoise_model");
                if enhance.is_empty() {
                    o.remove("enhance");
                }
            }
            // AI Defringe is per photo, like AI Denoise's switch: its switch and Amount stay with the photo they were set on
            if let Some(optics) = o.get_mut("optics").and_then(Value::as_object_mut) {
                optics.remove("ai_defringe");
                optics.remove("ai_defringe_on");
                if optics.is_empty() {
                    o.remove("optics");
                }
            }
            // The channel mixer is one matrix, so it goes over whole. The delta is leaf-wise: a pick or
            // a swap on the active photo would send only the coefficients that changed there, and a
            // photo whose mixer was different would keep its others, a matrix neither photo had.
            if o.contains_key("channel_mixer") {
                o.insert("channel_mixer".into(), new_json["channel_mixer"].clone());
            }
            // The crop rectangle is defined in the frame rotated by the straighten angle, so the two go
            // over together: a rectangle alone would land in the wrong place on a photo whose angle
            // differs, and Constrain Crop does not refit a carried rectangle. The aspect lock and the
            // flips stay leaf-wise.
            if let Some(c) = o.get_mut("crop").and_then(Value::as_object_mut)
                && c.contains_key("geometry")
            {
                c.insert("geometry".into(), new_json["crop"]["geometry"].clone());
            }
            // A measurement is one scan's, and `merged` takes a partial one as the whole: send the active
            // photo's whole measurement (null when it was cleared), never the leaves that changed.
            // Switching the conversion on sends it too, also through the section eye, where the
            // `negative` leaves do not change (a roll converts with the active frame's); an active
            // photo without one sends none, so the targets keep their own. `measure_neutral` says
            // how the measurement was made, so the two go together.
            let switched_on =
                !lightcraft_pipeline::negative::enabled(old) && lightcraft_pipeline::negative::enabled(new) && new.negative.measured.is_some();
            let carries = switched_on
                || o.get("negative")
                    .and_then(Value::as_object)
                    .is_some_and(|n| n.contains_key("measured") || n.contains_key("measure_neutral") || n.contains_key("measure_border"));
            if carries {
                let n = o.entry("negative").or_insert_with(|| Value::Object(Default::default()));
                if let Some(n) = n.as_object_mut() {
                    // (no measurement before or after is no change to it: only the choice goes, and
                    // a target that has a measurement keeps its choice, see `auto_sync_ops`)
                    let unmeasured = old.negative.measured.is_none() && new.negative.measured.is_none();
                    for k in ["measured", "measure_neutral", "measure_border"] {
                        if k == "measured" && unmeasured {
                            continue;
                        }
                        n.insert(k.into(), new_json["negative"][k].clone());
                    }
                }
            }
            if o.is_empty() {
                return None;
            }
        }
        Some(delta)
    }

    /// With Auto Sync on, the ops that carry an edit of the active photo `id` (to `new`, as asked,
    /// before its crop is fitted) over to the other selected photos: only the settings that changed;
    /// never spot removal or red eye (they belong to one photo's pixels), nor the rendering process
    /// (Sync doesn't carry it either), nor history / snapshot restores. A changed crop geometry (the
    /// rect and its angle go together, [`Session::auto_sync_delta`]) is refitted to each photo's
    /// shape as Sync does ([`lightcraft_develop::Crop::refit`]), in the shape of the photo's own lock
    /// when it has one the edit didn't change. A new lock alone is fitted to each photo's crop at its
    /// own angle, unless the crop already has its shape; unlocking leaves the crop as it is. The
    /// flips, and a lock the edit didn't change, stay each photo's own.
    /// Constrain Crop then fits each photo's own crop: the active photo's fitted crop is never
    /// copied over another's.
    ///
    /// White balance goes on each photo as the active photo's mode or value on the photo's own
    /// scale ([`sync_same`]): As Shot its own camera white, Auto its own (`own_auto`, worked out on
    /// its pixels), a Temp or Tint the same number, only the slider that moved.
    ///
    /// `supplied` is what the edit supplied to the active photo ([`Session::develop_op_supplied`]).
    fn auto_sync_ops(&self, id: PhotoId, new: &DevelopSettings, label: &str, own_auto: &HashMap<PhotoId, (f64, f64)>, supplied: Supplied) -> Vec<Op> {
        if !self.auto_sync_applies(id, label) {
            return Vec::new();
        }
        let Some(old) = self.develop_of(id) else { return Vec::new() };
        let Some(delta) = Self::auto_sync_delta(&old, new) else { return Vec::new() };
        // an Upright correction moves only between entries of the same file
        let source = self.catalog.photo(id).map(|p| crate::upright_transfer::source_of(p, new, &self.library_identity));
        let ainfo = self.source_info(id);
        let wb_changed = old.wb != new.wb;
        self.selection
            .ids
            .iter()
            .filter(|x| **x != id)
            .filter_map(|x| self.develop_of(*x).map(|d| (*x, d)))
            .filter_map(|(x, d)| {
                // a profile made for another camera than this photo's stays off it: it keeps its own profile and
                // Amount, also when the edit changed only the active photo's Amount
                let (mut synced, _) = self.carried_onto(x, Some(&new.profile.id), &d, &delta);
                if let Some(p) = self.catalog.photo(x) {
                    crate::upright_transfer::settle(p, &d, &mut synced, &delta, source.as_ref());
                }
                // a choice sent without a measurement leaves a measured photo's pair together
                let choice_only = delta.get("negative").and_then(Value::as_object).is_some_and(|n| !n.contains_key("measured"));
                if choice_only && d.negative.measured.is_some() {
                    synced.negative.measure_neutral = d.negative.measure_neutral;
                    synced.negative.measure_border = d.negative.measure_border;
                }
                if wb_changed {
                    sync_same::synced_wb(&ainfo, &old, new, &self.source_info(x), &d, own_auto.get(&x).copied(), &mut synced);
                }
                // Unlocking alone leaves the target's geometry untouched.
                let crop = delta.get("crop");
                let rect_changed = crop.and_then(|c| c.get("geometry")).is_some_and(|g| g.get("rect").is_some());
                let aspect_changed = crop.is_some_and(|c| c.get("aspect").is_some());
                if (rect_changed || (aspect_changed && new.crop.aspect.is_some()))
                    && let (Some(from), Some(to)) = (self.oriented_dims(id, new.orientation), self.oriented_dims(x, synced.orientation))
                {
                    let fit = new.crop.refit(from, to);
                    // A lock that is the active crop's shape rounded to hundredths of its pixels (`current`) also
                    // stands for that exact shape: a larger photo magnifies the rounding. An Original lock the
                    // refit made this photo's own is another shape.
                    let active = new.crop.geometry.rect_px(from.0, from.1);
                    let near = |a: f64, b: f64, tolerance: f64| (a - b).abs() <= tolerance * b;
                    let rounded_from_active = fit.aspect == new.crop.aspect
                        && fit
                            .aspect
                            .is_some_and(|(aw, ah)| near(aw as f64 / ah as f64, active.aspect(), 0.01 / active.width() + 0.01 / active.height()));
                    if rect_changed {
                        // A lock the edit didn't change stays the target's own (#6238): the rect takes its shape,
                        // which the refitted crop has already when that lock is the active crop's.
                        let own_lock = synced.crop.aspect.filter(|_| !aspect_changed);
                        let ratio = own_lock.map(|(aw, ah)| aw as f64 / ah as f64).filter(|r| r.is_finite() && *r > 0.0);
                        synced.crop.geometry.rect = match ratio {
                            Some(ratio) if !(rounded_from_active && own_lock == fit.aspect) => new.crop.geometry.refit_aspect(from, to, ratio).rect,
                            _ => fit.geometry.rect,
                        };
                    } else if let Some((aw, ah)) = fit.aspect {
                        // Only the lock travelled. A crop that already has its shape (locking a crop
                        // Auto Sync carried, as it is) stays where it is; any other is centred in the
                        // target's own rotated frame.
                        let ratio = aw as f64 / ah as f64;
                        let own = synced.crop.geometry.rect_px(to.0, to.1);
                        let fitted = own.fit_aspect(ratio);
                        let shaped = !own.is_empty()
                            && own.aspect().is_finite()
                            && ((rounded_from_active && near(own.aspect(), active.aspect(), 1e-9))
                                || ((own.width() - fitted.width()).abs() <= 0.5 && (own.height() - fitted.height()).abs() <= 0.5));
                        if !shaped {
                            synced.crop.geometry = lightcraft_geom::crop_fit_angle(to.0, to.1, synced.crop.geometry.angle, Some(ratio));
                        }
                    }
                    if aspect_changed {
                        synced.crop.aspect = fit.aspect;
                    }
                }
                let synced = self.fit_carried_crop(x, synced, &delta);
                // (the delta's masks are the active photo's before they turned with it: here too, the ones the photo
                // already has turn, unless the edit supplied them all and none turned)
                let named = Supplied::of_partial(&delta);
                let supplied = Supplied { masks: named.masks && supplied.masks, ..named };
                (synced != *d).then(|| self.develop_op_supplied(x, synced, label, supplied)).flatten()
            })
            .collect()
    }

    /// Photo `id`'s size as oriented with `orientation`; `None` when the catalog doesn't know it.
    pub(crate) fn oriented_dims(&self, id: PhotoId, orientation: lightcraft_geom::Orientation) -> Option<(f64, f64)> {
        let p = self.catalog.photo(id)?;
        let (w, h) = (p.width as f64, p.height as f64);
        (w > 0.0 && h > 0.0).then_some(if orientation.swaps_axes() { (h, w) } else { (w, h) })
    }

    /// Auto Sync carries an edit of photo `id` labelled `label` to the other selected photos: it is
    /// on, `id` is the active photo of a selection of two or more, and the edit is not a History or
    /// snapshot restore.
    fn auto_sync_applies(&self, id: PhotoId, label: &str) -> bool {
        self.auto_sync
            && self.active() == Some(id)
            && self.selection.ids.len() >= 2
            && !label.starts_with("History:")
            && !label.starts_with("Restore ")
    }

    /// Amount edits, presets and the first toggle all remember which denoiser made the picture.
    fn pin_denoiser(&self, id: PhotoId, settings: &mut DevelopSettings) {
        if settings.enhance.needs_denoise_model() && self.catalog.photo(id).is_some_and(|photo| denoise::eligible(photo)) {
            settings.enhance.denoise_model = Some(self.denoise_assignment_pin());
        }
    }

    /// Note the orientation of the content a probe read and hashed.
    pub(crate) fn note_orientation(&self, info: &media::ProbeInfo) {
        let (Some(hash), Some(orientation)) = (&info.content_hash, info.frame_orientation) else { return };
        self.decoded_orientations.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(hash.clone(), orientation);
    }

    /// The shown size and orientation of the content the catalog holds for photo `p`; `None` when this session
    /// hasn't probed that content (the catalog doesn't record an orientation).
    pub(crate) fn known_frame(&self, p: &lightcraft_catalog::Photo) -> Option<(u32, u32, lightcraft_geom::Orientation)> {
        let hash = cmd::missing::stored_hash(p)?;
        let orientation = *self.decoded_orientations.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(hash)?;
        Some((p.width, p.height, orientation))
    }

    /// Photo `id` kept its own profile in the running command (see [`Session::kept_own_profile`]).
    pub(crate) fn note_kept_own_profile(&self, id: PhotoId) {
        self.kept_own_profile.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id);
    }

    /// The photos that kept their own profile so far in the running command, taken (none are left).
    pub(crate) fn take_kept_own_profile(&self) -> std::collections::BTreeSet<PhotoId> {
        std::mem::take(&mut *self.kept_own_profile.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// The op that sets a photo's develop settings and appends a History entry (for batches).
    ///
    /// Every edit commits through here, so the camera rule holds whatever the edit: a profile made for another camera
    /// than the photo's doesn't go on it, and it keeps its own ([`presets::fit_profile`], counted for the running
    /// command's `keptOwnProfile`). A request naming such a profile for one photo is refused before it gets here
    /// ([`Session::profile_misfit`]); edits that carry settings leave it out first ([`Session::carried_onto`]).
    pub fn develop_op(&self, id: PhotoId, settings: DevelopSettings, label: &str) -> Option<Op> {
        self.develop_op_with(id, settings, label, None, Supplied::default(), None)
    }

    /// [`Session::develop_op`] for an edit that may bring masks, spots, red eyes or Lens Blur geometry
    /// in (a paste, sync, Auto Sync, preset, version restore or sidecar). Those `supplied` names stay
    /// in the frame they came in, while the others (kept from the photo's own settings) turn with an
    /// orientation change like the photo does.
    pub(crate) fn develop_op_supplied(&self, id: PhotoId, settings: DevelopSettings, label: &str, supplied: Supplied) -> Option<Op> {
        self.develop_op_with(id, settings, label, None, supplied, None)
    }

    /// [`Self::develop_op_supplied`] for a batch whose earlier ops change the photo itself (a reload of its file):
    /// `onto` is the photo as they leave it.
    pub(crate) fn develop_op_reloaded(&self, id: PhotoId, onto: &Photo, settings: DevelopSettings, label: &str, supplied: Supplied) -> Option<Op> {
        self.develop_op_with(id, settings, label, None, supplied, Some(onto))
    }

    /// [`Self::develop_op_supplied`] for an edit that carries settings to photos (Paste, Paste from Previous,
    /// Sync, a preset), or `None` when the camera rule made the carry a no-op: this carry kept the photo's own profile
    /// (`kept`: the carried one is made for another camera, [`presets::fit_profile`] / [`Session::carried_onto`],
    /// counted for `keptOwnProfile`) and so the settings it would set are its own already. What another step of the
    /// command did to the photo doesn't decide it: the command-wide set ([`Session::kept_own_profile`]) is for the
    /// report only. Such a photo gets no History entry, and
    /// an edit that changes no photo so makes no undo step (which would clear the redo history). A carry the camera
    /// rule didn't touch is recorded as asked, even when it sets the photo's own settings again (a repeat paste is a
    /// History entry and an undo step).
    pub(crate) fn develop_op_carried(&self, id: PhotoId, settings: DevelopSettings, label: &str, supplied: Supplied, kept: bool) -> Option<Op> {
        self.develop_op_with(id, settings, label, Some(kept), supplied, None)
    }

    /// `carried`: `None` for an edit that sets settings, `Some(kept)` for one that carries them, `kept` telling whether
    /// the carry kept the photo's own profile ([`Self::develop_op_carried`]). `onto`: the photo the settings go on,
    /// when earlier ops of the batch change it ([`Self::develop_op_reloaded`]); what it had before stays the catalog's.
    fn develop_op_with(
        &self,
        id: PhotoId,
        settings: DevelopSettings,
        label: &str,
        carried: Option<bool>,
        supplied: Supplied,
        onto: Option<&Photo>,
    ) -> Option<Op> {
        let photo = self.catalog.photo(id)?;
        let target: &Photo = onto.unwrap_or(photo);
        let mut settings = settings;
        let fit_kept = presets::fit_profile(&self.lut_profiles, target, &target.develop.profile, &mut settings);
        if fit_kept {
            self.note_kept_own_profile(id);
        }
        self.pin_denoiser(id, &mut settings);
        // old masks (on the corrected frame) go onto the photo, from the frame they were drawn on:
        // masks this edit kept, under the photo's settings before it (a geometry edit then moves
        // the photo, not them); masks it brought in (paste, sync, a preset, a history step, a
        // sidecar), under the settings they came with, where they render now. Kept masks also
        // turn with an orientation change the edit makes (a sync or paste of the Crop group), and
        // so do kept heal spots, red-eye corrections and Lens Blur geometry, which are in the same
        // oriented frame.
        let before = match &self.interaction {
            Some(i) if i.photo == id => Some(i.original.clone()),
            _ => self.develop_of(id),
        };
        let now = self.develop_of(id);
        self.turn_kept_geometry(id, target, now.as_deref(), supplied, &mut settings);
        // (only the camera rule makes a carry a no-op, and only when it kept this photo's profile in this carry: a carry of
        // the photo's own settings without it is recorded)
        if carried.is_some_and(|kept| kept || fit_kept) && self.catalog.photo(id).is_some_and(|p| *p.develop == settings) {
            return None;
        }
        let settings = Arc::new(settings);
        let step = lightcraft_catalog::HistoryStep { label: label.into(), settings: settings.clone(), start: false, control: None };
        let mut ops = vec![Op::SetDevelop { id, settings, label: label.into(), edited: Some((self.clock)()) }];
        // a photo's first edit also lists where it started, as Lightroom's "Import" step: there to go back to (#4203)
        if let Some(start) = before.filter(|_| self.catalog.photo(id).is_some_and(|p| p.history.is_empty())) {
            ops.push(Op::PushHistory {
                id,
                step: lightcraft_catalog::HistoryStep { label: lightcraft_catalog::IMPORT_STEP.into(), settings: start, start: true, control: None },
            });
        }
        ops.push(Op::PushHistory { id, step });
        Some(Op::Batch { ops })
    }

    /// Attach unplaced masks onto the photo and turn kept masks, heal spots, red-eye corrections,
    /// and Lens Blur geometry from `now` (the photo's current mask-owning settings) when an edit
    /// changes orientation.
    ///
    /// Shared between committing an edit (`develop_op_with`, which keeps the interaction's
    /// original separately for `IMPORT_STEP`) and composing preset previews (`preset_composed`),
    /// so previews match what `preset.apply` commits (#7489).
    pub(crate) fn turn_kept_geometry(
        &self,
        id: PhotoId,
        target: &Photo,
        now: Option<&DevelopSettings>,
        supplied: Supplied,
        settings: &mut DevelopSettings,
    ) {
        let turn = now.and_then(|b| orientation_change(b.orientation, settings.orientation));
        if settings.masks.iter().any(|m| !m.on_photo) || turn.is_some() {
            let kept_frame = now.and_then(|b| self.mask_frame(id, b));
            let new_frame = Some(mask_frame_of(target, settings));
            for m in &mut settings.masks {
                let kept = !supplied.masks && now.is_some_and(|b| b.masks.contains(m));
                if let Some(f) = if kept { kept_frame.as_ref() } else { new_frame.as_ref() } {
                    lightcraft_pipeline::mask_space::attach(m, f);
                }
                if let (true, Some(t)) = (kept, turn) {
                    lightcraft_pipeline::mask_space::turn(m, t);
                }
            }
        }
        if let Some(now) = now {
            self.turn_kept_overlays(id, target, now, supplied, settings);
        }
    }

    /// Turn kept heal spots, red-eye corrections, and Lens Blur geometry when `settings` changes
    /// orientation relative to `now`.
    fn turn_kept_overlays(&self, id: PhotoId, target: &Photo, now: &DevelopSettings, supplied: Supplied, settings: &mut DevelopSettings) {
        let Some(t) = orientation_change(now.orientation, settings.orientation) else { return };
        let kept_spot = |s: &lightcraft_develop::Spot| !supplied.spots && now.spots.contains(s);
        let kept_eye = |e: &lightcraft_develop::RedEye| !supplied.red_eye && now.red_eye.contains(e);
        // a kept Wide or Tall shape that was never moved has no area to swap: its preset oval
        // turns with the photo by becoming the other one
        if !supplied.shape
            && settings.lens_blur.shape == now.lens_blur.shape
            && settings.lens_blur.area.is_none()
            && now.lens_blur.area.is_none()
            && !t.to_parts().1.is_multiple_of(2)
        {
            settings.lens_blur.shape = match settings.lens_blur.shape {
                lightcraft_develop::FocusShape::Wide => lightcraft_develop::FocusShape::Tall,
                lightcraft_develop::FocusShape::Tall => lightcraft_develop::FocusShape::Wide,
                other => other,
            };
        }
        let turn_area = !supplied.area && settings.lens_blur.area == now.lens_blur.area && settings.lens_blur.area.is_some();
        let turn_focus = !supplied.focus_strokes && settings.lens_blur.focus_strokes.iter().any(|s| now.lens_blur.focus_strokes.contains(s));
        let turn_blur = !supplied.blur_strokes && settings.lens_blur.blur_strokes.iter().any(|s| now.lens_blur.blur_strokes.contains(s));
        if (turn_area || turn_focus || turn_blur || settings.spots.iter().any(kept_spot) || settings.red_eye.iter().any(kept_eye))
            && let (Some(old), new) = (self.mask_frame(id, now), mask_frame_of(target, settings))
        {
            if turn_area && let Some(area) = &mut settings.lens_blur.area {
                lightcraft_pipeline::mask_space::turn_focus_area(area, t, &old, &new);
            }
            for stroke in settings.lens_blur.focus_strokes.iter_mut().filter(|s| turn_focus && now.lens_blur.focus_strokes.contains(s)) {
                lightcraft_pipeline::mask_space::turn_lens_blur_stroke(stroke, t, &old, &new);
            }
            for stroke in settings.lens_blur.blur_strokes.iter_mut().filter(|s| turn_blur && now.lens_blur.blur_strokes.contains(s)) {
                lightcraft_pipeline::mask_space::turn_lens_blur_stroke(stroke, t, &old, &new);
            }
            for spot in settings.spots.iter_mut().filter(|s| kept_spot(s)) {
                lightcraft_pipeline::mask_space::turn_spot(spot, t, &old, &new);
            }
            for eye in settings.red_eye.iter_mut().filter(|e| kept_eye(e)) {
                lightcraft_pipeline::mask_space::turn_red_eye(eye, t, &old, &new);
            }
        }
    }

    /// Put the old masks of `d` (on the corrected frame, `Mask::on_photo` false) on photo `id`
    /// before the warp, from the frame of `drawn` (the settings they were drawn under): they
    /// render where they did and from then on stay on their content when lens corrections,
    /// Upright or Transform change.
    pub fn attach_masks(&self, id: PhotoId, drawn: &DevelopSettings, d: &mut DevelopSettings) {
        if d.masks.iter().all(|m| m.on_photo) {
            return;
        }
        let Some(frame) = self.mask_frame(id, drawn) else { return };
        for m in &mut d.masks {
            lightcraft_pipeline::mask_space::attach(m, &frame);
        }
    }

    /// The uncropped frame of photo `id` under settings `d`, with its lens: where mask
    /// coordinates go through its warp ([`lightcraft_pipeline::geometry::Frame::for_mask`]).
    pub(crate) fn mask_frame(&self, id: PhotoId, d: &DevelopSettings) -> Option<lightcraft_pipeline::geometry::Frame> {
        self.catalog.photo(id).map(|p| mask_frame_of(p, d))
    }

    pub fn begin_interaction(&mut self, label: &str) -> Result<()> {
        if self.interaction.is_some() {
            self.end_interaction()?;
        }
        let id = self.active().ok_or_else(|| EngineError::Other("no active photo".into()))?;
        let original_edited = self.catalog.photo(id).and_then(|photo| photo.edited.clone());
        // old masks go onto the photo before a drag moves the frame under them (they then stay on
        // their content while it does, not only once it ends)
        if let Some(d) = self.develop_of(id).filter(|d| d.masks.iter().any(|m| !m.on_photo)) {
            let mut on = (*d).clone();
            self.attach_masks(id, &d, &mut on);
            self.apply_silent(Op::SetDevelop { id, settings: Arc::new(on), label: label.into(), edited: original_edited.clone() })?;
        }
        let original = self.develop_of(id).unwrap_or_default();
        self.interaction_serial = self.interaction_serial.wrapping_add(1);
        let serial = self.interaction_serial;
        self.interaction = Some(Interaction {
            serial,
            label: label.into(),
            history_control: None,
            photo: id,
            requested_wb: original.wb,
            auto_unresolved: false,
            numbers_wb: false,
            auto_failed_at: None,
            original,
            original_edited,
            deferred_sidecar: false,
            crop_edited: false,
            superseded: None,
            replaced_masks: Vec::new(),
            component_slots: Vec::new(),
            masks_in_place: true,
            masks_changed: false,
        });
        Ok(())
    }

    /// The number of the running interaction, if there is one. Another `begin_interaction` over it
    /// gives the new one a different number, so a client that began one and finds this changed (or
    /// gone) no longer holds it.
    pub fn interaction_serial(&self) -> Option<u64> {
        self.interaction.as_ref().map(|i| i.serial)
    }

    /// Settle a preview before writing to its photo. Writes to other photos leave it open.
    fn end_interaction_on(&mut self, photo: PhotoId) -> Result<()> {
        if self.interaction.as_ref().is_some_and(|i| i.photo == photo) {
            self.end_interaction()?;
        }
        Ok(())
    }

    /// Commit the interaction as one undo step (no-op if nothing changed).
    pub fn end_interaction(&mut self) -> Result<()> {
        let Some(i) = self.interaction.take() else { return Ok(()) };
        let Some(cur) = self.develop_of(i.photo) else { return Ok(()) };
        // What the drag started from: its own snapshot, or the edit committed over it mid-drag
        // (which is then what Undo of this step goes back to).
        let (start, start_edited) = match i.superseded {
            Some((settings, edited)) => (settings, edited),
            None => (i.original, i.original_edited),
        };
        // What the edits asked for: the previews may show another white balance (the Auto of the positive they drew, or
        // the last one for pixels that didn't load). A crop nobody edited goes back to the original's: Constrain Crop
        // fits it again for the final warp, and Auto Sync carries the edit, not the active photo's fitted crop
        // (review of #1990).
        let mut last = (*cur).clone();
        last.wb = i.requested_wb;
        if !i.crop_edited {
            last.crop.geometry = start.crop.geometry;
        }
        if i.auto_unresolved && last.wb.mode == lightcraft_develop::WbMode::Auto {
            // an Auto that no preview worked out is worked out here even when the conversion didn't change, so the
            // commit doesn't store values that were never worked out on pixels (it keeps the start's, and says so)
            let read = self.sources_with(&[(i.photo, Some(Arc::new(last.clone())))], crate::media::SourceLevel::Thumb).into_iter().next();
            match read.map(|r| r.1) {
                Some(Ok((src, info))) => {
                    self.auto_wb_kept.retain(|kept| *kept != i.photo);
                    work_out_auto_wb(&src, &info, &mut last);
                }
                other => {
                    if let Some(Err(e)) = other {
                        log::warn!("Auto white balance on photo {}: {e}", i.photo.0);
                    }
                    self.auto_wb_kept.push(i.photo);
                    keep_wb(&start, &mut last);
                }
            }
        }
        if last == *start {
            // Live previews can change only the timestamp (or the white balance shown) when a drag returns to its start.
            if self.catalog.photo(i.photo).is_some_and(|photo| photo.edited != start_edited) || *cur != *start {
                self.apply_silent(Op::SetDevelop { id: i.photo, settings: start, label: i.label, edited: start_edited })?;
            }
            self.write_deferred_sidecar(i.photo, i.deferred_sidecar);
            return Ok(());
        }
        // Restoring the start may momentarily turn conversion off or revert
        // its raw decode. Keep the final failure if the same preview survives.
        let frame = media::NegativeFrame::from(&last);
        let failed = self.media.unmeasurable_preview(i.photo, frame).map(Arc::downgrade);
        // Restore the start silently, then commit the final value as one step. A conversion that changed works its Auto
        // out on the final positive there (or keeps the start's and says so), one that didn't keeps the requested white
        // balance: Auto Sync reads a white balance change off this commit.
        self.apply_silent(Op::SetDevelop { id: i.photo, settings: start.clone(), label: i.label.clone(), edited: start_edited })?;
        // numbers a merge set on an Auto photo are stored as they are, as the same merge does outside a drag; the step
        // edits masks in place when every edit of the drag did, whatever ended it
        let committed = self.marking_masks(i.masks_in_place.then_some(i.photo), |s| {
            if i.numbers_wb && cmd::converts_alike(&start, &last) {
                s.set_develop_with_wb_numbers(i.photo, last, &i.label)
            } else {
                s.set_develop_control(i.photo, last, &i.label, i.history_control.flatten())
            }
        });
        committed?;
        if let Some(image) = failed.and_then(|image| image.upgrade()) {
            self.media.remember_unmeasurable(i.photo, &image, frame);
        }
        // Inside a command, its ordinary auto-write already covers this commit.
        if self.depth == 0 {
            self.write_deferred_sidecar(i.photo, i.deferred_sidecar);
        }
        Ok(())
    }

    pub fn cancel_interaction(&mut self) -> Result<()> {
        // A snapshot an edit was committed over is not the photo's: the previews drawn after that
        // edit are given up and the photo comes back to what it left (CodeRabbit #4750).
        if let Some(i) = self.interaction.take() {
            self.last_cancel_replaced_masks = i.replaced_masks;
            self.last_cancel_component_slots = i.component_slots;
            self.last_cancel_photo = Some(i.photo);
            let (settings, edited) = match i.superseded {
                Some((settings, edited)) => (settings, edited),
                None => (i.original, i.original_edited),
            };
            self.apply_silent(Op::SetDevelop { id: i.photo, settings, label: i.label, edited })?;
            self.write_deferred_sidecar(i.photo, i.deferred_sidecar);
        } else {
            self.last_cancel_replaced_masks.clear();
            self.last_cancel_component_slots.clear();
            self.last_cancel_photo = None;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- library view

    /// Library > Enable Filters is off: a filter is put aside (`library.toggleFilters`).
    pub fn filters_off(&self) -> bool {
        self.shelved_filter.is_some()
    }

    /// The regular album shown, if any: the one a Custom Order sorts.
    pub fn custom_order_album(&self) -> Option<lightcraft_catalog::AlbumId> {
        match self.source {
            LibrarySource::Album(a) if self.catalog.has_custom_order(a) => Some(a),
            _ => None,
        }
    }

    /// The sort chosen for the source shown, which `library.sort` changes: [`Session::deleted_sort`]
    /// in Recently Deleted, else [`Session::sort`].
    pub fn chosen_sort(&self) -> lightcraft_catalog::Sort {
        match self.source {
            LibrarySource::RecentlyDeleted => lightcraft_catalog::Sort { group: self.sort.group, ..self.deleted_sort },
            _ => self.sort,
        }
    }

    /// Change [`Session::chosen_sort`]. The date grouping is one choice for every source.
    pub(crate) fn choose_sort(&mut self, sort: lightcraft_catalog::Sort) {
        match self.source {
            LibrarySource::RecentlyDeleted => {
                self.deleted_sort = sort;
                self.sort.group = sort.group;
            }
            _ => self.sort = sort,
        }
    }

    /// The sort the library is shown in: [`Session::chosen_sort`], except that a Custom Order left over from an
    /// album is capture date in a view it doesn't sort (the grid, its date headers and the Sort menus all
    /// go by this, so they agree).
    pub fn view_sort(&self) -> lightcraft_catalog::Sort {
        let sort = self.chosen_sort();
        if sort.key == lightcraft_catalog::SortKey::Custom && self.custom_order_album().is_none() {
            lightcraft_catalog::Sort { key: lightcraft_catalog::SortKey::CaptureDate, ..sort }
        } else {
            sort
        }
    }

    /// `ids` in the order the grid shows them (any not shown last, in their given order): what a
    /// command that numbers or orders the selection goes by, and what its preview shows.
    pub fn in_shown_order(&mut self, mut ids: Vec<PhotoId>) -> Vec<PhotoId> {
        if ids.len() > 1 {
            // (only the named photos are ranked: the Print dialog asks every frame, in a library of any size)
            let mut rank: std::collections::HashMap<PhotoId, usize> = ids.iter().map(|id| (*id, usize::MAX)).collect();
            for (i, id) in self.visible().iter().enumerate() {
                if let Some(r) = rank.get_mut(id) {
                    *r = i;
                }
            }
            ids.sort_by_key(|id| rank.get(id).copied().unwrap_or(usize::MAX));
        }
        ids
    }

    /// Makes the view show only albums the library holds: one that is gone is no longer the
    /// source (All Photos is) or the filter's album. THE place this is checked: commands, undo
    /// and redo, opening a library and every look at the grid run it, so whatever removed an
    /// album (a command, an undo, a background task) or named one (a saved filter, a saved view)
    /// need not know. Two lookups: it runs every time.
    ///
    /// An album that comes back (its deletion undone) is not shown again by itself, as after
    /// `album.delete` and undo before: the grid stays where the person was put.
    ///
    /// What is only looked up when it is used is left as it is, and so comes back with an undo:
    /// the target album (a missing one means the Quick Collection) and the selection (`active`
    /// and `targets` leave out photos that are gone).
    pub fn reconcile_view(&mut self) {
        let cat = &self.catalog;
        let gone = |a: &lightcraft_catalog::AlbumId| cat.album(*a).is_none();
        if matches!(&self.source, LibrarySource::Album(a) if gone(a)) {
            self.source = LibrarySource::All;
        }
        if self.filter.album.as_ref().is_some_and(gone) {
            self.filter.album = None;
        }
        // the filter Enable Filters put aside is checked the same way, or turning filters back
        // on would bring back an album that returned by undo
        if let Some(f) = self.shelved_filter.as_mut()
            && f.album.as_ref().is_some_and(gone)
        {
            f.album = None;
        }
    }

    /// Photos shown in the grid/filmstrip for the current source, filter and sort, narrowed by
    /// [`Session::narrow`] when a view sets it.
    pub fn visible(&mut self) -> &[PhotoId] {
        self.visible_unnarrowed();
        let Some(rules) = &self.narrow else { return &self.visible };
        // The base list can survive a develop edit. The narrowing may also read develop state or the clock,
        // directly or through a smart album, and needs its own key in that case.
        let cat = &self.catalog;
        let clocked = cat.rules_depend_on_clock(rules);
        let now = clocked.then(|| (self.clock)());
        let revision = (clocked || cat.rules_read_develop(rules)).then_some(cat.revision);
        let key = (self.visible_gen, revision, now.as_deref().map(clock_minute).map(str::to_owned), format!("{rules:?}"));
        if self.narrow_key.as_ref() != Some(&key) {
            lightcraft_catalog::rules::set_now(Some(now.unwrap_or_else(|| (self.clock)())));
            let matches = |id: &PhotoId| cat.photo(*id).is_some_and(|p| rules.matches(p, cat));
            self.narrowed = self.visible.iter().copied().filter(matches).collect::<Vec<_>>().into();
            self.hidden_narrowed = self.hidden_here.iter().filter(|id| matches(id)).count();
            self.narrowed_gen = VISIBLE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.narrow_key = Some(key);
        }
        &self.narrowed
    }

    /// The photos for the current source, filter and sort before [`Session::narrow`], with their
    /// generation (as [`Session::visible_shared`]): what the Map view pins and counts.
    pub fn visible_base_shared(&mut self) -> (u64, Arc<[PhotoId]>) {
        self.visible_unnarrowed();
        (self.visible_gen, self.visible.clone())
    }

    /// The current source, filter and sort's photos, without [`Session::narrow`].
    fn visible_unnarrowed(&mut self) -> &[PhotoId] {
        self.reconcile_view();
        // The list fills in as background checks find files gone or back.
        let availability =
            (self.source == LibrarySource::Missing && self.media.availability.is_background()).then(|| self.media.availability.gone_generation());
        let current_now = self.visible_clock_minute.is_some().then(|| (self.clock)());
        let current_minute = current_now.as_deref().map(clock_minute);
        let clock_changed = self.visible_clock_minute.as_deref().is_some_and(|cached| current_minute != Some(cached));
        if clock_changed || !self.keep_visible(availability) {
            let key = ViewKey::of(self, true, availability);
            let shown = format!("{:?}|{:?}|{:?}|{:?}|{:?}", self.source, self.filter, self.chosen_sort(), self.browse, self.library_folder);
            // What a held view is told apart by: what is shown and how, and for a smart album its rules (rules that were
            // changed ask something else). Not the checks of Missing Photos below: they fill the view in, they are
            // no other view.
            let asks = matches!(self.source, LibrarySource::Picks)
                || matches!(self.source, LibrarySource::Album(a) if self.catalog.album(a).is_some_and(|al| al.is_smart()));
            let rules = match self.source {
                LibrarySource::Album(a) if asks => self.catalog.album(a).map(|al| format!("{:?}", al.smart)).unwrap_or_default(),
                _ => String::new(),
            };
            let view = format!("{shown}|{rules}");
            // Use this same value to evaluate relative rules and stamp the result.
            let now = current_now.unwrap_or_else(|| (self.clock)());
            lightcraft_catalog::rules::set_now(Some(now.clone()));
            let f = self.view_filter(self.source, &self.filter);
            // A held view keeps the photos it shows that stopped matching what is asked of them (a smart album's
            // rules, a flag, the filter bar), as long as they are still where the view looks: in the library for
            // a view that is only a question, else in the album or folder shown. Taking a photo out of an album
            // or the library takes it out of the view at once, held or not.
            // (only a view that asks something can lose a photo to an edit: the others are queried as ever, at no
            // cost for the hold)
            let holds = self.hold_view && (asks || self.filter != Filter::default());
            let within = holds.then(|| {
                if asks {
                    self.view_filter(LibrarySource::All, &Filter::default())
                } else if self.source == LibrarySource::RecentlyAdded {
                    // (how far back it reaches was worked out for `f`: not a second pass over the library)
                    Filter { imported_from: f.imported_from.clone(), ..Default::default() }
                } else {
                    self.view_filter(self.source, &Filter::default())
                }
            });
            // Views whose photos are not the query's alone are worked out whole each time: Recently Added (how far
            // back it reaches moves with every import) and Missing Photos.
            let whole = matches!(self.source, LibrarySource::RecentlyAdded | LibrarySource::Missing);
            // A view that asks about "the last N days" (itself, or through a smart album it looks into) changes
            // with the clock as well as with edits: a photo nobody touched can stop matching. It is asked whole.
            let clocked = self.catalog.filter_depends_on_clock(&f);
            let sort = self.view_sort();
            let base = self.base.take().filter(|(of, _, _)| *of == view);
            // A small edit to the same view: the photos it touched are taken out, asked about again, and put back
            // at their place in the order. The others neither stopped matching nor moved.
            #[cfg(test)]
            let clocked = clocked || self.never_follow;
            let followed = base.as_ref().filter(|_| !whole && !clocked).and_then(|(_, revision, ids)| {
                let touched = self.catalog.touched_since(*revision).filter(|touched| touched.len() <= MAX_FOLLOWED)?;
                Some(self.catalog.follow(ids, &touched, &f, &sort, within.as_ref()))
            });
            match followed {
                Some(_) => self.view_followed += 1,
                None => self.view_worked_out += 1,
            }
            let mut visible = match (followed, &base, &within) {
                (Some(ids), _, _) => ids,
                (None, Some((_, _, held)), Some(within)) => {
                    let keep: std::collections::HashSet<PhotoId> = held.iter().copied().collect();
                    self.catalog.query_keeping(&f, &sort, &keep, within)
                }
                _ => self.catalog.query(&f, &sort),
            };
            // what the view shows now is what the next edit is followed from, and what it holds until it is
            // refreshed (taken before stacks are arranged, so a photo folded into a stack is held with it)
            self.base = (!whole || holds).then(|| (view, self.catalog.revision, visible.clone()));
            if visible.is_empty() && self.source == LibrarySource::LibraryFolder && !self.folder_is_listed() {
                // the shown folder lost its last photo (deleted, moved, removed): everything, not
                // an empty grid under the name of a folder that is gone from the sidebar
                self.source = LibrarySource::All;
                self.library_folder = None;
                return self.visible_unnarrowed();
            }
            if self.source == LibrarySource::RecentlyAdded {
                // newest import first, whatever the sort direction (the grid groups by import day);
                // a batch stays in file order (name, then id)
                let cat = &self.catalog;
                let mut entries: Vec<_> = visible
                    .iter()
                    .map(|&id| {
                        let photo = cat.photo(id);
                        (id, photo.map_or("", |p| p.imported.as_str()), photo.map(|p| p.file_name.as_str()))
                    })
                    .collect();
                entries.sort_unstable_by(|(a, date_a, name_a), (b, date_b, name_b)| {
                    date_b
                        .cmp(date_a)
                        .then_with(|| match (name_a, name_b) {
                            (Some(x), Some(y)) => lightcraft_catalog::query::cmp_name(x, y),
                            _ => std::cmp::Ordering::Equal,
                        })
                        .then(a.cmp(b))
                });
                for (id, (sorted, _, _)) in visible.iter_mut().zip(entries) {
                    *id = sorted;
                }
            }
            if self.source == LibrarySource::Missing {
                // only the photos the query kept (library photos, not Local browse records) are checked
                let (cat, avail) = (&self.catalog, &self.media.availability);
                visible.retain(|id| cmd::missing::is_missing(cat, avail, *id));
            }
            self.leave_out_hidden(&mut visible);
            if self.source != LibrarySource::RecentlyDeleted {
                visible = self.catalog.arrange_stacks(&visible);
            }
            self.visible = visible.into();
            self.visible_gen = VISIBLE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.visible_key = Some(key);
            self.visible_clock_minute = clocked.then(|| clock_minute(&now).to_owned());
        }
        &self.visible
    }

    /// Keep the last view if its inputs and the catalog state it reads are still current.
    fn keep_visible(&mut self, availability: Option<u64>) -> bool {
        let Some(at) = self.visible_key.as_ref().filter(|k| k.is(self, true, availability)).map(|k| k.revision) else { return false };
        let revision = self.catalog.revision;
        if at == revision {
            return true;
        }
        // A clocked query checks the current time on edits. Foreground Missing Photos checks the files then.
        if self.visible_clock_minute.is_some() || (self.source == LibrarySource::Missing && availability.is_none()) {
            return false;
        }
        if !self.catalog.unchanged_for(at, self.reads(&self.filter, Some(&self.view_sort()))) {
            return false;
        }
        // A develop edit changed nothing the view reads: keep the list and its generation.
        self.view_kept += 1;
        if let Some(k) = &mut self.visible_key {
            k.revision = revision;
        }
        if let Some(base) = self.base.as_mut().filter(|b| b.1 == at) {
            base.1 = revision;
        }
        true
    }

    /// `source` as a filter over `base` (the filter bar's, or none), with the folder it shows.
    fn view_filter(&self, source: LibrarySource, base: &Filter) -> Filter {
        let mut f = source.to_filter(base, &self.catalog);
        if source == LibrarySource::Folder {
            // no folder chosen: nothing (an empty path matches nothing)
            let b = self.browse.clone().unwrap_or_default();
            f.folder = Some(b.path);
            f.subfolders = b.subfolders;
        }
        if source == LibrarySource::LibraryFolder {
            // no folder chosen: nothing (`.` names no folder)
            f.library_folder = Some(self.library_folder.clone().unwrap_or_else(|| ".".into()));
        }
        f
    }

    /// Whether photo `id` matches what the view asks (its source, folder, filter bar and [`Session::narrow`]) and isn't
    /// hidden, stacks aside: a member of a collapsed stack that matches is shown once the stack opens. Nothing is changed.
    pub fn view_matches(&self, id: PhotoId) -> bool {
        !self.is_hidden(id)
            && self.filter_matches(id)
            && self.catalog.photo(id).is_some_and(|p| self.narrow.as_ref().is_none_or(|rules| rules.matches(p, &self.catalog)))
    }

    /// [`Session::view_matches`] without the view's narrowing: the source, folder and filter bar alone. Relative
    /// rules ("in the last N days") are asked at the session's clock, as [`Session::visible`] asks them.
    pub fn filter_matches(&self, id: PhotoId) -> bool {
        lightcraft_catalog::rules::set_now(Some((self.clock)()));
        let f = self.view_filter(self.source, &self.filter);
        self.catalog.photo(id).is_some_and(|p| f.matches(p, &self.catalog))
    }

    /// The photos the People view lists people and unnamed faces from: the ones the view shows (its source over the
    /// filter bar), the person filter aside. Where the People view lists everyone ([`Session::people_follow_source`]),
    /// the filter bar alone.
    pub fn people_filter(&self) -> Filter {
        let f = if self.people_follow_source() { self.view_filter(self.source, &self.filter) } else { self.filter.clone() };
        Filter { person: None, ..f }
    }

    /// Whether the People view's photos change with the clock: [`Session::people_filter`] has an "in the last…" rule,
    /// its own or a smart album's it looks into. A cache of what the People view lists then keys on the clock's minute
    /// too, so it moves on with the clock as the grid does. (Works out the filter: Recently Added looks through the
    /// library for its start, so ask it when the source, filter or library changed, not every frame.)
    pub fn people_depends_on_clock(&self) -> bool {
        self.catalog.filter_depends_on_clock(&self.people_filter())
    }

    /// [`Catalog::people_in`] the People view's photos ([`Session::people_filter`]), "in the last…" rules counting
    /// back from the session clock as the grid's do.
    pub fn people_in_view(&self) -> Vec<lightcraft_catalog::Person> {
        lightcraft_catalog::rules::set_now(Some((self.clock)()));
        self.catalog.people_in(&self.people_filter())
    }

    /// [`Session::people_in_view`] in the People view's order: the most photos first, or with `by_name` A to Z, ignoring
    /// capitals; names that differ only in capitals keep a fixed order.
    pub fn people_in_view_sorted(&self, by_name: bool) -> Vec<lightcraft_catalog::Person> {
        let mut people = self.people_in_view();
        if by_name {
            people.sort_by_cached_key(|p| (p.name.to_lowercase(), p.name.clone()));
        }
        people
    }

    /// Whether the People view lists only the people of the source shown (an album, a folder, Picks…). All Photos,
    /// Missing Photos (no filter of its own) and Recently Deleted (photos out of the library, while a person's faces
    /// are the library's) list everyone.
    pub fn people_follow_source(&self) -> bool {
        !matches!(self.source, LibrarySource::All | LibrarySource::Missing | LibrarySource::RecentlyDeleted)
    }

    /// Let go of what a held view kept: the view shows what matches now ([`Session::hold_view`]).
    pub fn refresh_view(&mut self) {
        self.base = None;
        self.visible_key = None;
    }

    /// [`Session::visible`] worked out from every photo, whatever was followed before: what following an edit
    /// has to equal.
    /// Nothing the session keeps is changed by asking: the next edit is followed from where the last one left the
    /// view, so a list followed many times over is compared, not only one followed once.
    #[cfg(test)]
    pub(crate) fn visible_in_full(&mut self) -> Vec<PhotoId> {
        let kept = (
            self.base.clone(),
            self.visible_key.clone(),
            self.visible_clock_minute.clone(),
            self.visible.clone(),
            self.visible_gen,
            self.view_followed,
            self.view_worked_out,
            self.view_kept,
        );
        self.never_follow = true;
        self.visible_key = None;
        let whole = self.visible().to_vec();
        self.never_follow = false;
        (
            self.base,
            self.visible_key,
            self.visible_clock_minute,
            self.visible,
            self.visible_gen,
            self.view_followed,
            self.view_worked_out,
            self.view_kept,
        ) = kept;
        whole
    }

    /// Whether the folder a `LibraryFolder` source shows is still in the folder list: the library
    /// holds a photo imported from it, or it was made through LightCraft (and so stays listed
    /// empty).
    fn folder_is_listed(&self) -> bool {
        let Some(folder) = self.library_folder.as_deref() else { return false };
        let f = Filter { library_folder: Some(folder.to_string()), ..Default::default() };
        self.catalog.holds_made_folder(folder) || !self.catalog.query(&f, &Sort::default()).is_empty()
    }

    /// Photos in the current source (folder, album, …) before the filter bar and search narrow
    /// them; `None` where that is not a separate number (Missing Photos).
    pub fn source_total(&mut self) -> Option<usize> {
        self.reconcile_view();
        if self.source == LibrarySource::Missing {
            return None;
        }
        if self.filter == Filter::default() && !self.hold_view {
            // nothing narrows the source: what the view lists is all of it, and is counted already (not a view
            // that holds photos that stopped matching: those are not of the source any more)
            let _ = self.visible();
            if let Some((_, revision, ids)) = &self.base
                && *revision == self.catalog.revision
            {
                return Some(ids.len());
            }
        }
        let cached_minute = self.total.as_ref().and_then(|total| total.2.as_deref());
        let current_now = cached_minute.map(|_| (self.clock)());
        let current_minute = current_now.as_deref().map(clock_minute);
        let clock_changed = cached_minute.is_some_and(|cached| current_minute != Some(cached));
        let revision = self.catalog.revision;
        let counted = self.total.as_ref().filter(|(k, _, _)| k.is(self, false, None)).map(|(k, _, _)| k.revision);
        let kept = !clock_changed
            && counted.is_some_and(|at| {
                at == revision || (cached_minute.is_none() && self.catalog.unchanged_for(at, self.reads(&Filter::default(), None)))
            });
        if kept {
            // (an edit that changed nothing the source reads: the same count)
            if let Some((k, _, _)) = &mut self.total {
                k.revision = revision;
            }
        } else {
            let key = ViewKey::of(self, false, None);
            // The source count can be requested before `visible`; bind it to the session's clock itself.
            let now = current_now.unwrap_or_else(|| (self.clock)());
            lightcraft_catalog::rules::set_now(Some(now.clone()));
            let mut f = self.source.to_filter(&Filter::default(), &self.catalog);
            if self.source == LibrarySource::Folder {
                let b = self.browse.clone().unwrap_or_default();
                f.folder = Some(b.path);
                f.subfolders = b.subfolders;
            }
            if self.source == LibrarySource::LibraryFolder {
                f.library_folder = Some(self.library_folder.clone().unwrap_or_else(|| ".".into()));
            }
            // (how many, not which: nothing to put in order)
            let n = self.catalog.count(&f);
            let clocked = self.catalog.filter_depends_on_clock(&f);
            self.total = Some((key, n, clocked.then(|| clock_minute(&now).to_owned())));
        }
        self.total.as_ref().map(|t| t.1)
    }

    /// What the current source, filter and optional sort read from the catalog.
    fn reads(&self, filter: &Filter, sort: Option<&Sort>) -> lightcraft_catalog::Aspects {
        let develop = sort.is_some_and(Sort::reads_develop)
            || self.catalog.filter_reads_develop(filter)
            || matches!(self.source, LibrarySource::Album(a) if self.catalog.album_reads_develop(a));
        if develop { lightcraft_catalog::Aspects::ALL } else { lightcraft_catalog::Aspects::ALL_BUT_DEVELOP }
    }

    /// A copy of the visible list. Costs what the view holds: a frame must take [`Self::visible_shared`]
    /// (or the slice [`Self::visible`] lends) instead.
    pub fn visible_cloned(&mut self) -> Vec<PhotoId> {
        self.visible_copies += 1;
        self.visible().to_vec()
    }

    /// How many times [`Self::visible_cloned`] copied the list in this session (a frame that
    /// copies it each time shows here).
    pub fn visible_copies(&self) -> u64 {
        self.visible_copies
    }

    /// After the source changes, the active photo follows the rule every source shares: it stays
    /// when the view shows it, else the view's first photo becomes the active (and only selected)
    /// one, or nothing when the view is empty. A view never keeps an active photo it doesn't show
    /// (issue #1447: a Local folder kept a library photo active, so Detail and the info showed a
    /// photo the grid didn't).
    pub fn keep_active_in_view(&mut self) {
        let active = self.selection.active;
        let vis = self.visible();
        if active.is_some_and(|a| vis.contains(&a)) {
            return;
        }
        let first = vis.first().copied();
        self.selection = first.map(Selection::single).unwrap_or_default();
    }

    /// The visible photos without copying them, with their generation: equal generations mean
    /// the very same list (same source, filter, sort, and no edit to what they read), so a frontend can cache
    /// whatever it derives from the list under that number.
    pub fn visible_shared(&mut self) -> (u64, Arc<[PhotoId]>) {
        self.visible();
        if self.narrow.is_some() { (self.narrowed_gen, self.narrowed.clone()) } else { (self.visible_gen, self.visible.clone()) }
    }

    /// Find `id` in the `ids` and `generation` returned together by [`Self::visible_shared`].
    /// Engine steps remember their destination. Shift+Left/Right select through a separate
    /// command, so check the neighbours before falling back to a search of the whole view.
    /// That the view doesn't show `id` is remembered too: a filter can hide the active photo for long.
    pub fn visible_position(&mut self, generation: u64, ids: &[PhotoId], id: PhotoId) -> Option<usize> {
        let last = self.visible_position.filter(|(last_gen, ..)| *last_gen == generation);
        if matches!(last, Some((_, last_id, None)) if last_id == id) {
            return None;
        }
        let near = last.and_then(|(_, last_id, at)| {
            let at = at?;
            if last_id == id && ids.get(at) == Some(&id) {
                return Some(at);
            }
            [at.checked_sub(1), at.checked_add(1)].into_iter().flatten().find(|&i| ids.get(i) == Some(&id))
        });
        let at = near.or_else(|| {
            #[cfg(test)]
            {
                self.visible_position_scans += 1;
            }
            ids.iter().position(|&p| p == id)
        });
        self.visible_position = Some((generation, id, at));
        at
    }

    /// Targets of photo commands: the explicit `ids` (photo ids) or `id` (a photo id) param, else [`Self::selected`].
    /// An `ids` or `id` that is there but isn't photo ids is an error, never the selection or part of the list
    /// (issue #1506): a mistyped target mustn't turn a command meant for one photo into one for every selected photo.
    pub fn targets(&self, p: &Value) -> Result<Vec<PhotoId>> {
        let invalid = |what: &str| EngineError::BadParams { cmd: String::new(), msg: format!("`{what}` must be photo ids (whole numbers)") };
        match p.get("ids") {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) => return a.iter().map(|v| v.as_u64().map(PhotoId).ok_or_else(|| invalid("ids"))).collect(),
            Some(_) => return Err(invalid("ids")),
        }
        match p.get("id") {
            None | Some(Value::Null) => Ok(self.selected()),
            Some(v) => v.as_u64().map(|id| vec![PhotoId(id)]).ok_or_else(|| invalid("id")),
        }
    }

    /// [`Self::targets`] for a command that lays the photos out one after another (a print, a contact sheet): the
    /// selection comes in the order the grid shows it ([`Self::in_shown_order`]), not the order it was clicked in.
    /// Photos the call names keep the order it gives them.
    pub fn targets_in_shown_order(&mut self, p: &Value) -> Result<Vec<PhotoId>> {
        let ids = self.targets(p)?;
        let named = ["ids", "id"].iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()));
        Ok(if named { ids } else { self.in_shown_order(ids) })
    }

    /// The photos commands act on when a call names none: the selection, else the active photo.
    /// As far as its photos are there: one taken away by undo stays selected for the redo, and is
    /// acted on by nothing meanwhile.
    pub fn selected(&self) -> Vec<PhotoId> {
        let there = |id: &PhotoId| self.catalog.photo(*id).is_some();
        if self.selection.ids.is_empty() {
            self.selection.active.into_iter().filter(there).collect()
        } else {
            self.selection.ids.iter().copied().filter(there).collect()
        }
    }

    /// [`Self::selected`] as album commands take it: a collapsed stack shows as one photo, but the
    /// stack is what was picked, so it comes whole (issue #4977). Ids named outright stay as they are.
    pub fn selected_with_stacks(&self) -> Vec<PhotoId> {
        self.catalog.with_collapsed_stacks(&self.selected())
    }
}

/// What [`Session::visible`] (or [`Session::source_total`]) was worked out from. Compared every frame, so without
/// formatting or copying anything.
#[derive(Clone, Debug, PartialEq)]
struct ViewKey {
    /// The catalog's revision then, or since: an edit that changed nothing the view reads moves it on.
    revision: u64,
    source: LibrarySource,
    /// The filter bar and sort (`None` for the source total, which ignores them).
    view: Option<(Filter, Sort)>,
    browse: Option<Browse>,
    library_folder: Option<String>,
    /// The background checks' generation of files found gone, for Missing Photos while they run.
    availability: Option<u64>,
}

impl ViewKey {
    fn of(s: &Session, filtered: bool, availability: Option<u64>) -> ViewKey {
        ViewKey {
            revision: s.catalog.revision,
            source: s.source,
            view: filtered.then(|| (s.filter.clone(), s.chosen_sort())),
            browse: s.browse.clone(),
            library_folder: s.library_folder.clone(),
            availability,
        }
    }

    /// Whether this is the key of the view `s` shows now, at whatever revision.
    fn is(&self, s: &Session, filtered: bool, availability: Option<u64>) -> bool {
        let view = match &self.view {
            Some((f, sort)) => filtered && *f == s.filter && *sort == s.chosen_sort(),
            None => !filtered,
        };
        self.source == s.source && view && self.browse == s.browse && self.library_folder == s.library_folder && self.availability == availability
    }
}

/// Automatic versions kept per photo.
pub const AUTO_VERSIONS: usize = 20;

/// The parts of `new` that differ from `old` (objects recurse; anything else is taken whole).
pub fn json_delta(old: &Value, new: &Value) -> Option<Value> {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            let m: serde_json::Map<String, Value> =
                b.iter().filter_map(|(k, nv)| json_delta(a.get(k).unwrap_or(&Value::Null), nv).map(|d| (k.clone(), d))).collect();
            (!m.is_empty()).then_some(Value::Object(m))
        }
        (a, b) if a == b => None,
        (_, b) => Some(b.clone()),
    }
}

#[cfg(test)]
mod lightroom_fixture;
#[cfg(test)]
mod tests;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
use tests::face_recognize as tests_face_recognize;
#[cfg(test)]
use tests::xmp as tests_xmp;

/// The turn or flip that takes orientation `from` to `to` (`None` when they are the same): what the
/// masks, on the oriented photo, must follow ([`lightcraft_pipeline::mask_space::turn`]).
pub(crate) fn orientation_change(from: lightcraft_geom::Orientation, to: lightcraft_geom::Orientation) -> Option<lightcraft_geom::Orientation> {
    use lightcraft_geom::Orientation;
    if from == to {
        return None;
    }
    let inv = from.inverse();
    let probes = [(0.2, 0.3), (0.7, 0.1), (0.4, 0.9)];
    let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9;
    (0..8u8).map(|k| Orientation::from_parts(k >= 4, k % 4)).find(|t| {
        probes.iter().all(|&(x, y)| {
            let (rx, ry) = inv.map(x, y, 1.0, 1.0);
            let (tx, ty) = from.map(rx, ry, 1.0, 1.0);
            close(t.map(tx, ty, 1.0, 1.0), to.map(rx, ry, 1.0, 1.0))
        })
    })
}

#[cfg(test)]
mod tests_upright;
