//! The LightCraft library (catalog).
//!
//! State changes only through [`Op`]s. [`Catalog::apply`] returns the inverse op, which gives:
//! - **persistence**: ops are appended to a log (JSON lines) and replayed on load after the last
//!   snapshot — crash-safe and diff-friendly (see [`journal`]);
//! - **undo/redo**: the engine keeps inverse ops;
//! - **determinism**: replaying the log reproduces the state exactly (property-tested).
//!
//! **Catalog format version** ([`journal::VERSION`], see [`journal`] → *Format versions*): adding
//! an [`Op`] variant or a serialized field means adding a row to [`journal::FORMATS`]. Newer
//! builds read every older format (and upgrade it on open); older builds refuse a newer library
//! with [`CatalogError::Newer`] instead of reading part of it.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod bursts;
pub mod dates;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod fault;
pub mod folders;
mod index;
pub mod journal;
pub mod keywords;
pub mod local;
pub mod lock;
#[cfg(not(target_arch = "wasm32"))]
mod log_writer;
pub mod model;
pub mod opened_folder;
mod photo_map;
pub mod query;
pub mod reads;
pub mod rules;
pub mod safe_file;
pub mod segments;
pub mod shared;
pub mod stacks;
pub mod store;
mod stored;
pub mod tally;

use std::collections::BTreeMap;
#[cfg(not(test))]
use std::collections::HashSet as DedupSet;
use std::sync::Arc;

pub use dates::{DateRun, GroupBy};
pub use folders::{FolderNode, FolderRecord};
use index::file_path;
pub use index::{file_name_index_key, folder_index_key, photo_folder_index_key};
pub use journal::{Journal, LoadReport, PersistStats, SnapshotPolicy, SnapshotTiming};
pub use keywords::KeywordNode;
use lightcraft_develop::{DenoiseModelPin, DevelopSettings};
pub use local::{DEFAULT_FORGET_DAYS, ForgetPlan, LocalRecords, folder_of};
pub use lock::{LibraryLock, LockError, LockOwner};
pub use model::*;
pub use opened_folder::OpenedFolder;
pub use query::{DateGroup, Filter, Person, RatingOp, Sort, SortKey, mix64};
pub use rules::{Match, Rule, RuleSet};
use serde::{Deserialize, Serialize};
pub use store::{FsStore, MemStore, Store, WriteCheck};
#[cfg(test)]
use tests::dedup::DedupSet;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CatalogError {
    #[error("no such photo {0:?}")]
    NoPhoto(PhotoId),
    #[error("no such album {0:?}")]
    NoAlbum(AlbumId),
    #[error("no such stack {0:?}")]
    NoStack(StackId),
    #[error("invalid: {0}")]
    Invalid(String),
    /// A keyword of that name is there already: moving or renaming onto it would merge the two.
    #[error("there is a keyword “{0}” already")]
    KeywordExists(String),
    #[error("corrupt catalog data: {0}")]
    Corrupt(String),
    #[error("catalog storage: {0}")]
    Io(String),
    /// The library was written by a newer LightCraft (a newer catalog format, or a change this
    /// version doesn't know). Nothing was read into the session and nothing was modified.
    #[error("this library was written by a newer version of LightCraft ({0}); update LightCraft to open it. The library was left unchanged.")]
    Newer(String),
    /// A batch failed, and rolling back what it had applied failed too: the catalog is not as it was, and part of
    /// the batch stays. `remaining` is what is left of the rollback (applied in order, it takes the catalog back to
    /// where it was before the batch), so the change can still be undone, and the batch itself is the record to keep
    /// of it: replaying the batch from the same catalog fails the same way and leaves the same changes.
    #[error("{cause}; the change was only partly taken back, so part of it stays")]
    PartlyApplied { cause: Box<CatalogError>, remaining: Box<Op> },
}

pub type Result<T> = std::result::Result<T, CatalogError>;

/// Maximum History entries kept per photo.
pub const HISTORY_LIMIT: usize = 200;

/// The label of the History step a photo's first edit in History adds at the bottom: the photo's settings before that
/// edit, to go back to (#4203), marked [`HistoryStep::start`]. Trimming to [`HISTORY_LIMIT`] keeps it and drops the
/// oldest edits after it. The engine refuses this label for an edit; an older version did not, so its catalogs and
/// journals can hold an ordinary edit labelled this way, unmarked, which History keeps and trims as an edit.
pub const IMPORT_STEP: &str = "Import";

/// The History steps to drop so that `history` keeps [`HISTORY_LIMIT`]: the oldest, except a starting step
/// ([`HistoryStep::start`]) at the bottom, which stays (with a limit of at least two, there is always an edit to drop
/// instead).
pub(crate) fn history_overflow(history: &[HistoryStep]) -> std::ops::Range<usize> {
    let n = history.len().saturating_sub(HISTORY_LIMIT);
    let from = usize::from(n > 0 && history.first().is_some_and(|s| s.start));
    from..from + n
}

/// Every catalog mutation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Op {
    AddPhoto {
        #[serde(serialize_with = "stored::photo")]
        photo: Box<Photo>,
    },
    RemovePhoto {
        id: PhotoId,
    },
    SetRating {
        id: PhotoId,
        rating: u8,
    },
    SetFlag {
        id: PhotoId,
        flag: Flag,
    },
    SetLabel {
        id: PhotoId,
        label: Option<ColorLabel>,
    },
    SetDevelop {
        id: PhotoId,
        #[serde(serialize_with = "stored::settings", deserialize_with = "stored::read_settings")]
        settings: Arc<DevelopSettings>,
        label: String,
        edited: Option<String>,
    },
    SetMeta {
        id: PhotoId,
        #[serde(serialize_with = "stored::meta")]
        meta: Box<Meta>,
    },
    /// The country code alone ([`Op::set_meta`]). Its own kind while files do not carry the code: the change then says
    /// by itself, undone and redone too, that no sidecar has to follow it.
    SetCountryCode {
        id: PhotoId,
        code: String,
    },
    /// Move to Recently Deleted (`true`, see [`Catalog::delete_op`]) or out of it.
    SetDeleted {
        id: PhotoId,
        deleted: bool,
        /// [`Photo::deleted_at`]; dropped when `deleted` is `false`. Without one, a photo that is already
        /// deleted keeps the date it has (an older build sends no date).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deleted_at: Option<String>,
    },
    /// Browsed-only (`true`) or part of the library.
    SetLocal {
        id: PhotoId,
        local: bool,
    },
    SetVersions {
        id: PhotoId,
        #[serde(serialize_with = "stored::versions")]
        versions: Vec<Version>,
    },
    SetHistory {
        id: PhotoId,
        #[serde(serialize_with = "stored::history")]
        history: Vec<HistoryStep>,
    },
    /// Append one History entry (dropping the oldest beyond [`HISTORY_LIMIT`]). Logged instead of
    /// a full `SetHistory` so each edit costs one step in the op log.
    PushHistory {
        id: PhotoId,
        #[serde(serialize_with = "stored::step")]
        step: HistoryStep,
    },
    /// Move the History cursor (see [`Photo::history_cursor`]) without changing the steps.
    SetHistoryCursor {
        id: PhotoId,
        #[serde(default)]
        cursor: Option<usize>,
    },
    /// Remember rendered looks exported successfully, independently of edit undo/redo.
    SetHistoryExports {
        id: PhotoId,
        serials: Vec<u64>,
    },
    /// Promote or repoint a virtual copy without replacing the rest of the photo record (#6868).
    SetCopy {
        id: PhotoId,
        copy_of: Option<PhotoId>,
        copy_name: Option<String>,
    },
    AddAlbum {
        album: Album,
    },
    RemoveAlbum {
        id: AlbumId,
    },
    RenameAlbum {
        id: AlbumId,
        name: String,
    },
    MoveAlbum {
        id: AlbumId,
        parent: Option<AlbumId>,
    },
    /// Where the album stands among its siblings (`None`: by name). Format version 3.
    SetAlbumOrder {
        id: AlbumId,
        order: Option<u32>,
    },
    SetAlbumPhotos {
        id: AlbumId,
        photos: Vec<PhotoId>,
    },
    /// The album's Custom Order ([`Album::photo_order`]; empty clears it). Ids that aren't members
    /// and repeats are dropped. Format version 16.
    SetAlbumPhotoOrder {
        id: AlbumId,
        order: Vec<PhotoId>,
    },
    SetAlbumCover {
        id: AlbumId,
        cover: Option<PhotoId>,
    },
    /// Replace a smart album's rules.
    SetAlbumRules {
        id: AlbumId,
        rules: Box<Filter>,
    },
    AddStack {
        stack: Stack,
    },
    RemoveStack {
        id: StackId,
    },
    /// Replace a stack's members (first = top) and collapsed state.
    SetStack {
        id: StackId,
        photos: Vec<PhotoId>,
        collapsed: bool,
    },
    /// Set a photo's capture time (ISO 8601 local time; `None` = unknown).
    SetCaptured {
        id: PhotoId,
        captured: Option<String>,
    },
    /// Assisted culling scores.
    SetAnalysis {
        id: PhotoId,
        analysis: Option<crate::Analysis>,
    },
    /// Rename a photo: its file name and the source it points to. Applying the op never touches
    /// the disk — the engine moves the file before it commits (and on undo/redo).
    SetFile {
        id: PhotoId,
        file_name: String,
        source: Source,
    },
    /// Point a photo at its file's new location (a moved or renamed original found again). Unlike
    /// [`Op::SetFile`], undo and redo never move files.
    Relink {
        id: PhotoId,
        file_name: String,
        source: Source,
        /// The file's format when it changes too (Convert to DNG or a fresh probe).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
        /// A fresh probe's media kind; omitted by older journals and path-only moves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<MediaKind>,
    },
    /// What a photo's file is now (after it changed on disk: Reload).
    SetContent {
        id: PhotoId,
        width: u32,
        height: u32,
        file_size: u64,
        #[serde(default)]
        content_hash: Option<String>,
        /// Why the file can only be shown from its embedded preview (see [`Photo::preview_only`]);
        /// `None` = its raw data decodes (or it isn't a raw).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_only: Option<String>,
        /// The app version that decided `preview_only` (see [`Photo::preview_checked`]); also
        /// retained for supported ORFs and raws promoted from their embedded preview.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        preview_checked: String,
    },
    /// The verified raw and DNG hashes paired by a conversion or legacy Restore.
    SetDngOrigin {
        id: PhotoId,
        origin: Option<Box<(String, String)>>,
    },
    /// The lens data a photo's file carries (what Reload finds when it was read after import).
    SetEmbeddedLens {
        id: PhotoId,
        lens: Option<Box<lightcraft_develop::EmbeddedLens>>,
    },
    /// Remember a lens lookup miss or pending database replacement (see [`Photo::lens_checked`]).
    /// This bookkeeping affects neither tallies nor rendering.
    SetLensChecked {
        id: PhotoId,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        checked: String,
    },
    /// Which sidecars the photo has read or saved, and the profile at the last foreign XMP read
    /// ([`Photo::sidecar_read_profile`]). An empty record means no sidecar is known.
    /// Bookkeeping: nothing a tally or a render depends on.
    SetSidecarReadProfile {
        id: PhotoId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    /// A raw's as-shot white balance (Kelvin, tint) as its file reads now: what a decode or Reload finds when the
    /// camera's colour matrices give the file a Kelvin scale it was imported without (issue #730). Bookkeeping,
    /// not an edit: the look does not change, only the As Shot readout.
    SetAsShotWb {
        id: PhotoId,
        wb: Option<(f64, f64)>,
    },
    /// Source white balance verified from the file when its camera and catalog metadata disagree.
    SetSourceWb {
        id: PhotoId,
        wb: Option<(f64, f64)>,
        relative: Option<bool>,
    },
    /// The name shown for a colour label (`None` = its colour's name).
    SetLabelName {
        label: ColorLabel,
        name: Option<String>,
    },
    /// When a Local folder was last browsed (ISO 8601; `None` = forget the time). Not an undo
    /// step: it drives forgetting untouched Local records (see [`local`]).
    SetBrowsed {
        folder: String,
        at: Option<String>,
    },
    /// List a keyword in the library's keyword list with these attributes, or take it off the list
    /// (`None`; photos that carry it keep it). Format version 4.
    SetKeyword {
        path: String,
        info: Option<keywords::KeywordInfo>,
    },
    /// What the library keeps about one of its folders (see [`folders::FolderRecord`]), under
    /// its identity ([`query::folder_key`]); `None` or an empty record = keep nothing.
    SetFolderRecord {
        folder: String,
        record: Option<FolderRecord>,
    },
    /// Several ops as one step (undo applies the inverses in reverse).
    Batch {
        ops: Vec<Op>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    /// Shared by copies of the catalog until either changes ([`photo_map`]).
    #[serde(serialize_with = "stored::photos")]
    photos: photo_map::PhotoMap,
    albums: BTreeMap<AlbumId, Album>,
    next_photo: u64,
    next_album: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    stacks: BTreeMap<StackId, Stack>,
    #[serde(default)]
    next_stack: u64,
    /// Custom colour label names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    label_names: BTreeMap<ColorLabel, String>,
    /// When each Local folder was last browsed (folder path → ISO 8601), see [`local`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    browsed: BTreeMap<String, String>,
    /// Keywords listed on their own or given attributes, by lower-case path (see [`keywords`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keyword_list: BTreeMap<String, keywords::ListedKeyword>,
    /// What the library keeps about its folders (folder identity → record), see [`folders`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    folder_records: BTreeMap<String, FolderRecord>,
    /// Segmentation grids shared by this snapshot's masks: each distinct grid's data once, in
    /// first-appearance order, referenced by index from the masks ([`lightcraft_develop::\
    /// SegMask::grid`] is a position here). A serialization detail of snapshots
    /// ([`journal`]): never held in the live catalog — [`Catalog::repair`] resolves the
    /// references and clears the table when a snapshot is read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    grids: Vec<Arc<str>>,
    /// Increments on every applied op, and when a batch fails and part of it stays ([`CatalogError::PartlyApplied`]): the
    /// catalog changed, so what is keyed by the revision is out of date.
    #[serde(skip)]
    pub revision: u64,
    /// Which photos the latest ops touched ([`Catalog::touched_since`]).
    #[serde(skip)]
    changes: Changes,
    /// Lookups derived from the above (never saved), see [`index`].
    #[serde(skip)]
    index: index::Indexes,
    /// Each smart album's rules ready to run (cheapest rule first), worked out when first asked and
    /// forgotten when an op adds or removes an album or changes rules.
    #[serde(skip)]
    plans: PlansMemo,
}

/// What of a photo an op changed: enough to tell which tallies of the library an edit leaves as they were (a
/// rating changes no folder's count; a slider changes none at all).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Aspects(u16);

impl Aspects {
    pub const NONE: Aspects = Aspects(0);
    pub const RATING: Aspects = Aspects(1);
    pub const FLAG: Aspects = Aspects(1 << 1);
    pub const LABEL: Aspects = Aspects(1 << 2);
    /// Develop settings, versions and history.
    pub const DEVELOP: Aspects = Aspects(1 << 3);
    /// Title, caption, keywords, people, place and the rest of the metadata.
    pub const META: Aspects = Aspects(1 << 4);
    pub const CAPTURED: Aspects = Aspects(1 << 5);
    /// Where its file is.
    pub const FILE: Aspects = Aspects(1 << 6);
    pub const ANALYSIS: Aspects = Aspects(1 << 7);
    /// Whether it is in the library at all: added, removed, deleted, restored, taken in from Local.
    pub const PRESENCE: Aspects = Aspects(1 << 8);
    /// The keyword list (keywords on their own and their attributes).
    /// Changes to searchable synonyms also invalidate queries across photos.
    pub const KEYWORD_LIST: Aspects = Aspects(1 << 9);
    /// The photo's keywords. An op that changes them says [`Aspects::META`] too, so what reads all the metadata
    /// needs no more; what reads only keywords (the keyword tree and index) reads this one, and a title, a place
    /// or a face region set leaves it as it was.
    pub const KEYWORDS: Aspects = Aspects(1 << 10);
    /// The camera, lens and film notes (the make, camera, lens, film stock, film camera and film lens fields of
    /// [`Meta`]). An op that changes them says [`Aspects::META`] too, as for [`Aspects::KEYWORDS`].
    pub const GEAR: Aspects = Aspects(1 << 11);
    /// Everything: the photo may count differently for any tally.
    pub const ALL: Aspects = Aspects(u16::MAX);
    /// Everything but develop state: what a view reads that a slider tick leaves as it was ([`reads`]).
    pub const ALL_BUT_DEVELOP: Aspects = Aspects::ALL.without(Aspects::DEVELOP);

    pub const fn with(self, other: Aspects) -> Aspects {
        Aspects(self.0 | other.0)
    }

    /// These, but none of `other`.
    pub const fn without(self, other: Aspects) -> Aspects {
        Aspects(self.0 & !other.0)
    }

    /// Whether any of `other` is among these.
    pub const fn any_of(self, other: Aspects) -> bool {
        self.0 & other.0 != 0
    }

    fn bits(self) -> impl Iterator<Item = usize> {
        (0..u16::BITS as usize).filter(move |&bit| self.0 & (1 << bit) != 0)
    }
}

/// The most photos remembered as touched; older changes are then answered with "anything may have changed".
const MAX_TOUCHED: usize = 8192;

/// The names Lightroom Classic's default colour label set gives the colours in German, French,
/// Spanish and Italian, as it writes them into a catalog (`Adobe_images.colorLabels`) and into
/// `xmp:Label` (issue #4560). The set takes the names in the interface language when it is chosen and
/// keeps them, so a catalog made in German says `Rot` for red. Observed, not derived: the Spanish and
/// Italian names are feminine (`Roja`, `Rossa`). No name stands for two colours; Italian green is
/// Spanish `Verde`.
const LIGHTROOM_LABEL_NAMES: [(&str, ColorLabel); 19] = [
    ("Rot", ColorLabel::Red),
    ("Gelb", ColorLabel::Yellow),
    ("Grün", ColorLabel::Green),
    ("Blau", ColorLabel::Blue),
    ("Lila", ColorLabel::Purple),
    ("Rouge", ColorLabel::Red),
    ("Jaune", ColorLabel::Yellow),
    ("Vert", ColorLabel::Green),
    ("Bleu", ColorLabel::Blue),
    ("Violet", ColorLabel::Purple),
    ("Roja", ColorLabel::Red),
    ("Amarilla", ColorLabel::Yellow),
    ("Verde", ColorLabel::Green),
    ("Azul", ColorLabel::Blue),
    ("Púrpura", ColorLabel::Purple),
    ("Rossa", ColorLabel::Red),
    ("Gialla", ColorLabel::Yellow),
    ("Blu", ColorLabel::Blue),
    ("Viola", ColorLabel::Purple),
];

/// [`Catalog::plans`] as last worked out: derived from the albums, like [`index::Indexes`], so no
/// part of what a catalog is; a copy starts without it.
#[derive(Default)]
struct PlansMemo {
    plans: std::sync::OnceLock<std::collections::HashMap<AlbumId, query::Prepared>>,
    guard: std::sync::OnceLock<bool>,
}

impl Clone for PlansMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for PlansMemo {
    fn eq(&self, _: &PlansMemo) -> bool {
        true
    }
}

impl std::fmt::Debug for PlansMemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlansMemo")
    }
}

