//! Crash-safe catalog persistence: an append-only op log plus periodic snapshots.
//!
//! Files (in a [`Store`]):
//! - `catalog.snap` — `{"format":"lightcraft-catalog","version":V,"seq":N,"defaults":{…},"catalog":{…}}`, the
//!   state after op `N` in catalog format `V` ([`VERSION`]); replaced atomically (temp + fsync +
//!   rename).
//! - `catalog.log` — JSON lines, one per op applied after the snapshot:
//!   `{"seq":N,"crc":C,"op":{…}}` where `C` is the CRC-32 of the op's JSON text. Appends are
//!   fsynced before [`Journal::append`] returns, except natively: [`crate::FsStore`] hands them to
//!   a thread of its own that writes and syncs them in order right after (so a flag never waits
//!   for the drive), holds and retries whatever fails ([`Journal::unwritten`]) and refuses later
//!   appends meanwhile, so the log never has a gap and nothing handed over is dropped.
//!
//! Loading = snapshot + replay of the records with `seq > snapshot seq`. Recovery rules:
//! - a **torn final record** (crash mid-append: truncated line or bad CRC at the end) is dropped
//!   and the file is cut back to the last good record, so later appends start on a clean line;
//! - a **failed append** (disk full, a dropped network share) may leave part of its batch in the
//!   file: [`Journal::append`] cuts the log back to the last whole record before returning the
//!   error (or, if that fails too, before the next append), so the retry — the same ops with the
//!   same `seq`s — starts on a clean line. Logs written by builds without that cut-back hold the
//!   fragment glued to the first retried record on one line; the loader recognises the whole,
//!   CRC-valid record at the end of such a line and skips only the fragment. (An append the log's
//!   thread refuses after an earlier failure took none of its bytes: nothing is cut, and the
//!   caller doesn't wait for the drive.)
//! - records already covered by the snapshot (crash between writing the snapshot and resetting
//!   the log) are skipped;
//! - a bad record **followed by good ones** is real damage: replay stops there, the log is kept
//!   as `catalog.log.damaged-<seq>` (`catalog.log.damaged-<seq>-2`, `-3`, … when another log's
//!   copy is already there: one is never replaced), and a fresh snapshot is written so the library
//!   stays usable.
//!
//! Segmentation grids are shared within a snapshot (issue #2154): each distinct grid is written
//! once into `Catalog.grids` and the masks of the photo's develop settings, versions, history
//! steps and import look refer to it by index, so an unchanged mask no longer repeats with every
//! history step. The table lives only in the snapshot file; log records keep the full grids
//! inline.
//!
//! **Background compaction** ([`Journal::snapshot_in_background`], when the store offers a
//! [`Store::background_writer`]): a worker thread writes the snapshot of a copy of the catalog at
//! op `N` while appends go on (durably, as always) to the same log. Once the snapshot is durable,
//! [`Journal::poll`] atomically replaces the log with the records appended since the snapshot
//! started (`seq > N`, kept in memory). Every crash point is covered by the rules above:
//! - before the rename of `catalog.snap`: the old snapshot + the whole log (nothing was removed);
//! - between the rename and the log rewrite: the new snapshot + the whole log, whose records
//!   `<= N` are skipped as stale;
//! - after the log rewrite: the new snapshot + exactly the records `> N`.
//!
//! **When to compact** ([`SnapshotPolicy`]): a snapshot rewrites the whole catalog, so it is due
//! when the log has grown to a share of the snapshot's size, not after a fixed number of changes.
//! Writing then stays proportional to what changed: an import rewrites a few times the final
//! snapshot in all, where compacting every 2000 records rewrote it once per 2000 photos. (That
//! holds up to a snapshot of four times [`SnapshotPolicy::log_cap_bytes`], 1 GB; beyond it the log
//! reaches the cap first, and the snapshot is rewritten once per 256 MB of log.)
//! Over a store whose append rewrites the whole file ([`Store::appends_in_place`] false: the
//! browser's) the journal compacts by the log's length alone ([`SnapshotPolicy::whole_file_appends`]).
//!
//! Closing a library compacts its log too, unless the snapshot is large and the log still short
//! ([`Journal::wants_snapshot_on_close`]): quitting after a few changes doesn't rewrite a large
//! catalog, and after a quit a log is never left long.
//!
//! At most one snapshot is in flight; a synchronous [`Journal::snapshot`] and dropping the journal
//! first wait for it, so an older snapshot can never replace a newer one. Compaction with a deferred
//! copy repair is synchronous so the next edit sees the same copy ownership as the saved catalog.
//!
//! # Format versions
//!
//! The snapshot's `version` is the catalog format, and it covers the log beside it: the log has
//! no header of its own, and is appended to under a snapshot of this build's format. Records
//! there are compact: they leave out unset fields and default develop settings ([`crate::stored`],
//! format 39). A library left in an older format, or whose header lacks a setting this build has,
//! gets whole records until a snapshot is written. (Except
//! for a library left in an older format because its files could not be kept or its upgrade
//! written: it goes on as it is, and its log gets this build's ops until a snapshot upgrades it,
//! except that a snapshot must upgrade it before appending what its readers cannot replay:
//! source facts before v18, measured lens shading before v20, missing-metadata smart album
//! filters before v21, film fields (film notes, film rules and film search tokens) before v25,
//! DNG origins before v27, Fujifilm recipes before v28, JPEG-only filters before v29, enabled
//! infrared settings before v30, sensor promotion history before v31, country codes before v32,
//! mask effects (Grain, section eyes, Point Color) before v33, mask Curves before v38, mask grading before v42,
//! mask Color Mixer adjustments before v43, Whole Photo masks before v46 and ignored faces before v47.
//! A deletion's date (v36) does not wait: an older build replays the deletion and drops only the date,
//! and a tag it refused would lock it out of the log after one deletion. Nor does History control provenance and
//! export boundaries (v40): it is left out of the entries appended meanwhile
//! ([`Journal::omit_deferred_history_provenance`]), and the live catalog keeps it for the snapshot.)
//!
//! Every format, what it adds and which build wrote it first is one row of [`FORMATS`]: the
//! newest row that is in this build ([`Format::here`]) is [`VERSION`], what this build writes.
//!
//! Rules:
//! - **Add a row to [`FORMATS`]** in the change that adds an [`Op`] variant or a serialized field
//!   to the catalog, a photo, an album, a stack or develop settings that an older build would
//!   misread or silently drop. New fields must deserialize from older data (`#[serde(default)]`),
//!   so newer builds keep reading every older format. The row says whether it adds an op
//!   ([`NEW_OP`]), which its description must then name, or only fields ([`FIELDS`]); the
//!   description of those is free to name an op too (a field an op carries).
//! - **A number means one format, and is final only on `main`.** Two changes written at the same
//!   time both take the next number; the one that lands second takes the number after it (and
//!   renames its fixture). A number that is spoken for but not in this build yet can have its
//!   row all the same ([`Format::here`] set to `false`), so nothing else takes it.
//! - **Each new format needs a fixture** (`fixtures/v<N>-catalog.*`, `tests_format_version`): a
//!   small library in that format, written by `tests_stored::write_this_formats_fixture`, which
//!   every later build must open as it was. Formats 6 and 7 have the files that build wrote; those
//!   of 8 and 9 are format 7's library under their own number plus a record of what the format
//!   added (the History cursor; the preview-only recheck stamp) added by hand in that build's
//!   form; formats 10 to 35 have none.
//! - **Opening an older format upgrades it**: right after loading, [`Journal::open`] writes a
//!   snapshot in this build's format (also for a new library), before anything is appended — so a
//!   library is never a mix, and older builds refuse it from then on instead of reading part of it.
//!   (Except where the upgrade can't be written or its files can't be kept: see the next rule.)
//!   [`LoadReport::upgraded_from`] says when the upgrade happened at open.
//! - **A snapshot states what its records' missing develop settings read as** (`"defaults"`, see
//!   [`crate::stored`]): the defaults of the build that wrote it, which cover the log beside it.
//!   Written from format 34 on: older builds refuse such a library by its version, and the files
//!   it was are kept (see the upgrade rules above). An older snapshot states none, and is read over
//!   this build's. A build whose defaults differ reads the library over the library's own, and
//!   rewrites it with its own before anything is appended ([`LoadReport::other_defaults`]). One
//!   with a setting the library doesn't state restates them too ([`LoadReport::defaults_added`]),
//!   but if that can't be written the library opens and its records stay whole until it can.
//! - **An upgrade keeps what it replaces**: older builds can't read the upgraded library, so the
//!   files it was are first kept beside it as `catalog.snap.v<format>-<seq>` and
//!   `catalog.log.v<format>-<seq>` (`seq`: the last change they hold), byte for byte
//!   ([`LoadReport::kept`]; a damaged log is kept under its own name instead, as it always was).
//!   A file already there under one of the names above is never replaced or removed (a library
//!   restored from an older backup can reach the same format and change as a set kept before):
//!   other bytes make both names end `-2` (then `-3`, … up to 100 sets, then the upgrade is
//!   refused), the same bytes are the copy already. Put back under
//!   their own names, they are the catalog as the older build left it. The copies do not include
//!   preferences such as filter presets (see `docs/catalog-persistence.md`). What a later snapshot
//!   keeps is the library as it was at open: a torn tail already cut, and what a session of this
//!   build appended while it stayed in its old format, which an older build may refuse.
//!   If an ordinary upgrade at open fails and the library is still in its old format on disk,
//!   LightCraft removes only the copies that attempt wrote. Once the upgrade is written, the
//!   copies stay even if a later step fails.
//!   During repair, if there is a kept snapshot, the two copy names are recorded in
//!   `<kept snapshot>.with-<damaged log>.txt` before replacing the active snapshot. Both copies
//!   stay even if the upgrade fails.
//!   Nothing removes them afterwards: they are the user's to delete. (Not where the store says
//!   there is no going back, [`Store::keeps_replaced_formats`].) A library left in its old format
//!   at open (its files couldn't be kept, or the upgrade couldn't be written) is upgraded by a
//!   later snapshot (compaction, or closing), which first keeps the files as they were at open
//!   (the snapshot, and the log up to where it ended then) and is not written when it can't. Those
//!   files stay even if that snapshot then fails and the library is still in its old format.
//!   Until the new snapshot is written, ops carrying a denoiser pin use a journal tag older
//!   builds refuse (while the library is below the format that records denoiser choices), and an
//!   album with a Custom Order (`Op::AddAlbum`, alone or in a batch) uses a tag that every build
//!   before format 26 refuses. Develop settings with a Lens Blur bokeh shape other than Circle (in a
//!   photo, its versions, history or import look, alone or in a batch) use a tag that every build before
//!   format 35 refuses. A folder record saying the folder was made through LightCraft
//!   (`Op::SetFolderRecord`, alone or in a batch) uses a tag that every build before format 41 refuses.
//!   Keep using these tags during deferred upgrades from formats 26, 35 and 41: earlier Face Ignore
//!   builds shared those stamps without Custom Order, bokeh shapes and made folders, respectively.
//!   Empty or packed sidecar records likewise use a tag that every build before format 45 refuses, so it
//!   cannot mistake them for a profile ID. An op that holds more than one of these takes the tag of the
//!   newest format among them.
//!   If an older snapshot or a replayed log record already carries enabled infrared settings,
//!   sensor promotion history, mask effects, mask Curves, mask Color Mixer adjustments or Whole Photo masks, the upgrade must succeed before
//!   the library opens. The same holds when the snapshot states other develop defaults than this build's.
//! - **A newer format is refused, untouched**: a snapshot whose `version` is above [`VERSION`],
//!   or a log record whose CRC matches (so it is exactly what was written) but whose op doesn't
//!   parse, fails [`Journal::open`] with [`CatalogError::Newer`] before any file is modified — it
//!   is never mistaken for a torn tail or damage. (Builds up to v0.2.0 refuse a v2 snapshot with
//!   "unsupported format".)
//! - **An unknown layout is refused, untouched** (#3962): a snapshot at a readable version with a
//!   top-level key other than `format`, `version`, `seq`, `defaults` and `catalog`, or a `segments` folder
//!   next to it, fails [`Journal::open`] with [`CatalogError::Newer`] the same way — the photos may
//!   live where this version doesn't look, and the upgrade rewrite would save an empty catalog.
//!   The `segments` folder is refused with no `catalog.snap` at all too (with or without a log):
//!   a new, empty snapshot would otherwise be written beside it. A store that can't tell whether
//!   the folder is there fails the open with that error instead of guessing.

use std::collections::BTreeMap;

use crate::store::Store;
use crate::{Catalog, CatalogError, Op, PhotoId, Result, SENSOR_PROMOTION_STAMP};

pub const SNAPSHOT: &str = "catalog.snap";
pub const LOG: &str = "catalog.log";
const FORMAT: &str = "lightcraft-catalog";

/// One catalog format: a number in `catalog.snap` that says how the library beside it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub version: u32,
    /// What it came with.
    pub written_by: &'static str,
    /// What it adds to the format before it.
    pub adds: &'static str,
    /// It adds an [`Op`] variant ([`NEW_OP`]), not only fields ([`FIELDS`]): the guard test
    /// `op_variants_are_versioned` holds every row's flag and name against the ops.
    pub adds_op: bool,
    /// This build reads and writes what the format adds. `false`: the number is spoken for by a
    /// change that is not in this build yet (see the module docs → *Format versions*).
    pub here: bool,
}

/// A row of [`FORMATS`] that adds an [`Op`] variant ([`Format::adds_op`]).
pub const NEW_OP: bool = true;
/// A row of [`FORMATS`] that adds fields, or a way of storing records, but no op.
pub const FIELDS: bool = false;

const fn format(version: u32, written_by: &'static str, adds_op: bool, adds: &'static str) -> Format {
    Format { version, written_by, adds, adds_op, here: true }
}