/// What [`resolve_grids`] has made of each value with references so far: the value as read (held
/// here so its address stays its own), what it resolved to and how many dangling references it
/// held. Holders that shared a value before resolving share the result, whatever else is between
/// them (a photo's settings and its last history step, with the earlier steps in between).
type ResolvedGrids = std::collections::HashMap<*const DevelopSettings, (Arc<DevelopSettings>, Arc<DevelopSettings>, usize)>;

/// Resolves the shared-grid references of one settings holder (see [`Photo::settings_holders`])
/// against a snapshot's grid table: each referenced mask takes its
/// grid's data and the reference is cleared. A reference past the table (a damaged snapshot)
/// leaves the mask empty — it renders nothing, like any other damaged grid. Data present on the
/// mask itself wins over a stray reference. Returns the dangling count added to `dangling`.
///
/// Settings that refer to no grid (nearly all of them) are left alone, so a value shared by many
/// holders stays shared: [`Arc::make_mut`] would copy it for each. A value with references is
/// resolved once (`done`): every holder that held it takes the same result, which is handed to
/// [`shared::settings`], so holders that are equal once resolved share one value too.
fn resolve_grids(settings: &mut Arc<DevelopSettings>, grids: &[Arc<str>], dangling: usize, done: &mut ResolvedGrids) -> usize {
    let mut referenced = false;
    settings.visit_seg_masks(&mut |m| referenced |= m.grid.is_some());
    if !referenced {
        return dangling;
    }
    if let Some((_, resolved, dangled)) = done.get(&Arc::as_ptr(settings)) {
        *settings = resolved.clone();
        return dangling + dangled;
    }
    let original = settings.clone();
    let mut dangled = 0usize;
    Arc::make_mut(settings).visit_seg_masks_mut(&mut |m| {
        if let Some(i) = m.grid.take() {
            match (m.data.is_empty(), grids.get(i as usize)) {
                (true, Some(data)) => m.data = data.clone(),
                (true, None) => dangled += 1,
                (false, _) => {}
            }
        }
    });
    *settings = shared::settings(settings.clone());
    done.insert(Arc::as_ptr(&original), (original, settings.clone(), dangled));
    dangling + dangled
}

/// A short memory of what the latest ops changed, so that what is derived from the catalog (the grid's list) can
/// follow a small edit without being worked out again from every photo.
#[derive(Clone, Debug, Default)]
struct Changes {
    /// The photos ops changed, each with the revision the op made and what of the photo it changed. Oldest first.
    touched: std::collections::VecDeque<(u64, PhotoId, Aspects)>,
    /// What the op being applied changes of its photo.
    now: Aspects,
    /// The latest revision made by an op that changed more than photos of its own (an album, a stack…): what it
    /// changed for which photos is not known.
    broad: u64,
    /// The latest revision made by an op that changed the keyword list ([`Aspects::KEYWORD_LIST`]).
    keyword_list: u64,
    /// Changes up to this revision are no longer all in `touched`.
    floor: u64,
    /// Last revision dropped for each aspect. A long run of ratings can evict every note
    /// without losing any information about which files moved.
    dropped: [u64; u16::BITS as usize],
    /// No aspect is known before the library was loaded.
    loaded: u64,
    /// The revision the last op recorded here made. When the catalog's revision is another, it was set from
    /// outside (a library just loaded takes a range of its own, so that nothing kept from another library is
    /// taken for this one's): nothing is known of how the catalog got to where it is.
    seen: u64,
    /// The inverses of a failed batch's ops that could not be applied when it was rolled back, in the order they
    /// are to be applied (see [`CatalogError::PartlyApplied`]). Empty unless a rollback is under way or has just
    /// failed; [`Catalog::apply`] hands it out.
    leftover: Vec<Op>,
}

impl PartialEq for Changes {
    /// Two catalogs are the same catalog whatever each remembers of how it got there.
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// `op` and, when it is a batch, the ops in it (nested batches too), each alone and in the order the batch lists them.
fn unbatch(op: Op, out: &mut Vec<Op>) {
    match op {
        Op::Batch { ops } => ops.into_iter().for_each(|op| unbatch(op, out)),
        op => out.push(op),
    }
}

impl Catalog {
    pub fn new() -> Catalog {
        Catalog { next_photo: 1, next_album: 1, next_stack: 1, ..Default::default() }
    }

    // ---- ids

    // (saturating: a counter a damaged snapshot left at the top hands out its last id again, which
    // the op that adds it then refuses as taken, rather than overflowing)
    pub fn alloc_photo_id(&mut self) -> PhotoId {
        let id = PhotoId(self.next_photo.max(1));
        self.next_photo = id.0.saturating_add(1);
        id
    }
    pub fn alloc_album_id(&mut self) -> AlbumId {
        let id = AlbumId(self.next_album.max(1));
        self.next_album = id.0.saturating_add(1);
        id
    }
    pub fn alloc_stack_id(&mut self) -> StackId {
        let id = StackId(self.next_stack.max(1));
        self.next_stack = id.0.saturating_add(1);
        id
    }

    // ---- reads

    pub fn photo(&self, id: PhotoId) -> Option<&Arc<Photo>> {
        self.photos.get(&id)
    }
    pub fn photos(&self) -> impl Iterator<Item = &Arc<Photo>> {
        self.photos.values()
    }
    /// The photos after `after` (all of them for `None`), in id order: what a walk over the library in steps
    /// picks up where it stopped, without a pass over the ones it has been through.
    pub fn photos_after(&self, after: Option<PhotoId>) -> impl Iterator<Item = &Arc<Photo>> {
        self.photos.after(after)
    }
    pub fn len(&self) -> usize {
        self.photos.len()
    }
    pub fn is_empty(&self) -> bool {
        self.photos.is_empty()
    }
    pub fn album(&self, id: AlbumId) -> Option<&Album> {
        self.albums.get(&id)
    }
    pub fn albums(&self) -> impl Iterator<Item = &Album> {
        self.albums.values()
    }
    /// The albums and folders directly inside `parent` (`None`: the top level), in the order the
    /// sidebar lists them: by their place if the user ordered them, folders and albums mixed as
    /// they were put; those without a place after, folders first, by name.
    pub fn album_children(&self, parent: Option<AlbumId>) -> Vec<&Album> {
        let mut kids: Vec<&Album> = self.albums.values().filter(|a| a.parent == parent).collect();
        kids.sort_by_cached_key(|a| album_order_key(a));
        kids
    }
    /// [`Self::album_children`] of every folder (and of the top level, under `None`) in one pass:
    /// what a tree view that draws all of them wants each frame.
    pub fn album_children_by_parent(&self) -> std::collections::HashMap<Option<AlbumId>, Vec<&Album>> {
        let mut map: std::collections::HashMap<Option<AlbumId>, Vec<&Album>> = std::collections::HashMap::new();
        for a in self.albums.values() {
            map.entry(a.parent).or_default().push(a);
        }
        map.values_mut().for_each(|kids| kids.sort_by_cached_key(|a| album_order_key(a)));
        map
    }
    /// Whether anything inside `parent` has a place of its own (the folder is ordered by hand).
    pub fn album_children_are_ordered(&self, parent: Option<AlbumId>) -> bool {
        self.albums.values().any(|a| a.parent == parent && a.order.is_some())
    }
    /// The Quick Collection, once something was added to it.
    pub fn quick_collection(&self) -> Option<AlbumId> {
        self.albums.values().find(|a| a.quick).map(|a| a.id)
    }