/// Every catalog format, oldest first. (Before them: early builds wrote a log without a snapshot.)
pub const FORMATS: &[Format] = &[
    format(1, "up to v0.2.0", FIELDS, ""),
    format(2, "after v0.2.0", NEW_OP, "`Op::SetBrowsed`, `Catalog.browsed`, `Photo.local_baseline`"),
    format(3, "albums by hand", NEW_OP, "`Op::SetAlbumOrder`, `Album.order`"),
    format(4, "Reload reads lens data", NEW_OP, "`Op::SetEmbeddedLens`"),
    format(5, "the keyword list", NEW_OP, "`Op::SetKeyword`, `Catalog.keyword_list`"),
    format(6, "folder labels", NEW_OP, "`Op::SetFolderRecord`, `Catalog.folder_records`"),
    format(7, "Kelvin white balance (#730)", NEW_OP, "`Op::SetAsShotWb`, `WhiteBalance.scale`"),
    format(8, "the History cursor", NEW_OP, "`Op::SetHistoryCursor`, `Photo.history_cursor`"),
    format(9, "preview-only recheck (#974)", FIELDS, "`Photo.preview_checked`, `Op::SetContent`'s `preview_checked`"),
    format(10, "masks stay on the photo under lens corrections, Upright and Transform", FIELDS, "`Mask.on_photo` (develop settings)"),
    format(11, "lens database profiles named in the Optics panel", FIELDS, "`EmbeddedLens.source`"),
    format(12, "history steps and versions share segmentation grids (#2154)", FIELDS, "`Catalog.grids`, `SegMask.grid`"),
    format(13, "Lens Blur", FIELDS, "`DevelopSettings.lens_blur`, `Mask.adjust.lens_blur`"),
    format(14, "bursts arranged by hand in Assisted Culling", FIELDS, "`Analysis.rank`"),
    format(15, "per-photo denoiser selection", FIELDS, "`DevelopSettings.enhance.denoise_model`"),
    format(16, "a lens lookup that found nothing isn't repeated at every start (#3767)", NEW_OP, "`Op::SetLensChecked`, `Photo.lens_checked`"),
    format(17, "lens profiles chosen by hand (#1049)", FIELDS, "`EmbeddedLens.source = chosen`"),
    format(
        18,
        "probed source classification and white balance on Relink and Reload",
        NEW_OP,
        "`Op::Relink.kind`, `Op::SetSourceWb`, `Photo.source_relative_wb`",
    ),
    format(19, "the measurement border kept per photo", FIELDS, "`Negative.measure_border` (develop settings)"),
    format(20, "lens shading stored as measured attenuation", FIELDS, "`EmbeddedVignette.k` also accepts an attenuation model"),
    format(21, "smart albums with missing metadata", FIELDS, "`Filter.missing` and Missing Value rules at any level of a rule set"),
    format(22, "History's Import step is marked, so an older edit labelled Import is trimmed as an edit (#4203)", FIELDS, "`HistoryStep.start`"),
    format(23, "the profile a photo had when another app's sidecar was read", NEW_OP, "`Op::SetSidecarReadProfile`, `Photo.sidecar_read_profile`"),
    format(
        24,
        "film toning controls kept per photo",
        FIELDS,
        "`Negative.separation`, `highlight_hue`, `highlight_amount`, `highlight_reach`, `shadow_hue`, `shadow_amount`, `shadow_reach`, `mid_hue`, `mid_amount`, `highlight_rolloff`, `shadow_rolloff` (develop settings)",
    ),
    format(25, "film stock, film camera and film lens (#5897)", FIELDS, "`Meta.film_stock`, `Meta.film_camera`, `Meta.film_lens`"),
    format(26, "Custom Order of an album's photos", NEW_OP, "`Op::SetAlbumPhotoOrder`, `Album.photo_order`"),
    format(27, "raw duplicate detection after conversion", NEW_OP, "`Photo.dng_origin`, `Op::SetDngOrigin`"),
    format(28, "Fujifilm film recipe kept on the photo", FIELDS, "`Meta.fuji_recipe`, `Meta.fuji_recipe_known`, `Meta.fuji_recipe_recheck`"),
    format(29, "JPEG-only smart albums and filter presets", FIELDS, "`Filter.jpeg_only`"),
    format(30, "an infrared camera look for an individual raw (#5533)", FIELDS, "`DevelopSettings.infrared`"),
    format(
        31,
        "sensor promotion history for Smart Preview interpretation",
        FIELDS,
        "`Photo.sensor_promoted`, promotion stamp in `Op::SetContent.preview_checked`",
    ),
    format(32, "ISO country code of a photo", NEW_OP, "`Meta.country_code`, `Op::SetCountryCode`"),
    format(
        33,
        "local effects on masks: Grain, section eyes, Point Color",
        FIELDS,
        "`LocalAdjustments.grain`, `Mask.disabled_sections`, `Mask.point_colors` (develop settings)",
    ),
    format(34, "a library states what its missing develop settings read as (#800)", FIELDS, "`catalog.snap` `defaults`"),
    format(35, "Lens Blur bokeh shapes", FIELDS, "`LensBlur.bokeh` (develop settings, left out while Circle)"),
    format(36, "when a photo moved to Recently Deleted (#2690)", FIELDS, "`Photo.deleted_at`, `Op::SetDeleted.deleted_at`"),
    format(37, "Reload recognizes the unchanged file described by a header import", FIELDS, "`Photo.header_probe_source`"),
    format(38, "a mask's local Curve (LR-MASK-CURVE)", FIELDS, "`Mask.curve` (develop settings, left out while it has no points)"),
    format(39, "compact records", FIELDS, "the stored form (`crate::stored`): unset fields and default develop settings are left out"),
    format(40, "History compression (#7307)", NEW_OP, "`HistoryStep.control`, `Photo.history_exports`, `Op::SetHistoryExports`"),
    format(41, "folders made in LightCraft keep their row while empty", FIELDS, "`FolderRecord.made`"),
    format(42, "independent color grading on masks", FIELDS, "`Mask.grading` and the grading section eye"),
    format(43, "per-mask Color Mixer adjustments (#5491)", FIELDS, "`Mask.mixer` (develop settings, left out while neutral)"),
    format(44, "promote virtual copies without replacing the whole photo (#6868)", NEW_OP, "`Op::SetCopy`"),
    format(
        45,
        "the sidecars read and saved beside a photo",
        FIELDS,
        "`Photo.sidecar_read_profile` and `Op::SetSidecarReadProfile.profile` carry sidecar endings with the profile id, or an empty string for none",
    ),
    format(46, "masks of the whole photo (#7298)", FIELDS, "`MaskShape::WholePhoto` (develop settings); an older build can't read settings with one"),
    format(47, "persistent ignored faces", FIELDS, "`RegionKind::IgnoredFace`"),
];

/// The catalog format this build writes (and the newest it reads): the newest of [`FORMATS`]
/// that is [`Format::here`].
pub const VERSION: u32 = newest(FORMATS);

const fn newest(formats: &[Format]) -> u32 {
    match formats.split_last() {
        Some((f, _)) if f.here => f.version,
        Some((_, rest)) => newest(rest),
        None => 0,
    }
}

const DENOISER_FORMAT_VERSION: u32 = 15;
/// The format that records and replays source facts (`Op::Relink.kind`, `Op::SetSourceWb`, `Photo.source_relative_wb`).
const SOURCE_FACTS_FORMAT_VERSION: u32 = 18;
/// The format that records and replays measured lens shading (`VignettePolynomial::Attenuation`); an older reader
/// refuses the whole library on one.
const ATTENUATION_FORMAT_VERSION: u32 = 20;
/// The first format that preserves missing metadata filters, including nested rules.
const MISSING_FORMAT_VERSION: u32 = 21;
/// The format that marks History's Import step (`HistoryStep.start`).
const START_STEP_FORMAT_VERSION: u32 = 22;
/// The format that records and replays film notes, film rules and film search tokens.
const FILM_FORMAT_VERSION: u32 = 25;
/// The format that records and replays an album's Custom Order (`Album.photo_order`); an older reader keeps the
/// album and silently drops its order.
const ALBUM_ORDER_FORMAT_VERSION: u32 = 26;
/// The format that journals the original raw hash with its converted DNG.
const DNG_ORIGIN_FORMAT_VERSION: u32 = 27;
/// The format that journals Fujifilm recipes and records when a photo has been checked for one.
const FUJI_RECIPE_FORMAT_VERSION: u32 = 28;
/// The first format that preserves the JPEG-only filter.
const JPEG_FILTER_FORMAT_VERSION: u32 = 29;
/// The format that preserves each photo's infrared camera look.
const INFRARED_FORMAT_VERSION: u32 = 30;
/// The format that preserves promotion history used to interpret Smart Previews.
const SENSOR_PROMOTION_FORMAT_VERSION: u32 = 31;
/// The format that records and replays a photo's country code (`Meta.country_code`), which only the library holds; an
/// older reader silently drops it.
const COUNTRY_CODE_FORMAT_VERSION: u32 = 32;
/// The format that preserves the masks' Grain, section eyes and Point Color.
const MASK_EFFECTS_FORMAT_VERSION: u32 = 33;
/// The first format whose snapshot states what a record's missing develop settings read as (`"defaults"`). Nothing
/// waits for it: a record states what it holds whatever the library's format is.
#[cfg(test)]
pub(crate) const STATED_DEFAULTS_FORMAT_VERSION: u32 = 34;
/// The format that records and replays the Lens Blur bokeh shape (`LensBlur.bokeh`); an older reader
/// silently drops it.
const BOKEH_FORMAT_VERSION: u32 = 35;
/// The format that keeps when a photo moved to Recently Deleted (`Photo.deleted_at`). Nothing waits for it: an older
/// build replays a deletion and drops only the date, and a tag it refused would lock it out of the log after one
/// deletion.
#[cfg(test)]
pub(crate) const DELETION_DATE_FORMAT_VERSION: u32 = 36;
/// The format that keeps the original file's identity from a native header import.
#[cfg(test)]
pub(crate) const HEADER_PROBE_FORMAT_VERSION: u32 = 37;
/// The format that preserves a mask's local Curve.
pub(crate) const MASK_CURVE_FORMAT_VERSION: u32 = 38;
/// The first format whose records leave out unset fields and default develop settings ([`crate::stored`]). Nothing
/// waits for it: a library behind it gets whole records.
#[cfg(test)]
pub(crate) const COMPACT_RECORDS_FORMAT_VERSION: u32 = 39;
/// The format that records History control IDs and export boundaries.
pub(crate) const HISTORY_EXPORTS_FORMAT_VERSION: u32 = 40;
/// The format that records that a folder was made through LightCraft (`FolderRecord.made`).
pub(crate) const MADE_FOLDER_FORMAT_VERSION: u32 = 41;
/// Older readers silently drop a mask's grade.
pub(crate) const MASK_GRADING_FORMAT_VERSION: u32 = 42;
/// The format that preserves a mask's Color Mixer adjustments.
pub(crate) const MASK_MIXER_FORMAT_VERSION: u32 = 43;
/// The format that promotes or repoints virtual copies without replacing the photo (`Op::SetCopy`).
#[cfg(test)]
pub(crate) const COPY_PROMOTION_FORMAT_VERSION: u32 = 44;
/// The first format that understands sidecar endings and the empty record.
pub(crate) const SIDECAR_RECORD_FORMAT_VERSION: u32 = 45;
/// The first format with masks of the whole photo (`MaskShape::WholePhoto`); an older reader refuses a record with one.
pub(crate) const WHOLE_PHOTO_MASK_FORMAT_VERSION: u32 = 46;
/// The format that stores persistent ignored face regions.
pub(crate) const IGNORED_FACES_FORMAT_VERSION: u32 = 47;

/// When [`Journal::wants_snapshot`] says it's time to compact the log.
///
/// The log is worth compacting once it is long (`max_records` or `max_bytes`) **and** has grown
/// to `1 / snapshot_share` of the snapshot it would replace; or, whatever the snapshot's size,
/// once it reaches `log_cap_bytes` (what opening the library has to replay stays bounded).
#[derive(Clone, Copy, Debug)]
pub struct SnapshotPolicy {
    pub max_records: u64,
    pub max_bytes: u64,
    /// The log must also have reached this share of the snapshot's size: 4 = a quarter of it.
    /// 0: no such condition (a long log is compacted whatever the snapshot's size).
    pub snapshot_share: u64,
    /// A log this large is compacted in any case, with one exception: after a compaction fails, the next
    /// attempt waits for another `max_records` records, so the log can pass this size while writes keep failing.
    pub log_cap_bytes: u64,
    /// Closing the library compacts whatever log there is while the snapshot is at most this
    /// large (rewriting it is quick, and the next open has nothing to replay). A larger snapshot
    /// is rewritten on close only once the log is long (`max_records` or `max_bytes`): after a
    /// quit, a log is never longer than that, so what a damaged record in it can cost stays what
    /// it was. (A session that ends without a quit leaves the log as long as it had grown.)
    pub close_bytes: u64,
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        SnapshotPolicy { max_records: 2000, max_bytes: 16 << 20, snapshot_share: 4, log_cap_bytes: 256 << 20, close_bytes: 64 << 20 }
    }
}

impl SnapshotPolicy {
    /// The policy for a store whose append rewrites the whole log ([`Store::appends_in_place`] is `false`: the
    /// browser's): compacted by the log's length alone, the rule before the share (`snapshot_share` 0), so a save
    /// never rewrites more than a log of 2000 records or 16 MB, however large the snapshot is.
    pub fn whole_file_appends() -> Self {
        SnapshotPolicy { snapshot_share: 0, ..SnapshotPolicy::default() }
    }

    /// Whether a log of `records` records and `bytes` bytes is due for compaction into a snapshot
    /// that is now `snapshot_bytes` long.
    pub fn due(&self, records: u64, bytes: u64, snapshot_bytes: u64) -> bool {
        if bytes >= self.log_cap_bytes {
            return true;
        }
        let share = match self.snapshot_share {
            0 => true,
            n => bytes >= snapshot_bytes / n,
        };
        self.long(records, bytes) && share
    }

    /// A log of this length is long (`max_records` or `max_bytes`), whatever the snapshot's size.
    pub fn long(&self, records: u64, bytes: u64) -> bool {
        records >= self.max_records || bytes >= self.max_bytes
    }
}

/// How much an upgrade to this build's format is needed (see [`Journal::upgrade`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Upgrade<'a> {
    /// The library may go on as it is if it can't be upgraded now.
    May,
    /// The library already contains infrared settings, sensor promotion history, mask effects, mask Curves, mask Color Mixer
    /// adjustments or Whole Photo masks its format cannot protect, or it states other develop defaults than this build's.
    Required,
    /// The library can't be used as it is: its damaged log would be appended to after the damage,
    /// so the snapshot must also have replaced that log.
    Repair { damaged_log: &'a str },
}

/// The files kept for one upgrade (see [`Journal::keep_replaced`]).
#[derive(Default)]
struct Kept {
    /// All of them: the snapshot, then the log.
    names: Vec<String>,
    /// Those this attempt wrote. The others were there already, byte for byte the same.
    created: Vec<String>,
}

/// How many sets of kept files with the same format and change can stand side by side before a
/// further one is refused (an upgrade that can't keep its files is not done).
const MAX_KEPT_COPIES: u32 = 100;

/// What happened while loading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadReport {
    /// `seq` of the snapshot that was loaded (0 = none).
    pub snapshot_seq: u64,
    /// Log records applied on top of the snapshot.
    pub replayed: usize,
    /// Records skipped because the snapshot already contained them.
    pub stale: usize,
    /// Records whose op failed to apply (should never happen; reported, not fatal).
    pub failed: usize,
    /// Bytes of a torn final record that were dropped.
    pub torn_bytes: u64,
    /// Partial records left mid-log by a failed append that was retried (written by builds that
    /// didn't cut the log back after a failed write): skipped, the retried records were replayed.
    pub torn_fragments: usize,
    /// The damaged log was preserved under this name.
    pub damaged: Option<String>,
    /// No catalog files existed (a new library).
    pub created: bool,
    /// The library was in an older catalog format (`0` = before format versions: a log without a
    /// snapshot) and was rewritten in this version's format ([`VERSION`]).
    pub upgraded_from: Option<u32>,
    /// What [`Catalog::repair`] changed in a damaged snapshot (empty for a sound one).
    pub repaired: Vec<String>,
    /// The files that upgrade replaced, kept beside the library under these names (the snapshot,
    /// then the log; a file there was none of has no copy).
    pub kept: Vec<String>,
    /// The store keeps the files an upgrade replaces ([`Store::keeps_replaced_formats`]): a
    /// store that doesn't (the browser's) has no copy of the library as it was, whatever else it
    /// set aside (a damaged log).
    pub kept_files: bool,
    /// The library stated other defaults for develop settings than this build has (it was written
    /// by a build with other ones): its records were read over its own defaults, and it was
    /// rewritten with this build's.
    pub other_defaults: bool,
    /// The library is in this build's format and its stated defaults lack a setting this build
    /// has (it was written by a build that didn't know it), or it states none: they are restated
    /// at open, before any compact record is appended; where that can't be written, records are
    /// whole until a snapshot is.
    pub defaults_added: bool,
}

/// Where persistence time goes (reported by `library.info` → `persistence`; printed to stderr
/// per write under `LIGHTCRAFT_PROFILE`). Times are wall-clock milliseconds on the calling
/// thread, i.e. how long the caller (the UI thread, for the app) was blocked.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistStats {
    /// [`Journal::append`] calls that wrote something.
    pub appends: u64,
    /// Encode + write + `sync_data` of the last / slowest append.
    pub last_append_ms: f64,
    pub max_append_ms: f64,
    /// Snapshots written (compactions, plus the ones on close / repair).
    pub snapshots: u64,
    /// The last snapshot, by stage.
    pub last_snapshot: SnapshotTiming,
    /// Total time of the slowest snapshot.
    pub max_snapshot_ms: f64,
    /// Longest time a snapshot blocked the caller (for background snapshots: copying the catalog
    /// and starting the worker, plus rewriting the log when it is done).
    pub max_blocking_ms: f64,
    /// A background snapshot is being written.
    pub snapshot_running: bool,
    /// Background snapshots that failed (the log was kept whole; retried later).
    pub failed_snapshots: u64,
}

/// One snapshot (compaction), by stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotTiming {
    /// Serialising the catalog to JSON, streamed into the temp file (buffered writes included).
    pub serialize_ms: f64,
    /// Flushing, `sync_all` and the atomic rename of `catalog.snap`.
    pub write_sync_ms: f64,
    /// Resetting `catalog.log` (an atomic rewrite to empty, or to the records appended while a
    /// background snapshot ran; fsynced).
    pub reset_ms: f64,
    /// Start to finish (for a background snapshot: until [`Journal::poll`] saw it done).
    pub total_ms: f64,
    /// How long the caller was blocked (equal to `total_ms` unless `background`).
    pub blocking_ms: f64,
    /// Written by a worker thread.
    pub background: bool,
    /// Size of `catalog.snap`.
    pub bytes: u64,
    /// Log records the snapshot compacted.
    pub records: u64,
}

/// `LIGHTCRAFT_PROFILE` is set: print persistence timings to stderr.
fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIGHTCRAFT_PROFILE").is_some())
}

fn ms_since(t: web_time::Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

pub struct Journal {
    store: Box<dyn Store>,
    /// `seq` of the last durable op.
    seq: u64,
    snapshot_seq: u64,
    /// Size of `catalog.snap` (0: none yet).
    snapshot_bytes: u64,
    /// The snapshot in the store is still in an older format (`Some(format)`): the library was
    /// not upgraded at open, because its files could not be kept or the upgrade could not be
    /// written. A later snapshot (a compaction, or closing) writes the upgrade then,
    /// and keeps the files first ([`Journal::keep_before_upgrade`]).
    behind: Option<u32>,
    /// What the library was at open while `behind` is set: the `seq` its files held and the
    /// length of its log. Appends only add to the log after that, so the first `log_len` bytes
    /// and the snapshot are the library as this session opened it, whatever is appended
    /// meanwhile (an earlier session of this build may have appended already, while the library
    /// stayed in its old format: that is in them, and an older build may refuse it).
    behind_at: (u64, u64),
    /// The files [`Journal::keep_before_upgrade`] kept for a snapshot that is not written yet,
    /// and, once that snapshot is, the names for [`Journal::take_kept`].
    kept_pending: Option<Vec<String>>,
    kept_written: Vec<String>,
    log_records: u64,
    log_bytes: u64,
    pub policy: SnapshotPolicy,
    stats: PersistStats,
    /// The background snapshot in flight.
    pending: Option<Pending>,
    /// Once that is written: the log's replacement, which holds only what came after it.
    reset: Option<LogReset>,
    /// Why the last background upgrade failed, or the log's replacement after it; `None` once a snapshot goes through.
    upgrade_error: Option<String>,
    /// After a failed background snapshot: don't retry before the log has this many records.
    retry_at_records: u64,
    /// A failed append may have left part of its records after `log_bytes`, and cutting them off
    /// failed too: the next append cuts the log back to `log_bytes` first.
    tail_dirty: bool,
    /// An append failed (natively that can be the store's own log thread failing to write records
    /// handed over before, which it holds and retries): the next chance writes a snapshot, a fresh
    /// file holding everything, in case only the log's file is broken.
    snapshot_due: bool,
    /// The snapshot's header doesn't state every setting this build has (it was written by a
    /// build that didn't know one, and restating it failed at open): records are written whole
    /// ([`crate::stored::writing_full`]) until a snapshot, which states them all, is written.
    header_incomplete: bool,
    copy_repair: CopyRepair,
    repaired_copy_owners: BTreeMap<PhotoId, PhotoId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyRepair {
    None,
    /// The old snapshot is still in place. Compatible appends can continue.
    Deferred,
    /// A failed write may have replaced the snapshot. Save queued edits in a new snapshot
    /// before allowing any more appends.
    Unverified,
}

/// A background snapshot in flight.
struct Pending {
    /// The snapshot holds the state after this op.
    seq: u64,
    /// Log bytes / records appended since it started (all `> seq`): the log once it's done.
    tail: Vec<u8>,
    tail_records: u64,
    /// Log records it compacts.
    records: u64,
    started: web_time::Instant,
    /// Time the caller spent starting it.
    start_ms: f64,
    worker: std::thread::JoinHandle<SnapshotEnd>,
    /// It upgrades a library left in an older format.
    upgrades: bool,
}

/// What a background snapshot's worker hands back.
struct SnapshotEnd {
    /// The files it kept before an upgrade (see [`Journal::keep_as_opened`]).
    kept: Option<Vec<String>>,
    written: Result<SnapshotTiming>,
    /// It failed, but the upgrade is on disk (see [`Journal::upgraded_despite_error`]). The worker looks, so that a drive
    /// that has stopped answering doesn't hold the thread that polls.
    upgraded: bool,
}

/// The log's replacement after a background snapshot, handed to the store ([`Store::write_atomic_later`]). Until its answer
/// comes the log counts as whole, with the records the snapshot holds in it (a load skips them).
struct LogReset {
    done: std::sync::mpsc::Receiver<std::io::Result<()>>,
    /// Records and bytes the log loses by it.
    records: u64,
    bytes: u64,
    timing: SnapshotTiming,
    /// When the snapshot was started, and the replacement handed over.
    started: web_time::Instant,
    handed: web_time::Instant,
    upgrades: bool,
    /// A cut of the log failed since (see [`Journal::tail_dirty`]).
    cut_failed: bool,
}

impl LogReset {
    /// How long [`Journal::wait`] waits for it.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    /// The store's answer; `None` when it isn't there yet (with `wait`, after a minute).
    fn answer(&self, wait: bool) -> Option<std::io::Result<()>> {
        use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
        let stopped = || Some(Err(std::io::Error::other("the catalog log writer stopped")));
        match self.done.try_recv() {
            Ok(done) => Some(done),
            Err(TryRecvError::Disconnected) => stopped(),
            Err(TryRecvError::Empty) if !wait => None,
            Err(TryRecvError::Empty) => match self.done.recv_timeout(Self::WAIT) {
                Ok(done) => Some(done),
                Err(RecvTimeoutError::Disconnected) => stopped(),
                Err(RecvTimeoutError::Timeout) => None,
            },
        }
    }
}

fn io(e: std::io::Error) -> CatalogError {
    CatalogError::Io(e.to_string())
}

/// One log line (without the newline) for op number `seq`.
pub fn encode_record(seq: u64, op: &Op) -> String {
    record(seq, serde_json::to_string(op).unwrap_or_default())
}

fn record(seq: u64, body: String) -> String {
    let crc = crc32fast::hash(body.as_bytes());
    format!("{{\"seq\":{seq},\"crc\":{crc},\"op\":{body}}}")
}

/// A log-only tag for an edit the snapshot of a library left in an older format does not yet protect: an older build
/// that knows no such op refuses the library instead of dropping what the edit holds.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum ProtectedOp<T> {
    /// A denoiser pin (format 15).
    PinnedDenoise { change: T },
    /// History's Import step, marked [`HistoryStep::start`](crate::HistoryStep::start) (format 22): a build from
    /// format 15 to 21 reads `PinnedDenoise` and would drop the marker, so this tag is new.
    StartStep { change: T },
    /// An album with a Custom Order (format 26): a build from format 15 to 25 reads `PinnedDenoise` and
    /// `StartStep` and would keep the album and drop its order, so this tag is new.
    PinnedAlbumOrder { change: T },
    /// Develop settings with a Lens Blur bokeh shape other than Circle (format 35): a build from format 15 to 34
    /// reads the tags above and would keep the settings and drop the shape, so this tag is new.
    BokehShape { change: T },
    /// A folder record saying the folder was made through LightCraft (`FolderRecord.made`, format 41): a build from
    /// format 6 on reads `setFolderRecord` and would keep the record and drop `made`, so this tag is new.
    MadeFolder { change: T },
    /// An empty or packed sidecar record (format 45): builds from format 23 on would use it as a profile ID.
    SidecarRecord { change: T },
}

impl<T> ProtectedOp<T> {
    fn change(self) -> T {
        match self {
            ProtectedOp::PinnedDenoise { change }
            | ProtectedOp::StartStep { change }
            | ProtectedOp::PinnedAlbumOrder { change }
            | ProtectedOp::BokehShape { change }
            | ProtectedOp::MadeFolder { change }
            | ProtectedOp::SidecarRecord { change } => change,
        }
    }
}

fn has_start_step(op: &Op) -> bool {
    match op {
        Op::AddPhoto { photo } => photo.history.iter().any(|h| h.start),
        Op::SetHistory { history, .. } => history.iter().any(|h| h.start),
        Op::PushHistory { step, .. } => step.start,
        Op::Batch { ops } => ops.iter().any(has_start_step),
        _ => false,
    }
}

/// Format 23 stored bare profile IDs. An empty record or a packed ending needs the new format.
fn is_sidecar_record(profile: Option<&str>) -> bool {
    profile.is_some_and(|profile| profile.is_empty() || profile.split_once('/').is_some_and(|(read, _)| read.is_empty() || read.starts_with('.')))
}

fn has_sidecar_record(op: &Op) -> bool {
    match op {
        Op::AddPhoto { photo } => is_sidecar_record(photo.sidecar_read_profile.as_deref()),
        Op::SetSidecarReadProfile { profile, .. } => is_sidecar_record(profile.as_deref()),
        Op::Batch { ops } => ops.iter().any(has_sidecar_record),
        _ => false,
    }
}

fn has_attenuation(lens: &lightcraft_develop::EmbeddedLens) -> bool {
    lens.vignette.is_some_and(|v| matches!(v.k, lightcraft_develop::VignettePolynomial::Attenuation { .. }))
}

fn any_settings(op: &Op, matches: fn(&lightcraft_develop::DevelopSettings) -> bool) -> bool {
    match op {
        Op::AddPhoto { photo } => photo.settings_holders().any(|s| matches(s)),
        Op::SetDevelop { settings, .. } => matches(settings),
        Op::SetVersions { versions, .. } => versions.iter().any(|v| matches(&v.settings)),
        Op::SetHistory { history, .. } => history.iter().any(|h| matches(&h.settings)),
        Op::PushHistory { step, .. } => matches(&step.settings),
        Op::Batch { ops } => ops.iter().any(|op| any_settings(op, matches)),
        _ => false,
    }
}

fn has_denoiser_pin(op: &Op) -> bool {
    any_settings(op, |s| s.enhance.denoise_model.is_some())
}

fn has_infrared(op: &Op) -> bool {
    any_settings(op, |s| s.infrared)
}

/// A mask with its own Grain, a section eye off or Point Color samples.
fn settings_have_mask_effects(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.masks.iter().any(|m| m.adjust.grain != 0.0 || !m.disabled_sections.is_empty() || !m.point_colors.is_empty())
}

/// History control IDs or export boundaries, which a library in an older format can't replay.
pub(crate) fn has_history_provenance(op: &Op) -> bool {
    match op {
        Op::SetHistoryExports { .. } => true,
        Op::PushHistory { step, .. } => step.control.is_some(),
        Op::SetHistory { history, .. } => history.iter().any(|step| step.control.is_some()),
        Op::AddPhoto { photo } => !photo.history_exports.is_empty() || photo.history.iter().any(|step| step.control.is_some()),
        Op::Batch { ops } => ops.iter().any(has_history_provenance),
        _ => false,
    }
}

fn has_mask_effects(op: &Op) -> bool {
    any_settings(op, settings_have_mask_effects)
}

fn settings_have_mask_grading(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.masks.iter().any(|m| !m.grading.is_default() || !m.section_enabled("grading"))
}

fn settings_have_mask_curve(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.masks.iter().any(|m| !m.curve.is_empty())
}

fn settings_have_mask_mixer(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.masks.iter().any(|m| !m.mixer.is_neutral())
}

fn settings_have_whole_photo_mask(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.masks.iter().flat_map(|m| &m.components).any(|c| c.shape == lightcraft_develop::MaskShape::WholePhoto)
}

fn has_sensor_promotion(op: &Op) -> bool {
    match op {
        Op::AddPhoto { photo } => photo.sensor_promoted,
        Op::SetContent { preview_checked, .. } => preview_checked == SENSOR_PROMOTION_STAMP,
        Op::Batch { ops } => ops.iter().any(has_sensor_promotion),
        _ => false,
    }
}

/// Develop settings with a Lens Blur bokeh shape other than Circle, in the photo, its versions, its history or its
/// import look: an older build would keep the settings and drop the shape.
fn has_bokeh_shape(op: &Op) -> bool {
    let shaped = |s: &lightcraft_develop::DevelopSettings| s.lens_blur.bokeh != lightcraft_develop::Bokeh::Circle;
    match op {
        Op::AddPhoto { photo } => photo.settings_holders().any(|s| shaped(s)),
        Op::SetDevelop { settings, .. } => shaped(settings),
        Op::SetVersions { versions, .. } => versions.iter().any(|v| shaped(&v.settings)),
        Op::SetHistory { history, .. } => history.iter().any(|h| shaped(&h.settings)),
        Op::PushHistory { step, .. } => shaped(&step.settings),
        Op::Batch { ops } => ops.iter().any(has_bokeh_shape),
        _ => false,
    }
}

/// A folder record that says the folder was made through LightCraft: an older build would keep the record and drop
/// that.
fn has_made_folder(op: &Op) -> bool {
    match op {
        Op::SetFolderRecord { record: Some(record), .. } => record.made.is_some(),
        Op::Batch { ops } => ops.iter().any(has_made_folder),
        _ => false,
    }
}

/// An album with a Custom Order: an older build would keep the album and drop its order.
fn has_album_order(op: &Op) -> bool {
    match op {
        Op::AddAlbum { album } => !album.photo_order.is_empty(),
        Op::Batch { ops } => ops.iter().any(has_album_order),
        _ => false,
    }
}

/// Parse one log line (without the newline). `None` if it's malformed, the CRC doesn't match, or
/// the op is one this version doesn't know (see [`Journal::open`]).
pub fn decode_record(line: &str) -> Option<(u64, Op)> {
    match decode_line(line) {
        Line::Record(seq, op) => Some((seq, op)),
        Line::Newer(_) | Line::Bad => None,
    }
}

/// One log line, decoded.
enum Line {
    Record(u64, Op),
    /// The CRC matches — the line is exactly what was written — but the op doesn't parse: it
    /// was written by a newer LightCraft (an op or field this version doesn't know), not damaged.
    Newer(u64),
    /// Malformed or a CRC mismatch: torn or damaged.
    Bad,
}

fn decode_line(line: &str) -> Line {
    let parts = || {
        let rest = line.strip_prefix("{\"seq\":")?;
        let (seq, rest) = rest.split_once(",\"crc\":")?;
        let (crc, rest) = rest.split_once(",\"op\":")?;
        let body = rest.strip_suffix('}')?;
        Some((seq.parse::<u64>().ok()?, crc.parse::<u32>().ok()?, body))
    };
    let Some((seq, crc, body)) = parts() else { return Line::Bad };
    if crc32fast::hash(body.as_bytes()) != crc {
        return Line::Bad;
    }
    match serde_json::from_str(body).or_else(|_| serde_json::from_str(body).map(ProtectedOp::change)) {
        Ok(op) => Line::Record(seq, op),
        Err(_) => Line::Newer(seq),
    }
}

/// The error for a library written by a newer LightCraft.
fn newer(what: String) -> CatalogError {
    CatalogError::Newer(format!("{what}; this version reads catalog format v{VERSION} and older"))
}

#[cfg(test)]
thread_local! {
    /// Start markers that `resync` decoded on this thread (test builds only; see the cost test).
    pub(crate) static RESYNC_CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Total bytes of candidate suffixes `resync` may decode per damaged line: every
/// attempt reads the rest of the line, so trying every candidate of a crafted line would make
/// [`Journal::open`] quadratic in the line length (CWE-407). The budget is far above any
/// fragment-plus-retry a failed append can leave, but caps the stall; past it the line reads as
/// damage, which is handled safely.
pub(crate) const MAX_SCAN: usize = 64 << 20;

/// Total bytes of candidate suffixes `resync` may decode in one [`Journal::open`], across all its damaged lines (#5997):
/// about two seconds of decoding, and far above what the fragments and retries of failed appends add up to in a real log,
/// so a real log is not cut short by it. Past it the line reads as damage, which is handled safely.
pub(crate) const MAX_OPEN_SCAN: usize = 1 << 30;

/// A line that doesn't decode but ends with a whole record: a fragment of a failed append followed
/// by the record that retried it (the retry re-encodes the same ops with the same `seq`s). Returns
/// the fragment's length and the record, if that record continues the log (`seq <= last + 1`).
/// The record's CRC must match, so damage is never mistaken for it.
fn resync(line: &[u8], last: u64, budget: &mut usize) -> Option<(usize, (u64, Op))> {
    const START: &[u8] = b"{\"seq\":";
    // The retry record starts with the `{"seq":` marker, but that marker can also occur inside
    // the op body (a smart-album rule value such as `{"seq":1}`); then the last occurrence is
    // nested, not the record start, and decoding it rejects a valid retry. Scan every marker
    // once, left to right, then try them from the end. A candidate must match the record header
    // shape — `{"seq":<digits>,"crc":<digits>,"op":`, what `encode_record` writes — so a marker
    // nested inside the op body (followed by `}` or `,`) or plain junk never reaches
    // `decode_record`; only a real record start does. This imposes no fixed limit on how many
    // nested markers a valid record may contain. Each attempt then decodes the rest of the line,
    // so the scan budget bounds the total when a hostile line still holds many header-shaped
    // markers, keeping the work near-linear instead of quadratic. The fragment that precedes the
    // record stays to its left (`i > 0`).
    let digits = |b: &[u8]| b.iter().take_while(|x| x.is_ascii_digit()).count();
    let mut candidates: Vec<usize> = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].windows(START.len()).position(|w| w == START) {
        let pos = from + i;
        let Some(after) = line.get(pos + START.len()..) else { break };
        let seq_digits = digits(after);
        let crc_field = after.get(seq_digits..).and_then(|rest| rest.strip_prefix(b",\"crc\":"));
        let crc_digits = crc_field.map(digits).unwrap_or(0);
        let op_field = crc_field.and_then(|rest| rest.get(crc_digits..)).and_then(|rest| rest.strip_prefix(b",\"op\":"));
        if seq_digits > 0 && crc_digits > 0 && op_field.is_some() {
            candidates.push(pos);
        }
        from = pos + START.len();
    }
    let mut scanned = 0usize;
    for &i in candidates.iter().rev() {
        if i == 0 {
            break; // the record must follow a fragment
        }
        let Some(suffix) = line.get(i..) else { continue };
        scanned = match scanned.checked_add(suffix.len()) {
            Some(total) if total <= MAX_SCAN => total,
            _ => break, // the line's budget is spent: stop trying further candidates
        };
        let Some(left) = budget.checked_sub(suffix.len()) else {
            *budget = 0; // so is the open's: `Journal::open` keeps the log when it sees this, rather than cut a tail it didn't finish reading
            break;
        };
        *budget = left;
        let Ok(text) = std::str::from_utf8(suffix) else { continue };
        #[cfg(test)]
        RESYNC_CANDIDATES.with(|c| c.set(c.get() + 1));
        if let Some((seq, op)) = decode_record(text.trim_end_matches('\u{0D}'))
            && seq <= last.saturating_add(1)
        {
            return Some((i, (seq, op)));
        }
    }
    None
}

/// Write `catalog.snap` for the state after op `seq`, streaming the JSON into the store (no
/// whole-file string). The bytes are exactly [`snapshot_head`] (`seq`), the catalog's JSON
/// (`serde_json`) and `}\n`, as before streaming. Each distinct segmentation grid of the photos'
/// settings holders (see `Photo::settings_holders`) is written once (`Catalog.grids`), with the
/// masks referring to it by index, so an unchanged mask does not repeat with every history step
/// (issue #2154). Fills in the serialise / write+sync times and the size.
fn write_snapshot_owned(store: &mut dyn Store, seq: u64, mut snapshot: Catalog) -> std::io::Result<SnapshotTiming> {
    let t0 = web_time::Instant::now();
    let mut serialize_ms = 0.0;
    let bytes = store.write_atomic_with(SNAPSHOT, &mut |w| {
        use std::io::Write;
        let t = web_time::Instant::now();
        // serde_json emits many tiny writes: buffer them in a concrete writer (inlined), so only
        // 1 MiB chunks go through the store's `dyn Write`
        let mut b = std::io::BufWriter::with_capacity(1 << 20, w);
        write!(b, "{}", snapshot_head(seq))?;
        // The shared grids, in first-appearance order. The pool is a serialization detail:
        // `snapshot` itself is never modified (log records, presets and XMP stay inline).
        let mut pool: Vec<std::sync::Arc<str>> = Vec::new();
        let mut index: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        {
            let mut see = |s: &lightcraft_develop::DevelopSettings| {
                s.visit_seg_masks(&mut |m| {
                    // borrowed lookup: a grid every history step shares is not cloned just to
                    // find it already indexed (only a new grid is copied, into pool and table)
                    if !m.data.is_empty() && !index.contains_key(&*m.data) {
                        index.insert(m.data.to_string(), pool.len() as u32);
                        pool.push(m.data.clone());
                    }
                });
            };
            for p in snapshot.photos.values() {
                for settings in p.settings_holders() {
                    see(settings);
                }
            }
        }
        snapshot.grids = pool;
        match lightcraft_develop::with_grid_interner(index, || serde_json::to_writer(&mut b, &snapshot)) {
            // no interner can be active here (snapshot writes don't nest), so `None` is a bug:
            // fail the write rather than store a truncated or reference-less snapshot
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(std::io::Error::other(e)),
            None => return Err(std::io::Error::other("nested grid interner while writing a snapshot")),
        }
        b.write_all(b"}\n")?;
        b.flush()?;
        serialize_ms = ms_since(t);
        Ok(())
    })?;
    Ok(SnapshotTiming { serialize_ms, write_sync_ms: (ms_since(t0) - serialize_ms).max(0.0), bytes, ..Default::default() })
}

/// The highest `seq` a snapshot may hold; beyond it the counter is treated as corrupt, far from overflow.
const MAX_SEQ: u64 = u64::MAX / 2;

/// How `catalog.snap` starts for the state after op `seq`, up to the catalog itself: what it is,
/// and what a record's missing develop settings read as ([`crate::stored`]).
fn snapshot_head(seq: u64) -> String {
    format!("{{\"format\":\"{FORMAT}\",\"version\":{VERSION},\"seq\":{seq},\"defaults\":{},\"catalog\":", crate::stored::base().0)
}

/// How many damaged logs for one change number can stand side by side before a further one is
/// refused (a copy is never replaced to make room).
const MAX_DAMAGED_COPIES: u32 = 100;

/// Keep the damaged `log` of a library that replayed up to change `seq` as
/// `catalog.log.damaged-<seq>`, and return that name. A library restored from an older backup can
/// reach the same change number again with another damaged log: a file already there is never
/// replaced, the copy goes to `catalog.log.damaged-<seq>-2` (then `-3`, …, up to
/// [`MAX_DAMAGED_COPIES`] names, then an error). An identical regular file is reused when
/// retrying an open whose snapshot failed. Links also take up names, including dangling links.
///
/// A name is claimed with [`Store::write_new_with`], which fails when the name is taken, so a copy
/// that appears between the read and the write (a second open of the same folder) is never
/// replaced either. The entry is checked again for an identical copy ([`Store::matches_file`]).
/// A new or reused copy is synced before the original log can be replaced.
fn keep_damaged_log(store: &mut dyn Store, seq: u64, log: &[u8]) -> std::io::Result<String> {
    for copy in 1..=MAX_DAMAGED_COPIES {
        let name = damaged_log_name(seq, copy);
        if keep_recovery_file(store, &name, log)? {
            return Ok(name);
        }
    }
    Err(std::io::Error::other(format!(
        "{MAX_DAMAGED_COPIES} damaged logs of change {seq} are already kept in the library folder ({} to {}), so this one can't be; \
         nothing was changed. Move those files out of the library folder (keep them if you may want to recover from them) and open the library again",
        damaged_log_name(seq, 1),
        damaged_log_name(seq, MAX_DAMAGED_COPIES),
    )))
}

/// The name of the `copy`th kept damaged log of change `seq` (from 1).
fn damaged_log_name(seq: u64, copy: u32) -> String {
    if copy == 1 { format!("{LOG}.damaged-{seq}") } else { format!("{LOG}.damaged-{seq}-{copy}") }
}

/// Keep and sync a recovery file. Return false if another file occupies the name.
fn keep_recovery_file(store: &mut dyn Store, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
    let matches =
        |store: &mut dyn Store| store.matches_file(name, bytes).map_err(|e| std::io::Error::new(e.kind(), format!("can't read {name}: {e}")));
    match matches(store)? {
        Some(true) => {}
        Some(false) => return Ok(false),
        None => match store.write_new_with(name, &mut |w| w.write_all(bytes)) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if matches(store)? != Some(true) {
                    return Ok(false);
                }
            }
            Err(e) => return Err(e),
        },
    }
    store.sync()?;
    Ok(true)
}