    /// Albums (regular and smart) that contain the photo; not the folders those albums are in.
    pub fn albums_of(&self, id: PhotoId) -> Vec<AlbumId> {
        let Some(p) = self.photos.get(&id) else { return Vec::new() };
        self.albums.values().filter(|a| !a.folder && self.album_contains(a.id, p)).map(|a| a.id).collect()
    }

    /// Whether album `id` contains `p` (a smart album evaluates its rules; deleted photos are in
    /// no smart album). A folder contains what the albums inside it do ([`Self::album_members`]).
    pub fn album_contains(&self, id: AlbumId, p: &Photo) -> bool {
        match self.albums.get(&id) {
            // a folder first: one that also has rules (a damaged library) is still a folder.
            // Within a pass over the library its photos were gathered once; for one photo, no
            // list is built
            Some(a) if a.folder => match gathered(self, id, || self.folder_photos(id)) {
                Some(folder) => folder.holds(self, p),
                None => self.albums.values().any(|m| !m.folder && self.album_is_within(m, id) && self.album_contains(m.id, p)),
            },
            Some(Album { smart: Some(rules), .. }) => match self.plans().get(&id) {
                Some(plan) => self.smart_album_has(id, rules, plan, p),
                None => self.smart_album_has(id, rules, &rules.prepare_one(self), p),
            },
            Some(a) => self.album_lists(a.id, p.id),
            None => false,
        }
    }

    /// Every smart album's [`Filter::prepare_one`], worked out once for the albums as they are
    /// (so a photo asked about does not prepare the album's rules again).
    fn plans(&self) -> &std::collections::HashMap<AlbumId, query::Prepared> {
        self.plans.plans.get_or_init(|| self.albums.values().filter_map(|a| a.smart.as_ref().map(|rules| (a.id, rules.prepare_one(self)))).collect())
    }

    /// Whether rules must be tested as written, not cheapest first ([`Filter::prepare`]): some smart
    /// album tests itself (a saved or damaged catalog; the app refuses to make one), or a chain of
    /// smart albums testing smart albums is as long as [`rules::MAX_ALBUM_DEPTH`], where the
    /// innermost hold nothing. There an answer can depend on which album was asked first (the
    /// answers memo keeps what was worked out under the cut), so reordering could change who
    /// matches. Worked out once for the albums as they are.
    pub(crate) fn keeps_written_order(&self) -> bool {
        *self.plans.guard.get_or_init(|| !self.looping().is_empty() || self.longest_chain() >= rules::MAX_ALBUM_DEPTH)
    }

    /// The most smart albums one smart album leads through, itself included, by the smart albums
    /// its rules and album filter test. Only asked of albums that lead back to none.
    fn longest_chain(&self) -> usize {
        let tests = |id: &AlbumId| -> Vec<AlbumId> {
            let tested = self.albums.get(id).and_then(|a| a.smart.as_deref()).map(Filter::albums_tested).unwrap_or_default();
            tested.into_iter().flat_map(|t| self.album_members(t)).filter(|t| self.albums.get(t).is_some_and(Album::is_smart)).collect()
        };
        let mut chain: std::collections::HashMap<AlbumId, usize> = std::collections::HashMap::new();
        for root in self.albums.values().filter(|a| !a.folder && a.is_smart()).map(|a| a.id) {
            let mut stack = vec![root];
            while let Some(a) = stack.last().copied() {
                if chain.contains_key(&a) {
                    stack.pop();
                    continue;
                }
                let kids = tests(&a);
                let pending: Vec<AlbumId> = kids.iter().copied().filter(|k| !chain.contains_key(k)).collect();
                if pending.is_empty() {
                    chain.insert(a, 1 + kids.iter().filter_map(|k| chain.get(k)).copied().max().unwrap_or(0));
                    stack.pop();
                } else {
                    stack.extend(pending);
                }
            }
        }
        chain.values().copied().max().unwrap_or(0)
    }

    /// Whether smart album `id` with `rules` (as [`Filter::prepare`]d) holds `p`.
    fn smart_album_has(&self, id: AlbumId, rules: &Filter, prepared: &query::Prepared, p: &Photo) -> bool {
        // an album on a loop holds nothing, whoever asks (see `album_on_a_loop`); beyond that, a
        // smart album testing smart albums can't recurse without end (the guard)
        !p.deleted && !self.looping().contains(&id) && rules::smart_album_holds(id, p.id, || rules.matches_in(p, self, prepared))
    }

    /// Whether album `id` is on a loop: a smart album that includes itself, directly or through
    /// the smart albums it tests. Such an album holds no photos ([`Self::album_photos`],
    /// [`Self::album_count`], [`Self::album_contains`] and the grid all agree), until its rules or
    /// those of an album on the loop change. An album that only tests a looping album is not on
    /// the loop: it is worked out as usual, seeing the looping album as empty.
    pub fn album_on_a_loop(&self, id: AlbumId) -> bool {
        self.looping().contains(&id)
    }

    /// For an album on a loop, an album it tests that leads back to it: the one to name when
    /// saying why it is empty (itself when it tests itself and nothing else on the loop). `None`
    /// for an album that is not on a loop.
    pub fn album_loops_through(&self, id: AlbumId) -> Option<AlbumId> {
        if !self.album_on_a_loop(id) {
            return None;
        }
        let tested = self.albums.get(&id)?.smart.as_deref()?.albums_tested();
        tested.iter().copied().find(|b| *b != id && self.album_reaches(*b, id)).or_else(|| tested.contains(&id).then_some(id))
    }

    /// The albums and smart albums whose photos `id` shows: those inside a folder, at any depth
    /// (the folders themselves left out), or an album alone. Empty when there is no such album.
    pub fn album_members(&self, id: AlbumId) -> Vec<AlbumId> {
        match self.albums.get(&id) {
            Some(a) if a.folder => self.albums.values().filter(|m| !m.folder && self.album_is_within(m, id)).map(|m| m.id).collect(),
            Some(a) => vec![a.id],
            None => Vec::new(),
        }
    }

    /// Whether `album` sits inside `folder`, directly or through the folders between them, as the
    /// sidebar lists it: a parent that is no folder, or is gone, leads nowhere. Parents that lead
    /// round in a ring (a damaged library) end the search after one pass round it.
    fn album_is_within(&self, album: &Album, folder: AlbumId) -> bool {
        self.album_is_within_any(album, |p| p == folder)
    }

    /// [`Self::album_is_within`] one of the folders `is_one` picks.
    fn album_is_within_any(&self, album: &Album, is_one: impl Fn(AlbumId) -> bool) -> bool {
        let mut parent = album.parent;
        for _ in 0..=self.albums.len() {
            match parent {
                Some(p) if is_one(p) => return true,
                Some(p) => match self.albums.get(&p) {
                    Some(between) if between.folder => parent = between.parent,
                    _ => return false,
                },
                None => return false,
            }
        }
        false
    }

    /// What folder `id` shows, gathered for a question about many photos.
    fn folder_photos(&self, id: AlbumId) -> FolderPhotos {
        #[cfg(test)]
        FOLDER_GATHERS.with(|n| n.set(n.get() + 1));
        let mut shown = FolderPhotos::default();
        for member in self.album_members(id).iter().filter_map(|m| self.albums.get(m)) {
            match member.smart {
                Some(_) => shown.smart.push(member.id),
                None => shown.listed.extend(member.photos.iter().copied()),
            }
        }
        shown
    }

    /// Whether smart album `from` tests `to`, directly or through the smart albums it tests and the
    /// folders they are in (the rules of `from` would then change when those of `to` do). Loops in
    /// saved rules end the search, they don't repeat it.
    pub fn album_reaches(&self, from: AlbumId, to: AlbumId) -> bool {
        self.album_search(self.album_leads_to(from), |a| a == to)
    }

    /// Whether a smart album with `rules` would include itself if it were in folder `parent`: its
    /// rules lead (as in [`Self::album_reaches`]) to that folder or to one around it.
    pub fn smart_album_would_loop_in(&self, rules: &Filter, parent: AlbumId) -> bool {
        let Some(inside) = self.albums.get(&parent) else { return false };
        self.album_search(rules.albums_tested(), |a| {
            self.albums.get(&a).is_some_and(|f| f.folder) && (a == parent || self.album_is_within(inside, a))
        })
    }

    /// The smart album that would include itself if album or folder `id` were moved into folder
    /// `parent`: `id` itself or, for a folder, one inside it ([`Self::smart_album_would_loop_in`]).
    /// `None` when the move makes no loop.
    pub fn album_move_would_loop(&self, id: AlbumId, parent: AlbumId) -> Option<AlbumId> {
        let moved = self.album_members(id);
        moved
            .into_iter()
            .find(|m| self.albums.get(m).and_then(|a| a.smart.as_deref()).is_some_and(|rules| self.smart_album_would_loop_in(rules, parent)))
    }

    /// Every folder that album or folder `id` can't be moved into, as [`Self::album_move_would_loop`]
    /// answers folder by folder, found in one search (what a Move to menu offers): the folders the
    /// rules of the smart albums that move lead to, and the folders inside those.
    pub fn album_move_loops_in(&self, id: AlbumId) -> std::collections::HashSet<AlbumId> {
        let start: Vec<AlbumId> =
            self.album_members(id).iter().filter_map(|m| self.albums.get(m)?.smart.as_deref()).flat_map(Filter::albums_tested).collect();
        let mut reached = std::collections::HashSet::new();
        self.album_search(start, |a| {
            if self.albums.get(&a).is_some_and(|f| f.folder) {
                reached.insert(a);
            }
            false
        });
        if reached.is_empty() {
            return reached;
        }
        self.albums
            .values()
            .filter(|f| f.folder && (reached.contains(&f.id) || self.album_is_within_any(f, |p| reached.contains(&p))))
            .map(|f| f.id)
            .collect()
    }

    /// The albums whose photos decide those of `a`: the albums a smart album tests, or the albums
    /// inside a folder.
    fn album_leads_to(&self, a: AlbumId) -> Vec<AlbumId> {
        match self.albums.get(&a) {
            Some(al) if al.folder => self.album_members(a),
            Some(al) => al.smart.as_deref().map(Filter::albums_tested).unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// Whether `found` holds for one of `start` or for an album they lead to
    /// ([`Self::album_leads_to`]); each album is looked at once.
    fn album_search(&self, start: Vec<AlbumId>, mut found: impl FnMut(AlbumId) -> bool) -> bool {
        let mut seen: std::collections::HashSet<AlbumId> = std::collections::HashSet::new();
        let mut next = start;
        while let Some(a) = next.pop() {
            if !seen.insert(a) {
                continue;
            }
            if found(a) {
                return true;
            }
            next.extend(self.album_leads_to(a));
        }
        false
    }

    /// What is wrong with a saved smart album's rules now (`RuleSet::check`, after
    /// `RuleSet::upgrade`): typically a rule testing an album that has since been deleted. Empty
    /// for a sound smart album, a plain album or no album.
    pub fn smart_album_problems(&self, id: AlbumId) -> Vec<rules::Problem> {
        let Some(filter) = self.albums.get(&id).and_then(|a| a.smart.as_deref()) else { return Vec::new() };
        let mut out: Vec<rules::Problem> = self.album_filter_problem(filter, Some(id)).into_iter().collect();
        if let Some(mut rules) = filter.rule_set.clone() {
            rules.upgrade();
            out.extend(rules.check_for(self, Some(id)));
        }
        out
    }

    /// What is wrong with `filter`'s own album field (not its rules): it names an album that is
    /// gone (a view of an album, saved as a smart album, after that album was deleted), or, for
    /// smart album `owner`, itself or an album that leads back to it.
    pub fn album_filter_problem(&self, filter: &Filter, owner: Option<AlbumId>) -> Option<rules::Problem> {
        let a = filter.album?;
        let problem = |issue, message| rules::Problem { path: Vec::new(), field: Some("album".into()), issue, message };
        if !self.albums.contains_key(&a) {
            return Some(problem(rules::Issue::NoSuchAlbum, format!("its album filter names album {}, which is gone", a.0)));
        }
        let owner = owner?;
        (a == owner || self.album_reaches(a, owner))
            .then(|| problem(rules::Issue::AlbumLoop, format!("its album filter (album {}) would make this album include itself", a.0)))
    }

    /// The photos of an album: the stored list, or a smart album's current matches (id order). A
    /// folder's are those of the albums inside it, each once, without the deleted ones (id order).
    pub fn album_photos(&self, id: AlbumId) -> Vec<PhotoId> {
        match self.albums.get(&id) {
            Some(a) if a.folder => gathering(|| self.photos.values().filter(|p| !p.deleted && self.album_contains(id, p)).map(|p| p.id).collect()),
            Some(Album { smart: Some(rules), .. }) => {
                let prepared = rules.prepare(self);
                gathering(|| self.photos.values().filter(|p| self.smart_album_has(id, rules, &prepared, p)).map(|p| p.id).collect())
            }
            Some(a) => a.photos.clone(),
            None => Vec::new(),
        }
    }

    /// Number of photos shown for an album in the sources list (excludes deleted photos).
    pub fn album_count(&self, id: AlbumId) -> usize {
        match self.albums.get(&id) {
            Some(a) if a.folder => gathering(|| self.photos.values().filter(|p| !p.deleted && self.album_contains(id, p)).count()),
            // counted in place: no id list is built just for its length
            Some(Album { smart: Some(rules), .. }) => {
                let prepared = rules.prepare(self);
                gathering(|| self.photos.values().filter(|p| self.smart_album_has(id, rules, &prepared, p)).count())
            }
            Some(a) => a.photos.iter().filter(|p| self.photos.get(p).is_some_and(|p| !p.deleted)).count(),
            None => 0,
        }
    }

    /// The [`Catalog::album_count`] of every folder of albums, worked out in one pass over the
    /// photos: each folder's photos are gathered once, not once per folder asked about.
    pub fn folder_counts(&self) -> std::collections::HashMap<AlbumId, usize> {
        let folders: Vec<AlbumId> = self.albums.values().filter(|a| a.folder).map(|a| a.id).collect();
        let mut counts: std::collections::HashMap<AlbumId, usize> = folders.iter().map(|id| (*id, 0)).collect();
        if folders.is_empty() {
            return counts;
        }
        gathering(|| {
            for p in self.photos.values().filter(|p| !p.deleted) {
                for id in &folders {
                    if self.album_contains(*id, p) {
                        *counts.entry(*id).or_default() += 1;
                    }
                }
            }
        });
        counts
    }

    /// Smart-album rules must not reference another smart album (no recursion) or deleted photos.
    fn validate_rules(&self, rules: &Filter) -> Result<()> {
        if rules.deleted {
            return Err(CatalogError::Invalid("smart album rules can't select deleted photos".into()));
        }
        if let Some(a) = rules.album
            && self.albums.get(&a).is_some_and(Album::is_smart)
        {
            return Err(CatalogError::Invalid("smart album rules can't reference another smart album".into()));
        }
        Ok(())
    }

    /// The name of a colour label: its custom name, else the colour (`Red`).
    pub fn label_name(&self, l: ColorLabel) -> String {
        self.label_names.get(&l).cloned().unwrap_or_else(|| format!("{l:?}"))
    }
    /// A listed keyword's attributes (any case), `None` when it isn't listed.
    pub fn keyword_info(&self, path: &str) -> Option<&keywords::KeywordInfo> {
        self.keyword_list.get(&keywords::clean(path).to_lowercase()).map(|k| &k.info)
    }
    /// How the keyword list spells a listed keyword (any case), `None` when it isn't listed.
    pub fn listed_path(&self, path: &str) -> Option<&str> {
        self.keyword_list.get(&keywords::clean(path).to_lowercase()).map(|k| k.path.as_str())
    }
    /// The keyword list: keywords listed on their own or given attributes, by path.
    pub fn listed_keywords(&self) -> impl Iterator<Item = &keywords::ListedKeyword> {
        self.keyword_list.values()
    }
    /// The custom name of a colour label, if any.
    pub fn custom_label_name(&self, l: ColorLabel) -> Option<&str> {
        self.label_names.get(&l).map(String::as_str)
    }
    /// The label a name stands for: a custom name first, then a colour's own name, then the name
    /// Lightroom's default label set gives it in another language (any case).
    pub fn label_from_name(&self, name: &str) -> Option<ColorLabel> {
        let name = name.trim();
        // any case, accents included (Été / été), as rules compare names
        let name_lower = name.to_lowercase();
        self.label_names
            .iter()
            .find(|(_, n)| n.trim().to_lowercase() == name_lower)
            .map(|(l, _)| *l)
            .or_else(|| ColorLabel::parse(name))
            .or_else(|| LIGHTROOM_LABEL_NAMES.iter().find(|(n, _)| n.to_lowercase() == name_lower).map(|(_, l)| *l))
    }

    // ---- writes

    /// Freeze a pre-v15 library's global denoiser before writing its upgraded snapshot.
    fn pin_legacy_denoise(&mut self, resolve: impl FnOnce() -> Result<DenoiseModelPin>) -> Result<()> {
        let needs_pin = |settings: &DevelopSettings| settings.enhance.needs_denoise_model();
        let mut photos = self.photos.values_mut().filter(|photo| photo.settings_holders().any(|s| needs_pin(s)));
        let Some(first) = photos.next() else { return Ok(()) };
        let pin = resolve()?;
        for p in std::iter::once(first).chain(photos) {
            let p = Arc::make_mut(p);
            self.index.text_moved(p.id, p);
            let at_baseline = p.local_baseline.is_some_and(|b| b == p.fingerprint());
            for settings in p.settings_holders_mut().filter(|s| needs_pin(s)) {
                Arc::make_mut(settings).enhance.denoise_model = Some(pin.clone());
                *settings = shared::settings(settings.clone());
            }
            if at_baseline {
                p.set_local_baseline();
            }
        }
        Ok(())
    }

    fn photo_mut(&mut self, id: PhotoId) -> Result<&mut Photo> {
        self.touch(id);
        let p = self.photos.get_mut(&id).map(Arc::make_mut).ok_or(CatalogError::NoPhoto(id))?;
        // (`Arc::make_mut` copies a photo others hold: the text kept for it goes with the copy)
        self.index.text_moved(id, p);
        Ok(p)
    }

    /// The op being applied changes photo `id` (or adds or removes it).
    fn touch(&mut self, id: PhotoId) {
        // (the revision the op will make: `apply` counts up once it is done)
        self.changes.touched.push_back((self.revision.saturating_add(1), id, self.changes.now));
        while self.changes.touched.len() > MAX_TOUCHED {
            if let Some((revision, _, aspects)) = self.changes.touched.pop_front() {
                self.changes.floor = revision;
                for bit in aspects.bits() {
                    self.changes.dropped[bit] = revision;
                }
            }
        }
    }

    /// What of its photos the ops since `revision` changed, taken together ([`Aspects::NONE`] when there were
    /// none). `None` when that is not known ([`Catalog::touched_since`]). A tally of the library that reads only
    /// other things of a photo is still right.
    pub fn aspects_since(&self, revision: u64) -> Option<Aspects> {
        if !self.remembers(revision) {
            return None;
        }
        let photos = self.changes.touched.iter().rev().take_while(|(r, _, _)| *r > revision).fold(Aspects::NONE, |all, (_, _, a)| all.with(*a));
        Some(if self.changes.keyword_list > revision { photos.with(Aspects::KEYWORD_LIST) } else { photos })
    }

    /// Whether every change since the catalog was at `revision` is remembered photo by photo.
    fn remembers(&self, revision: u64) -> bool {
        self.remembers_photos(revision, Aspects::ALL) && self.changes.broad <= revision
    }

    /// Whether every change the caller reads is still in the log. ALL also includes touches
    /// marked NONE, so it needs the full history.
    fn remembers_photos(&self, revision: u64, reads: Aspects) -> bool {
        if self.changes.seen != self.revision || revision > self.revision || revision < self.changes.loaded {
            return false;
        }
        revision >= self.changes.floor || (reads != Aspects::ALL && reads.bits().all(|bit| self.changes.dropped[bit] <= revision))
    }

    /// The photos changed, added or removed since the catalog was at `revision`, each once. `None` when that is not
    /// known: an op since then changed more than photos of its own, or it was too long ago. Then anything may
    /// have changed.
    pub fn touched_since(&self, revision: u64) -> Option<Vec<PhotoId>> {
        self.remembers(revision).then(|| self.touched_after(revision, Aspects::ALL))
    }

    /// The photos whose `reads` (what a tally reads of them) changed since the catalog was at
    /// `revision`, added and removed photos included, each once; ops that change no photo of their
    /// own (an album, a stack, the keyword list, a folder's label) and other things of a photo (a
    /// rating, a slider) aside: for what is counted from the photos alone (the folders, days and
    /// keywords they carry). `None` when that is not known: too long ago, or the catalog was set
    /// from outside (a library loaded).
    pub fn photos_changed_since(&self, revision: u64, reads: Aspects) -> Option<Vec<PhotoId>> {
        // (every op that changes a photo says which, in `photo_mut` or as it adds or removes it:
        // the ops `apply_inner` marks broad change no photo)
        self.remembers_photos(revision, reads).then(|| self.touched_after(revision, reads))
    }

    fn touched_after(&self, revision: u64, reads: Aspects) -> Vec<PhotoId> {
        let mut ids: Vec<PhotoId> = self
            .changes
            .touched
            .iter()
            .filter(|(r, _, a)| *r > revision && (reads == Aspects::ALL || a.any_of(reads)))
            .map(|(_, id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
    fn album_mut(&mut self, id: AlbumId) -> Result<&mut Album> {
        self.albums.get_mut(&id).ok_or(CatalogError::NoAlbum(id))
    }

    /// Apply an op; returns its inverse. On error the catalog is as it was, the revision included, and nothing is
    /// remembered of the op in what the latest ops touched. The one exception is a batch that fails and cannot be rolled
    /// back whole: it is [`CatalogError::PartlyApplied`], the catalog did change (the revision advances and anything may
    /// be taken to have changed), and the caller must record the op.
    pub fn apply(&mut self, op: Op) -> Result<Op> {
        if self.changes.seen != self.revision {
            // the revision was set from outside: what is remembered is of another past
            self.changes = Changes { loaded: self.revision, seen: self.revision, ..Default::default() };
        }
        let broad = self.changes.broad;
        let keyword_list = self.changes.keyword_list;
        let before = self.revision;
        let inv = match self.apply_inner(op) {
            Ok(inv) => inv,
            Err(cause) => {
                let made = self.revision.saturating_add(1);
                let left = std::mem::take(&mut self.changes.leftover);
                if left.is_empty() {
                    // (everything the failed op, or the rollback of a batch, noted was made for the revision it
                    // would have made: nothing earlier has that one. A note the cap already dropped stays
                    // dropped, which only says less than is known, as the cap does.)
                    while self.changes.touched.back().is_some_and(|(r, _, _)| *r == made) {
                        self.changes.touched.pop_back();
                    }
                    self.changes.broad = broad;
                    self.changes.keyword_list = keyword_list;
                    return Err(cause);
                }
                // (a batch the rollback of which failed changed something and says not what: it makes a revision, so
                // what is kept for the one before is dropped, and anything may have changed, as after an op of a
                // wider reach)
                self.changes.broad = made;
                self.revision = made;
                self.changes.seen = made;
                self.index.keywords_changed();
                return Err(CatalogError::PartlyApplied { cause: Box::new(cause), remaining: Box::new(Op::Batch { ops: left }) });
            }
        };
        self.revision += 1;
        self.changes.seen = self.revision;
        if self.aspects_since(before).is_none_or(|a| a.any_of(Aspects::KEYWORDS.with(Aspects::PRESENCE).with(Aspects::KEYWORD_LIST))) {
            self.index.keywords_changed();
        }
        Ok(inv)
    }

    /// [`Self::apply`] for a new edit (not an undo, a redo or the replay of a saved log, which bring
    /// back what was): refused when it would put a smart album on a loop, one that includes itself
    /// through the albums it tests. THE place that rule is kept, whichever command, importer or
    /// task makes the edit, alone or in a batch. A library that already holds a loop still opens,
    /// and an edit that puts no album on one it was not on goes through, also to an album on a loop.
    ///
    /// The check is made on what the edit would do to the albums, before it is done: a refused
    /// edit never touched the library, so there is nothing to take back.
    pub fn apply_new(&mut self, op: Op) -> Result<Op> {
        if let Some((id, name)) = self.would_put_on_a_loop(&op) {
            return Err(CatalogError::Invalid(format!(
                "smart album “{name}” (album {}) would include itself: its rules lead back to it through the albums they test",
                id.0
            )));
        }
        self.apply(op)
    }

    /// The album `op` would newly put on a loop, as its id and name: the album the op is about
    /// when that is one of them. `None` when it makes none (or changes no album's rules).
    fn would_put_on_a_loop(&self, op: &Op) -> Option<(AlbumId, String)> {
        if !changes_what_albums_test(op) {
            return None;
        }
        let mut graph = AlbumGraph::of(self.albums.values());
        let now = graph.on_a_loop();
        let mut edited = Vec::new();
        foresee(&mut graph, op, &mut edited);
        let then = graph.on_a_loop();
        let name_of = |id: AlbumId| self.albums.get(&id).map(|a| a.name.clone()).unwrap_or_default();
        let new_edited = edited.iter().find(|(id, _)| then.contains(id) && !now.contains(id));
        match new_edited {
            Some((id, name)) => Some((*id, name.map_or_else(|| name_of(*id), str::to_string))),
            // an album the edit is not about (it tests one that now leads back to it)
            None => then.difference(&now).next().map(|id| (*id, name_of(*id))),
        }
    }

    fn apply_inner(&mut self, op: Op) -> Result<Op> {
        // a photo that comes, goes, is deleted or restored, is imported from Local, changes copy ownership or gets other content can change
        // whether the photos with its content have the same content as another one (`index::content_key`), when
        // anything asks
        let photo = match &op {
            Op::AddPhoto { photo } => Some(photo.id),
            Op::RemovePhoto { id } | Op::SetDeleted { id, .. } | Op::SetLocal { id, .. } | Op::SetContent { id, .. } | Op::SetCopy { id, .. } => {
                Some(*id)
            }
            _ => None,
        }
        .filter(|_| self.follows_contents());
        let albums = matches!(op, Op::AddAlbum { .. } | Op::RemoveAlbum { .. } | Op::SetAlbumRules { .. });
        let before = photo.and_then(|id| self.content_of(id));
        let inv = self.apply_op(op)?;
        if let Some(id) = photo {
            let after = self.content_of(id);
            self.content_moved(id, before, after);
        }
        if albums {
            self.index.albums_changed();
        }
        Ok(inv)
    }

    fn apply_op(&mut self, op: Op) -> Result<Op> {
        // An op that changes one photo says which (`photo_mut`, and adding or removing it below). Most other kinds
        // can change what any photo matches or where it sorts: an album's photos or rules, a stack. The keyword
        // list changes only lists of keywords. Listed kind by kind, so a new one has to be put on one side.
        match &op {
            // (a photo that comes, goes, or changes what it is to the library counts for every tally; so do the
            // rare kinds whose reach nobody has to think about)
            Op::AddPhoto { photo } => {
                self.changes.now = Aspects::ALL;
                self.touch(photo.id);
            }
            Op::RemovePhoto { id } => {
                self.changes.now = Aspects::ALL;
                self.touch(*id);
            }
            Op::SetDeleted { .. }
            | Op::SetCopy { .. }
            | Op::SetLocal { .. }
            | Op::SetContent { .. }
            | Op::SetEmbeddedLens { .. }
            | Op::SetAsShotWb { .. }
            | Op::SetSourceWb { .. } => self.changes.now = Aspects::ALL,
            Op::SetRating { .. } => self.changes.now = Aspects::RATING,
            Op::SetFlag { .. } => self.changes.now = Aspects::FLAG,
            Op::SetLabel { .. } => self.changes.now = Aspects::LABEL,
            Op::SetMeta { id, meta } => {
                let was = self.photos.get(id).map(|p| &p.meta);
                let mut now = Aspects::META;
                if was.is_none_or(|m| m.keywords != meta.keywords) {
                    now = now.with(Aspects::KEYWORDS);
                }
                if was.is_none_or(|m| !m.same_gear(meta)) {
                    now = now.with(Aspects::GEAR);
                }
                self.changes.now = now;
            }
            Op::SetCountryCode { .. } => self.changes.now = Aspects::META,
            Op::SetCaptured { .. } => self.changes.now = Aspects::CAPTURED,
            Op::Relink { kind: Some(_), .. } => self.changes.now = Aspects::ALL,
            Op::SetFile { .. } | Op::Relink { .. } => self.changes.now = Aspects::FILE,
            Op::SetAnalysis { .. } => self.changes.now = Aspects::ANALYSIS,
            Op::SetLensChecked { .. } | Op::SetDngOrigin { .. } | Op::SetSidecarReadProfile { .. } | Op::SetHistoryExports { .. } => {
                self.changes.now = Aspects::NONE
            }
            Op::SetDevelop { .. } | Op::SetVersions { .. } | Op::SetHistory { .. } | Op::PushHistory { .. } | Op::SetHistoryCursor { .. } => {
                self.changes.now = Aspects::DEVELOP
            }
            // (its ops say for themselves, one by one)
            Op::Batch { .. } => {}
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
            | Op::SetFolderRecord { .. } => self.changes.broad = self.revision.saturating_add(1),
            // A change to synonyms also affects searches, checked below.
            Op::SetKeyword { .. } => self.changes.keyword_list = self.revision.saturating_add(1),
        }
        Ok(match op {
            Op::AddPhoto { mut photo } => {
                if self.photos.contains_key(&photo.id) {
                    return Err(CatalogError::Invalid(format!("photo {:?} exists", photo.id)));
                }
                photo.trim_history();
                let id = photo.id;
                self.next_photo = self.next_photo.max(id.0.saturating_add(1));
                shared::photo(&mut photo);
                self.index.file_changed(id, None, file_path(&photo.source));
                self.photos.insert(id, Arc::new(*photo));
                self.index.text_changed(id, self.photos.get(&id).map(|p| &**p));
                Op::RemovePhoto { id }
            }
            Op::RemovePhoto { id } => {
                let p = self.photos.remove(&id).ok_or(CatalogError::NoPhoto(id))?;
                self.index.file_changed(id, file_path(&p.source), None);
                self.index.text_changed(id, None);
                // album membership is restored by the batch the engine builds (see `delete_permanently`)
                Op::AddPhoto { photo: Box::new((*p).clone()) }
            }
            Op::SetRating { id, rating } => {
                if rating > 5 {
                    return Err(CatalogError::Invalid("rating must be 0..=5".into()));
                }
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.rating, rating);
                Op::SetRating { id, rating: old }
            }
            Op::SetFlag { id, flag } => {
                let p = self.photo_mut(id)?;
                Op::SetFlag { id, flag: std::mem::replace(&mut p.flag, flag) }
            }
            Op::SetLabel { id, label } => {
                let p = self.photo_mut(id)?;
                Op::SetLabel { id, label: std::mem::replace(&mut p.label, label) }
            }
            Op::SetDevelop { id, settings, label, edited } => {
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.develop, shared::settings(settings));
                let old_edit = std::mem::replace(&mut p.edited, edited);
                Op::SetDevelop { id, settings: old, label, edited: old_edit }
            }
            Op::SetMeta { id, meta } => {
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.meta, *meta);
                self.index.text_changed(id, self.photos.get(&id).map(|p| &**p));
                Op::SetMeta { id, meta: Box::new(old) }
            }
            Op::SetCountryCode { id, code } => {
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.meta.country_code, code);
                self.index.text_changed(id, self.photos.get(&id).map(|p| &**p));
                Op::SetCountryCode { id, code: old }
            }
            Op::SetDeleted { id, deleted, deleted_at } => {
                let p = self.photo_mut(id)?;
                // the inverse puts the old date back, so undo and redo keep the date of each deletion
                // an undated delete of a photo that is already deleted (an older build's record) keeps its date
                let new_at = if deleted && p.deleted && deleted_at.is_none() { p.deleted_at.clone() } else { deleted_at.filter(|_| deleted) };
                let was_at = std::mem::replace(&mut p.deleted_at, new_at);
                let dated = p.deleted_at.is_some();
                let was_deleted = std::mem::replace(&mut p.deleted, deleted);
                if was_deleted && was_at.is_none() && dated {
                    // a deleted photo with no date that was just dated: a single undated delete would keep the new
                    // date, so the inverse restores it first and then deletes it again without one
                    Op::Batch {
                        ops: vec![Op::SetDeleted { id, deleted: false, deleted_at: None }, Op::SetDeleted { id, deleted: true, deleted_at: None }],
                    }
                } else {
                    Op::SetDeleted { id, deleted: was_deleted, deleted_at: was_at }
                }
            }
            Op::SetLocal { id, local } => {
                let p = self.photo_mut(id)?;
                Op::SetLocal { id, local: std::mem::replace(&mut p.local, local) }
            }
            Op::SetVersions { id, mut versions } => {
                let p = self.photo_mut(id)?;
                shared::Anchor::new(p.develop.clone()).versions(&mut versions);
                Op::SetVersions { id, versions: std::mem::replace(&mut p.versions, versions) }
            }
            Op::SetHistory { id, mut history } => {
                let p = self.photo_mut(id)?;
                let own = shared::Anchor::new(p.develop.clone());
                history.iter_mut().for_each(|s| own.step(s));
                let old = std::mem::replace(&mut p.history, history);
                let old_cursor = p.history_cursor;
                p.trim_history();
                if p.history_cursor == old_cursor {
                    Op::SetHistory { id, history: old }
                } else {
                    Op::Batch { ops: vec![Op::SetHistory { id, history: old }, Op::SetHistoryCursor { id, cursor: old_cursor }] }
                }
            }
            Op::PushHistory { id, mut step } => {
                let p = self.photo_mut(id)?;
                // a batch naming one photo twice prepares both edits from the same empty History, so its second
                // Import step repeats the first one, and would hold a state the photo no longer had: skip it. That
                // happens right after the batch's first edit, so the cursor is at the newest step, and the photo has
                // moved on from the Import step unless the edit changed nothing, when the newest step holds it too.
                // Any other step is kept, such as an edit an older version let a caller label Import (unmarked),
                // replayed from its journal
                let repeats_import = step.start
                    && p.history_cursor.is_none()
                    && p.history.first().is_some_and(|first| first.start && *first.settings == *step.settings)
                    && (*p.develop != *step.settings || p.history.last().is_some_and(|last| *last.settings == *step.settings));
                if repeats_import {
                    return Ok(Op::SetHistory { id, history: p.history.clone() });
                }
                shared::Anchor::new(p.develop.clone()).step(&mut step);
                let old = p.history.clone();
                let old_cursor = p.history_cursor.take();
                // a new edit made from an earlier step drops the steps after it
                if let Some(c) = old_cursor {
                    p.history.truncate(c.saturating_add(1));
                }
                p.history.push(step);
                let drop = history_overflow(&p.history);
                p.history.drain(drop);
                if old_cursor.is_none() {
                    Op::SetHistory { id, history: old }
                } else {
                    Op::Batch { ops: vec![Op::SetHistory { id, history: old }, Op::SetHistoryCursor { id, cursor: old_cursor }] }
                }
            }
            Op::SetHistoryCursor { id, cursor } => {
                let p = self.photo_mut(id)?;
                Op::SetHistoryCursor { id, cursor: std::mem::replace(&mut p.history_cursor, cursor) }
            }
            Op::SetHistoryExports { id, mut serials } => {
                let p = self.photo_mut(id)?;
                serials.drain(..serials.len().saturating_sub(HISTORY_LIMIT));
                Op::SetHistoryExports { id, serials: std::mem::replace(&mut p.history_exports, serials) }
            }
            Op::SetCopy { id, copy_of, copy_name } => {
                let p = self.photo_mut(id)?;
                let old_of = std::mem::replace(&mut p.copy_of, copy_of);
                let old_name = std::mem::replace(&mut p.copy_name, copy_name);
                self.index.text_changed(id, self.photos.get(&id).map(|p| &**p));
                Op::SetCopy { id, copy_of: old_of, copy_name: old_name }
            }
            Op::AddAlbum { album } => {
                self.plans = PlansMemo::default();
                self.index.forget_loops();
                if self.albums.contains_key(&album.id) {
                    return Err(CatalogError::Invalid(format!("album {:?} exists", album.id)));
                }
                if let Some(parent) = album.parent
                    && !self.albums.get(&parent).is_some_and(|a| a.folder)
                {
                    return Err(CatalogError::Invalid("parent must be an existing folder".into()));
                }
                if let Some(rules) = &album.smart {
                    if album.folder || !album.photos.is_empty() {
                        return Err(CatalogError::Invalid("a smart album holds rules, not photos".into()));
                    }
                    self.validate_rules(rules)?;
                }
                let id = album.id;
                self.next_album = self.next_album.max(id.0.saturating_add(1));
                self.index.album_changed(id, Some(&album.photos));
                self.albums.insert(id, album);
                Op::RemoveAlbum { id }
            }
            Op::RemoveAlbum { id } => {
                self.plans = PlansMemo::default();
                self.index.forget_loops();
                if self.albums.values().any(|a| a.parent == Some(id)) {
                    return Err(CatalogError::Invalid("folder is not empty".into()));
                }
                let a = self.albums.remove(&id).ok_or(CatalogError::NoAlbum(id))?;
                self.index.album_changed(id, None);
                Op::AddAlbum { album: a }
            }
            Op::RenameAlbum { id, name } => {
                let a = self.album_mut(id)?;
                Op::RenameAlbum { id, name: std::mem::replace(&mut a.name, name) }
            }
            Op::MoveAlbum { id, parent } => {
                if let Some(p) = parent {
                    if p == id || !self.albums.get(&p).is_some_and(|a| a.folder) {
                        return Err(CatalogError::Invalid("parent must be another folder".into()));
                    }
                    // no cycles (bounded: a loop elsewhere in a damaged catalog must not hang this)
                    let mut cur = Some(p);
                    let mut steps = 0usize;
                    while let Some(c) = cur {
                        if c == id || steps > self.albums.len() {
                            return Err(CatalogError::Invalid("cannot move a folder into itself".into()));
                        }
                        cur = self.albums.get(&c).and_then(|a| a.parent);
                        steps += 1;
                    }
                }
                let a = self.album_mut(id)?;
                if a.parent == parent {
                    return Ok(Op::MoveAlbum { id, parent });
                }
                // its place belonged to the old neighbours: the undo gives it back with the folder
                let old_order = a.order.take();
                let old_parent = std::mem::replace(&mut a.parent, parent);
                self.plans = PlansMemo::default();
                self.index.forget_loops();
                match old_order {
                    Some(_) => Op::Batch { ops: vec![Op::MoveAlbum { id, parent: old_parent }, Op::SetAlbumOrder { id, order: old_order }] },
                    None => Op::MoveAlbum { id, parent: old_parent },
                }
            }
            Op::SetAlbumOrder { id, order } => {
                let a = self.album_mut(id)?;
                Op::SetAlbumOrder { id, order: std::mem::replace(&mut a.order, order) }
            }
            Op::SetAlbumPhotos { id, photos } => {
                // the field, not `album_mut`: the index is updated while the album is borrowed
                let a = self.albums.get_mut(&id).ok_or(CatalogError::NoAlbum(id))?;
                if (a.folder || a.smart.is_some()) && !photos.is_empty() {
                    return Err(CatalogError::Invalid(
                        if a.folder { "folders can't hold photos" } else { "smart albums update automatically" }.into(),
                    ));
                }
                // photos taken out leave the custom order: added again, they go at the end
                let kept: Vec<PhotoId> = {
                    let members: std::collections::HashSet<PhotoId> = photos.iter().copied().collect();
                    a.photo_order.iter().copied().filter(|p| members.contains(p)).collect()
                };
                let old_photos = std::mem::replace(&mut a.photos, photos);
                self.index.album_changed(id, Some(&a.photos));
                if kept.len() == a.photo_order.len() {
                    Op::SetAlbumPhotos { id, photos: old_photos }
                } else {
                    let old_order = std::mem::replace(&mut a.photo_order, kept);
                    Op::Batch { ops: vec![Op::SetAlbumPhotos { id, photos: old_photos }, Op::SetAlbumPhotoOrder { id, order: old_order }] }
                }
            }
            Op::SetAlbumPhotoOrder { id, order } => {
                let a = self.album_mut(id)?;
                if (a.folder || a.smart.is_some()) && !order.is_empty() {
                    return Err(CatalogError::Invalid("only regular albums have a custom order".into()));
                }
                let members: std::collections::HashSet<PhotoId> = a.photos.iter().copied().collect();
                let mut seen = std::collections::HashSet::new();
                let order: Vec<PhotoId> = order.into_iter().filter(|p| members.contains(p) && seen.insert(*p)).collect();
                Op::SetAlbumPhotoOrder { id, order: std::mem::replace(&mut a.photo_order, order) }
            }
            Op::SetAlbumCover { id, cover } => {
                let a = self.album_mut(id)?;
                Op::SetAlbumCover { id, cover: std::mem::replace(&mut a.cover, cover) }
            }
            Op::SetAlbumRules { id, rules } => {
                self.plans = PlansMemo::default();
                self.index.forget_loops();
                self.validate_rules(&rules)?;
                let a = self.album_mut(id)?;
                let Some(old) = a.smart.as_mut() else {
                    return Err(CatalogError::Invalid("not a smart album".into()));
                };
                Op::SetAlbumRules { id, rules: std::mem::replace(old, rules) }
            }
            Op::AddStack { stack } => {
                if self.stacks.contains_key(&stack.id) {
                    return Err(CatalogError::Invalid(format!("stack {:?} exists", stack.id)));
                }
                self.validate_stack(stack.id, &stack.photos)?;
                let id = stack.id;
                self.next_stack = self.next_stack.max(id.0.saturating_add(1));
                self.index.stack_changed(id, &[], &stack.photos);
                self.stacks.insert(id, stack);
                Op::RemoveStack { id }
            }
            Op::RemoveStack { id } => {
                let s = self.stacks.remove(&id).ok_or(CatalogError::NoStack(id))?;
                self.index.stack_changed(id, &s.photos, &[]);
                Op::AddStack { stack: s }
            }
            Op::SetStack { id, photos, collapsed } => {
                if !self.stacks.contains_key(&id) {
                    return Err(CatalogError::NoStack(id));
                }
                self.validate_stack(id, &photos)?;
                let s = self.stacks.get_mut(&id).ok_or(CatalogError::NoStack(id))?;
                let old_photos = std::mem::replace(&mut s.photos, photos);
                self.index.stack_changed(id, &old_photos, &s.photos);
                let old = Op::SetStack { id, photos: old_photos, collapsed: s.collapsed };
                s.collapsed = collapsed;
                old
            }
            Op::SetAnalysis { id, analysis } => {
                let p = self.photo_mut(id)?;
                Op::SetAnalysis { id, analysis: std::mem::replace(&mut p.analysis, analysis) }
            }
            Op::SetCaptured { id, captured } => {
                if let Some(c) = &captured
                    && stacks::iso_seconds(c).is_none()
                {
                    return Err(CatalogError::Invalid(format!("not a date: {c}")));
                }
                let p = self.photo_mut(id)?;
                Op::SetCaptured { id, captured: std::mem::replace(&mut p.captured, captured) }
            }
            Op::Relink { id, file_name, source, format, kind } => {
                if let Some(p) = self.photos.get(&id) {
                    self.index.file_changed(id, file_path(&p.source), file_path(&source));
                }
                let p = self.photo_mut(id)?;
                let old_name = std::mem::replace(&mut p.file_name, file_name);
                let old_format = format.map(|f| std::mem::replace(&mut p.format, f));
                let old_kind = kind.map(|k| std::mem::replace(&mut p.kind, k));
                let old =
                    Op::Relink { id, file_name: old_name, source: std::mem::replace(&mut p.source, source), format: old_format, kind: old_kind };
                self.index.text_changed(id, self.photos.get(&id).map(|p| &**p));
                old
            }
            Op::SetContent { id, width, height, file_size, content_hash, preview_only, preview_checked } => {
                let p = self.photo_mut(id)?;
                let previous_stamp = p.content_stamp().to_owned();
                p.sensor_promoted = preview_checked == SENSOR_PROMOTION_STAMP;
                p.preview_checked = if p.sensor_promoted { String::new() } else { preview_checked };
                Op::SetContent {
                    id,
                    width: std::mem::replace(&mut p.width, width),
                    height: std::mem::replace(&mut p.height, height),
                    file_size: std::mem::replace(&mut p.file_size, file_size),
                    content_hash: std::mem::replace(&mut p.content_hash, content_hash),
                    preview_only: std::mem::replace(&mut p.preview_only, preview_only),
                    preview_checked: previous_stamp,
                }
            }
            Op::SetEmbeddedLens { id, lens } => {
                let p = self.photo_mut(id)?;
                Op::SetEmbeddedLens { id, lens: std::mem::replace(&mut p.embedded_lens, lens) }
            }
            Op::SetDngOrigin { id, origin } => {
                let p = self.photo_mut(id)?;
                Op::SetDngOrigin { id, origin: std::mem::replace(&mut p.dng_origin, origin) }
            }
            Op::SetLensChecked { id, checked } => {
                let p = self.photo_mut(id)?;
                Op::SetLensChecked { id, checked: std::mem::replace(&mut p.lens_checked, checked) }
            }
            Op::SetSidecarReadProfile { id, profile } => {
                let p = self.photo_mut(id)?;
                Op::SetSidecarReadProfile { id, profile: std::mem::replace(&mut p.sidecar_read_profile, profile) }
            }
            Op::SetAsShotWb { id, wb } => {
                if wb.is_some_and(|(t, tint)| !(t.is_finite() && tint.is_finite())) {
                    return Err(CatalogError::Invalid("as-shot white balance is not a number".into()));
                }
                let p = self.photo_mut(id)?;
                Op::SetAsShotWb { id, wb: std::mem::replace(&mut p.as_shot_wb, wb) }
            }
            Op::SetSourceWb { id, wb, relative } => {
                if wb.is_some_and(|(t, tint)| !(t.is_finite() && tint.is_finite())) {
                    return Err(CatalogError::Invalid("as-shot white balance is not a number".into()));
                }
                let p = self.photo_mut(id)?;
                Op::SetSourceWb { id, wb: std::mem::replace(&mut p.as_shot_wb, wb), relative: std::mem::replace(&mut p.source_relative_wb, relative) }
            }
            Op::SetFile { id, file_name, source } => {
                if file_name.trim().is_empty() {
                    return Err(CatalogError::Invalid("empty file name".into()));
                }
                if let Some(p) = self.photos.get(&id) {
                    self.index.file_changed(id, file_path(&p.source), file_path(&source));
                }
                let p = self.photo_mut(id)?;
                let old_name = std::mem::replace(&mut p.file_name, file_name);
                let old = Op::SetFile { id, file_name: old_name, source: std::mem::replace(&mut p.source, source) };
                self.index.text_changed(id, self.photos.get(&id).map(|p| &**p));
                old
            }
            Op::SetLabelName { label, name } => {
                let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                let old = match name {
                    Some(n) => self.label_names.insert(label, n),
                    None => self.label_names.remove(&label),
                };
                Op::SetLabelName { label, name: old }
            }
            Op::SetKeyword { path, info } => {
                let path = keywords::clean(&path);
                if path.is_empty() {
                    return Err(CatalogError::Invalid("keyword names can't be empty".into()));
                }
                let key = path.to_lowercase();
                let before = self.keyword_list.get(&key).map(|k| k.info.synonyms.as_slice()).unwrap_or_default();
                let after = info.as_ref().map(|i| i.synonyms.as_slice()).unwrap_or_default();
                // A search or a smart album can now match different photos
                // without the op directly touching any one of them.
                if before != after {
                    self.changes.broad = self.revision.saturating_add(1);
                }
                let old = match info {
                    Some(info) => self.keyword_list.insert(key, keywords::ListedKeyword { path: path.clone(), info }),
                    None => self.keyword_list.remove(&key),
                };
                match old {
                    Some(old) => Op::SetKeyword { path: old.path, info: Some(old.info) },
                    None => Op::SetKeyword { path, info: None },
                }
            }
            Op::SetBrowsed { folder, at } => {
                let folder = crate::query::folder_key(&folder);
                let old = match at {
                    Some(t) => self.browsed.insert(folder.clone(), t),
                    None => self.browsed.remove(&folder),
                };
                Op::SetBrowsed { folder, at: old }
            }
            Op::SetFolderRecord { folder, record } => {
                let key = folders::record_key(&folder).ok_or_else(|| CatalogError::Invalid(format!("not a folder: {folder}")))?;
                let old = match record.filter(|r| !r.is_empty()) {
                    Some(r) => self.folder_records.insert(key.clone(), r),
                    None => self.folder_records.remove(&key),
                };
                Op::SetFolderRecord { folder: key, record: old }
            }
            Op::Batch { ops } => {
                let mut inverses = Vec::with_capacity(ops.len());
                for op in ops {
                    match self.apply_inner(op) {
                        Ok(inv) => inverses.push(inv),
                        Err(e) => {
                            // roll back what was applied: first what a batch inside this one could not take back
                            // (it was done last), then the inverses, newest first. A batch among them (the inverse
                            // of one that went through) goes op by op, in the order it lists them: as a whole it would
                            // stop at the first op that cannot go yet and be kept whole, to stop there again at the
                            // retry, while its later ops (the one that makes the first possible) never ran.
                            let mut todo = Vec::new();
                            let leftover = std::mem::take(&mut self.changes.leftover);
                            leftover.into_iter().chain(inverses.into_iter().rev()).for_each(|inv| unbatch(inv, &mut todo));
                            let mut left = Vec::new();
                            for inv in todo {
                                if self.apply_inner(inv.clone()).is_err() {
                                    left.push(inv);
                                }
                            }
                            self.changes.leftover = left;
                            return Err(e);
                        }
                    }
                }
                inverses.reverse();
                Op::Batch { ops: inverses }
            }
        })
    }

    /// The op that moves `id` to Recently Deleted at `now`. A photo already there keeps the date it
    /// has, or none.
    pub fn delete_op(&self, id: PhotoId, now: &str) -> Op {
        let deleted_at = match self.photos.get(&id) {
            Some(p) if p.deleted => p.deleted_at.clone(),
            _ => Some(now.to_string()),
        };
        Op::SetDeleted { id, deleted: true, deleted_at }
    }

    /// Ops that remove a photo permanently including album and stack memberships (one undoable
    /// batch). Its oldest surviving virtual copy becomes the original, and the remaining copies
    /// are repointed at it.
    pub fn delete_permanently_ops(&self, id: PhotoId) -> Op {
        let mut ops: Vec<Op> = self
            .albums
            .values()
            .filter(|a| a.photos.contains(&id))
            .map(|a| Op::SetAlbumPhotos { id: a.id, photos: a.photos.iter().copied().filter(|p| *p != id).collect() })
            .collect();
        ops.extend(self.remove_from_stacks_ops(&[id]));
        ops.extend(self.promote_copies_ops(&std::collections::HashSet::from([id])));
        ops.push(Op::RemovePhoto { id });
        Op::Batch { ops }
    }

    /// Check memberships before an irreversible file operation. Any subset of the
    /// selection may leave, so validating only the batch where every file went
    /// would miss an invalid folder whose last member failed to move.
    pub fn check_removal_memberships(&self, selected: &std::collections::HashSet<PhotoId>) -> Result<()> {
        for album in self.albums.values() {
            if (album.folder || album.smart.is_some()) && album.photos.iter().any(|id| selected.contains(id)) {
                return Err(CatalogError::Invalid(format!("album {} cannot hold explicit photo membership", album.id.0)));
            }
        }
        for stack in self.stacks.values() {
            if stack.photos.iter().any(|id| selected.contains(id)) {
                self.validate_stack(stack.id, &stack.photos)?;
            }
        }
        Ok(())
    }

    /// Ops that promote the oldest surviving virtual copy of each photo in `gone` to become the
    /// photo, and point the other surviving copies at it.
    fn promote_copies_ops(&self, gone: &std::collections::HashSet<PhotoId>) -> Vec<Op> {
        let orphaned = orphaned_copies(&self.photos, |id| gone.contains(&id) && self.photos.contains_key(&id));
        let mut ops = Vec::new();
        for copies in orphaned.into_values() {
            let Some(&first) = copies.first() else { continue };
            for (rank, &id) in copies.iter().enumerate() {
                let Some(orig_copy) = self.photos.get(&id) else { continue };
                let (copy_of, copy_name) = if rank == 0 { (None, None) } else { (Some(first), orig_copy.copy_name.clone()) };
                ops.push(Op::SetCopy { id, copy_of, copy_name });
            }
        }
        ops
    }

    /// [`Self::delete_permanently_ops`] for several photos at once. One op list built against the
    /// catalog as it is now: albums lose all of them in one write each, and stacks are shortened
    /// (or dissolved) once, however many of their photos go.
    pub fn delete_photos_permanently_ops(&self, ids: &[PhotoId]) -> Op {
        let gone: std::collections::HashSet<PhotoId> = ids.iter().copied().collect();
        let mut ops: Vec<Op> = self
            .albums
            .values()
            .filter(|a| a.photos.iter().any(|p| gone.contains(p)))
            .map(|a| Op::SetAlbumPhotos { id: a.id, photos: a.photos.iter().copied().filter(|p| !gone.contains(p)).collect() })
            .collect();
        ops.extend(self.remove_from_stacks_ops(ids));
        ops.extend(self.promote_copies_ops(&gone));
        ops.extend(gone.iter().map(|id| Op::RemovePhoto { id: *id }));
        Op::Batch { ops }
    }

    // ---- persistence

    /// Full snapshot as JSON.
    pub fn to_snapshot(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Load and repair a standalone JSON snapshot.
    pub fn from_snapshot(s: &str) -> Result<Catalog> {
        let mut c = Self::parse_snapshot(s)?;
        c.repair();
        Ok(c)
    }

    /// Load a plain JSON snapshot and its complete JSON-lines log, returning the catalog and
    /// the number of replayed operations. Copy ownership is repaired after the log has replayed.
    pub fn from_snapshot_and_log(snapshot: &str, log: &str) -> Result<(Catalog, usize)> {
        let mut c = Self::parse_snapshot(snapshot)?;
        c.repair_structural();
        let replayed = c.replay(log)?;
        Ok((c, replayed))
    }

    fn parse_snapshot(s: &str) -> Result<Catalog> {
        serde_json::from_str(s).map_err(|e| CatalogError::Corrupt(e.to_string()))
    }

    /// Make a catalog read from a snapshot hold together where a damaged or hand-edited file left
    /// it inconsistent, so nothing that relies on it can fail (code indexes stacks by the ids it
    /// finds in them, and walks folders up to the top): every photo, album and stack carries the
    /// id it is filed under; the id counters lie past every id in use; a stack keeps only photos
    /// in the catalog, once each, and goes when fewer than two are left; an album whose parent is
    /// missing, not a folder or inside itself moves to the top level; a photo keeps its newest
    /// [`HISTORY_LIMIT`] History steps; virtual copies whose original is missing are promoted and
    /// repointed. Returns what was changed (nothing, for a catalog this build wrote).
    pub fn repair(&mut self) -> Vec<String> {
        let mut changed = self.repair_structural();
        changed.extend(self.repair_orphaned_copies());
        changed
    }

    /// Structural snapshot repairs run before journal replay (leaving virtual-copy promotion for
    /// [`Self::repair_orphaned_copies`] after replay so replayed `AddPhoto` / legacy `RemovePhoto`
    /// records see the true surviving family).
    pub(crate) fn repair_structural(&mut self) -> Vec<String> {
        let mut changed = Vec::new();
        // Photos others hold are copied below (`Arc::make_mut`), which moves them in memory and strands the text kept
        // for their address ([`index::Indexes`]), and stacks and albums change outside `apply`: nothing derived is
        // kept across a repair, and the lookups are built again when asked.
        self.index = index::Indexes::default();
        // Segmentation grids shared by the snapshot this was read from (issue #2154): each
        // reference takes its grid's data, and the table is not kept — a live catalog always
        // stores the data inline, so masks render and serialize without the snapshot's table.
        // Resolving is the normal way a snapshot in this format reads (not reported); a
        // reference past the table is damage and is reported — that includes a reference into
        // an empty table, which is always dangling, so the table being empty does not skip it.
        let grids = std::mem::take(&mut self.grids);
        let mut dangling = 0usize;
        let mut done = ResolvedGrids::new();
        for p in self.photos.values_mut() {
            let photo = Arc::make_mut(p);
            for settings in photo.settings_holders_mut() {
                dangling = resolve_grids(settings, &grids, dangling, &mut done);
            }
        }
        if dangling > 0 {
            changed.push(format!("{dangling} segmentation grid reference(s) pointed past the shared table: cleared"));
        }
        for (id, p) in self.photos.iter_mut() {
            if p.id != *id {
                changed.push(format!("photo {} was filed as {}", p.id.0, id.0));
                Arc::make_mut(p).id = *id;
            }
            if p.history.len() > HISTORY_LIMIT {
                let n = Arc::make_mut(p).trim_history();
                changed.push(format!("photo {}: {n} History step(s) beyond the newest {HISTORY_LIMIT} dropped", id.0));
            }
        }
        for (id, a) in self.albums.iter_mut() {
            if a.id != *id {
                changed.push(format!("album {} was filed as {}", a.id.0, id.0));
                a.id = *id;
            }
        }
        let photos = &self.photos;
        self.stacks.retain(|id, st| {
            if st.id != *id {
                changed.push(format!("stack {} was filed as {}", st.id.0, id.0));
                st.id = *id;
            }
            let mut seen = std::collections::HashSet::new();
            let before = st.photos.len();
            st.photos.retain(|p| photos.contains_key(p) && seen.insert(*p));
            if st.photos.len() != before {
                changed.push(format!("stack {}: {} missing or repeated photo(s) left out", id.0, before - st.photos.len()));
            }
            let keep = st.photos.len() >= 2;
            if !keep {
                changed.push(format!("stack {} had fewer than two photos: removed", id.0));
            }
            keep
        });
        // a photo in two stacks stays in the first
        let mut stacked = std::collections::HashSet::new();
        self.stacks.retain(|id, st| {
            let before = st.photos.len();
            st.photos.retain(|p| stacked.insert(*p));
            if st.photos.len() != before {
                changed.push(format!("stack {}: {} photo(s) already in another stack left out", id.0, before - st.photos.len()));
            }
            st.photos.len() >= 2
        });
        let albums: Vec<AlbumId> = self.albums.keys().copied().collect();
        // Validate each parent link once (CWE-407), caching only chains that now reach a root.
        // A cached bad verdict is not enough: skipping its ancestors would leave their broken
        // links/cycle intact when a lower-id child was the first to walk into that chain.
        let mut valid: std::collections::HashSet<AlbumId> = std::collections::HashSet::new();
        for id in albums {
            let mut walked: Vec<AlbumId> = Vec::new();
            let broken = {
                let mut cur = id;
                let mut on: std::collections::HashSet<AlbumId> = std::collections::HashSet::new();
                loop {
                    if valid.contains(&cur) {
                        break None;
                    }
                    if !on.insert(cur) {
                        // Detach one actual cycle node, not the child that first reached it.
                        break self.albums.get(&cur).and_then(|a| a.parent).map(|parent| (cur, parent));
                    }
                    walked.push(cur);
                    let Some(parent) = self.albums.get(&cur).and_then(|a| a.parent) else { break None };
                    if !self.albums.get(&parent).is_some_and(|a| a.folder) {
                        break Some((cur, parent));
                    }
                    cur = parent;
                }
            };
            if let Some((id, p)) = broken
                && let Some(a) = self.albums.get_mut(&id)
            {
                changed.push(format!("album {}: its folder {} is missing, not a folder or inside it: moved to the top level", id.0, p.0));
                a.parent = None;
            }
            // Only visited nodes are cached, after every one can reach the repaired root or a
            // previously validated chain. Unvisited ancestors never inherit a guessed verdict.
            valid.extend(walked);
        }
        let past = |last: Option<u64>| last.map_or(1, |v| v.saturating_add(1));
        let (photo, album, stack) =
            (past(self.photos.last_id().map(|k| k.0)), past(self.albums.keys().last().map(|k| k.0)), past(self.stacks.keys().last().map(|k| k.0)));
        if self.next_photo < photo || self.next_album < album || self.next_stack < stack {
            changed.push("id counters behind the ids in use: moved past them".into());
            self.next_photo = self.next_photo.max(photo);
            self.next_album = self.next_album.max(album);
            self.next_stack = self.next_stack.max(stack);
        }
        if !changed.is_empty() {
            // stacks and albums changed outside `apply`: what was worked out from the albums is made again (the guard of
            // [`Self::keeps_written_order`] too)
            self.plans = PlansMemo::default();
            self.index.forget_loops();
        }
        changed
    }

    /// Whether any virtual copy points at a missing original (without mutating the catalog).
    pub(crate) fn has_orphaned_copies(&self) -> bool {
        self.photos.values().any(|p| p.copy_of.is_some_and(|orig| !self.photos.contains_key(&orig)))
    }

    /// Promote the oldest surviving virtual copy of any photo missing from the catalog, and
    /// point the remaining copies at it.
    /// Called after journal replay in [`Journal::open`] so replayed `AddPhoto` / legacy
    /// `RemovePhoto` records see the true surviving family (#6868).
    pub(crate) fn repair_orphaned_copies(&mut self) -> Vec<String> {
        self.repair_orphaned_copies_recording(|_, _| {})
    }

    fn repair_orphaned_copies_recording(&mut self, mut promoted: impl FnMut(PhotoId, PhotoId)) -> Vec<String> {
        let mut changed = Vec::new();
        let orphaned = orphaned_copies(&self.photos, |id| !self.photos.contains_key(&id));
        if !orphaned.is_empty() {
            self.index = index::Indexes::default();
            self.revision = self.revision.saturating_add(1);
            self.changes = Changes { loaded: self.revision, seen: self.revision, ..Default::default() };
        }
        for (orig, copies) in orphaned {
            let Some(&first) = copies.first() else { continue };
            promoted(orig, first);
            if let Some(p) = self.photos.get_mut(&first) {
                let photo = Arc::make_mut(p);
                photo.copy_of = None;
                photo.copy_name = None;
            }
            for id in copies.iter().skip(1) {
                if let Some(p) = self.photos.get_mut(id) {
                    Arc::make_mut(p).copy_of = Some(first);
                }
            }
            if copies.len() == 1 {
                changed.push(format!("virtual copy {} pointed to missing photo {}: promoted", first.0, orig.0));
            } else {
                changed.push(format!(
                    "{} virtual copies pointed to missing photo {}: promoted {} and repointed the rest",
                    copies.len(),
                    orig.0,
                    first.0
                ));
            }
        }
        changed
    }

    /// Replay a complete op log (JSON lines) on top of `self`, then repair orphaned copies.
    /// A torn final line is ignored. Use [`Self::from_snapshot_and_log`] when loading a snapshot
    /// so the snapshot's copy relationships also survive until replay is complete.
    pub fn replay(&mut self, log: &str) -> Result<usize> {
        let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut n = 0;
        for (i, line) in lines.iter().enumerate() {
            match serde_json::from_str::<Op>(line) {
                Ok(op) => {
                    self.replay_op(op)?;
                    n += 1;
                }
                Err(e) if i + 1 == lines.len() => {
                    let _ = e;
                    break;
                }
                Err(e) => return Err(CatalogError::Corrupt(format!("log line {}: {e}", i + 1))),
            }
        }
        self.repair_orphaned_copies();
        Ok(n)
    }

    /// Apply one op of a saved log: the one place that says which failures of a logged op are the log being replayed, not
    /// damage (`Journal::open` and [`Self::replay`] both go through it). A batch that was only partly taken back when it
    /// was applied is logged as it was ([`CatalogError::PartlyApplied`]) and fails the same way again, leaving the same
    /// changes, so replaying it counts as done; any other error is the caller's to handle.
    pub(crate) fn replay_op(&mut self, op: Op) -> Result<()> {
        match self.apply(op) {
            Ok(_) | Err(CatalogError::PartlyApplied { .. }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub fn op_to_log_line(op: &Op) -> String {
        let mut s = serde_json::to_string(op).unwrap_or_default();
        s.push('\n');
        s
    }
}

/// Surviving virtual copies whose `copy_of` target satisfies `is_missing`, grouped by that target
/// and sorted oldest-first by `PhotoId`.
fn orphaned_copies(photos: &photo_map::PhotoMap, is_missing: impl Fn(PhotoId) -> bool) -> BTreeMap<PhotoId, Vec<PhotoId>> {
    let mut by_orig: BTreeMap<PhotoId, Vec<PhotoId>> = BTreeMap::new();
    for p in photos.values() {
        if let Some(orig) = p.copy_of
            && is_missing(orig)
            && !is_missing(p.id)
        {
            by_orig.entry(orig).or_default().push(p.id);
        }
    }
    for copies in by_orig.values_mut() {
        copies.sort_unstable();
    }
    by_orig
}

/// Whether `op` changes which albums a smart album tests: it adds, removes or moves an album, or
/// changes rules (alone or in a batch).
fn changes_what_albums_test(op: &Op) -> bool {
    // listed kind by kind (as in `apply_inner`), so a new kind has to be put on one side
    match op {
        Op::AddAlbum { .. } | Op::RemoveAlbum { .. } | Op::MoveAlbum { .. } | Op::SetAlbumRules { .. } => true,
        Op::Batch { ops } => ops.iter().any(changes_what_albums_test),
        Op::AddPhoto { .. }
        | Op::RemovePhoto { .. }
        | Op::SetDeleted { .. }
        | Op::SetLocal { .. }
        | Op::SetContent { .. }
        | Op::SetEmbeddedLens { .. }
        | Op::SetLensChecked { .. }
        | Op::SetDngOrigin { .. }
        | Op::SetSidecarReadProfile { .. }
        | Op::SetAsShotWb { .. }
        | Op::SetSourceWb { .. }
        | Op::SetRating { .. }
        | Op::SetFlag { .. }
        | Op::SetLabel { .. }
        | Op::SetMeta { .. }
        | Op::SetCountryCode { .. }
        | Op::SetCaptured { .. }
        | Op::SetFile { .. }
        | Op::Relink { .. }
        | Op::SetAnalysis { .. }
        | Op::SetDevelop { .. }
        | Op::SetVersions { .. }
        | Op::SetHistory { .. }
        | Op::PushHistory { .. }
        | Op::SetHistoryCursor { .. }
        | Op::SetHistoryExports { .. }
        | Op::SetCopy { .. }
        | Op::RenameAlbum { .. }
        | Op::SetAlbumOrder { .. }
        | Op::SetAlbumPhotos { .. }
        | Op::SetAlbumPhotoOrder { .. }
        | Op::SetAlbumCover { .. }
        | Op::AddStack { .. }
        | Op::RemoveStack { .. }
        | Op::SetStack { .. }
        | Op::SetLabelName { .. }
        | Op::SetBrowsed { .. }
        | Op::SetKeyword { .. }
        | Op::SetFolderRecord { .. } => false,
    }
}

/// What `op` would do to `graph`, as far as loops go (which album tests which), without the
/// checks `apply` makes: an op it would refuse is refused there. `edited` gets the albums the op
/// is about, with their name when the op brings it.
fn foresee<'a>(graph: &mut AlbumGraph, op: &'a Op, edited: &mut Vec<(AlbumId, Option<&'a str>)>) {
    match op {
        Op::AddAlbum { album } => {
            // an id that is taken stays as it is: `apply` refuses the add
            if let std::collections::hash_map::Entry::Vacant(slot) = graph.albums.entry(album.id) {
                slot.insert(AlbumEdges::from(album));
                edited.push((album.id, Some(album.name.as_str())));
            }
        }
        Op::RemoveAlbum { id } => {
            graph.albums.remove(id);
        }
        Op::MoveAlbum { id, parent } => {
            if let Some(album) = graph.albums.get_mut(id) {
                album.parent = *parent;
                edited.push((*id, None));
            }
        }
        Op::SetAlbumRules { id, rules } => {
            // only a smart album has rules: `apply` refuses them for another
            if let Some(tested) = graph.albums.get_mut(id).and_then(|a| a.tested.as_mut()) {
                *tested = rules.albums_tested();
                edited.push((*id, None));
            }
        }
        Op::Batch { ops } => ops.iter().for_each(|op| foresee(graph, op, edited)),
        _ => {}
    }
}

/// The albums a smart album tests and the folders that contain them, for loop checks.
struct AlbumGraph {
    albums: std::collections::HashMap<AlbumId, AlbumEdges>,
}

struct AlbumEdges {
    parent: Option<AlbumId>,
    folder: bool,
    tested: Option<Vec<AlbumId>>,
}

impl From<&Album> for AlbumEdges {
    fn from(album: &Album) -> Self {
        let tested = if album.folder { None } else { album.smart.as_deref().map(Filter::albums_tested) };
        Self { parent: album.parent, folder: album.folder, tested }
    }
}

impl AlbumGraph {
    fn of<'a>(albums: impl Iterator<Item = &'a Album>) -> AlbumGraph {
        AlbumGraph { albums: albums.map(|a| (a.id, AlbumEdges::from(a))).collect() }
    }

    fn children_by_parent(&self) -> std::collections::HashMap<AlbumId, Vec<AlbumId>> {
        let mut children = std::collections::HashMap::<AlbumId, Vec<AlbumId>>::new();
        for (&id, album) in &self.albums {
            if let Some(parent) = album.parent {
                children.entry(parent).or_default().push(id);
            }
        }
        children
    }

    /// The smart albums that lead back to themselves: those in a ring of albums leading to one
    /// another (a strongly connected part of more than one album), or testing themselves. One
    /// walk over the albums (Tarjan's, with its own stack rather than recursion: a chain of
    /// thousands of albums must not overflow the call stack).
    fn on_a_loop(&self) -> std::collections::BTreeSet<AlbumId> {
        // A folder shows its children. Each folder needs only its immediate children in the graph.
        let children = self.children_by_parent();
        // Only nodes with outgoing edges can be on a ring.
        let testing: Vec<(AlbumId, &[AlbumId])> = self
            .albums
            .iter()
            .filter_map(|(&id, album)| {
                let tested = if album.folder { children.get(&id).map(Vec::as_slice) } else { album.tested.as_deref() };
                tested.filter(|t| !t.is_empty()).map(|t| (id, t))
            })
            .collect();
        let number: std::collections::HashMap<AlbumId, usize> = testing.iter().enumerate().map(|(i, (id, _))| (*id, i)).collect();
        let leads: Vec<Vec<usize>> = testing.iter().map(|(_, t)| t.iter().filter_map(|to| number.get(to).copied()).collect()).collect();
        const UNSEEN: usize = usize::MAX;
        let n = testing.len();
        // when each was first reached, the earliest still-open album it leads back to, the open
        // ones in the order reached, and whether each ended up on a ring
        let (mut reached, mut back) = (vec![UNSEEN; n], vec![0usize; n]);
        let (mut open, mut is_open, mut ringed) = (Vec::new(), vec![false; n], vec![false; n]);
        let mut clock = 0usize;
        for root in 0..n {
            if reached[root] != UNSEEN {
                continue;
            }
            // (album, how many of its leads were followed)
            let mut walk: Vec<(usize, usize)> = vec![(root, 0)];
            while let Some(&(v, followed)) = walk.last() {
                if followed == 0 && reached[v] == UNSEEN {
                    reached[v] = clock;
                    back[v] = clock;
                    clock += 1;
                    open.push(v);
                    is_open[v] = true;
                }
                if let Some(&w) = leads[v].get(followed) {
                    if let Some(top) = walk.last_mut() {
                        top.1 += 1;
                    }
                    if reached[w] == UNSEEN {
                        walk.push((w, 0));
                    } else if is_open[w] {
                        back[v] = back[v].min(reached[w]);
                    }
                    continue;
                }
                // every lead of `v` followed: it closes, and with it the ring it is the first of
                walk.pop();
                if let Some(&(parent, _)) = walk.last() {
                    back[parent] = back[parent].min(back[v]);
                }
                if back[v] == reached[v] {
                    let mut ring = Vec::new();
                    while let Some(w) = open.pop() {
                        is_open[w] = false;
                        ring.push(w);
                        if w == v {
                            break;
                        }
                    }
                    if ring.len() > 1 || leads[v].contains(&v) {
                        ring.into_iter().for_each(|w| ringed[w] = true);
                    }
                }
            }
        }
        testing
            .iter()
            .zip(&ringed)
            .filter(|((id, _), ringed)| **ringed && self.albums.get(id).is_some_and(|album| !album.folder))
            .map(|((id, _), _)| *id)
            .collect()
    }
}

/// How siblings are listed: the ones with a place of their own by it, whether folder or album (a
/// folder can be put after albums by hand); then the others, folders first, by name. The id
/// settles any tie.
fn album_order_key(a: &Album) -> (bool, u32, bool, String, AlbumId) {
    (a.order.is_none(), a.order.unwrap_or(0), !a.folder, a.name.to_lowercase(), a.id)
}

/// The photos a folder of albums shows: what the albums inside it list, and the smart albums
/// inside it, whose rules are asked per photo.
#[derive(Default)]
struct FolderPhotos {
    listed: std::collections::HashSet<PhotoId>,
    smart: Vec<AlbumId>,
}

impl FolderPhotos {
    fn holds(&self, cat: &Catalog, p: &Photo) -> bool {
        self.listed.contains(&p.id) || self.smart.iter().any(|s| cat.album_contains(*s, p))
    }
}

#[cfg(test)]
thread_local! {
    /// How many times a folder's photos were gathered on this thread (tests count passes, not time).
    static FOLDER_GATHERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// The folders asked about during a pass over the library ([`gathering`]), by catalog (where
    /// it is, which holds for the pass: it is borrowed throughout) and id: `None` outside one.
    static GATHERED: std::cell::RefCell<Option<std::collections::HashMap<(usize, AlbumId), std::rc::Rc<FolderPhotos>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `pass`, a question put to many photos of one catalog: each folder of albums it asks about
/// (the one shown, or one a smart album is limited to) has its photos gathered once, not looked
/// up album by album for every photo. Forgotten when the outermost pass ends, however it ends.
pub(crate) fn gathering<T>(pass: impl FnOnce() -> T) -> T {
    struct Forget(bool);
    impl Drop for Forget {
        fn drop(&mut self) {
            if self.0 {
                GATHERED.with_borrow_mut(|g| *g = None);
            }
        }
    }
    let outermost = GATHERED.with_borrow_mut(|g| g.is_none().then(|| *g = Some(Default::default())).is_some());
    let _forget = Forget(outermost);
    pass()
}

/// Folder `id` of `cat`'s photos during a pass ([`gathering`]), made by `gather` the first time;
/// `None` outside one.
fn gathered(cat: &Catalog, id: AlbumId, gather: impl FnOnce() -> FolderPhotos) -> Option<std::rc::Rc<FolderPhotos>> {
    let key = (std::ptr::from_ref(cat) as usize, id);
    if let Some(known) = GATHERED.with_borrow(|g| g.as_ref().map(|folders| folders.get(&key).cloned()))? {
        return Some(known);
    }
    // gathered with nothing borrowed, then kept
    let folder = std::rc::Rc::new(gather());
    GATHERED.with_borrow_mut(|g| g.as_mut().map(|folders| folders.insert(key, folder.clone())));
    Some(folder)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_album_folder_photos;
#[cfg(test)]
mod tests_album_loops;
#[cfg(test)]
mod tests_album_order;
#[cfg(test)]
mod tests_background;
#[cfg(test)]
mod tests_custom_order;
#[cfg(test)]
mod tests_folder_index;
#[cfg(test)]
mod tests_folder_records;
#[cfg(test)]
mod tests_folders;
#[cfg(test)]
mod tests_format_version;
#[cfg(test)]
mod tests_grids;
#[cfg(test)]
mod tests_index;
#[cfg(test)]
mod tests_journal;
#[cfg(test)]
mod tests_local;
#[cfg(test)]
mod tests_lock;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests_log_thread;
#[cfg(test)]
mod tests_looping_albums;
#[cfg(test)]
mod tests_opened_folder;
#[cfg(test)]
mod tests_policy;
#[cfg(test)]
mod tests_repair;
#[cfg(test)]
mod tests_rule_order;
#[cfg(test)]
mod tests_scale;
#[cfg(test)]
mod tests_search_text;
#[cfg(test)]
mod tests_segments;
#[cfg(test)]
mod tests_shared;
#[cfg(test)]
mod tests_stored;
#[cfg(test)]
mod tests_stored_settings;
#[cfg(test)]
mod tests_tally;
#[cfg(test)]
mod tests_torn_append;