/// Just the identification of `catalog.snap` (read before the catalog itself).
#[derive(serde::Deserialize)]
struct SnapHeader {
    format: String,
    version: u32,
    /// What a record's missing develop settings read as.
    #[serde(default)]
    defaults: Option<serde_json::Value>,
}

/// The top-level keys a `catalog.snap` of this format may have. Anything else means the library is
/// laid out in a way this version doesn't read (#3962): ignoring the key would load part of it and
/// the upgrade-on-open rewrite would then save that part over the whole.
const SNAP_KEYS: [&str; 5] = ["format", "version", "seq", "defaults", "catalog"];
/// A folder next to `catalog.snap` that this format never writes (a segment-file layout keeps the
/// photos there). Its presence means the snapshot alone isn't the library (#3962).
const SEGMENTS: &str = "segments";

/// The reason every unknown-layout refusal ends with (#3962).
const LAYOUT: &str = "this library's layout isn't one this version reads";

/// Refuse a library whose layout this version doesn't read, before anything reads it into the
/// catalog or writes to it: a top-level key in `catalog.snap` outside [`SNAP_KEYS`] (`snap`), or a
/// [`SEGMENTS`] folder next to it — also when there is no `catalog.snap` (`snap` is `None`), where
/// a new empty one would otherwise be written beside the folder. Without this guard such a library
/// loads as an empty catalog and the first snapshot overwrites it (#3962). A store that can't tell
/// whether the folder is there fails the open with its error: guessing "no" would let it write.
fn refuse_unknown_layout(store: &mut dyn Store, snap: Option<&[u8]>) -> Result<()> {
    if let Some(bytes) = snap {
        // (values are skipped, not built; only reached when the one-pass read in `read_snapshot`
        // didn't finish, to give the same answer the checks give in order)
        type Keys = std::collections::BTreeMap<String, serde::de::IgnoredAny>;
        let keys: Keys = serde_json::from_slice(bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
        if let Some(key) = keys.keys().find(|k| !SNAP_KEYS.contains(&k.as_str())) {
            return Err(newer(format!("{SNAPSHOT} has a top-level {key:?} this version doesn't know: {LAYOUT}")));
        }
    }
    refuse_segments_folder(store)
}

/// The [`SEGMENTS`] half of [`refuse_unknown_layout`].
fn refuse_segments_folder(store: &mut dyn Store) -> Result<()> {
    if store.has_folder(SEGMENTS).map_err(io)? {
        return Err(newer(format!("the library has a {SEGMENTS:?} folder next to {SNAPSHOT}: {LAYOUT}")));
    }
    Ok(())
}

/// The whole `catalog.snap` (after [`SnapHeader`] was checked; `format` and `version` are ignored).
#[derive(serde::Deserialize)]
struct SnapFile {
    seq: u64,
    catalog: Catalog,
}

/// `catalog.snap` read in one pass, when it is the snapshot this build writes: an object whose
/// `format` and `version` come before `catalog`, are this format and a readable version, and with
/// no key outside [`SNAP_KEYS`] and none twice. Then the catalog is built straight from the bytes,
/// with no pass beforehand to check the stamp and the keys (#3989: a large catalog was parsed
/// twice on every open). Anything else stops the pass at once ([`OnePass::deserialize`] errs), and
/// [`read_snapshot`] runs the checks one by one instead, so every outcome and its message stay what
/// the checks in order give.
struct OnePass {
    version: u32,
    file: SnapFile,
    /// The snapshot's stated defaults, where they are not this build's: what its records (and
    /// the log beside it) are read over, and what the caller keeps reading over while it replays
    /// the log ([`crate::stored::reading_over`]).
    other_defaults: Option<std::sync::Arc<serde_json::Value>>,
    /// The stated defaults have every setting this build has ([`crate::stored::states_every_setting`]).
    states_every_setting: bool,
}

impl<'de> serde::Deserialize<'de> for OnePass {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_map(OnePassVisitor)
    }
}

struct OnePassVisitor;

impl<'de> serde::de::Visitor<'de> for OnePassVisitor {
    type Value = OnePass;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a catalog snapshot laid out as this version writes it")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<OnePass, A::Error> {
        use serde::de::Error;
        // (the messages are never shown: any error here sends `read_snapshot` to the checks)
        let stop = || A::Error::custom("not this build's snapshot layout");
        let (mut format, mut version, mut seq, mut catalog) = (None::<String>, None::<u32>, None::<u64>, None::<Catalog>);
        // (`Some` once the key is read; `Some(None)`: it states nothing other than this build's)
        let (mut defaults, mut reading) = (None::<Option<std::sync::Arc<serde_json::Value>>>, None::<crate::stored::ReadingOver>);
        let mut states_every_setting = false;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "format" if format.is_none() => format = Some(map.next_value()?),
                "version" if version.is_none() => version = Some(map.next_value()?),
                "seq" if seq.is_none() => seq = Some(map.next_value()?),
                // what the catalog's missing settings read as, before the catalog: while it is
                // read, records are read over the snapshot's defaults where they are not this
                // build's (`reading` lives to the end of this pass)
                "defaults" if defaults.is_none() && catalog.is_none() => {
                    let stated: serde_json::Value = map.next_value()?;
                    states_every_setting = crate::stored::states_every_setting(&stated);
                    let theirs = crate::stored::other_defaults(stated).map_err(|_| stop())?;
                    if theirs.is_some() {
                        reading = Some(crate::stored::reading_over(theirs.clone()));
                    }
                    defaults = Some(theirs);
                }
                // the catalog only once the stamp says this version can read it
                "catalog" if catalog.is_none() && format.as_deref() == Some(FORMAT) && version.is_some_and(|v| v <= VERSION) => {
                    catalog = Some(map.next_value()?)
                }
                // an unknown or repeated key, the catalog before a readable stamp, or
                // defaults after the catalog (too late to read it over them in this pass)
                _ => return Err(stop()),
            }
        }
        let _ = &reading;
        match (version, seq, catalog) {
            (Some(version), Some(seq), Some(catalog)) => {
                Ok(OnePass { version, file: SnapFile { seq, catalog }, other_defaults: defaults.flatten(), states_every_setting })
            }
            _ => Err(stop()),
        }
    }
}

/// Read `catalog.snap` and check it, in order: the stamp ([`SnapHeader`]: a snapshot of another
/// format is corrupt, a newer version is refused), then the layout ([`refuse_unknown_layout`]: an
/// unknown top-level key or a [`SEGMENTS`] folder is refused), then the defaults it states
/// ([`crate::stored::other_defaults`]: too large to be a build's is corrupt), then the catalog
/// itself. One parse when the file is laid out as this build writes it ([`OnePass`]); otherwise
/// each check parses the bytes it needs, as before. Nothing is written either way.
///
/// Returns the snapshot, its version, the defaults to read it over where they are not this build's,
/// and whether it states every setting this build has.
fn read_snapshot(store: &mut dyn Store, bytes: &[u8]) -> Result<(SnapFile, u32, Option<std::sync::Arc<serde_json::Value>>, bool)> {
    if let Ok(one) = serde_json::from_slice::<OnePass>(bytes) {
        // format, version and keys were checked during the pass; the folder is all that's left
        refuse_segments_folder(store)?;
        return Ok((one.file, one.version, one.other_defaults, one.states_every_setting));
    }
    // the header first: a newer snapshot may not parse as this version's catalog
    let h: SnapHeader = serde_json::from_slice(bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
    if h.format != FORMAT {
        return Err(CatalogError::Corrupt(format!("{SNAPSHOT}: not a LightCraft catalog (format {:?})", h.format)));
    }
    if h.version > VERSION {
        return Err(newer(format!("{SNAPSHOT} is catalog format v{}", h.version)));
    }
    // a readable stamp, but a layout this version doesn't read: refused untouched (#3962)
    refuse_unknown_layout(store, Some(bytes))?;
    // the catalog is read over the snapshot's own defaults where they are not this build's
    let states_every_setting = h.defaults.as_ref().is_some_and(crate::stored::states_every_setting);
    let other_defaults = h
        .defaults
        .map(crate::stored::other_defaults)
        .transpose()
        .map_err(|_| CatalogError::Corrupt(format!("{SNAPSHOT}: its stated develop defaults are far larger than any build writes")))?
        .flatten();
    let reading = crate::stored::reading_over(other_defaults.clone());
    let s: SnapFile = serde_json::from_slice(bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
    drop(reading);
    Ok((s, h.version, other_defaults, states_every_setting))
}

/// Read a library over the defaults it states (`theirs`), which are not this build's, while the guard lives.
fn read_over_its_own(theirs: std::sync::Arc<serde_json::Value>) -> crate::stored::ReadingOver {
    log::info!("catalog: the library was written with other develop defaults; reading it over its own");
    crate::stored::reading_over(Some(theirs))
}

/// Whether a photo carries a film stock, film camera or film lens, which a format-21 build drops on replay.
fn has_film_notes(meta: &crate::Meta) -> bool {
    !(meta.film_stock.is_empty() && meta.film_camera.is_empty() && meta.film_lens.is_empty())
}

fn has_fuji_recipe_metadata(meta: &crate::Meta) -> bool {
    meta.fuji_recipe_known || meta.fuji_recipe_recheck || meta.fuji_recipe.is_some()
}

/// Whether a smart album's filter tests a film field which a format-21 build ignores (it would match more photos).
fn names_film_field(filter: &crate::Filter) -> bool {
    fn in_set(set: &crate::RuleSet) -> bool {
        set.rules.iter().any(|rule| match rule {
            crate::Rule::Group { group } => in_set(group),
            crate::Rule::Field { field, .. } => matches!(field.as_str(), "filmStock" | "filmCamera" | "filmLens"),
        })
    }
    filter.film_stock.is_some()
        || filter.film_camera.is_some()
        || filter.film_lens.is_some()
        || filter.rule_set.as_ref().is_some_and(in_set)
        || crate::query::has_film_token(&filter.text)
}

impl Journal {
    /// Open (or create) the catalog in `store`: load the snapshot, replay the log, repair a torn
    /// tail. Fails if the snapshot is unreadable (also when the develop defaults it states are far
    /// larger than any build writes) or a newer LightCraft's (then nothing is modified), if a
    /// damaged log can't be kept (every name for its copy is taken, or the copy can't be written:
    /// the log stays as it is), if the library is in an older format and its
    /// damaged log can't be replaced, its snapshot can't be kept, or it can't be told whether its
    /// upgrade was written, or if the library states other develop defaults than this build's and
    /// its rewrite with this build's can't be written, or its log can't then be emptied (see the
    /// module docs → *Format versions*).
    /// When unassigned denoise edits in an old library need their previous global model,
    /// use [`Self::open_with_legacy_denoise`] to supply it.
    pub fn open(store: Box<dyn Store>) -> Result<(Journal, Catalog, LoadReport)> {
        Self::open_with_legacy_denoise(store, || Err(CatalogError::Invalid("opening this older library requires its previous denoise model".into())))
    }

    /// Open a library with access to the previous globally selected denoiser. The resolver
    /// runs only if an older catalog holds denoise settings that need that model's identity.
    /// The pins are written in the same snapshot as the format upgrade and add no history.
    pub fn open_with_legacy_denoise(
        mut store: Box<dyn Store>,
        resolve: impl FnOnce() -> Result<lightcraft_develop::DenoiseModelPin>,
    ) -> Result<(Journal, Catalog, LoadReport)> {
        let mut report = LoadReport::default();
        let snap = store.read(SNAPSHOT).map_err(io)?;
        let log = store.read(LOG).map_err(io)?;
        report.created = snap.is_none() && log.is_none();
        let snapshot_bytes = snap.as_ref().map_or(0, |b| b.len() as u64);
        report.kept_files = store.keeps_replaced_formats();
        // (dropped once the snapshot and the log are read: their records are read over the
        // library's own defaults where those are not this build's)
        let mut reading = None;
        let (mut catalog, snapshot_seq, snapshot_version) = match &snap {
            Some(bytes) => {
                // stamp, then layout (#3962), then catalog: refused untouched at any of them;
                // the catalog is read over the snapshot's own defaults where they are not this
                // build's, and the log below is read over them too (`reading`)
                let (s, version, other_defaults, states_every_setting) = read_snapshot(store.as_mut(), bytes)?;
                // (an older library is upgraded, or left behind and written whole)
                report.defaults_added = version == VERSION && !states_every_setting;
                report.other_defaults = other_defaults.is_some();
                reading = other_defaults.map(read_over_its_own);
                // a seq this high can't come from real use; the next record's seq would wrap
                if s.seq > MAX_SEQ {
                    return Err(CatalogError::Corrupt(format!("{SNAPSHOT}: seq {} is out of range", s.seq)));
                }
                let mut catalog = s.catalog;
                report.repaired = catalog.repair_structural();
                for r in &report.repaired {
                    log::warn!("{SNAPSHOT}: {r}");
                }
                (catalog, s.seq, Some(version))
            }
            None => {
                // no snapshot: refused all the same, or a fresh one would be written beside the segments
                refuse_unknown_layout(store.as_mut(), None)?;
                (Catalog::new(), 0, None)
            }
        };
        report.snapshot_seq = snapshot_seq;
        let policy = if store.appends_in_place() { SnapshotPolicy::default() } else { SnapshotPolicy::whole_file_appends() };
        let mut j = Journal {
            store,
            seq: snapshot_seq,
            snapshot_seq,
            snapshot_bytes,
            behind: None,
            behind_at: (0, 0),
            kept_pending: None,
            kept_written: Vec::new(),
            log_records: 0,
            log_bytes: 0,
            policy,
            stats: PersistStats::default(),
            pending: None,
            reset: None,
            upgrade_error: None,
            retry_at_records: 0,
            tail_dirty: false,
            // a repaired snapshot is only repaired in memory: the next compaction or the quit writes it
            snapshot_due: !report.repaired.is_empty(),
            header_incomplete: false,
            copy_repair: CopyRepair::None,
            repaired_copy_owners: BTreeMap::new(),
        };
        let log = log.unwrap_or_default();
        let predates_infrared = snapshot_version.unwrap_or(0) < INFRARED_FORMAT_VERSION;
        let predates_sensor_promotion = snapshot_version.unwrap_or(0) < SENSOR_PROMOTION_FORMAT_VERSION;
        let predates_mask_effects = snapshot_version.unwrap_or(0) < MASK_EFFECTS_FORMAT_VERSION;
        let predates_mask_grading = snapshot_version.unwrap_or(0) < MASK_GRADING_FORMAT_VERSION;
        let predates_mask_curve = snapshot_version.unwrap_or(0) < MASK_CURVE_FORMAT_VERSION;
        let predates_mask_mixer = snapshot_version.unwrap_or(0) < MASK_MIXER_FORMAT_VERSION;
        let predates_whole_photo_mask = snapshot_version.unwrap_or(0) < WHOLE_PHOTO_MASK_FORMAT_VERSION;
        let mut requires_upgrade = (predates_infrared && catalog.photos().any(|photo| photo.settings_holders().any(|s| s.infrared)))
            || (predates_sensor_promotion && catalog.photos().any(|photo| photo.sensor_promoted))
            || (predates_mask_effects && catalog.photos().any(|photo| photo.settings_holders().any(|s| settings_have_mask_effects(s))))
            || (predates_mask_curve && catalog.photos().any(|photo| photo.settings_holders().any(|s| settings_have_mask_curve(s))))
            || (predates_mask_grading && catalog.photos().any(|photo| photo.settings_holders().any(|s| settings_have_mask_grading(s))))
            || (predates_mask_mixer && catalog.photos().any(|photo| photo.settings_holders().any(|s| settings_have_mask_mixer(s))))
            || (predates_whole_photo_mask && catalog.photos().any(|photo| photo.settings_holders().any(|s| settings_have_whole_photo_mask(s))));

        // Scan records; `good_end` is the byte offset just past the last good record.
        let mut pos = 0usize;
        let mut good_end = 0usize;
        let mut damaged_at: Option<usize> = None;
        let mut needs_newline = false;
        // one budget for every damaged line of this log, so a crafted log can't spend it again on each line (#5997)
        let mut resync_budget = MAX_OPEN_SCAN;
        while pos < log.len() {
            let (line_end, next, has_nl) = match log[pos..].iter().position(|b| *b == b'\n') {
                Some(i) => (pos + i, pos + i + 1, true),
                None => (log.len(), log.len(), false),
            };
            let line = std::str::from_utf8(&log[pos..line_end]).ok().map(|l| l.trim_end_matches('\r'));
            if line.is_some_and(|l| l.trim().is_empty()) {
                pos = next;
                good_end = next;
                continue;
            }
            let mut record = line.and_then(decode_record);
            if record.is_none()
                && let Some((at, r)) = resync(&log[pos..line_end], j.seq, &mut resync_budget)
            {
                // the torn start of a failed append, then the retried records (older builds
                // appended them right after the fragment)
                log::warn!("catalog log: skipped a partial record ({at} bytes) left by a failed write");
                report.torn_fragments += 1;
                record = Some(r);
            }
            if record.is_none()
                && let Some(Line::Newer(seq)) = line.map(decode_line)
            {
                return Err(newer(format!("{LOG} record {seq} holds a change this version doesn't know")));
            }
            match record {
                Some((seq, op)) if seq <= j.seq => {
                    // already in the snapshot
                    let _ = op;
                    report.stale += 1;
                }
                Some((seq, op)) if j.seq.checked_add(1) == Some(seq) => {
                    requires_upgrade = requires_upgrade
                        || (predates_infrared && has_infrared(&op))
                        || (predates_sensor_promotion && has_sensor_promotion(&op))
                        || (predates_mask_effects && has_mask_effects(&op))
                        || (predates_mask_curve && any_settings(&op, settings_have_mask_curve))
                        || (predates_mask_grading && any_settings(&op, settings_have_mask_grading))
                        || (predates_mask_mixer && any_settings(&op, settings_have_mask_mixer))
                        || (predates_whole_photo_mask && any_settings(&op, settings_have_whole_photo_mask));
                    // (a batch that was only partly taken back when it was applied is logged as it was: replaying it is
                    // not damage, see `Catalog::replay_op`)
                    if catalog.replay_op(op).is_err() {
                        report.failed += 1;
                    } else {
                        report.replayed += 1;
                    }
                    j.seq = seq;
                }
                _ => {
                    // bad record (or a gap): torn tail if nothing good follows, else damage
                    let mut rest_has_good = false;
                    for l in log[next..].split(|b| *b == b'\n') {
                        match std::str::from_utf8(l).map(|l| decode_line(l.trim_end_matches('\r'))) {
                            Ok(Line::Record(..)) => rest_has_good = true,
                            // refused before anything is modified
                            Ok(Line::Newer(seq)) => return Err(newer(format!("{LOG} record {seq} holds a change this version doesn't know"))),
                            Ok(Line::Bad) | Err(_) => {}
                        }
                    }
                    // (a spent resync budget means the line was not fully looked at: kept as damage, not cut as a torn tail)
                    if rest_has_good || resync_budget == 0 {
                        damaged_at = Some(pos);
                    }
                    break;
                }
            }
            j.log_records += 1;
            pos = next;
            good_end = next;
            needs_newline = !has_nl;
        }

        drop(reading);

        // An older (or snapshot-less) library is brought to this build's format before anything
        // is appended: a snapshot in this format makes older builds refuse the library instead
        // of misreading ops or dropping fields they don't know.
        let older = (!report.created && snapshot_version != Some(VERSION)).then(|| snapshot_version.unwrap_or(0));
        if older.is_some_and(|version| version < DENOISER_FORMAT_VERSION) {
            catalog.pin_legacy_denoise(resolve)?;
        }
        // Promote orphaned virtual copies after replay so a replayed AddPhoto restores an
        // original before its copy is detached, and a replayed legacy RemovePhoto still promotes
        // its surviving copies (#6868). For writes that may be deferred, install the repair only
        // after the snapshot is written so a later append sees the same owner as replay.
        let may_defer = damaged_at.is_none() && !requires_upgrade && !report.other_defaults;
        if !may_defer {
            Self::record_copy_repairs(catalog.repair_orphaned_copies(), &mut report);
        }
        // (what this open has written the library anew with: this build's format and defaults)
        let mut rewritten = false;
        // (why a library with other defaults is refused when it can't be written anew)
        let unwritten =
            |e: CatalogError| CatalogError::Io(format!("the library states other develop defaults and can't be rewritten with this version's: {e}"));
        if let Some(at) = damaged_at {
            let name = keep_damaged_log(&mut *j.store, j.seq, &log).map_err(io)?;
            log::warn!("catalog log damaged at byte {at}; kept as {name}; state recovered up to op {}", j.seq);
            match older {
                // (its log goes either way: the snapshot it was is kept like any other upgrade's)
                Some(from) => {
                    report.kept = j.upgrade(&catalog, from, snap.as_deref(), &[], Upgrade::Repair { damaged_log: &name })?.unwrap_or_default();
                    report.upgraded_from = Some(from);
                }
                None => j.snapshot(&catalog).map_err(|e| if report.other_defaults { unwritten(e) } else { e })?,
            }
            report.damaged = Some(name);
            rewritten = true;
        } else {
            j.reconcile_log_tail(&log, good_end, needs_newline, &mut report)?;
        }
        if report.created {
            j.write_first_snapshot(&catalog);
        } else if let (Some(from), false) = (older, rewritten) {
            // The library may go on as it is when it can't be upgraded now (the next open tries
            // again), unless it already contains settings or promotion history an older build would drop,
            // or states other defaults than this build's: what is appended would leave out values
            // that mean something else there.
            // New changes that an older reader cannot replay wait for an upgrade (see `needs_snapshot_for`).
            // What is appended is this build's ops; the files kept when a later snapshot upgrades it are
            // the library as it is here (`behind_at`), which an older build reads.
            let how = if requires_upgrade || report.other_defaults { Upgrade::Required } else { Upgrade::May };
            rewritten = j.upgrade_with_copy_repair(&mut catalog, from, snap.as_deref(), &log, how, &mut report)?;
        }
        if report.other_defaults && !rewritten {
            // The same format, other defaults: the library must state this build's before
            // anything is appended. Nothing is kept for that: any build reads a library over
            // the defaults it states.
            j.snapshot(&catalog).map_err(unwritten)?;
        } else if !rewritten && older.is_none() && catalog.has_orphaned_copies() {
            j.repair_current_catalog(&mut catalog, &mut report)?;
        } else if report.defaults_added && !rewritten {
            j.restate_defaults(&mut catalog);
        }
        // History for this open starts after all repairs installed here.
        j.repaired_copy_owners.clear();
        catalog.revision = 0;
        Ok((j, catalog, report))
    }

    fn record_copy_repairs(copy_repairs: Vec<String>, report: &mut LoadReport) {
        for r in &copy_repairs {
            log::warn!("{LOG}: {r}");
        }
        report.repaired.extend(copy_repairs);
    }

    fn repair_current_catalog(&mut self, catalog: &mut Catalog, report: &mut LoadReport) -> Result<()> {
        self.copy_repair = CopyRepair::Deferred;
        self.header_incomplete = report.defaults_added;
        let mut repairs = Vec::new();
        let saved = self.snapshot_adjusted(catalog.clone(), Some(catalog), 0, |_| Ok(()), &mut repairs);
        Self::record_copy_repairs(repairs, report);
        match saved {
            Err(e) if self.copy_repair == CopyRepair::Unverified => Err(e),
            Err(e) => {
                log::warn!("catalog: copy repair snapshot: {e}");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn upgrade_with_copy_repair(
        &mut self,
        catalog: &mut Catalog,
        from: u32,
        snap: Option<&[u8]>,
        log: &[u8],
        how: Upgrade<'_>,
        report: &mut LoadReport,
    ) -> Result<bool> {
        let staged = (how == Upgrade::May && catalog.has_orphaned_copies()).then(|| {
            let mut next = catalog.clone();
            let copy_repairs = next.repair_orphaned_copies();
            (next, copy_repairs)
        });
        let target = staged.as_ref().map_or(&*catalog, |(next, _)| next);
        let Some(kept) = self.upgrade(target, from, snap, log, how)? else {
            self.behind = Some(from);
            self.behind_at = (self.seq, self.log_bytes);
            if staged.is_some() {
                self.copy_repair = CopyRepair::Deferred;
            }
            return Ok(false);
        };
        report.upgraded_from = Some(from);
        report.kept = kept;
        if let Some((next, copy_repairs)) = staged {
            *catalog = next;
            Self::record_copy_repairs(copy_repairs, report);
        }
        Ok(true)
    }

    fn reconcile_log_tail(&mut self, log: &[u8], good_end: usize, needs_newline: bool, report: &mut LoadReport) -> Result<()> {
        if good_end < log.len() {
            report.torn_bytes = (log.len() - good_end) as u64;
            log::warn!("catalog log: dropped a torn final record ({} bytes)", report.torn_bytes);
            self.store.truncate(LOG, good_end as u64).map_err(io)?;
            self.log_bytes = good_end as u64;
        } else if needs_newline {
            self.store.append(LOG, b"\n").map_err(io)?;
            self.log_bytes = good_end as u64 + 1;
        } else {
            self.log_bytes = good_end as u64;
        }
        Ok(())
    }

    /// A setting this build has that the header doesn't state: restate it before a compact record
    /// is appended. If that can't be done now (a full disk, a read-only volume), the library still
    /// opens, and records are written whole until a snapshot succeeds (`header_incomplete`). A
    /// crash at any point finds the old files whole, or a header that states every setting before
    /// any compact record was written.
    fn restate_defaults(&mut self, catalog: &mut Catalog) {
        self.header_incomplete = true;
        match self.snapshot_mut(catalog) {
            Ok(()) => {}
            Err(e) if self.header_incomplete => log::warn!("catalog: can't restate the library's defaults ({e}); writing whole records until it can"),
            Err(e) => log::warn!("catalog: the library's defaults were restated, but its log could not be reset: {e}"),
        }
    }

    /// Write a new library's empty snapshot: tiny, so written directly and not counted as a compaction.
    fn write_first_snapshot(&mut self, catalog: &Catalog) {
        let empty = format!("{}{}}}\n", snapshot_head(0), catalog.to_snapshot());
        match self.store.write_atomic(SNAPSHOT, empty.as_bytes()) {
            Ok(()) => self.snapshot_bytes = empty.len() as u64,
            Err(e) => {
                log::warn!("catalog: can't write the new library's snapshot: {e}");
                // Until its first snapshot is durable, even a new library is log-only.
                self.behind = Some(0);
            }
        }
    }

    /// Bring a library in format `from` to this build's: keep the files it was (`snap` and `log`,
    /// see [`Journal::keep_replaced`]), then write the snapshot. `Some`: upgraded, with the names
    /// of the files kept. `None` (only with [`Upgrade::May`]): not upgraded, and as it was, with
    /// nothing kept. Otherwise that is an error: the library can't be used as it is.
    ///
    /// The kept files stay unless the library on disk is known to be in its old format still:
    /// also when the snapshot was committed and something after it failed (emptying the log),
    /// and when what is on disk can't be read to say. A repair also retains the files named
    /// by its pairing record if the old format is still on disk.
    fn upgrade(&mut self, catalog: &Catalog, from: u32, snap: Option<&[u8]>, log: &[u8], how: Upgrade<'_>) -> Result<Option<Vec<String>>> {
        let refused = |what: &str, e: String| CatalogError::Io(format!("the library is in an older format (v{from}) and {what}: {e}"));
        let kept = match Self::keep_replaced(self.store.as_mut(), self.seq, from, snap, log) {
            Ok(kept) => kept,
            Err(e) if how == Upgrade::May => {
                // not upgraded without its way back: it opens as it is; retried on next open
                log::warn!("catalog: can't keep the format v{from} files, so the library is not upgraded: {e}");
                return Ok(None);
            }
            Err(e) => return Err(refused("its files can't be kept before it is upgraded", e.to_string())),
        };
        if let (Upgrade::Repair { damaged_log }, Some(snapshot)) = (how, kept.names.first()) {
            let name = format!("{snapshot}.with-{damaged_log}.txt");
            let pair = format!("{snapshot}\n{damaged_log}\n");
            // Keep both copies even if publication reports a failure: the record may have landed.
            let failure = |reason: &str| refused("its recovery pairing can't be kept before it is upgraded", format!("{name}: {reason}"));
            if !keep_recovery_file(&mut *self.store, &name, pair.as_bytes()).map_err(|e| failure(&e.to_string()))? {
                return Err(failure("the existing pairing record differs"));
            }
        }
        if let Err(e) = self.snapshot(catalog) {
            let recovery_files = |damaged_log: &str| match kept.names.first() {
                Some(snapshot) => format!("The kept snapshot \"{snapshot}\" and damaged log \"{damaged_log}\" belong together."),
                None => format!("The damaged log was kept as \"{damaged_log}\"."),
            };
            match Self::on_disk_version(self.store.as_mut()) {
                // Committed all the same (the log could not be emptied): the library is upgraded,
                // and its way back stays. Its log's records are in the snapshot and are passed
                // over when it is read. Not so a damaged log, which would be appended to after
                // its damage: the next open has to deal with it first.
                Some(Some(VERSION)) => {
                    if let Upgrade::Repair { damaged_log } = how {
                        return Err(CatalogError::Io(format!(
                            "the library was upgraded from format v{from}, but its damaged log is still in place: {e}. {}",
                            recovery_files(damaged_log)
                        )));
                    }
                    log::warn!("catalog: upgraded to format v{VERSION}, but: {e}");
                }
                // what is on disk can't be read to say: the way back stays
                None => {
                    return Err(if let Upgrade::Repair { damaged_log } = how {
                        CatalogError::Io(format!(
                            "LightCraft could not verify whether the upgrade from format v{from} was written: {e}. {}",
                            recovery_files(damaged_log)
                        ))
                    } else {
                        refused("it can't be told whether its upgrade was written", e.to_string())
                    });
                }
                // The old files are intact. Keep the copies named in a repair's pairing record.
                Some(_) => {
                    if !matches!(how, Upgrade::Repair { .. }) {
                        Self::forget_kept(self.store.as_mut(), &kept.created);
                    }
                    if how != Upgrade::May {
                        return Err(refused("can't be upgraded", e.to_string()));
                    }
                    log::warn!("catalog: can't write the format v{VERSION} snapshot: {e}");
                    return Ok(None);
                }
            }
        }
        log::info!("catalog: upgraded from format v{from} to v{VERSION}; the files it was are kept as {:?}", kept.names);
        Ok(Some(kept.names))
    }

    /// The format of the snapshot in the store: `Some(None)` where there is none, `None` where
    /// it can't be read to say.
    fn on_disk_version(store: &mut dyn Store) -> Option<Option<u32>> {
        match store.read(SNAPSHOT) {
            Ok(None) => Some(None),
            Ok(Some(bytes)) => serde_json::from_slice::<SnapHeader>(&bytes).ok().map(|h| Some(h.version)),
            Err(_) => None,
        }
    }

    /// Keep the files of a library in format `from` before an upgrade replaces them: `snap` and
    /// `log` as they were read, under names that say their format and the last change they hold (`seq`).
    /// Returns the names (none where the store keeps none). All or nothing: on an error, what
    /// this call wrote is removed again.
    ///
    /// A file that is in the way is never replaced or removed: a library restored from an older
    /// backup can reach the same format and change as a set kept before, with other bytes. The
    /// names then end `-2`, `-3`, … (for both files alike), the first that holds nothing, or
    /// these very bytes (that file is reused, and is not this call's to remove).
    fn keep_replaced(store: &mut dyn Store, seq: u64, from: u32, snap: Option<&[u8]>, log: &[u8]) -> std::io::Result<Kept> {
        let mut kept = Kept::default();
        if !store.keeps_replaced_formats() {
            return Ok(kept);
        }
        let files: Vec<(&str, &[u8])> =
            [(SNAPSHOT, snap), (LOG, (!log.is_empty()).then_some(log))].into_iter().filter_map(|(name, bytes)| Some((name, bytes?))).collect();
        // (nothing is written until every name of the set is known to be free or ours)
        let mut plan: Vec<(String, &[u8], bool)> = Vec::new();
        'sets: for copy in 1..=MAX_KEPT_COPIES {
            plan.clear();
            for &(name, bytes) in &files {
                let name = if copy == 1 { format!("{name}.v{from}-{seq}") } else { format!("{name}.v{from}-{seq}-{copy}") };
                match store.read(&name)? {
                    None => plan.push((name, bytes, true)),
                    Some(there) if there == bytes => plan.push((name, bytes, false)),
                    Some(_) => continue 'sets,
                }
            }
            break;
        }
        if plan.len() != files.len() {
            return Err(std::io::Error::other(format!("{MAX_KEPT_COPIES} sets of files kept as format v{from} at change {seq} are in the way")));
        }
        for (name, bytes, write) in plan {
            if write {
                if let Err(e) = store.write_atomic(&name, bytes) {
                    // (a write that says it failed may have landed all the same, a network share that
                    // dropped its answer: the name was free, so what is there now is this call's)
                    kept.created.push(name);
                    Self::forget_kept(store, &kept.created);
                    return Err(e);
                }
                kept.created.push(name.clone());
            }
            kept.names.push(name);
        }
        Ok(kept)
    }

    /// Remove kept files that keep nothing (the upgrade they were for did not happen): only
    /// those a call of [`Journal::keep_replaced`] wrote, never one that was there before.
    fn forget_kept(store: &mut dyn Store, created: &[String]) {
        for name in created {
            if let Err(e) = store.remove(name) {
                log::warn!("catalog: can't remove {name}: {e}");
            }
        }
    }

    /// A library that was left in an older format at open (see `behind`) keeps its files, as
    /// they were then, before a snapshot upgrades it: the snapshot as it is (nothing writes it
    /// until the upgrade) and the log up to its length at open (what was appended since is this
    /// build's, which an older build may refuse). The names are those the open would have kept
    /// them under (a name taken since ends `-2`, … as there), so files kept for an upgrade that
    /// did not land are not left behind under other names. Kept once: when a snapshot failed and is tried again, they stay as they are
    /// (the failed one may have landed all the same, and the snapshot is then no longer what
    /// could be kept). A snapshot that is already in this build's format (that landed after its
    /// files were kept, or before them, reporting a failure) is the upgrade done, with nothing
    /// to keep. An error means they could not be kept (or read): the snapshot is not written, so
    /// the library stays as it was, with its way back.
    fn keep_before_upgrade(&mut self) -> Result<()> {
        let Some(from) = self.behind else { return Ok(()) };
        if self.kept_pending.is_some() {
            return Ok(());
        }
        match Self::keep_as_opened(self.store.as_mut(), from, self.behind_at)? {
            Some(kept) => self.kept_pending = Some(kept),
            None => self.upgraded_later(),
        }
        Ok(())
    }

    /// The files' part of [`Journal::keep_before_upgrade`], also for a snapshot's own thread: keep the library in format
    /// `from` as it was `at` open (see `behind_at`). `None`: the snapshot is in this build's format already.
    fn keep_as_opened(store: &mut dyn Store, from: u32, at: (u64, u64)) -> Result<Option<Vec<String>>> {
        let snap = store.read(SNAPSHOT).map_err(io)?;
        if let Some(bytes) = snap.as_deref() {
            match serde_json::from_slice::<SnapHeader>(bytes).ok().map(|h| h.version) {
                Some(v) if v == from => {}
                // the upgrade is written already: the snapshot after it is a plain one
                Some(VERSION) => return Ok(None),
                _ => return Err(CatalogError::Io(format!("the snapshot is no longer in format v{from}, and can't be kept as it was"))),
            }
        }
        let mut log = store.read(LOG).map_err(io)?.unwrap_or_default();
        let (seq, log_len) = at;
        log.truncate(usize::try_from(log_len).unwrap_or(usize::MAX));
        let kept = Self::keep_replaced(store, seq, from, snap.as_deref(), &log).map_err(io)?;
        log::info!("catalog: the files of format v{from} are kept as {:?} before the upgrade", kept.names);
        Ok(Some(kept.names))
    }

    /// The snapshot that upgrades a library left behind is durable: the files kept for it are
    /// now the library's way back, for [`Journal::take_kept`] to tell.
    fn upgraded_later(&mut self) {
        self.behind = None;
        if let Some(kept) = self.kept_pending.take() {
            self.kept_written.extend(kept);
        }
    }

    /// A snapshot reported a failure: one that landed all the same (a share that dropped its answer) and is in this
    /// build's format did the upgrade, so the files kept for it are the way back now, to be told without waiting for
    /// a later snapshot that succeeds. (A background snapshot's worker looks itself: [`SnapshotEnd::upgraded`].)
    fn upgraded_despite_error(&mut self) {
        if self.behind.is_some() && Self::on_disk_version(self.store.as_mut()) == Some(Some(VERSION)) {
            self.upgraded_later();
        }
    }

    /// The files a snapshot kept when it upgraded a library that was left in an older format at
    /// open (see `behind`), once, after it was written: [`LoadReport::kept`] has only what the
    /// open kept. Empty when there are none.
    pub fn take_kept(&mut self) -> Vec<String> {
        std::mem::take(&mut self.kept_written)
    }

    /// Presets and smart albums must wait for a snapshot if an older
    /// reader would silently drop a condition on the saved filter.
    pub fn needs_snapshot_for_filter(&self, filter: &crate::Filter) -> bool {
        self.behind.is_some_and(|version| {
            (version < MISSING_FORMAT_VERSION && filter.tests_missing_metadata())
                || (version < FILM_FORMAT_VERSION && names_film_field(filter))
                || (version < JPEG_FILTER_FORMAT_VERSION && filter.jpeg_only)
        })
    }

    /// DNG origins need format 27 before a conversion can be journaled.
    pub fn needs_snapshot_for_dng_origin(&self) -> bool {
        self.behind.is_some_and(|version| version < DNG_ORIGIN_FORMAT_VERSION)
    }

    /// A country code needs format 32 before a change that gives a photo one can be journaled.
    pub fn needs_snapshot_for_country_code(&self) -> bool {
        self.behind.is_some_and(|version| version < COUNTRY_CODE_FORMAT_VERSION)
    }

    /// Strip the rebuildable recipe cache from pending log entries while the upgrade is
    /// deferred. The live catalog keeps it for the next snapshot. Older logs can still
    /// save the import and the user's edits, and reopening can read the original again.
    pub fn omit_deferred_recipes(&mut self, ops: &mut [Op]) {
        if self.behind.is_none_or(|version| version >= FUJI_RECIPE_FORMAT_VERSION) {
            return;
        }
        let mut pending: Vec<_> = ops.iter_mut().collect();
        while let Some(op) = pending.pop() {
            let meta = match op {
                Op::AddPhoto { photo } => &mut photo.meta,
                Op::SetMeta { meta, .. } => meta.as_mut(),
                Op::Batch { ops } => {
                    pending.extend(ops);
                    continue;
                }
                _ => continue,
            };
            if !has_fuji_recipe_metadata(meta) {
                continue;
            }
            // A SetMeta in the tail replaces the entire snapshot value. Resolve an
            // in-flight upgrade before choosing which format to write for this edit.
            if self.snapshot_running() {
                if let Err(e) = self.wait() {
                    log::warn!("catalog: finishing the deferred upgrade before an edit: {e}");
                }
                if self.behind.is_none() {
                    return;
                }
            }
            meta.fuji_recipe = None;
            meta.fuji_recipe_known = false;
            meta.fuji_recipe_recheck = false;
        }
    }

    /// Strip History provenance (control IDs and export boundaries) from pending log entries while
    /// the upgrade is deferred. The live catalog keeps it for the next snapshot. A step logged
    /// without a control is only a compression boundary, which is the safe side, and an older
    /// build refuses the op that records export boundaries. Edits then keep being saved where
    /// there is no room for the upgrade. An op that only recorded boundaries stays as an empty
    /// batch, so the queue keeps its length.
    pub fn omit_deferred_history_provenance(&mut self, ops: &mut [Op]) {
        if self.behind.is_none_or(|version| version >= HISTORY_EXPORTS_FORMAT_VERSION) || !ops.iter().any(has_history_provenance) {
            return;
        }
        // An in-flight upgrade decides which format this edit is written in.
        if self.snapshot_running() {
            if let Err(e) = self.wait() {
                log::warn!("catalog: finishing the deferred upgrade before an edit: {e}");
            }
            if self.behind.is_none() {
                return;
            }
        }
        let mut pending: Vec<_> = ops.iter_mut().collect();
        while let Some(op) = pending.pop() {
            if matches!(op, Op::SetHistoryExports { .. }) {
                *op = Op::Batch { ops: Vec::new() };
                continue;
            }
            match op {
                Op::PushHistory { step, .. } => step.control = None,
                Op::SetHistory { history, .. } => history.iter_mut().for_each(|step| step.control = None),
                Op::AddPhoto { photo } => {
                    photo.history_exports.clear();
                    photo.history.iter_mut().for_each(|step| step.control = None);
                }
                Op::Batch { ops } => pending.extend(ops),
                _ => {}
            }
        }
    }

    /// Whether `ops` hold what a reader of the library's older format cannot replay, so a snapshot
    /// must upgrade it first: source facts before v18, measured lens shading before v20, smart album
    /// filters on missing metadata before v21, film notes and film rules before v25, DNG origins before v27,
    /// Fujifilm recipes before v28, JPEG-only filters before v29, enabled infrared settings before v30,
    /// sensor promotion history before v31, country codes before v32, mask effects before v33, mask Curves
    /// before v38, mask grading before v42, mask Color Mixer adjustments before v43, Whole Photo masks
    /// before v46 and ignored faces before v47. Check each change against its own minimum version.
    /// In this build's format, this always returns false. Other format changes can still be written when an upgrade is deferred.
    /// History provenance (v40) does not wait: it is stripped from the pending entries
    /// ([`Journal::omit_deferred_history_provenance`]). If the last repair snapshot could not be
    /// verified, queued ops are saved by snapshot so they cannot append against a different owner.
    pub fn needs_snapshot_for(&self, ops: &[Op]) -> bool {
        if self.copy_repair == CopyRepair::Unverified && !ops.is_empty() {
            return true;
        }
        let Some(behind) = self.behind else { return false };
        let facts = behind < SOURCE_FACTS_FORMAT_VERSION;
        let shading = behind < ATTENUATION_FORMAT_VERSION;
        let origin = self.needs_snapshot_for_dng_origin();
        let film = behind < FILM_FORMAT_VERSION;
        let recipe = behind < FUJI_RECIPE_FORMAT_VERSION;
        let infrared = behind < INFRARED_FORMAT_VERSION;
        let sensor_promotion = behind < SENSOR_PROMOTION_FORMAT_VERSION;
        let code = self.needs_snapshot_for_country_code();
        let mask_effects = behind < MASK_EFFECTS_FORMAT_VERSION;
        let mask_curve = behind < MASK_CURVE_FORMAT_VERSION;
        let mask_grading = behind < MASK_GRADING_FORMAT_VERSION;
        let mask_mixer = behind < MASK_MIXER_FORMAT_VERSION;
        let whole_photo_mask = behind < WHOLE_PHOTO_MASK_FORMAT_VERSION;
        let ignored = behind < IGNORED_FACES_FORMAT_VERSION;
        let needs_meta = |meta: &crate::Meta| {
            (film && has_film_notes(meta))
                || (recipe && has_fuji_recipe_metadata(meta))
                || (code && !meta.country_code.is_empty())
                || (ignored && meta.regions.iter().any(|r| r.kind == lightcraft_meta::RegionKind::IgnoredFace))
        };
        let mut pending: Vec<_> = ops.iter().collect();
        while let Some(op) = pending.pop() {
            match op {
                Op::SetDngOrigin { .. } if origin => return true,
                Op::AddPhoto { photo } if origin && photo.dng_origin.is_some() => return true,
                Op::SetCountryCode { .. } if code => return true,
                Op::Relink { kind: Some(_), .. } | Op::SetSourceWb { .. } if facts => return true,
                Op::AddPhoto { photo } if (facts && photo.source_relative_wb.is_some()) || needs_meta(&photo.meta) => return true,
                Op::SetEmbeddedLens { lens: Some(lens), .. } if shading && has_attenuation(lens) => return true,
                Op::AddPhoto { photo } if shading && photo.embedded_lens.as_deref().is_some_and(has_attenuation) => return true,
                Op::SetMeta { meta, .. } if needs_meta(meta) => return true,
                Op::SetAlbumRules { rules, .. } if self.needs_snapshot_for_filter(rules) => return true,
                Op::AddAlbum { album } if album.smart.as_deref().is_some_and(|filter| self.needs_snapshot_for_filter(filter)) => return true,
                Op::Batch { ops } => pending.extend(ops),
                _ if infrared && has_infrared(op) => return true,
                _ if sensor_promotion && has_sensor_promotion(op) => return true,
                _ if (mask_effects && has_mask_effects(op)) || (mask_curve && any_settings(op, settings_have_mask_curve)) => return true,
                _ if mask_grading && any_settings(op, settings_have_mask_grading) => return true,
                _ if mask_mixer && any_settings(op, settings_have_mask_mixer) => return true,
                _ if whole_photo_mask && any_settings(op, settings_have_whole_photo_mask) => return true,
                _ => {}
            }
        }
        false
    }

    /// Whether saving `ops` could keep the caller waiting for the drive: they need a snapshot first, one that upgrades the
    /// library is under way, an append before them failed and the log has to be cut back, or the log is still to be opened
    /// ([`Store::append_waits`]). Never waits.
    pub fn save_waits(&self, ops: &[Op]) -> bool {
        self.tail_dirty
            || self.store.unwritten().is_some()
            || self.store.append_waits()
            || (self.behind.is_some() && self.snapshot_running())
            || self.needs_snapshot_for(ops)
    }

    /// Append ops (already applied to the live catalog) durably, in order.
    pub fn append(&mut self, ops: &[Op]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        if self.copy_repair == CopyRepair::Unverified {
            return Err(CatalogError::Io("save a snapshot before appending after an unverified copy repair".into()));
        }
        if self.needs_snapshot_for(ops) {
            return Err(CatalogError::Io(format!(
                "save a format v{VERSION} snapshot before journaling source facts, lens shading, newer filter conditions, film fields, DNG origins, Fujifilm recipes, infrared settings, sensor promotion history, country codes, mask effects, mask Curves, mask grading, mask Color Mixer adjustments, Whole Photo masks or ignored faces"
            )));
        }
        let t0 = web_time::Instant::now();
        let mut buf = String::new();
        let mut seq = self.seq;
        // what a library left behind, or with a header short of a setting, can read: whole records
        let _whole = (self.behind.is_some() || self.header_incomplete).then(crate::stored::writing_full);
        for op in ops {
            seq = seq.checked_add(1).ok_or_else(|| CatalogError::Corrupt(format!("{LOG}: op counter overflow")))?;
            // newest format first: an op can hold several of these, and its one tag must be refused by every build
            // that would drop any of them. Earlier Face Ignore builds shared the v26, v35 and v41 stamps.
            let line = if self.behind.is_some_and(|version| version < SIDECAR_RECORD_FORMAT_VERSION) && has_sidecar_record(op) {
                record(seq, serde_json::to_string(&ProtectedOp::SidecarRecord { change: op }).unwrap_or_default())
            } else if self.behind.is_some_and(|version| version <= MADE_FOLDER_FORMAT_VERSION) && has_made_folder(op) {
                record(seq, serde_json::to_string(&ProtectedOp::MadeFolder { change: op }).unwrap_or_default())
            } else if self.behind.is_some_and(|version| version <= BOKEH_FORMAT_VERSION) && has_bokeh_shape(op) {
                record(seq, serde_json::to_string(&ProtectedOp::BokehShape { change: op }).unwrap_or_default())
            } else if self.behind.is_some_and(|version| version <= ALBUM_ORDER_FORMAT_VERSION) && has_album_order(op) {
                record(seq, serde_json::to_string(&ProtectedOp::PinnedAlbumOrder { change: op }).unwrap_or_default())
            } else if self.behind.is_some_and(|version| version < START_STEP_FORMAT_VERSION) && has_start_step(op) {
                record(seq, serde_json::to_string(&ProtectedOp::StartStep { change: op }).unwrap_or_default())
            } else if self.behind.is_some_and(|version| version < DENOISER_FORMAT_VERSION) && has_denoiser_pin(op) {
                record(seq, serde_json::to_string(&ProtectedOp::PinnedDenoise { change: op }).unwrap_or_default())
            } else {
                encode_record(seq, op)
            };
            buf.push_str(&line);
            buf.push('\n');
        }
        if self.tail_dirty {
            self.cut_log_back()?;
        }
        if let Err(e) = self.store.append(LOG, buf.as_bytes()) {
            self.snapshot_due = true;
            // Part of the batch may be in the file. Cut it back to the last whole record, so the
            // retry (same seqs) starts on a clean line instead of after a fragment that would
            // read back as damage. An append refused whole left nothing to cut, and the log's thread,
            // which a stalled drive may be holding, is not asked.
            if crate::store::may_have_written(&e)
                && let Err(t) = self.cut_log_back()
            {
                log::error!("catalog: can't cut the log back after a failed append: {t}");
                self.tail_dirty = true;
                if let Some(reset) = self.reset.as_mut() {
                    reset.cut_failed = true;
                }
            }
            return Err(io(e));
        }
        if let Some(p) = self.pending.as_mut() {
            p.tail.extend_from_slice(buf.as_bytes());
            p.tail_records += ops.len() as u64;
        }
        self.seq = seq;
        self.log_records += ops.len() as u64;
        self.log_bytes += buf.len() as u64;
        let ms = ms_since(t0);
        self.stats.appends += 1;
        self.stats.last_append_ms = ms;
        self.stats.max_append_ms = self.stats.max_append_ms.max(ms);
        if profiling() {
            eprintln!("catalog: append {} op(s), {} B: {ms:.2} ms", ops.len(), buf.len());
        }
        Ok(())
    }

    /// Cut the log back to its last whole record.
    fn cut_log_back(&mut self) -> Result<()> {
        // (how long the log is depends on how its replacement goes; if that fails, all of it is still there)
        if let Err(e) = self.settle_reset(true) {
            log::warn!("catalog: {e}");
        }
        if self.reset.is_some() {
            return Err(CatalogError::Io("the log is still being replaced".into()));
        }
        self.store.truncate(LOG, self.log_bytes).map_err(io)?;
        self.tail_dirty = false;
        Ok(())
    }

    /// Write a snapshot of `catalog` (which must reflect every appended op) and reset the log.
    /// Returns an error before writing if copy repair is pending. Use [`Journal::snapshot_mut`]
    /// to install it in the live catalog.
    pub fn snapshot(&mut self, catalog: &Catalog) -> Result<()> {
        self.snapshot_with_unlogged(catalog, 0)
    }

    /// [`Journal::snapshot`] of a catalog that also reflects `unlogged` ops applied after the
    /// last appended one but never written to the log (their append failed). The snapshot counts
    /// them (it holds the state after op `seq + unlogged`), so they are saved and must not be
    /// appended afterwards. Once the snapshot is durable [`Journal::seq`] includes them, even if
    /// resetting the log then fails (the error is still returned). Use
    /// [`Journal::snapshot_with_unlogged_mut`] if copy repair is pending.
    pub fn snapshot_with_unlogged(&mut self, catalog: &Catalog, unlogged: u64) -> Result<()> {
        self.require_no_copy_repair()?;
        self.snapshot_adjusted(catalog.clone(), None, unlogged, |_| Ok(()), &mut Vec::new())
    }

    /// Like [`Journal::snapshot`], installing any deferred copy repair in `catalog` once the
    /// snapshot is written, even if resetting the log fails.
    pub fn snapshot_mut(&mut self, catalog: &mut Catalog) -> Result<()> {
        self.snapshot_with_unlogged_mut(catalog, 0)
    }

    /// Like [`Journal::snapshot_with_unlogged`], installing any deferred copy repair in `catalog`
    /// once the snapshot is written, even if resetting the log fails.
    pub fn snapshot_with_unlogged_mut(&mut self, catalog: &mut Catalog, unlogged: u64) -> Result<()> {
        self.snapshot_with_unlogged_adjusted(catalog, unlogged, |_| Ok(()))
    }

    /// Like [`Journal::snapshot_with_unlogged_mut`], with an adjustment to the snapshot's develop
    /// settings to exclude a live preview. The adjustment may only change develop state.
    pub fn snapshot_with_unlogged_adjusted(
        &mut self,
        catalog: &mut Catalog,
        unlogged: u64,
        adjust: impl FnOnce(&mut Catalog) -> Result<()>,
    ) -> Result<()> {
        self.snapshot_adjusted(catalog.clone(), Some(catalog), unlogged, adjust, &mut Vec::new())
    }

    /// Map from missing originals to their promoted copies for repairs installed by snapshots
    /// after opening. Use it to update copy relationships in retained history before replaying it.
    pub fn repaired_copy_owners(&self) -> &BTreeMap<PhotoId, PhotoId> {
        &self.repaired_copy_owners
    }

    fn require_no_copy_repair(&self) -> Result<()> {
        if self.copy_repair != CopyRepair::None {
            return Err(CatalogError::Invalid("deferred copy repair requires a mutable catalog snapshot".into()));
        }
        Ok(())
    }

    fn snapshot_adjusted(
        &mut self,
        mut target: Catalog,
        live: Option<&mut Catalog>,
        unlogged: u64,
        adjust: impl FnOnce(&mut Catalog) -> Result<()>,
        repairs: &mut Vec<String>,
    ) -> Result<()> {
        // never two snapshot writers; the one in flight is older, so it must land first
        if let Err(e) = self.wait() {
            log::warn!("catalog: background snapshot failed ({e}); writing one now");
        }
        let t0 = web_time::Instant::now();
        let seq = self.seq.checked_add(unlogged).ok_or_else(|| CatalogError::Corrupt(format!("{SNAPSHOT}: op counter overflow")))?;
        if let Err(e) = self.keep_before_upgrade() {
            // not upgraded without its way back; try again later like any failed snapshot
            self.stats.failed_snapshots += 1;
            self.retry_at_records = self.log_records + self.policy.max_records;
            return Err(e);
        }
        adjust(&mut target)?;
        let repair = self.copy_repair != CopyRepair::None && !target.repair_orphaned_copies().is_empty();
        let mut timing = self.write_compaction_snapshot(seq, target, repair)?;
        if let Some(live) = live.filter(|_| repair) {
            repairs.extend(live.repair_orphaned_copies_recording(|missing, owner| {
                self.repaired_copy_owners.insert(missing, owner);
            }));
        }
        self.copy_repair = CopyRepair::None;
        // the snapshot is durable: it holds every op up to `seq`
        self.seq = seq;
        self.snapshot_seq = seq;
        self.snapshot_bytes = timing.bytes;
        self.upgraded_later();
        self.header_incomplete = false;
        let t2 = web_time::Instant::now();
        // (one still under way, which `wait` gave up on, is done before this one)
        self.reset = None;
        // A crash here leaves old records in the log; they are skipped by seq on load.
        if let Err(e) = self.store.write_atomic(LOG, b"") {
            // the log stays whole: compact again later, not on the next frame
            self.retry_at_records = self.log_records + self.policy.max_records;
            return Err(io(e));
        }
        timing.reset_ms = ms_since(t2);
        timing.total_ms = ms_since(t0);
        timing.blocking_ms = timing.total_ms;
        timing.records = self.log_records;
        self.record_snapshot(timing);
        self.log_records = 0;
        self.log_bytes = 0;
        self.retry_at_records = 0;
        self.tail_dirty = false;
        Ok(())
    }

    fn write_compaction_snapshot(&mut self, seq: u64, target: Catalog, repair: bool) -> Result<SnapshotTiming> {
        // On a share a failed replacement can have landed. Compatible appends can resume only
        // if the old snapshot is still there, or after another snapshot installs the repair.
        let before = (repair && self.copy_repair == CopyRepair::Deferred).then(|| self.store.read(SNAPSHOT));
        let result = match before {
            Some(Err(e)) => Err(e),
            before => match write_snapshot_owned(self.store.as_mut(), seq, target) {
                Err(e) => {
                    if let Some(Ok(before)) = before
                        && !self.store.read(SNAPSHOT).is_ok_and(|after| after == before)
                    {
                        self.copy_repair = CopyRepair::Unverified;
                    }
                    self.upgraded_despite_error();
                    Err(e)
                }
                ok => ok,
            },
        };
        result.map_err(|e| {
            self.stats.failed_snapshots += 1;
            self.retry_at_records = self.log_records + self.policy.max_records;
            io(e)
        })
    }

    /// Compact like [`Journal::snapshot`], but write the snapshot on a worker thread from a copy
    /// of `catalog` (cheap: photos are shared) when the store supports it (else synchronously); the
    /// worker also keeps the files an upgrade replaces. `catalog` must reflect every appended op.
    /// Appends go on meanwhile; [`Journal::poll`] finishes the compaction. No-op while a snapshot is
    /// already in flight. If copy repair is pending, use [`Journal::snapshot_in_background_mut`].
    pub fn snapshot_in_background(&mut self, catalog: &Catalog) -> Result<()> {
        self.require_no_copy_repair()?;
        if self.snapshot_running() {
            return Ok(());
        }
        let t0 = web_time::Instant::now();
        let Some(mut writer) = self.store.background_writer() else { return self.snapshot(catalog) };
        let copy = catalog.clone();
        let seq = self.seq;
        // (once kept they stay as they are, see `keep_before_upgrade`)
        let keep = self.behind.filter(|_| self.kept_pending.is_none());
        let opened_at = self.behind_at;
        let upgrades = self.behind.is_some();
        let work = move || {
            let (kept, written) = match keep.map(|from| Self::keep_as_opened(writer.as_mut(), from, opened_at)).transpose() {
                Ok(kept) => (kept.flatten(), write_snapshot_owned(writer.as_mut(), seq, copy).map_err(io)),
                // not upgraded without its way back
                Err(e) => (None, Err(e)),
            };
            let upgraded = upgrades && written.is_err() && Self::on_disk_version(writer.as_mut()) == Some(Some(VERSION));
            SnapshotEnd { kept, written, upgraded }
        };
        let spawned = std::thread::Builder::new().name("catalog-snapshot".into()).spawn(work);
        let worker = match spawned {
            Ok(w) => w,
            Err(e) => {
                log::warn!("catalog: can't start a snapshot thread ({e}); writing it now");
                return self.snapshot(catalog);
            }
        };
        let (records, start_ms) = (self.log_records, ms_since(t0));
        self.pending = Some(Pending { seq, tail: Vec::new(), tail_records: 0, records, started: t0, start_ms, worker, upgrades });
        Ok(())
    }

    /// Like [`Journal::snapshot_in_background`]. A deferred copy repair runs synchronously so
    /// the live catalog adopts the saved ownership before the next edit can be built against it.
    pub fn snapshot_in_background_mut(&mut self, catalog: &mut Catalog) -> Result<()> {
        if self.copy_repair != CopyRepair::None {
            return self.snapshot_mut(catalog);
        }
        self.snapshot_in_background(catalog)
    }

    /// Finish a background snapshot if its worker is done and the store has replaced the log (cheap
    /// otherwise, and never waits for the drive). Returns whether one finished. An error means the
    /// snapshot failed: nothing was lost (the log is whole), and compaction is retried once the log
    /// has grown by another [`SnapshotPolicy::max_records`].
    pub fn poll(&mut self) -> Result<bool> {
        if self.snapshot_written() {
            self.apply_snapshot()?;
        }
        self.settle_reset(false)
    }

    /// Wait for the background snapshot in flight, if any, and finish it.
    pub fn wait(&mut self) -> Result<()> {
        self.apply_snapshot()?;
        self.settle_reset(true)?;
        if self.reset.is_some() {
            return Err(CatalogError::Io("the drive took over a minute to write the catalog log".into()));
        }
        Ok(())
    }

    /// A background snapshot is in flight (until [`Journal::poll`] or [`Journal::wait`] finish it).
    pub fn snapshot_running(&self) -> bool {
        self.pending.is_some() || self.reset.is_some()
    }

    /// The background snapshot in flight upgrades a library left in an older format.
    pub fn upgrade_running(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.upgrades) || self.reset.as_ref().is_some_and(|r| r.upgrades)
    }

    /// Whether saving `ops` would wait for the background upgrade in flight: its snapshot decides which format they are
    /// written in. Never waits.
    pub fn awaits_upgrade(&self, ops: &[Op]) -> bool {
        self.pending.is_some()
            && self.behind.is_some_and(|version| {
                self.needs_snapshot_for(ops) || (version < HISTORY_EXPORTS_FORMAT_VERSION && ops.iter().any(has_history_provenance))
            })
    }

    /// Why the last background upgrade failed, or the log's replacement after it, whoever finished it (`None`: neither
    /// did, or a snapshot went through since).
    pub fn upgrade_error(&self) -> Option<&str> {
        self.upgrade_error.as_deref()
    }

    /// The background worker is done (its result not yet applied by [`Journal::poll`]).
    pub fn snapshot_written(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.worker.is_finished())
    }

    /// Join the worker; on success hand the store the log with the records appended meanwhile only.
    fn apply_snapshot(&mut self) -> Result<()> {
        let Some(p) = self.pending.take() else { return Ok(()) };
        let t0 = web_time::Instant::now();
        let panicked = || SnapshotEnd { kept: None, written: Err(CatalogError::Io("snapshot thread panicked".into())), upgraded: false };
        let SnapshotEnd { kept, written, upgraded } = p.worker.join().unwrap_or_else(|_| panicked());
        if kept.is_some() {
            self.kept_pending = kept;
        }
        let mut timing = match written {
            Ok(t) => t,
            Err(e) => {
                // the log still holds every record: nothing lost, retry later
                if upgraded {
                    self.upgraded_later();
                }
                self.stats.failed_snapshots += 1;
                self.retry_at_records = self.log_records + self.policy.max_records;
                log::error!("catalog: background snapshot failed: {e}");
                if p.upgrades {
                    self.upgrade_error = Some(e.to_string());
                }
                return Err(e);
            }
        };
        // `catalog.snap` (op `p.seq`) is durable; the log's records `<= p.seq` are now stale.
        // Keep exactly the ones appended since (a crash before this rewrite skips the stale ones).
        let handed = web_time::Instant::now();
        self.snapshot_seq = p.seq;
        self.snapshot_bytes = timing.bytes;
        self.upgraded_later();
        self.header_incomplete = false;
        let done = self.store.write_atomic_later(LOG, &p.tail);
        timing.blocking_ms = p.start_ms + ms_since(t0);
        timing.background = true;
        timing.records = p.records;
        let records = self.log_records.saturating_sub(p.tail_records);
        let bytes = self.log_bytes.saturating_sub(p.tail.len() as u64);
        self.reset = Some(LogReset { done, records, bytes, timing, started: p.started, handed, upgrades: p.upgrades, cut_failed: false });
        Ok(())
    }

    /// Take the store's answer to the log's replacement, once it is there (`wait`: wait for it, a minute at most).
    /// Returns whether it was.
    fn settle_reset(&mut self, wait: bool) -> Result<bool> {
        let Some(mut r) = self.reset.take() else { return Ok(false) };
        match r.answer(wait) {
            None => {
                self.reset = Some(r);
                return Ok(false);
            }
            Some(Err(e)) => {
                // the log stays whole (stale records are skipped on load); compact again later
                self.retry_at_records = self.log_records + self.policy.max_records;
                log::error!("catalog: can't trim the log after a snapshot: {e}");
                let e = io(e);
                if r.upgrades {
                    self.upgrade_error = Some(e.to_string());
                }
                return Err(e);
            }
            Some(Ok(())) => {}
        }
        r.timing.reset_ms = ms_since(r.handed);
        r.timing.total_ms = ms_since(r.started);
        self.record_snapshot(r.timing);
        // (what was appended since is behind it)
        self.log_records = self.log_records.saturating_sub(r.records);
        self.log_bytes = self.log_bytes.saturating_sub(r.bytes);
        self.retry_at_records = 0;
        self.tail_dirty = r.cut_failed;
        Ok(true)
    }

    fn record_snapshot(&mut self, t: SnapshotTiming) {
        self.upgrade_error = None;
        self.snapshot_due = false;
        self.snapshot_bytes = t.bytes;
        self.stats.snapshots += 1;
        self.stats.last_snapshot = t;
        self.stats.max_snapshot_ms = self.stats.max_snapshot_ms.max(t.total_ms);
        self.stats.max_blocking_ms = self.stats.max_blocking_ms.max(t.blocking_ms);
        if profiling() {
            eprintln!(
                "catalog: {}snapshot of {} records, {} B: serialize {:.1} ms, write+sync {:.1} ms, log reset {:.1} ms, total {:.1} ms, blocking {:.1} ms",
                if t.background { "background " } else { "" },
                t.records,
                t.bytes,
                t.serialize_ms,
                t.write_sync_ms,
                t.reset_ms,
                t.total_ms,
                t.blocking_ms
            );
        }
    }

    /// Wait until every appended record is in the file and synced (natively the store writes the
    /// log on a thread of its own, [`crate::FsStore`]): before the files are read or copied from
    /// outside. An error says why some aren't yet: they are held and retried, never dropped.
    pub fn flush(&mut self) -> Result<()> {
        self.store.flush().map_err(io)
    }

    /// Ask whether the library's folder takes writes now ([`Store::check_writes`]). The log gets no record of it.
    pub fn check_writes(&mut self) -> crate::WriteCheck {
        self.store.check_writes()
    }

    /// Request durability for appends already handed to the store and return their completion.
    pub fn flush_later(&mut self) -> Result<crate::store::FlushLog> {
        self.store.flush_later().map_err(io)
    }

    /// Appended records the store holds because writing them failed (retried), and why; `None`
    /// when nothing is held back. Never waits for the drive.
    pub fn unwritten(&self) -> Option<(usize, String)> {
        // a snapshot that holds every op holds whatever the log's thread still holds
        if self.snapshot_seq >= self.seq && self.pending.is_none() {
            return None;
        }
        self.store.unwritten()
    }

    /// Where persistence time went so far.
    pub fn stats(&self) -> PersistStats {
        PersistStats { snapshot_running: self.snapshot_running(), ..self.stats }
    }

    /// The log is long enough to be worth compacting.
    pub fn wants_snapshot(&self) -> bool {
        !self.snapshot_running()
            && self.log_records >= self.retry_at_records
            && (self.snapshot_due || self.unwritten().is_some() || self.policy.due(self.log_records, self.log_bytes, self.snapshot_bytes))
    }

    /// Whether closing the library should compact the log: the snapshot is in an older format
    /// than this build's (an upgrade at open could not write it), or its header lacks a setting
    /// this build has and could not be restated (`header_incomplete`: records are whole until a
    /// snapshot is written), or records are held back or an
    /// append failed (a snapshot is a fresh file holding everything, so it saves what the log's
    /// thread couldn't write), or there is a log and the snapshot is small enough to rewrite in
    /// passing ([`SnapshotPolicy::close_bytes`]) or the log is long ([`SnapshotPolicy::long`];
    /// during a session it may grow further, to its share of the snapshot, but after a quit it
    /// isn't left that long). Nothing is lost either way: what isn't compacted stays in the log
    /// and is replayed on open.
    pub fn wants_snapshot_on_close(&self) -> bool {
        self.header_incomplete || self.wants_snapshot_on_close_apart_from_header()
    }

    /// Whether the closing snapshot is wanted only to restate a header that lacks a setting
    /// (`header_incomplete`), and for no other reason in [`Self::wants_snapshot_on_close`]. The log
    /// then holds everything, as whole records, so a snapshot that fails loses nothing: the caller
    /// may close all the same, and the next open tries the restatement again.
    pub fn snapshot_on_close_only_restates_header(&self) -> bool {
        self.header_incomplete && !self.wants_snapshot_on_close_apart_from_header()
    }

    fn wants_snapshot_on_close_apart_from_header(&self) -> bool {
        self.behind.is_some()
            || self.copy_repair == CopyRepair::Unverified
            || self.snapshot_due
            || self.unwritten().is_some()
            || (self.log_records > 0 && (self.snapshot_bytes <= self.policy.close_bytes || self.policy.long(self.log_records, self.log_bytes)))
    }

    /// Size of `catalog.snap` as last written or loaded (0: none yet).
    pub fn snapshot_bytes(&self) -> u64 {
        self.snapshot_bytes
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }
    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq
    }
    pub fn log_records(&self) -> u64 {
        self.log_records
    }
    pub fn log_bytes(&self) -> u64 {
        self.log_bytes
    }
    pub fn describe(&self) -> String {
        self.store.describe()
    }
}

impl Drop for Journal {
    /// Wait for a background snapshot (never leave a writer behind that could replace a newer
    /// snapshot of a journal reopened on the same files). The log is left whole: the snapshot's
    /// records in it are skipped as stale on the next load.
    fn drop(&mut self) {
        if let Some(p) = self.pending.take()
            && let Ok(SnapshotEnd { written: Err(e), .. }) = p.worker.join()
        {
            log::error!("catalog: background snapshot failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests_resync {
    use super::*;

    /// A torn first line may end at any byte and a failed append's retried records may follow its
    /// own start `{"seq":` more than once: `resync` finds the CRC-valid record after a fragment of
    /// many record starts. UTF-8 is validated once for a valid line, and for a line that isn't
    /// wholly valid only up to the budget instead of the suffix length per candidate (CWE-407).
    #[test]
    fn resync_finds_the_retried_record_after_a_fragment_of_many_starts() {
        let op = Op::Batch { ops: vec![] };
        let record = encode_record(5, &op);
        let mut line = Vec::from(b"\xf2" as &[u8]); // an invalid byte, so the whole line is not UTF-8
        for i in 0..1024 {
            line.extend_from_slice(format!("{{\"seq\":{},\"crc\":{{", i).as_bytes());
        }
        let fragment = line.len();
        line.extend_from_slice(record.as_bytes());
        assert_eq!(resync(&line, 4, &mut MAX_OPEN_SCAN.clone()).map(|(at, (seq, _))| (at, seq)), Some((fragment, 5)));
        // a retry is still recognised past `last`: the fragment logs nothing valid, but the CRC
        // matches, so the double `Some` is only reached with `last >= 4`
        assert_eq!(resync(&line, 100, &mut MAX_OPEN_SCAN.clone()).map(|(at, (seq, _))| (at, seq)), Some((fragment, 5)));
    }

    /// #5997: the scan budget is shared by the damaged lines of one log: what one line spends is gone for the next.
    #[test]
    fn resync_spends_one_budget_across_lines() {
        let record = encode_record(5, &Op::Batch { ops: vec![] });
        let mut line = Vec::from(b"torn fragment" as &[u8]);
        line.extend_from_slice(record.as_bytes());
        let mut budget = record.len() + 10;
        assert!(resync(&line, 4, &mut budget).is_some(), "the first line fits the budget");
        assert!(budget < record.len(), "and spends it: {budget}");
        assert!(resync(&line, 4, &mut budget).is_none(), "the next line finds it gone");
        assert_eq!(budget, 0, "and says so, so that `open` keeps the log instead of cutting it");
    }

    /// A retry record whose op body holds more than eight nested `{"seq":` markers (a
    /// `SetAlbumRules` with nine rule values of `{"seq":1}`) exhausts `resync`'s fixed
    /// `MAX_DECODES = 8` decode budget on the nested markers, so the outer record's real
    /// start is never decoded and the valid operation is truncated as damage.
    #[test]
    fn resync_recovers_retry_beyond_eight_nested_markers() {
        let mut c = Catalog::new();
        let album_id = c.alloc_album_id();
        let mut rules = Vec::new();
        for _ in 0..9 {
            rules.push(crate::Rule::Field { field: "title".into(), op: "isEmpty".into(), value: serde_json::json!({ "seq": 1 }) });
        }
        let retry_op = Op::SetAlbumRules {
            id: album_id,
            rules: Box::new(crate::Filter { rule_set: Some(crate::RuleSet { mode: crate::Match::All, rules }), ..Default::default() }),
        };
        let body = serde_json::to_string(&retry_op).unwrap();
        let crc = crc32fast::hash(body.as_bytes());
        let record = format!("{{\"seq\":5,\"crc\":{crc},\"op\":{body}}}");
        let mut line = Vec::from(b"torn fragment" as &[u8]);
        let fragment = line.len();
        line.extend_from_slice(record.as_bytes());
        assert_eq!(resync(&line, 4, &mut MAX_OPEN_SCAN.clone()).map(|(at, (seq, _))| (at, seq)), Some((fragment, 5)));
    }
}

#[cfg(test)]
mod tests_format_table {
    use super::*;

    /// The `*_FORMAT_VERSION` constants declared in `source`, as `(name, number)`. A declaration whose value is not
    /// a plain number is returned as the error.
    fn format_version_constants(source: &str) -> std::result::Result<Vec<(&str, u32)>, String> {
        source
            .lines()
            .filter_map(|line| line.split_once("const "))
            .filter(|(visibility, _)| visibility.is_empty() || visibility.starts_with("pub"))
            .filter_map(|(_, declaration)| declaration.split_once(':'))
            .filter(|(name, _)| name.ends_with("_FORMAT_VERSION"))
            .map(|(name, rest)| {
                let value = rest.split_once('=').and_then(|(_, value)| value.split_once(';'));
                value.and_then(|(value, _)| value.trim().parse::<u32>().ok()).map(|number| (name, number)).ok_or_else(|| name.to_string())
            })
            .collect()
    }

    /// Two branches that each add a format change bump `VERSION` the same way; a merge must not keep
    /// two changes on one number, or an older build opens the library and rejects the other's records.
    #[test]
    fn format_version_constants_are_distinct_and_end_at_version() {
        // Read from the source, so that a new constant cannot be left out of the check.
        let constants = format_version_constants(include_str!("journal.rs"));
        let mut numbers: Vec<u32> = constants.iter().flatten().map(|(_, number)| *number).collect();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(constants.as_ref().map(Vec::len), Ok(numbers.len()), "two format changes share a number: {constants:?}");
        assert_eq!(numbers.last().copied(), Some(VERSION), "the newest format change is not VERSION");
    }

    #[test]
    fn format_version_constants_are_read_with_any_visibility() {
        let source = "const A_FORMAT_VERSION: u32 = 1;\npub(crate) const B_FORMAT_VERSION: u32 = 2; // note\npub const VERSION: u32 = 2;\n";
        assert_eq!(format_version_constants(source), Ok(vec![("A_FORMAT_VERSION", 1), ("B_FORMAT_VERSION", 2)]));
        assert_eq!(format_version_constants("const C_FORMAT_VERSION: u32 = VERSION;\n"), Err("C_FORMAT_VERSION".to_string()));
    }
}
