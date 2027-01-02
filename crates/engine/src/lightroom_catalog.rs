//! Direct, read-only Lightroom Classic catalog import. SQLite pages are read in Rust;
//! Lightroom, Python and a C SQLite runtime are not needed. Original paths stay in place.
//! Raw settings are archived before mutation; mapped edits are approximations, not Adobe renders.
use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::import::{CatalogScans, ScanRead, TurnedLook, Unmeasured};
use crate::lightroom_sqlite::{Database, FileSource, LiveTable, TableError, Value as SqlValue};
use lightcraft_catalog::{Album, Flag, Op, Photo, PhotoId, Source};
use lightcraft_geom::Orientation;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod file_types;
pub use file_types::{FileTypes, parse_file_types, types_only};

pub(crate) type Row = BTreeMap<String, Value>;
/// Largest catalog database or WAL read into memory (4 GiB). The whole file is held in RAM, so the cap stays finite.
const MAX_FILE: u64 = 1 << 32;
/// The longest XMP packet kept for one image (what a compressed one may expand to).
const MAX_XMP_PACKET: usize = 16 << 20;
/// Most decoded XMP bytes kept across all rows of `Adobe_AdditionalMetadata` (2 GiB). Real catalogs fit
/// comfortably; past this total, remaining packets are left out without being inflated and reported once.
const MAX_XMP_TOTAL: usize = 2 << 30;
/// What the row maps of one table may hold, all together: each entry counts its column name (every row owns a copy)
/// and [`ROW_ENTRY_OVERHEAD`]. Without it a table with a huge column name, or thousands of columns, would turn
/// compact records into gigabytes of maps.
const MAX_ROW_BYTES: usize = 2 << 30;
/// What a map entry costs besides its column name (the key's `String`, the value and the tree node, roughly).
const ROW_ENTRY_OVERHEAD: usize = 64;

/// Charges one entry named `column` to `used`, which may not go past `limit`; `table` names the culprit.
fn charge_entry(used: &mut usize, column: &str, limit: usize, table: &str) -> Result<(), TableError> {
    *used = used.saturating_add(column.len()).saturating_add(ROW_ENTRY_OVERHEAD);
    if *used > limit {
        return Err(TableError::TooLarge(format!("{table}: the rows are too large to import (columns or column names too big)")));
    }
    Ok(())
}
/// Keyword paths kept for the photos of one catalog, all together (a million photos at ~1 KB of paths each still fit).
const MAX_KEYWORD_BYTES: usize = 1 << 30;
/// Deepest keyword or collection hierarchy followed; a deeper chain is cut there.
const MAX_DEPTH: usize = 64;

/// The catalog at `path` can't be read (it is missing, not allowed, too large or changing): an
/// error naming it, not "invalid parameters".
fn unreadable(path: &Path, why: impl std::fmt::Display) -> crate::EngineError {
    crate::EngineError::Other(format!("the Lightroom catalog {} can't be read: {why}", path.display()))
}

/// The catalog at `path` is read but isn't a whole catalog (its database or a table it needs is
/// broken): an error naming it.
fn damaged(path: &Path, why: impl std::fmt::Display) -> crate::EngineError {
    crate::EngineError::Other(format!("the Lightroom catalog {} is damaged: {why}", path.display()))
}

fn text<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(Value::as_str).unwrap_or("")
}
/// The record a row's `k` column names: its value as a whole number, or `None` when that is missing, NULL, text, a
/// fraction or out of `i64` range. [`number`] reads a missing, NULL or text value as 0, naming the record whose `id_local` is 0, and
/// truncates a fraction (1.5 names record 1).
fn id_of(r: &Row, k: &str) -> Option<i64> {
    let n = r.get(k)?.as_number()?;
    // An integer is read exactly, as [`number`] reads the `id_local` it names: through f64 two ids past 2^53 can be one.
    if let Some(id) = n.as_i64() {
        return Some(id);
    }
    let f = n.as_f64()?;
    // (2^63 is the first value past i64::MAX; a cast would saturate onto a real id)
    (f.fract() == 0.0 && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0).then_some(f as i64)
}
/// A row's `k` column as a whole number: an integer exactly, a fraction truncated, and 0 when it is missing, NULL or text.
fn number(r: &Row, k: &str) -> i64 {
    let Some(v) = r.get(k) else { return 0 };
    v.as_i64().unwrap_or_else(|| v.as_f64().filter(|n| n.is_finite()).unwrap_or(0.0) as i64)
}

pub(crate) fn number_for_job(r: &Row, k: &str) -> i64 {
    number(r, k)
}
/// The photo a side-table row (captions, develop settings, XMP, keywords, history, snapshots, collection members) belongs to:
/// its `image` ([`id_of`]). [`number`] would read a missing, NULL or text one as 0, giving the row to a photo whose
/// `id_local` is 0, and 2.5 as 2, giving it to photo 2.
fn image_of(r: &Row) -> Option<i64> {
    id_of(r, "image")
}
/// `rows` of `table` with the photo each belongs to ([`image_of`]). Rows that name no photo are left out, with one
/// warning for the table.
fn by_image(table: &str, rows: Vec<Row>, warnings: &mut Vec<String>) -> Vec<(i64, Row)> {
    let total = rows.len();
    let keyed: Vec<_> = rows.into_iter().filter_map(|r| Some((image_of(&r)?, r))).collect();
    warn_unkeyed(table, total - keyed.len(), "skipped", warnings);
    keyed
}
/// One warning for the `count` rows of `table` whose `image` names no photo; `outcome` says what became of them.
fn warn_unkeyed(table: &str, count: usize, outcome: &str, warnings: &mut Vec<String>) {
    match count {
        0 => {}
        1 => warnings.push(format!("{table}: 1 record {outcome}; its image is not a photo id")),
        n => warnings.push(format!("{table}: {n} records {outcome}; their image is not a photo id")),
    }
}
pub(crate) fn key(path: &str) -> String {
    let path = path.replace('\\', "/");
    if cfg!(windows) { path.to_lowercase() } else { path }
}

fn source_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } => Some(path),
        _ => None,
    }
}

struct Reader {
    db: Database,
    tables: Vec<LiveTable>,
}
/// Most bytes of history-step or snapshot settings decoded from one table. They are only archived, and an archive
/// holds at most [`crate::lightroom_archive::MAX_ARCHIVE_BYTES`] of JSON, so this keeps all a catalog can archive while
/// a hostile one can't make the reader allocate without bound (each row alone may decode to 16 MiB).
const MAX_DECODED_SETTINGS: usize = crate::lightroom_archive::MAX_ARCHIVE_BYTES as usize;

/// The column of table `name` that Lightroom Classic 13 and later store as compressed text (see [`decode_compressed`]),
/// and what a warning calls one and several of its rows.
fn compressed_settings(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match name {
        "Adobe_libraryImageDevelopHistoryStep" => Some(("text", "history step", "history steps")),
        "Adobe_libraryImageDevelopSnapshot" => Some(("text", "snapshot", "snapshots")),
        _ => None,
    }
}

impl Reader {
    fn has(&self, name: &str) -> bool {
        self.tables.iter().any(|t| t.name == name)
    }

    /// The rows of table `name` (none when it is not in the catalog); an error says what is wrong
    /// with the table, the caller names it.
    fn table(&self, name: &str, warnings: &mut Vec<String>) -> Result<Vec<Row>, TableError> {
        self.table_within(name, MAX_DECODED_SETTINGS, warnings)
    }

    /// The rows of table `name` (none when it is not in the catalog). Its compressed settings column
    /// ([`compressed_settings`]) is decoded within `budget` bytes for the whole table: each value is charged its declared
    /// length before it is inflated, even one that then fails to decode. A value that can't be decoded is left out of
    /// its row with a warning naming the image (or the table, when the row names no photo), and those past the budget
    /// with one warning for all. Other BLOB columns are always left out.
    fn table_within(&self, name: &str, budget: usize, warnings: &mut Vec<String>) -> Result<Vec<Row>, TableError> {
        let Some(t) = self.tables.iter().find(|t| t.name == name) else { return Ok(Vec::new()) };
        let columns = t.column_names.as_ref().ok_or("cannot read its columns")?;
        let rows = self.db.read_table(t.rootpage, columns.len())?;
        if rows.len() > 1_000_000 {
            return Err(TableError::TooLarge("more than one million records".into()));
        }
        let compressed = compressed_settings(name);
        let mut left = budget;
        let mut over_budget = 0usize;
        let mut row_bytes = 0usize;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let mut row = Row::new();
            let mut settings = None;
            for (column, value) in columns.iter().zip(r.values) {
                let value = match value {
                    // a NULL (also what a record shorter than the schema is padded with) is the same as no entry
                    // for every reader here, and costs nothing, however many columns the table has
                    SqlValue::Null => continue,
                    SqlValue::Integer(n) => json!(n),
                    SqlValue::Real(n) => json!(n),
                    SqlValue::Text(s) => json!(s),
                    SqlValue::Blob(bytes) => {
                        if compressed.is_some_and(|(settings_column, _, _)| settings_column == column) {
                            settings = Some((column, bytes));
                        }
                        // Other opaque Lightroom payloads never become JSON byte arrays.
                        continue;
                    }
                };
                charge_entry(&mut row_bytes, column, MAX_ROW_BYTES, name)?;
                row.insert(column.clone(), value);
            }
            if let (Some((column, bytes)), Some((_, what, _))) = (settings, compressed) {
                // charged at its declared length before it is inflated (which never goes past that length), so
                // a row that then fails to decode counts too; past the budget, the rest aren't inflated at all
                let declared = compressed_len(&bytes);
                if declared.is_some_and(|n| over_budget > 0 || n > left) {
                    over_budget += 1;
                } else {
                    left -= declared.unwrap_or(0);
                    match decode_compressed(&bytes, "settings") {
                        Ok(text) => {
                            charge_entry(&mut row_bytes, column, MAX_ROW_BYTES, name)?;
                            row.insert(column.clone(), Value::String(text));
                        }
                        Err(why) => {
                            // as in `xmp_table_within`: a row that names no photo is reported under its table, and
                            // is skipped (`by_image` leaves it out), not archived
                            let (label, outcome) = match image_of(&row) {
                                Some(image) => (format!("image {image}"), "its settings are not archived"),
                                None => (name.to_string(), "skipped"),
                            };
                            warnings.push(format!("{label}: {what} {}: {why}; {outcome}", number(&row, "id_local")));
                        }
                    }
                }
            }
            out.push(row);
        }
        if let (Some((_, one, many)), 1..) = (compressed, over_budget) {
            let what = if over_budget == 1 { one } else { many };
            warnings.push(format!("the settings of {over_budget} {what} are not archived: more than {} MiB of settings in {name}", budget >> 20));
        }
        Ok(out)
    }

    /// The catalog's `Adobe_storeProviderID` (a UUID), kept by Lightroom in its backups; `None`
    /// when the table or the value is missing or doesn't look like an id.
    fn catalog_id(&self) -> Option<String> {
        let rows = self.table("Adobe_variablesTable", &mut Vec::new()).ok()?;
        let row = rows.iter().find(|r| text(r, "name") == "Adobe_storeProviderID")?;
        let id = text(row, "value").trim();
        (!id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| id.to_string())
    }

    /// The rows of table `name`, or none when the catalog hasn't that table or it can't be read (with a warning).
    fn optional_table(&self, name: &str, warnings: &mut Vec<String>) -> Vec<Row> {
        self.table_if_read(name, &[], warnings).unwrap_or_default()
    }

    /// [`Self::optional_table`], telling a table that was read and is empty from one that wasn't read (`None`). One
    /// without the columns it `needs` says nothing, also when it is empty: it is skipped with a warning.
    fn table_if_read(&self, name: &str, needs: &[&str], warnings: &mut Vec<String>) -> Option<Vec<Row>> {
        let columns = self.tables.iter().find(|t| t.name == name)?.column_names.as_deref();
        if let Some(missing) = columns.and_then(|columns| needs.iter().find(|n| !columns.iter().any(|c| c == *n))) {
            warnings.push(format!("skipping optional Lightroom table {name}: it has no {missing} column"));
            return None;
        }
        self.table(name, warnings).inspect_err(|error| warnings.push(format!("skipping optional Lightroom table {name}: {error}"))).ok()
    }

    fn xmp_table(&self, cancel: &AtomicBool) -> Result<(Vec<Row>, Vec<String>), TableError> {
        self.xmp_table_within(MAX_XMP_PACKET, MAX_XMP_TOTAL, cancel)
    }

    /// The `Adobe_AdditionalMetadata` rows. A packet past `max_packet` decoded bytes is left off
    /// its row and named in the warnings. Decoded XMP across the whole table is bounded by
    /// `max_total` bytes: each packet is charged before it is inflated, and packets past the
    /// budget are left out without being inflated and reported in one summary warning.
    fn xmp_table_within(&self, max_packet: usize, max_total: usize, cancel: &AtomicBool) -> Result<(Vec<Row>, Vec<String>), TableError> {
        let Some(t) = self.tables.iter().find(|t| t.name == "Adobe_AdditionalMetadata") else { return Ok((Vec::new(), Vec::new())) };
        let columns = t.column_names.as_ref().ok_or("cannot read its columns")?;
        let rows = self.db.read_table(t.rootpage, columns.len())?;
        if rows.len() > 1_000_000 {
            return Err(TableError::TooLarge("more than one million records".into()));
        }
        let mut warnings = Vec::new();
        let mut left = max_total;
        let mut over_budget = 0usize;
        let mut row_bytes = 0usize;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            ensure_read_active(cancel).map_err(|e| e.to_string())?;
            let mut mapped = Row::new();
            let mut errors = Vec::new();
            for (column, value) in columns.iter().zip(row.values) {
                let value = match value {
                    // as in `table_within`: a NULL (or padding) is no entry
                    SqlValue::Null => None,
                    SqlValue::Integer(n) => Some(json!(n)),
                    SqlValue::Real(n) => Some(json!(n)),
                    SqlValue::Text(s) if column == "xmp" => {
                        if s.len() > max_packet {
                            errors.push(format!("the XMP packet exceeds {} MiB; it is left out", max_packet >> 20));
                            None
                        } else if s.len() > left {
                            over_budget += 1;
                            None
                        } else {
                            left -= s.len();
                            Some(json!(s))
                        }
                    }
                    SqlValue::Text(s) => Some(json!(s)),
                    SqlValue::Blob(bytes) if column == "xmp" => {
                        // check the declared size against both per-packet and catalog-wide budgets before inflating
                        let declared = bytes.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map_or(0, |s| u32::from_be_bytes(s) as usize);
                        if declared > max_packet {
                            errors.push(format!("the XMP packet exceeds {} MiB; it is left out", max_packet >> 20));
                            None
                        } else if declared > left {
                            over_budget += 1;
                            None
                        } else {
                            left -= declared;
                            match decode_compressed(&bytes, "XMP") {
                                Ok(packet) if packet.len() <= max_packet => Some(Value::String(packet)),
                                Ok(_) => {
                                    errors.push(format!("the XMP packet exceeds {} MiB; it is left out", max_packet >> 20));
                                    None
                                }
                                Err(error) => {
                                    errors.push(error);
                                    None
                                }
                            }
                        }
                    }
                    SqlValue::Blob(_) => None,
                };
                if let Some(value) = value {
                    charge_entry(&mut row_bytes, column, MAX_ROW_BYTES, "Adobe_AdditionalMetadata")?;
                    mapped.insert(column.clone(), value);
                }
            }
            // a row that names no photo is skipped with the table's warning; its error is not one of photo 0's
            let label = image_of(&mapped).map_or_else(|| "Adobe_AdditionalMetadata".to_string(), |image| format!("image {image}"));
            warnings.extend(errors.into_iter().map(|error| format!("{label}: {error}")));
            out.push(mapped);
        }
        if over_budget > 0 {
            let what = if over_budget == 1 { "XMP packet" } else { "XMP packets" };
            warnings.push(format!("{over_budget} {what} left out: more than {} MiB of XMP metadata in Adobe_AdditionalMetadata", max_total >> 20));
        }
        Ok((out, warnings))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogPhoto {
    pub source_id: i64,
    pub uuid: String,
    pub path: String,
    pub image: Row,
    pub settings: String,
    /// Lightroom marks the settings as the photo's untouched defaults
    /// (`Adobe_imageDevelopSettings.hasDevelopAdjustmentsEx` = -1): it imports with the settings
    /// a file import gives it, and of `settings` only the crop applies (Lightroom doesn't count a crop as an
    /// adjustment); the rest is archived.
    #[serde(default)]
    pub untouched: bool,
    pub xmp: String,
    pub keywords: Vec<String>,
    pub history: Vec<Row>,
    pub snapshots: Vec<Row>,
    /// The caption Lightroom shows, from its `AgLibraryIPTC` table: it can be missing from the cached XMP packet
    /// ([`CatalogPhoto::xmp`]) Lightroom keeps for the image (issue #4043). Empty when the table has none.
    #[serde(default)]
    pub caption: String,
    /// Whether `path` may be looked at (derived when the catalog is read; not archived).
    #[serde(skip)]
    pub original: Original,
}

/// Whether the original a catalog lists may be looked at. Its path is resolved with the catalog
/// as the document ([`crate::doc_path::resolve`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Original {
    /// `path` is a local file path, or one on the network share the catalog is on.
    Local,
    /// `path` is not a path on this computer (a catalog made on another system): the photo is
    /// kept as an offline record for later relinking, and the path is not looked at.
    #[default]
    NotHere,
    /// `path` is refused (why): it is on another computer or a device, or its folder or file name
    /// is an absolute path. The photo is reported missing and not added to the library.
    Refused(String),
}

impl CatalogPhoto {
    /// Whether the original is a file here; only a [`Original::Local`] path is looked at.
    pub fn original_is_file(&self) -> bool {
        self.original == Original::Local && Path::new(&self.path).is_file()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogImport {
    pub source: String,
    /// The catalog's own id (`Adobe_storeProviderID` in `Adobe_variablesTable`), the same in the
    /// catalog and in every backup of it, so a backup's collections match those of an earlier import
    /// of the catalog (issue #2592). `None` when the catalog has none.
    #[serde(default)]
    pub catalog_id: Option<String>,
    /// Where the catalog was when it isn't `source`: for a backup zip, the `.lrcat` it was backed up
    /// from. Collections imported by earlier releases are keyed on that path, so a backup still finds
    /// them. `None` when the catalog was read where it is.
    #[serde(default)]
    pub catalog_path: Option<String>,
    pub photos: Vec<CatalogPhoto>,
    pub collections: Vec<Row>,
    pub members: Vec<Row>,
    pub collection_content: Vec<Row>,
    pub warnings: Vec<String>,
    /// Catalog images left out because their records are incomplete or contradictory; reported as data
    /// (not text) so each front end can say so in its own language.
    #[serde(default)]
    pub skipped: Vec<SkippedImage>,
    /// The records of the images in `skipped`, kept for the recovery archive and to tell a copy of a
    /// skipped virtual copy from one whose master is gone. One whose file, folder or root record is
    /// gone, or whose path is empty, has an empty `path`; one with the id of another image has only
    /// its own row, since what the catalog keeps under that id goes to that image, and so has one
    /// whose id names no image: its `source_id` is 0, which no virtual copy names as its master.
    #[serde(skip)]
    pub skipped_photos: Vec<CatalogPhoto>,
    /// Whether the catalog's keywords and their assignments were read. Then a photo without any has none in Lightroom;
    /// otherwise (the catalog lacks the tables, or they were skipped with a warning) nothing is known of its keywords.
    #[serde(default)]
    pub keywords_read: bool,
    /// The same for captions ([`CatalogPhoto::caption`]).
    #[serde(default)]
    pub captions_read: bool,
}

/// A catalog image that was not imported, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedImage {
    /// The image's `Adobe_images.id_local`; `None` when that names no image ([`SkipReason::InvalidId`]).
    pub image: Option<i64>,
    pub reason: SkipReason,
}

/// Why a catalog image was not imported. Incomplete records, which Lightroom leaves behind and
/// ignores, refer to a record that is gone or empty: every reason up to [`SkipReason::MissingMaster`]
/// (a virtual copy whose master is gone). Contradictory ones, [`SkipReason::MasterIsCopy`] and
/// [`SkipReason::DuplicateId`], conflict with another record of a damaged catalog. A record with
/// [`SkipReason::InvalidId`] can't be told apart from others at all. The desktop result window counts
/// the three kinds on a line each. Any of them costs that image, not the import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// Its `AgLibraryFile` record is gone, or its `rootFile` is not a whole number.
    MissingFile,
    /// Its file's `AgLibraryFolder` record is gone, or the file's `folder` is not a whole number.
    MissingFolder,
    /// Its folder's `AgLibraryRootFolder` record is gone, or the folder's `rootFolder` is not a whole number.
    MissingRoot,
    /// Its file name or root folder path is empty.
    IncompletePath,
    /// A virtual copy whose master was skipped.
    MasterSkipped,
    /// A virtual copy whose master is not in the catalog.
    MissingMaster,
    /// A virtual copy whose master is itself a virtual copy (or the copy itself).
    MasterIsCopy,
    /// An image whose id another image of the catalog keeps: the first one with it that can be imported.
    DuplicateId,
    /// An image whose id is not a whole number (NULL, text or a fraction) or is out of `i64` range.
    InvalidId,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct ImportIndex {
    pub(crate) photos: BTreeMap<String, u64>,
    pub(crate) collections: BTreeMap<String, u64>,
    /// The catalog id (`Adobe_storeProviderID`) each collection key was recorded for, when the
    /// import had one: a path key of one catalog never matches another catalog that later sits at
    /// the same path. Keys without an owner (earlier releases, catalogs without an id) match any.
    #[serde(default)]
    pub(crate) collection_owners: BTreeMap<String, String>,
}

impl ImportIndex {
    fn collection_keys(&self) -> Self {
        Self { collections: self.collections.clone(), collection_owners: self.collection_owners.clone(), ..Self::default() }
    }
}

/// The library's record of earlier imports (`Interop/lightroom-index.json`; none yet: empty). An
/// error names the file: it is the library's, not the catalog's.
pub(crate) fn load_index(path: Option<&Path>) -> crate::Result<ImportIndex> {
    match path {
        Some(path) => {
            let failed = |why: String| crate::EngineError::Other(format!("can't read the Lightroom import index {}: {why}", path.display()));
            let file = match std::fs::File::open(path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ImportIndex::default()),
                Err(e) => return Err(failed(e.to_string())),
            };
            if file.metadata().map_err(|e| failed(e.to_string()))?.len() > 16 * 1024 * 1024 {
                return Err(failed("it exceeds 16 MiB".into()));
            }
            let mut bytes = Vec::new();
            use std::io::Read;
            file.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes).map_err(|e| failed(e.to_string()))?;
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(failed("it exceeds 16 MiB".into()));
            }
            serde_json::from_slice(&bytes).map_err(|e| failed(format!("it is damaged: {e}")))
        }
        None => Ok(ImportIndex::default()),
    }
}

fn identity(data: &CatalogImport, photo: &CatalogPhoto) -> String {
    if photo.uuid.is_empty() {
        format!("{}:{}", key(data.catalog_path.as_deref().unwrap_or(&data.source)), photo.source_id)
    } else {
        photo.uuid.clone()
    }
}

impl CatalogImport {
    /// Leave `photo` out of the import: listed in `skipped` with the `reason`, and kept for the archive.
    fn skip(&mut self, photo: CatalogPhoto, reason: SkipReason) {
        let image = (reason != SkipReason::InvalidId).then_some(photo.source_id);
        self.skipped.push(SkippedImage { image, reason });
        self.skipped_photos.push(photo);
    }

    /// [`Self::skip`] every photo that `reason` gives a reason for.
    fn skip_where(&mut self, mut reason: impl FnMut(&CatalogPhoto) -> Option<SkipReason>) {
        let mut reasons = Vec::new();
        let photos: Vec<CatalogPhoto> = self
            .photos
            .extract_if(.., |p| {
                let why = reason(p);
                reasons.extend(why);
                why.is_some()
            })
            .collect();
        for (photo, reason) in photos.into_iter().zip(reasons) {
            self.skip(photo, reason);
        }
    }
}

/// Leave out the catalog's contradictory images, so one bad record costs that record and not the
/// import (#1588): an image with an id an earlier image has, and a virtual copy whose master is not
/// in the catalog or is itself a virtual copy. Called on the whole catalog, before it is archived,
/// narrowed to the chosen file types or split into batches: a master is then never missing only
/// because it is in another batch or wasn't chosen.
pub(crate) fn skip_inconsistent_records(data: &mut CatalogImport) {
    let mut seen = HashSet::new();
    data.skip_where(|p| (!seen.insert(p.source_id)).then_some(SkipReason::DuplicateId));
    // (`masterImage` is 0 for a master)
    let ids = |photos: &[CatalogPhoto], copies: bool| -> HashSet<i64> {
        photos.iter().filter(|p| (number(&p.image, "masterImage") != 0) == copies).map(|p| p.source_id).collect()
    };
    let (masters, copies, skipped_copies) = (ids(&data.photos, false), ids(&data.photos, true), ids(&data.skipped_photos, true));
    data.skip_where(|p| match number(&p.image, "masterImage") {
        0 => None,
        master if masters.contains(&master) => None,
        // (a copy already skipped with its own master is still a copy, not a missing record)
        master if copies.contains(&master) || skipped_copies.contains(&master) => Some(SkipReason::MasterIsCopy),
        _ => Some(SkipReason::MissingMaster),
    });
}

/// Cut each loop among `parents` (a record's id to its parent's, 0 for none), and give the records it
/// was cut at, which are now at the top level. A loop is cut once, at its oldest record (the lowest id:
/// Lightroom numbers records as they are made, so it is most likely the loop's real top). Each chain is
/// followed once.
fn cut_loops(parents: &mut HashMap<i64, i64>) -> HashSet<i64> {
    let ids: Vec<i64> = parents.keys().copied().collect();
    let mut cut = HashSet::new();
    // a record met again on the chain being followed closes a loop
    let mut done = HashSet::new();
    for start in ids {
        let mut chain = Vec::new();
        let mut on_chain = HashMap::new();
        let mut at = start;
        while at != 0 && !done.contains(&at) {
            let Some(&parent) = parents.get(&at) else { break };
            if let Some(&i) = on_chain.get(&at) {
                if let Some(&top) = chain.get(i..).and_then(|looped: &[i64]| looped.iter().min()) {
                    parents.insert(top, 0);
                    cut.insert(top);
                }
                break;
            }
            on_chain.insert(at, chain.len());
            chain.push(at);
            at = parent;
        }
        done.extend(chain);
    }
    cut
}

/// The collections whose parent link must go for the hierarchy to be a tree no deeper than
/// [`MAX_DEPTH`], and why. A loop is cut as [`cut_loops`] does; a chain too deep is cut every
/// [`MAX_DEPTH`] levels from its top, the collection there going to the top level. Each chain is
/// followed once.
fn collection_cuts(collections: &[&Row]) -> HashMap<i64, &'static str> {
    let mut parents: HashMap<i64, i64> = collections.iter().map(|r| (number(r, "id_local"), number(r, "parent"))).collect();
    let ids: Vec<i64> = collections.iter().map(|r| number(r, "id_local")).filter(|id| *id != 0).collect();
    let mut cut: HashMap<i64, &'static str> = cut_loops(&mut parents).into_iter().map(|id| (id, "its parent collections form a loop")).collect();
    // depth from the top, now that no chain loops (bounded all the same)
    let mut depth: HashMap<i64, usize> = HashMap::new();
    for &start in &ids {
        let mut chain = Vec::new();
        let mut at = start;
        let top = loop {
            if let Some(&known) = depth.get(&at) {
                break known + 1;
            }
            match parents.get(&at) {
                Some(&parent) if at != 0 && chain.len() <= ids.len() => {
                    chain.push(at);
                    at = parent;
                }
                // `chain`'s last collection is at the top level
                _ => break 0,
            }
        };
        for (i, id) in chain.into_iter().rev().enumerate() {
            depth.insert(id, top + i);
        }
    }
    for (id, d) in depth {
        if d > 0 && d.is_multiple_of(MAX_DEPTH) {
            cut.insert(id, "it is nested more than 64 collections deep");
        }
    }
    cut
}

fn bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len > MAX_FILE {
        return Err("catalog or WAL exceeds 4 GiB import limit".into());
    }
    let mut out = Vec::new();
    // Reserve the exact size up front: growing by doubling would briefly need about twice the catalog's size.
    let wanted = usize::try_from(len).map_err(|_| "catalog is too large for this platform".to_string())?;
    out.try_reserve_exact(wanted).map_err(|_| "not enough memory to read the catalog".to_string())?;
    f.take(MAX_FILE + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > MAX_FILE {
        return Err("catalog grew beyond import limit".into());
    }
    Ok(out)
}

fn xmp(v: Option<&Value>) -> Result<String, String> {
    match v {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Array(a)) if !a.is_empty() => {
            let b: Vec<u8> = a.iter().filter_map(|n| n.as_u64().and_then(|n| u8::try_from(n).ok())).collect();
            let size = b.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map(u32::from_be_bytes).ok_or("truncated XMP header")?;
            if size > 16 << 20 {
                return Err("XMP packet exceeds 16 MiB".into());
            }
            let compressed = b.get(4..).ok_or("truncated XMP")?;
            let decoded = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(compressed, 16 << 20).map_err(|_| "invalid compressed XMP")?;
            if decoded.len() != size as usize {
                return Err("XMP packet length mismatch".into());
            }
            String::from_utf8(decoded).map_err(|e| e.to_string())
        }
        _ => Ok(String::new()),
    }
}

/// The decoded length [`decode_compressed`] reads from `bytes`' header, when it has one of at most 16 MiB.
fn compressed_len(bytes: &[u8]) -> Option<usize> {
    let size = bytes.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map(u32::from_be_bytes)?;
    usize::try_from(size).ok().filter(|size| *size <= 16 << 20)
}

/// Lightroom's compressed text (`Adobe_AdditionalMetadata.xmp`, and history-step and snapshot settings since Lightroom
/// Classic 13): the decoded length as 4 big-endian bytes, then a zlib stream, at most 16 MiB decoded. Errors name it
/// `what`.
fn decode_compressed(bytes: &[u8], what: &str) -> Result<String, String> {
    if bytes.len() < 4 {
        return Err(format!("truncated {what} header"));
    }
    let size = compressed_len(bytes).ok_or_else(|| format!("{what} longer than 16 MiB"))?;
    // inflated no further than its declared length: a stream that goes on is invalid, at no more cost than a valid one
    let decoded = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes.get(4..).ok_or_else(|| format!("truncated {what}"))?, size)
        .map_err(|_| format!("invalid compressed {what}"))?;
    if decoded.len() != size {
        return Err(format!("{what} length mismatch"));
    }
    String::from_utf8(decoded).map_err(|e| format!("{what} not UTF-8: {e}"))
}

// SQLite file format §4: validate the live checksum chain in constant space, then overlay
// only its last committed prefix (shared in craft-sqlite). The forensic timeline materializes
// EVERY historical database snapshot; it must never be used to validate a large, actively used
// catalog.
fn committed_wal_len(main: &[u8], wal: &[u8]) -> Result<usize, String> {
    craft_sqlite::wal::committed_prefix_len(main, wal).map_err(String::from)
}

/// Where a root folder is when its `absolutePath` isn't a folder here (the catalog came from
/// another computer): `relativePathFromCatalog`, which Lightroom records for roots on the
/// catalog's volume, resolved against the catalog's folder, if that is a folder. Both paths are
/// looked at only when [`crate::doc_path::resolve`] follows them.
fn relocated_root(absolute: &str, relative: &str, catalog: &Path) -> Option<PathBuf> {
    if relative.is_empty() || !Path::new(relative).is_relative() || crate::doc_path::resolve(absolute, Some(catalog)).is_ok_and(|p| p.is_dir()) {
        return None;
    }
    crate::doc_path::resolve(relative, Some(catalog)).ok().filter(|dir| dir.is_dir())
}

/// Whether a folder path or file name from the catalog is absolute: `Path::join` would put it in
/// place of the root folder.
fn is_absolute_part(part: &str) -> bool {
    let bytes = part.as_bytes();
    part.starts_with(['/', '\\'])
        || (bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':'))
        || Path::new(part).is_absolute()
}

/// The path of an original under `root` and whether it may be looked at, resolved with the
/// catalog at `catalog` as the document.
fn original_path(root: &str, folder: &str, name: &str, catalog: &Path) -> (String, Original) {
    let stored = Path::new(root).join(folder).join(name).to_string_lossy().to_string();
    if is_absolute_part(folder) || is_absolute_part(name) {
        return (stored, Original::Refused("its folder or file name is an absolute path".into()));
    }
    match crate::doc_path::resolve(&stored, Some(catalog)) {
        Ok(found) => (found.to_string_lossy().to_string(), Original::Local),
        Err(crate::doc_path::NotFollowed::NotHere) => (stored, Original::NotHere),
        Err(crate::doc_path::NotFollowed::Refused(why)) => (stored, Original::Refused(why.to_string())),
    }
}

/// Inspect `.lrcat` plus committed WAL pages without modifying either source file.
pub fn read(path: &Path) -> crate::Result<CatalogImport> {
    let cancel = AtomicBool::new(false);
    let total = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    read_with_progress(path, &cancel, &total, &done)
}

/// Read a Lightroom Classic catalog for import, counting the tables read in `total` / `done` and
/// stopping when `cancel` is set ([`crate::EngineError::Cancelled`]). A bad record costs that
/// record, not the read: images whose records are incomplete or contradictory are left out and
/// listed in [`CatalogImport::skipped`], a looping keyword hierarchy is cut with a warning (a looping
/// collection hierarchy is cut, with its warning, when the import adds its albums). Only a catalog
/// that can't be read, or whose database or required tables are broken, is an error, naming the file.
pub fn read_with_progress(path: &Path, cancel: &AtomicBool, total: &AtomicUsize, done: &AtomicUsize) -> crate::Result<CatalogImport> {
    read_source(path, None, cancel, total, done)
}

/// Where a Lightroom backup's catalog is unpacked while it is read: the open library's `Interop/`
/// folder (on the library's disk), or `None` for the system's temporary folder.
pub fn backup_temp_root(s: &crate::Session) -> Option<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Interop"))
}

/// [`read_with_progress`] of a catalog or of a Lightroom catalog backup (`.zip`, issue #2592): a
/// backup's catalog is unpacked into a private folder under `temp_root` (else the system's temporary
/// folder), read, and removed again ([`crate::lightroom_backup`]). Paths the catalog records
/// relative to itself are taken from where the catalog was before it was backed up. An error names
/// the file given, the backup and not its unpacked catalog.
pub fn read_source(
    path: &Path,
    temp_root: Option<&Path>,
    cancel: &AtomicBool,
    total: &AtomicUsize,
    done: &AtomicUsize,
) -> crate::Result<CatalogImport> {
    // 13 catalog tables, the optional IPTC table (captions, #4043) and one last stage (archive, index); ImportJob adds one unit
    // per original path.
    total.store(15, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);
    ensure_read_active(cancel)?;
    if crate::lightroom_backup::is_backup(path) {
        let root = temp_root.map_or_else(std::env::temp_dir, Path::to_path_buf);
        let extracted = crate::lightroom_backup::extract(path, &root, cancel);
        // (a cancelled unpacking is not a backup that can't be read)
        ensure_read_active(cancel)?;
        let extracted = extracted.map_err(|e| unreadable(path, e))?;
        let (document, known) = crate::lightroom_backup::original_catalog(path, &extracted.entry);
        let mut data = read_file(&extracted.catalog, &document, path, cancel, done)?;
        if !known {
            // only a guess: it resolves relative paths, but never names the catalog
            data.catalog_path = None;
        }
        return Ok(data);
    }
    read_file(path, path, path, cancel, done)
}

/// Read the catalog file `path`, resolving the paths it records with `document` as the catalog's
/// place and reporting `source` as where it came from; an error names `source`.
fn read_file(path: &Path, document: &Path, source: &Path, cancel: &AtomicBool, done: &AtomicUsize) -> crate::Result<CatalogImport> {
    let before = std::fs::metadata(path).map_err(|e| unreadable(source, e))?;
    // Preserve the native filename when the catalog path cannot be represented as Unicode.
    let mut wal_path = path.as_os_str().to_os_string();
    wal_path.push("-wal");
    let wal_path = PathBuf::from(wal_path);
    let wal_before = std::fs::metadata(&wal_path).ok().map(|m| (m.len(), m.modified().ok()));
    let main = FileSource::open(path).map_err(|e| unreadable(source, e))?;
    let wal_error = |e: String| format!("its write-ahead log {}: {e}", wal_path.display());
    let wal = match std::fs::metadata(&wal_path) {
        Ok(_) => bytes(&wal_path).map_err(|e| unreadable(source, wal_error(e)))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(unreadable(source, wal_error(e.to_string()))),
    };
    let wal_len = committed_wal_len(main.header(), &wal).map_err(|e| damaged(source, wal_error(e)))?;
    ensure_read_active(cancel)?;
    let db = Database::open_file_with_wal(main, &wal[..wal_len]).map_err(|e| damaged(source, format!("not a readable SQLite database: {e}")))?;
    let after = std::fs::metadata(path).map_err(|e| unreadable(source, e))?;
    let wal_after = std::fs::metadata(&wal_path).ok().map(|m| (m.len(), m.modified().ok()));
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() || wal_before != wal_after {
        return Err(unreadable(source, "it changed during reading; close Lightroom and retry"));
    }
    let reader = Reader { tables: db.live_tables().map_err(|e| damaged(source, e))?, db };
    let mut warnings = Vec::new();
    // a table every catalog has: without it, or with it broken, there is nothing to import
    let table = |name: &str, warnings: &mut Vec<String>| -> crate::Result<Vec<Row>> {
        ensure_read_active(cancel)?;
        if !reader.has(name) {
            return Err(crate::EngineError::Other(format!(
                "{} is not a Lightroom Classic catalog (or is damaged): it has no {name} table",
                source.display()
            )));
        }
        let rows = reader.table(name, warnings).map_err(|e| match e {
            TableError::TooLarge(why) => unreadable(source, format!("table {name} is too large to import: {why}")),
            TableError::Damaged(why) => damaged(source, format!("table {name} can't be read: {why}")),
        })?;
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let optional_table = |name: &str, warnings: &mut Vec<String>| -> crate::Result<Vec<Row>> {
        ensure_read_active(cancel)?;
        let rows = reader.optional_table(name, warnings);
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let table_if_read = |name: &str, needs: &[&str], warnings: &mut Vec<String>| -> crate::Result<Option<Vec<Row>>> {
        ensure_read_active(cancel)?;
        let rows = reader.table_if_read(name, needs, warnings);
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let roots: HashMap<_, _> = table("AgLibraryRootFolder", &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let folders: HashMap<_, _> = table("AgLibraryFolder", &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let files: HashMap<_, _> = table("AgLibraryFile", &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    // the caption each image has in Lightroom's own IPTC table (the cached XMP below may not restate it)
    let caption_rows = table_if_read("AgLibraryIPTC", &["image", "caption"], &mut warnings)?;
    let captions_read = caption_rows.is_some();
    let mut captions: HashMap<_, _> = by_image("AgLibraryIPTC", caption_rows.unwrap_or_default(), &mut warnings)
        .into_iter()
        .filter_map(|(image, r)| {
            let caption = text(&r, "caption");
            (!caption.trim().is_empty()).then(|| (image, caption.to_string()))
        })
        .collect();
    let develop_rows = optional_table("Adobe_imageDevelopSettings", &mut warnings)?;
    let develops: HashMap<_, _> = by_image("Adobe_imageDevelopSettings", develop_rows, &mut warnings)
        .into_iter()
        .map(|(image, r)| (image, (text(&r, "text").to_string(), number(&r, "hasDevelopAdjustmentsEx") == -1)))
        .collect();
    ensure_read_active(cancel)?;
    let metadata_table = reader.xmp_table(cancel);
    // (a cancelled read is not a table that can't be read)
    ensure_read_active(cancel)?;
    let (metadata_rows, metadata_warnings) = match metadata_table {
        Ok(result) => result,
        Err(error) => {
            warnings.push(format!("skipping optional Lightroom table Adobe_AdditionalMetadata: {error}"));
            (Vec::new(), Vec::new())
        }
    };
    warnings.extend(metadata_warnings);
    done.fetch_add(1, Ordering::Relaxed);
    let metadata: HashMap<_, _> = by_image("Adobe_AdditionalMetadata", metadata_rows, &mut warnings).into_iter().collect();
    let keyword_rows = table_if_read("AgLibraryKeyword", &["id_local", "name"], &mut warnings)?;
    let names_read = keyword_rows.is_some();
    let keyword_rows: HashMap<_, _> = keyword_rows.unwrap_or_default().into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    // loops are cut once for the whole table, so every photo's keywords are paths in one tree
    let mut keyword_parents: HashMap<i64, i64> = keyword_rows.iter().map(|(id, r)| (*id, number(r, "parent"))).collect();
    let mut unreported_loops = cut_loops(&mut keyword_parents);
    let mut keywords: HashMap<i64, Vec<String>> = HashMap::new();
    // each keyword's path is resolved once, however many photos carry it (so one nested too deep is reported once)
    let mut paths: HashMap<i64, Option<String>> = HashMap::new();
    let mut keyword_bytes = 0usize;
    let keyword_images = table_if_read("AgLibraryKeywordImage", &["image", "tag"], &mut warnings)?;
    let keywords_read = names_read && keyword_images.is_some();
    for (image, r) in by_image("AgLibraryKeywordImage", keyword_images.unwrap_or_default(), &mut warnings) {
        ensure_read_active(cancel)?;
        let tag = number(&r, "tag");
        let path = match paths.get(&tag) {
            Some(p) => p.clone(),
            None => {
                let name = |id: i64| keyword_rows.get(&id).map_or("", |k| text(k, "name"));
                let (parts, top, too_deep) = keyword_path(tag, &keyword_rows, &keyword_parents);
                let p = (!parts.is_empty()).then(|| parts.join("|"));
                if too_deep {
                    let outcome = p.as_ref().map_or("none of them has a name, so it is left out".into(), |p| format!("its path is cut to “{p}”"));
                    warnings.push(format!("keyword “{}”: its parent keywords are nested more than 64 deep; {outcome}", name(tag)));
                }
                if unreported_loops.remove(&top) {
                    warnings.push(format!("keyword “{}”: its parent keywords form a loop; taken as a top-level keyword", name(top)));
                }
                paths.insert(tag, p.clone());
                p
            }
        };
        if let Some(p) = path {
            keyword_bytes = keyword_bytes.saturating_add(p.len());
            if keyword_bytes > MAX_KEYWORD_BYTES {
                return Err(unreadable(source, "its keyword assignments together exceed 1 GiB"));
            }
            keywords.entry(image).or_default().push(p);
        }
    }
    let group = |rows: Vec<(i64, Row)>| {
        let mut out: HashMap<i64, Vec<Row>> = HashMap::new();
        for (image, r) in rows {
            out.entry(image).or_default().push(r);
        }
        out
    };
    let mut root_paths = HashMap::new();
    let mut refused_roots = HashSet::new();
    let mut root_ids: Vec<_> = roots.keys().copied().collect();
    root_ids.sort_unstable();
    for (id, root) in root_ids.iter().filter_map(|id| Some((*id, roots.get(id)?))) {
        let absolute = text(root, "absolutePath");
        let resolved = match relocated_root(absolute, text(root, "relativePathFromCatalog"), document) {
            Some(found) => {
                let found = found.to_string_lossy().to_string();
                warnings.push(format!("root folder {}: {absolute} not found; using {found} (relative to the catalog)", text(root, "name")));
                found
            }
            None => absolute.to_string(),
        };
        if let Err(crate::doc_path::NotFollowed::Refused(why)) = crate::doc_path::resolve(&resolved, Some(document)) {
            warnings
                .push(format!("root folder {}: {resolved} is not opened: {why}; its photos are listed as missing and not added", text(root, "name")));
            refused_roots.insert(id);
        }
        root_paths.insert(id, resolved);
    }
    let history_rows = optional_table("Adobe_libraryImageDevelopHistoryStep", &mut warnings)?;
    let mut history = group(by_image("Adobe_libraryImageDevelopHistoryStep", history_rows, &mut warnings));
    let snapshot_rows = optional_table("Adobe_libraryImageDevelopSnapshot", &mut warnings)?;
    let mut snapshots = group(by_image("Adobe_libraryImageDevelopSnapshot", snapshot_rows, &mut warnings));
    let collections = optional_table("AgLibraryCollection", &mut warnings)?;
    // members stay as read (the archive keeps them); the ones that name no photo join no album
    let members = optional_table("AgLibraryCollectionImage", &mut warnings)?;
    let unkeyed = members.iter().filter(|m| image_of(m).is_none()).count();
    warn_unkeyed("AgLibraryCollectionImage", unkeyed, "added to no album", &mut warnings);
    let mut out = CatalogImport {
        source: source.to_string_lossy().into(),
        catalog_id: reader.catalog_id(),
        catalog_path: (document != source).then(|| document.to_string_lossy().into()),
        photos: Vec::new(),
        collections,
        members,
        collection_content: optional_table("AgLibraryCollectionContent", &mut warnings)?,
        warnings,
        skipped: Vec::new(),
        skipped_photos: Vec::new(),
        keywords_read,
        captions_read,
    };
    // images whose file, folder or root record is gone, or whose path is empty (Lightroom leaves
    // these behind and ignores them); they and their virtual copies are skipped and reported
    // instead of failing the import. Only the masters are listed here: a copy of a skipped virtual
    // copy is contradictory whatever happened to that one, which `skip_inconsistent_records` says
    let mut orphans = HashSet::new();
    // the root folder's id and path, the folder's path and the file name of an image's original.
    // Read strictly: a NULL, text or fractional reference names no record, not record 0 (or 1 for 1.5), whose
    // path would merge this image into another photo
    let original_of = |image: &Row| -> Result<(i64, &str, &str, &str), SkipReason> {
        let file = id_of(image, "rootFile").and_then(|f| files.get(&f)).ok_or(SkipReason::MissingFile)?;
        let folder = id_of(file, "folder").and_then(|f| folders.get(&f)).ok_or(SkipReason::MissingFolder)?;
        let root_id = id_of(folder, "rootFolder").filter(|r| roots.contains_key(r)).ok_or(SkipReason::MissingRoot)?;
        let root_path = root_paths.get(&root_id).map_or("", String::as_str);
        let name = text(file, "idx_filename");
        if root_path.is_empty() || name.is_empty() {
            return Err(SkipReason::IncompletePath);
        }
        Ok((root_id, root_path, text(folder, "pathFromRoot"), name))
    };
    let images = table("Adobe_images", &mut out.warnings)?;
    // of the images with one id, all but one are skipped before anything is keyed by the id, so they
    // can't take that one's records or its virtual copies with them (#1588)
    let owners = id_owners(&images, |image| {
        let (_, root, folder, name) = original_of(image).ok()?;
        (!matches!(original_path(root, folder, name, document).1, Original::Refused(_))).then_some(name)
    });
    for (row, image) in images.into_iter().enumerate() {
        ensure_read_active(cancel)?;
        // read strictly, as the rows that name an image read theirs: 1.5 is not image 1, whose records it would take
        let id = id_of(&image, "id_local");
        let mut photo = CatalogPhoto {
            source_id: id.unwrap_or(0),
            uuid: text(&image, "id_global").into(),
            path: String::new(),
            image,
            settings: String::new(),
            untouched: false,
            xmp: String::new(),
            keywords: Vec::new(),
            history: Vec::new(),
            snapshots: Vec::new(),
            caption: String::new(),
            original: Original::NotHere,
        };
        let Some(id) = id else {
            out.skip(photo, SkipReason::InvalidId);
            continue;
        };
        if owners.get(&id) != Some(&row) {
            out.skip(photo, SkipReason::DuplicateId);
            continue;
        }
        (photo.settings, photo.untouched) = develops.get(&id).cloned().unwrap_or_default();
        photo.xmp = match xmp(metadata.get(&id).and_then(|r| r.get("xmp"))) {
            Ok(s) => s,
            Err(e) => {
                out.warnings.push(format!("image {id}: {e}"));
                String::new()
            }
        };
        photo.keywords = keywords.remove(&id).unwrap_or_default();
        photo.history = history.remove(&id).unwrap_or_default();
        photo.snapshots = snapshots.remove(&id).unwrap_or_default();
        photo.caption = captions.remove(&id).unwrap_or_default();
        let is_master = number(&photo.image, "masterImage") == 0;
        let (root_id, root_path, folder_path, name) = match original_of(&photo.image) {
            Ok(found) => found,
            Err(reason) => {
                out.skip(photo, reason);
                orphans.extend(is_master.then_some(id));
                continue;
            }
        };
        (photo.path, photo.original) = original_path(root_path, folder_path, name, document);
        if let Original::Refused(why) = &photo.original
            && !refused_roots.contains(&root_id)
        {
            out.warnings.push(format!("image {id}: {} is not opened: {why}; listed as missing and not added", photo.path));
        }
        out.photos.push(photo);
    }
    drop_copies_of(&mut out, &orphans);
    skip_inconsistent_records(&mut out);
    refuse_non_media(&mut out);
    ensure_read_active(cancel)?;
    reader.db.ensure_unchanged().map_err(|e| unreadable(source, e))?;
    let wal_after = std::fs::metadata(&wal_path).ok().map(|m| (m.len(), m.modified().ok()));
    if wal_before != wal_after {
        return Err(unreadable(source, "it changed during reading; close Lightroom and retry"));
    }
    Ok(out)
}

/// The row in `images` that keeps each image id. That is the id's only row, unless a damaged catalog
/// repeats it. Then it is the first original that can be imported, else the first virtual copy of
/// such an original, else the first row: a row that would be left out anyway takes nothing from one
/// that wouldn't. `file_name` gives the file name of an image's original, when the catalog has its
/// records and its path is one that may be opened.
fn id_owners<'a>(images: &[Row], file_name: impl Fn(&Row) -> Option<&'a str>) -> HashMap<i64, usize> {
    let mut owners = HashMap::new();
    let mut repeated: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (row, id) in images.iter().enumerate().filter_map(|(row, image)| Some((row, id_of(image, "id_local")?))) {
        match owners.entry(id) {
            Entry::Vacant(free) => {
                free.insert(row);
            }
            Entry::Occupied(first) => repeated.entry(id).or_insert_with(|| vec![*first.get()]).push(row),
        }
    }
    let imports = |row: usize| {
        let image = &images[row];
        number(image, "masterImage") == 0 && file_name(image).is_some_and(|name| reads_original(image, Path::new(name)))
    };
    // originals first, since which copies can be imported depends on them
    repeated.retain(|id, rows| match rows.iter().find(|row| imports(**row)) {
        Some(original) => {
            owners.insert(*id, *original);
            false
        }
        None => true,
    });
    for (id, rows) in repeated {
        let copy = rows.into_iter().find(|row| {
            let master = number(&images[*row], "masterImage");
            master != 0 && file_name(&images[*row]).is_some() && owners.get(&master).is_some_and(|master| imports(*master))
        });
        if let Some(copy) = copy {
            owners.insert(id, copy);
        }
    }
    owners
}

/// A keyword's path from the top of its hierarchy (`Travel|Goa`), the id of the keyword it starts at,
/// and whether it was cut there because the hierarchy is deeper than [`MAX_DEPTH`]. `parents` are the
/// keywords' parents, their loops cut ([`cut_loops`]).
fn keyword_path(tag: i64, keywords: &HashMap<i64, Row>, parents: &HashMap<i64, i64>) -> (Vec<String>, i64, bool) {
    let mut parts = Vec::new();
    let (mut at, mut top) = (tag, tag);
    let mut levels = 0;
    let mut too_deep = false;
    while at != 0 {
        // (a parent that isn't in the catalog is no level: a path that ends at one is whole)
        let Some(k) = keywords.get(&at) else { break };
        if levels >= MAX_DEPTH {
            too_deep = true;
            break;
        }
        let name = text(k, "name");
        if !name.is_empty() {
            parts.push(name.to_string());
        }
        levels += 1;
        top = at;
        at = parents.get(&at).copied().unwrap_or(0);
    }
    parts.reverse();
    (parts, top, too_deep)
}

/// Drop the virtual copies whose master was skipped, adding them to the skipped images: a copy has
/// no original of its own.
fn drop_copies_of(data: &mut CatalogImport, masters: &HashSet<i64>) {
    if masters.is_empty() {
        return;
    }
    data.skip_where(|p| {
        let master = number(&p.image, "masterImage");
        // 0 marks a master, never a copy
        (master != 0 && masters.contains(&master)).then_some(SkipReason::MasterSkipped)
    });
}

/// A video the catalog lists with the format `VIDEO` and a video extension. Videos aren't image
/// types, but they become video records (never opened by the system opener), so they pass.
fn is_catalog_video(image: &Row, path: &Path) -> bool {
    const EXTENSIONS: [&str; 12] = ["mp4", "mov", "m4v", "avi", "mts", "m2ts", "3gp", "mkv", "webm", "wmv", "mpg", "mpeg"];
    text(image, "fileFormat").eq_ignore_ascii_case("VIDEO")
        && path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Whether LightCraft reads the file type of the original at `path` that `image` lists.
fn reads_original(image: &Row, path: &Path) -> bool {
    crate::open_path::is_media(path) || is_catalog_video(image, path)
}

/// Drop the catalog's images whose original is not a file type LightCraft reads, saying so in the
/// import's warnings.
///
/// The catalog decides these paths, and a record it leaves behind is one click from the system
/// opener (Photo ▸ Edit In ▸ Open Original in Other Editor). A record for `payload.exe`,
/// `start.lnk` or `Evil.app` would make a `.lrcat` someone was sent a way to have a program run
/// (issue #2135), so such an image never becomes a photo: not imported, not relinkable, not
/// openable. A virtual copy of a refused original goes with it — it has no original of its own.
///
/// Called where the catalog is read and again where its photos become records, so neither route
/// can keep one; the second pass finds nothing left to say.
pub(crate) fn refuse_non_media(data: &mut CatalogImport) {
    // masters first: a virtual copy may come before its master in the table
    let refused: HashSet<i64> = data
        .photos
        .iter()
        .filter(|p| number(&p.image, "masterImage") == 0 && !reads_original(&p.image, Path::new(&p.path)))
        .map(|p| p.source_id)
        .collect();
    if refused.is_empty() {
        return;
    }
    let mut warnings = Vec::new();
    data.photos.retain(|p| {
        let master = number(&p.image, "masterImage");
        // `masterImage` is 0 for a master, so a refused id of 0 (a malformed catalog) must not
        // take every master of the catalog with it
        if master != 0 {
            if !refused.contains(&master) {
                return true;
            }
            warnings.push(format!("image {}: not imported; its original was not imported", p.source_id));
            return false;
        }
        if !refused.contains(&p.source_id) {
            return true;
        }
        warnings.push(format!("image {}: not imported; {} isn't one of the file types LightCraft reads", p.source_id, p.path));
        false
    });
    data.warnings.extend(warnings);
}

fn ensure_read_active(cancel: &AtomicBool) -> crate::Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(crate::EngineError::Cancelled("Lightroom import cancelled".into())) } else { Ok(()) }
}

struct MappedSettings {
    partial: Value,
    unknown: Vec<String>,
    preserve_crop: bool,
}

fn mapped_settings(
    text: &str,
    target: crate::crs::Target,
    aspect: f64,
    frame: Option<crate::sidecar::StoredFrame>,
    user: Orientation,
) -> Result<MappedSettings, String> {
    use crate::crs::CROP_FIELDS;
    use crate::preset_import::Lua;

    let mut root = crate::preset_import::parse_lua(text)?;
    let field = |name: &str| match &root {
        Lua::Table(_, fields) => fields.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v),
        _ => None,
    };
    // Keep track of unusable fields before conversion drops sentinels, nils and empty tables.
    // CRS supplies frame edges for omitted fields, but a supplied unusable edge invalidates the crop.
    let crop_fields = CROP_FIELDS.map(|key| {
        field(key.trim_start_matches("crs:")).map(|value| match value {
            Lua::Num(n) => n.is_finite() && *n != -999999.0,
            Lua::Str(_) => true,
            _ => false,
        })
    });
    let stated = field("HasCrop");
    let has_crop = match stated {
        Some(Lua::Bool(value)) => Some(*value),
        Some(Lua::Num(n)) if *n == 0.0 || *n == 1.0 => Some(*n == 1.0),
        Some(Lua::Str(s)) if s.trim().eq_ignore_ascii_case("true") || s.trim() == "1" => Some(true),
        Some(Lua::Str(s)) if s.trim().eq_ignore_ascii_case("false") || s.trim() == "0" => Some(false),
        _ => None,
    };
    let edges_supplied = crop_fields.iter().any(Option::is_some);
    let crop_supplied = stated.is_some() || edges_supplied;
    let invalid_switch = stated.is_some() && has_crop.is_none();
    let deferred = strip_lua_sentinels(&mut root);
    let (mut props, mut values) = crate::preset_import::lua_settings_props(&root)?;
    for (key, field) in CROP_FIELDS.into_iter().zip(crop_fields) {
        if field == Some(false) {
            props.insert(key.into(), Vec::new());
        }
    }
    // Catalogs usually omit HasCrop. The edges still state a crop, including an explicit full frame.
    if let Some(on) = has_crop.or_else(|| edges_supplied.then_some(true)) {
        props.insert("crs:HasCrop".into(), vec![if on { "True" } else { "False" }.into()]);
    }
    // Catalog Lua names the component inversion `Inverted` while XMP's is `MaskInverted`;
    // rename it so an inverted mask keeps its inversion instead of importing as normal.
    // LR4 catalogs name a brush's settings `BrushRadius`/`BrushFeather`/`BrushFlow`/
    // `BrushDensity`/`BrushDabs`; rename them to the modern `Mask/Paint` names so size,
    // feather, flow and density do not fall back to defaults.
    for v in values.values_mut() {
        alias_catalog_inverted(v);
        alias_legacy_brush(v);
    }
    // Mask edges are fractions of the stored image, like the crop's, so radii go to long-edge units
    // with its aspect: `aspect` only stands in when the catalog gives no usable frame.
    let orientation = frame.as_ref().map(|f| f.orientation).unwrap_or_default();
    let stored_aspect = frame.as_ref().and_then(crate::sidecar::StoredFrame::aspect).unwrap_or(aspect);
    let mask_aspect = if stored_aspect.is_finite() && stored_aspect > 0.0 { stored_aspect } else { aspect };
    let (mut partial, mut unknown) = crate::crs::to_partial_report(&props, Some(&values), target, mask_aspect);
    // The empty placeholders above only mark the crop invalid; they are not fields LightCraft failed to map.
    let placeholders: Vec<&str> =
        CROP_FIELDS.into_iter().zip(crop_fields).filter(|&(_, f)| f == Some(false)).map(|(k, _)| k.trim_start_matches("crs:")).collect();
    unknown.retain(|k| !placeholders.contains(&k.as_str()));
    if invalid_switch && let Some(fields) = partial.as_object_mut() {
        fields.remove("crop");
    }
    // a crop in an unknown stored frame is held and reported, never read as if the photo were upright
    let mut sc = crate::sidecar::SidecarData { develop: Some(crate::sidecar::DevelopPatch::Partial(partial)), ..Default::default() };
    sc.prepare_frame(frame);
    unknown.extend(catalog_notes(&sc.warnings));
    let Some(crate::sidecar::DevelopPatch::Partial(mut partial)) = sc.develop else {
        return Err("catalog develop settings unavailable".into());
    };
    // the crop is in the photo's turned frame like the masks, whether the row is edited or untouched
    let turned = in_photo_frame(orientation, user);
    if let Some(frame) = sc.frame {
        // (a frame without a size keeps only a crop that isn't straightened, whose aspect doesn't matter)
        crate::crs::crop_in_frame(&mut partial, turned, frame.aspect().unwrap_or(1.0));
    }
    catalog_masks(&mut partial, turned);
    // (Upright's analysis record is one note, below, not a field each)
    unknown.retain(|name| !name.starts_with("Upright"));
    // Lightroom's saved Upright isn't kept from catalogs yet: how a catalog encodes it, and whether
    // its orientation agrees with the decoded file, haven't been checked on a real catalog (issue
    // #205). The mode is solved again, and the report says what was lost.
    if let Some(mode) = crate::crs::upright_at_risk(&props) {
        unknown.push(catalog_upright_note(mode));
    }
    if deferred > 0 {
        unknown.push("Deferred Lightroom adjustments (-999999)".into());
    }
    let preserve_crop = crop_supplied && partial.pointer("/crop/geometry").is_none();
    Ok(MappedSettings { partial, unknown, preserve_crop })
}

/// The develop settings the catalog's Lua reader can write. It reads masks from the local
/// corrections. Spot corrections are read only from XMP.
fn text_paths() -> impl Iterator<Item = &'static str> {
    crate::crs::mapped_paths().iter().map(String::as_str).chain(["masks"])
}

/// Start the text's mapped settings at the camera's defaults, keeping everything outside the mapping.
fn at_text_defaults(p: &Photo, preserve_crop: bool) -> Result<lightcraft_develop::DevelopSettings, serde_json::Error> {
    let defaults = p.camera_defaults();
    if *p.develop == defaults {
        return Ok(defaults);
    }

    fn reset_at(current: &mut Value, defaults: &Value, path: &str) {
        let Value::Object(fields) = current else { return };
        if let Some((group, rest)) = path.split_once('.') {
            let default_group = &defaults[group];
            if let Some(current_group) = fields.get_mut(group) {
                reset_at(current_group, default_group, rest);
            } else if default_group.is_object() {
                reset_at(fields.entry(group.to_string()).or_insert_with(|| json!({})), default_group, rest);
            }
        } else if let Some(value) = defaults.get(path) {
            fields.insert(path.to_string(), value.clone());
        } else {
            // Some settings (such as disabled HDR) are omitted when they are at their defaults.
            fields.remove(path);
        }
    }

    let mut current = p.develop.to_json();
    let defaults = defaults.to_json();
    for path in text_paths().filter(|&path| !preserve_crop || path != "crop.geometry") {
        reset_at(&mut current, &defaults, path);
    }
    serde_json::from_value(current)
}

/// The look a file import of `p` gives its settings, without what the file's XMP sidecar adds: its import look
/// when a default preset gave it one, else its built-in defaults, in the photo's own process. What an untouched
/// catalog photo gets instead of settings it already has (its master's edits, or those of an earlier import that
/// `updateExisting` replaces). The photo keeps its own Rotate Left / Right and Flip: they are not Lightroom
/// settings and no file import gives them. A measurement in the look may be of another part of the scan once it is
/// under that orientation: [`measure_turned_copy`] sees to it for a new copy whose file this import read.
fn file_import_look(p: &Photo) -> Arc<lightcraft_develop::DevelopSettings> {
    Arc::new(file_import_look_for(p.import_defaults(), &p.develop))
}

/// Place the import look in the photo's frame and rendering process, in the worker or at commit.
pub(crate) fn file_import_look_for(
    mut look: lightcraft_develop::DevelopSettings,
    settings: &lightcraft_develop::DevelopSettings,
) -> lightcraft_develop::DevelopSettings {
    look.process = settings.process;
    look.orientation = settings.orientation;
    look.crop.flip_h = settings.crop.flip_h;
    look.crop.flip_v = settings.crop.flip_v;
    look
}

/// An untouched record made from the catalog's row alone (`wanted`) has no file to read: it still gets what a file
/// import gives its kind (a raw's sharpening and colour noise reduction, the user's default preset). Only the develop
/// settings and import look: the metadata defaults go to every record alike, not to these alone. Returns whether the
/// record kept its own profile because the default preset's is made for another camera, as a file import says.
fn offline_import_defaults(s: &crate::Session, p: &mut Photo, wanted: bool) -> bool {
    wanted && crate::import::apply_import_look(s, p)
}

/// Puts `p` back to the look a file import gives it ([`file_import_look`]), unedited, when `untouched` (the other app
/// marks it untouched); returns whether it did.
fn back_to_file_import_look(p: &mut Photo, untouched: bool) -> bool {
    if untouched {
        p.develop = file_import_look(p);
        p.edited = None;
    }
    untouched
}

/// A new virtual copy that took its master's import look (`took_look`) has the look's measurement, made under the
/// look's own orientation. A different orientation can change which pixels the crop samples. Replace a scan-derived
/// measurement with the copy's own result and use its Auto white balance on the resulting conversion.
fn measure_turned_copy(
    s: &crate::Session,
    copy: &mut Photo,
    took_look: bool,
    read: Option<&TurnedLook>,
    failures: &mut HashMap<PhotoId, Unmeasured>,
) {
    let Some(read) = read.filter(|_| took_look) else { return };
    if crate::import::same_scan_inputs(&copy.import_defaults(), &copy.develop) {
        return;
    }
    let mut d = (*copy.develop).clone();
    if let Some(why) = read.fill(s, &mut d) {
        read.apply_auto(s, copy, &mut d);
        copy.develop = Arc::new(d);
        failures.entry(copy.id).or_default().settings = why;
    }
}

/// [`back_to_file_import_look`] for a photo the library has as `stored`: the profile recorded when a sidecar was read goes
/// back to the library's too, not the one an earlier row's packet recorded, as this row alone would leave it.
fn back_to_library_import_look(p: &mut Photo, untouched: bool, stored: Option<&Arc<Photo>>) -> bool {
    if untouched {
        p.sidecar_read_profile = stored.and_then(|stored| stored.sidecar_read_profile.clone());
    }
    back_to_file_import_look(p, untouched)
}

/// Whether the library photo a catalogue row resolves to (`existing_id`) already kept its own profile before the row:
/// as an earlier row of this import left it (`kept`), else as this import's file step left it (`files`).
fn kept_before_row(existing_id: Option<PhotoId>, kept: &HashMap<PhotoId, bool>, files: &crate::import::ImportReport) -> bool {
    existing_id.and_then(|id| kept.get(&id).copied()).unwrap_or_else(|| existing_id.is_some_and(|id| files.kept_own_profile_photos.contains(&id.0)))
}

/// Lightroom doesn't count a crop as a develop adjustment, so an untouched photo still takes the crop of
/// its mapped catalog settings (`partial`), and only that: it is edited when the crop changes its frame.
/// The mapped crop is already in the photo's own frame, its Rotate Left / Right included ([`mapped_settings`]).
fn untouched_crop(p: &mut Photo, partial: &Value, now: &str) {
    let Some(crop) = partial.get("crop") else { return };
    let cropped = lightcraft_develop::apply_partial(&p.develop, &json!({ "crop": crop }), 1.0);
    if cropped.crop != p.develop.crop {
        p.develop = Arc::new(cropped);
        p.edited = Some(now.to_string());
    }
}

/// Lightroom's `Adobe_images.orientation`: where the stored image's top-left and top-right corners
/// land in the displayed photo, naming the displayed corners A, B, C, D clockwise from the top left
/// (`AB` upright, `BC` a quarter turn clockwise, `DA` a quarter turn counter-clockwise, `BA` mirrored).
fn lightroom_orientation(code: &str) -> Option<Orientation> {
    const ALL: [Orientation; 8] = [
        Orientation::Normal,
        Orientation::FlipH,
        Orientation::Rotate180,
        Orientation::FlipV,
        Orientation::Transpose,
        Orientation::Rotate90,
        Orientation::Transverse,
        Orientation::Rotate270,
    ];
    let corner = |o: Orientation, x: f64, y: f64| match o.map(x, y, 1.0, 1.0) {
        (u, v) if u < 0.5 && v < 0.5 => 'A',
        (_, v) if v < 0.5 => 'B',
        (u, _) if u >= 0.5 => 'C',
        _ => 'D',
    };
    ALL.into_iter().find(|&o| code.chars().eq([corner(o, 0.0, 0.0), corner(o, 1.0, 0.0)]))
}

/// How a catalog import reports Lightroom Upright geometry it doesn't carry over.
fn catalog_upright_note(mode: crate::import::ImportUprightMode) -> String {
    match mode {
        crate::import::ImportUprightMode::Guided => "Upright (Guided: Lightroom's guides aren't read)".into(),
        _ => "Upright (Lightroom's saved geometry, solved again: not read from catalogs yet)".into(),
    }
}

/// Put what row `id` couldn't carry over in the report, each named once.
fn note_unmapped(unmapped: &mut BTreeMap<i64, Vec<String>>, id: i64, mut notes: Vec<String>) {
    let mut seen = HashSet::new();
    notes.retain(|n| seen.insert(n.clone()));
    if !notes.is_empty() {
        unmapped.insert(id, notes);
    }
}

/// The catalog report's names for what an XMP packet's import diagnostics say wasn't carried over.
fn catalog_notes(warnings: &[crate::import::ImportWarning]) -> Vec<String> {
    use crate::import::ImportWarningCode as C;
    warnings
        .iter()
        .flat_map(|w| match w.code {
            C::CameraProfile => vec!["CameraProfile".to_string()],
            C::UprightGeometry => vec![catalog_upright_note(w.mode.unwrap_or(crate::import::ImportUprightMode::Unknown))],
            C::UnmappedXmp => w.fields.clone(),
            // bookkeeping that changes nothing in the picture
            C::SkippedXmpMetadata => Vec::new(),
        })
        .collect()
}

/// The catalog's orientation (the stored image to the photo as Lightroom shows it), then the
/// photo's own Rotate Left / Right and Flip in LightCraft (`user`), which an update of a photo
/// already in the library keeps: the frame LightCraft draws the crop and masks in.
fn in_photo_frame(catalog: Orientation, user: Orientation) -> Orientation {
    let (flip, turns) = user.to_parts();
    let o = if flip { catalog.flipped_h() } else { catalog };
    (0..turns).fold(o, |o, _| o.rotated(true))
}

/// Rename a catalog Lua component's `Inverted` to XMP's `MaskInverted` (see [`mapped_settings`]);
/// a `crs:MaskInverted` already present wins, and this does not touch `Flipped`.
fn alias_catalog_inverted(v: &mut lightcraft_meta::XmpValue) {
    use lightcraft_meta::XmpValue;
    match v {
        XmpValue::Array(items) => items.iter_mut().for_each(alias_catalog_inverted),
        XmpValue::Struct(map) => {
            if let Some(inverted) = map.remove("crs:Inverted")
                && !map.contains_key("crs:MaskInverted")
            {
                map.insert("crs:MaskInverted".into(), inverted);
            }
            map.values_mut().for_each(alias_catalog_inverted);
        }
        XmpValue::Text(_) => {}
    }
}

/// Rename legacy LR4 brush fields to modern `Mask/Paint` names (see [`mapped_settings`]).
/// Modern names already present win. `BrushFeather` is a feather fraction, while `CenterWeight`
/// (which the mask reader turns into the feather) is the brush's hardness, so it is stored as
/// `1 - feather`; a value that is not a number is dropped, leaving the default feather.
fn alias_legacy_brush(v: &mut lightcraft_meta::XmpValue) {
    use lightcraft_meta::XmpValue;
    match v {
        XmpValue::Array(items) => items.iter_mut().for_each(alias_legacy_brush),
        XmpValue::Struct(map) => {
            const ALIASES: [(&str, &str); 5] = [
                ("crs:BrushRadius", "crs:Radius"),
                ("crs:BrushFeather", "crs:CenterWeight"),
                ("crs:BrushFlow", "crs:Flow"),
                ("crs:BrushDensity", "crs:MaskValue"),
                ("crs:BrushDabs", "crs:Dabs"),
            ];
            for (legacy, modern) in ALIASES {
                // A modern field that exists but is empty is not usable, so the
                // legacy value replaces it instead of being discarded.
                let modern_usable = map.get(modern).is_some_and(|v| match v {
                    XmpValue::Text(s) => !s.is_empty(),
                    _ => true,
                });
                if let Some(value) = map.remove(legacy) {
                    if modern_usable {
                        // modern value is usable and wins; the legacy field is dropped
                        continue;
                    }
                    map.remove(modern);
                    if legacy == "crs:BrushFeather" {
                        if let Some(f) = value.text().and_then(crate::crs::parse_num) {
                            map.insert(modern.into(), XmpValue::Text((1.0 - f).to_string()));
                        }
                    } else {
                        map.insert(modern.into(), value);
                    }
                }
            }
            map.values_mut().for_each(alias_legacy_brush);
        }
        XmpValue::Text(_) => {}
    }
}

/// Lightroom's masks in LightCraft's frame. Like the crop's corners, their positions are on the
/// stored image (before orientation), normalized to its size; LightCraft's are on the oriented
/// image. So the points go through the orientation, a radial's radii (in long-edge units, from the
/// stored image's aspect) swap when the axes do, and a mirror turns its angle the other way. A
/// quarter turn keeps the angle: the ellipse turned 90° is the same ellipse with its radii swapped.
fn catalog_masks(partial: &mut Value, orientation: Orientation) {
    if orientation == Orientation::Normal {
        return;
    }
    let point = |p: Option<&mut Value>| {
        let Some(p) = p.and_then(Value::as_object_mut) else { return };
        let (Some(x), Some(y)) = (p.get("x").and_then(Value::as_f64), p.get("y").and_then(Value::as_f64)) else { return };
        let (u, v) = orientation.map(x, y, 1.0, 1.0);
        p.insert("x".into(), json!(u));
        p.insert("y".into(), json!(v));
    };
    let Some(masks) = partial.get_mut("masks").and_then(Value::as_array_mut) else { return };
    let components = masks.iter_mut().filter_map(|m| m.get_mut("components").and_then(Value::as_array_mut)).flatten();
    for shape in components.filter_map(|c| c.get_mut("shape").and_then(Value::as_object_mut)) {
        point(shape.get_mut("start"));
        point(shape.get_mut("end"));
        point(shape.get_mut("center"));
        let strokes = shape.get_mut("strokes").and_then(Value::as_array_mut).into_iter().flatten();
        for points in strokes.filter_map(|s| s.get_mut("points").and_then(Value::as_array_mut)) {
            points.iter_mut().for_each(|p| point(Some(p)));
        }
        if shape.get("kind").and_then(Value::as_str) == Some("radial") {
            if orientation.swaps_axes()
                && let (Some(rx), Some(ry)) = (shape.get("rx").cloned(), shape.get("ry").cloned())
            {
                shape.insert("rx".into(), ry);
                shape.insert("ry".into(), rx);
            }
            if orientation.to_parts().0
                && let Some(angle) = shape.get("angle").and_then(Value::as_f64)
            {
                shape.insert("angle".into(), json!(-angle));
            }
        }
    }
}

/// The catalog's XMP masks use the same stored image as the develop row's masks in [`catalog_masks`].
/// The packet's radials come fitted to the sidecar default aspect and `sidecar::merge_into` re-fits them to the
/// photo's size, so they are fitted to the stored image to be turned (a quarter turn swaps the
/// radii) and handed back in the default aspect, for that re-fit to undo.
fn catalog_xmp_masks(partial: &mut Value, orientation: Orientation, stored_aspect: f64, photo: &Photo) {
    use crate::crs_masks::{DEFAULT_ASPECT, refit_radials};
    let merged = if photo.width > 0 && photo.height > 0 { photo.width as f64 / photo.height as f64 } else { DEFAULT_ASPECT };
    let fit = if stored_aspect.is_finite() && stored_aspect > 0.0 { stored_aspect } else { merged };
    refit_radials(partial, DEFAULT_ASPECT, fit);
    catalog_masks(partial, orientation);
    refit_radials(partial, merged, DEFAULT_ASPECT);
}

fn strip_lua_sentinels(value: &mut crate::preset_import::Lua) -> usize {
    use crate::preset_import::Lua;
    match value {
        Lua::Num(n) if *n == -999999.0 => {
            *value = Lua::Nil;
            1
        }
        Lua::Table(array, fields) => {
            let mut removed = array.iter_mut().map(strip_lua_sentinels).sum::<usize>();
            fields.retain_mut(|(_, value)| {
                removed += strip_lua_sentinels(value);
                !matches!(value, Lua::Nil)
            });
            removed
        }
        _ => 0,
    }
}

fn strip_xmp_sentinels(value: &mut Value) {
    match value {
        Value::Object(fields) => fields.retain(|_, value| {
            if value.as_f64() == Some(-999999.0) {
                return false;
            }
            strip_xmp_sentinels(value);
            true
        }),
        Value::Array(values) => {
            if values.iter().any(|v| v.as_f64() == Some(-999999.0)) {
                values.clear();
            } else {
                for v in values {
                    strip_xmp_sentinels(v);
                }
            }
        }
        _ => {}
    }
}

/// Import into the current library. Existing edited records are preserved unless explicitly
/// requested; missing originals remain catalogued for later relinking. The source catalog is read-only.
pub fn import(s: &mut crate::Session, path: &Path, update_existing: bool) -> crate::Result<Value> {
    import_selected(s, path, update_existing, None)
}

pub(crate) fn import_selected(s: &mut crate::Session, path: &Path, update_existing: bool, file_types: Option<FileTypes>) -> crate::Result<Value> {
    let mut job = crate::lightroom_job::LightroomJob::new(s, path.to_path_buf(), update_existing)?.with_file_types(file_types);
    crate::lightroom_job::run_sync(s, &mut job)
}

/// The catalog's collections with each id once, in catalog order. A row repeated as it is drops quietly; a different
/// collection with an id an earlier one has is left out with a warning naming both, since two albums can't have one id
/// (#1588: one bad Lightroom record costs that record, not the import). The photos listed under the id go to the first.
fn first_of_each_collection<'a>(data: &'a CatalogImport, mut warnings: Option<&mut Vec<String>>) -> Vec<&'a Row> {
    let mut first: HashMap<i64, &Row> = HashMap::new();
    let mut rows = Vec::new();
    for collection in &data.collections {
        let id = number(collection, "id_local");
        let Some(kept) = first.get(&id) else {
            first.insert(id, collection);
            rows.push(collection);
            continue;
        };
        if *kept != collection
            && let Some(warnings) = warnings.as_deref_mut()
        {
            let photos = if data.members.iter().any(|m| id_of(m, "collection") == Some(id)) {
                format!("; the photos listed under that id go to “{}”", text(kept, "name"))
            } else {
                String::new()
            };
            warnings.push(format!(
                "collection “{}”: not imported, it has the id of collection “{}”{photos}",
                text(collection, "name"),
                text(kept, "name")
            ));
        }
    }
    rows
}

fn assign_collection_albums(
    catalog: &lightcraft_catalog::Catalog,
    data: &CatalogImport,
    rows: &[&Row],
    index: &mut ImportIndex,
) -> crate::Result<HashMap<i64, lightcraft_catalog::AlbumId>> {
    // Album IDs come from the catalog's persisted counter. Take a scratch copy only when
    // matching cannot reuse all the albums, so numbering failures leave the live counter alone.
    let mut allocation = None;
    let mut albums = HashMap::new();
    // Two collections never share an album. An index that names one album for two gives the second a new one; the
    // counter saturates, so a damaged one hands out an id that's taken, and that stops the import instead.
    let mut assigned = HashSet::new();
    for &collection in rows {
        if number(collection, "systemOnly") != 0 {
            continue;
        }
        // keyed on the catalog's own id (the same in its backups); imports made before that was
        // read are keyed on the catalog's path, and are still found by it, also from a backup (the
        // path of the catalog it was backed up from)
        let path_key = format!("{}:{}", key(&data.source), number(collection, "id_local"));
        let original_key = data.catalog_path.as_ref().map(|p| format!("{}:{}", key(p), number(collection, "id_local")));
        let collection_key = data.catalog_id.as_ref().map_or_else(|| path_key.clone(), |c| format!("lrcat:{c}:{}", number(collection, "id_local")));
        // A path can be reused by a different catalog. Without an ID we cannot prove that an
        // owned path key belongs to this input, so refuse instead of silently mixing albums.
        if data.catalog_id.is_none()
            && [Some(&path_key), original_key.as_ref()].into_iter().flatten().any(|k| index.collection_owners.contains_key(k))
        {
            return Err(crate::EngineError::Other(
                "the Lightroom catalog has no stable identity and its path was previously associated with a catalog; cannot safely match collections"
                    .into(),
            ));
        }
        // a key recorded for another catalog (by its id) is not this one, whatever its path
        let mine = |k: &String| match (data.catalog_id.as_ref(), index.collection_owners.get(k)) {
            (Some(c), Some(owner)) => owner == c,
            _ => true,
        };
        let id = [Some(&collection_key), Some(&path_key), original_key.as_ref()]
            .into_iter()
            .flatten()
            .filter(|k| mine(k))
            .filter_map(|k| index.collections.get(k).copied())
            .map(lightcraft_catalog::AlbumId)
            .find(|id| catalog.album(*id).is_some() && !assigned.contains(id));
        let id = match id {
            Some(id) => id,
            None => {
                let id = allocation.get_or_insert_with(|| catalog.clone()).alloc_album_id();
                if catalog.album(id).is_some() || assigned.contains(&id) {
                    return Err(crate::EngineError::Other(format!(
                        "collection “{}”: the library has no unused album id left for it (its album numbering is exhausted or damaged)",
                        text(collection, "name")
                    )));
                }
                id
            }
        };
        assigned.insert(id);
        // recorded under its id and the live catalog's path (a backup's: the catalog it was made
        // from), so a later import of the same catalog finds it in either order; a zip's own path
        // is not kept when the catalog's is known (every dated backup has a new one)
        let path_kept = if data.catalog_path.is_some() { None } else { Some(path_key) };
        for k in [Some(collection_key), path_kept, original_key].into_iter().flatten() {
            if let Some(c) = &data.catalog_id {
                index.collection_owners.insert(k.clone(), c.clone());
            }
            index.collections.insert(k, id.0);
        }
        albums.insert(number(collection, "id_local"), id);
    }
    Ok(albums)
}

fn stage_collections(
    catalog: &lightcraft_catalog::Catalog,
    data: &CatalogImport,
    rows: Vec<&Row>,
    albums: &HashMap<i64, lightcraft_catalog::AlbumId>,
    ids: &HashMap<i64, PhotoId>,
    warnings: &mut Vec<String>,
) -> Vec<Op> {
    let mut ops = Vec::new();
    // a hierarchy that loops or is too deep is cut here, not where it is read: the archive keeps it as it was
    let cuts = collection_cuts(&rows);
    let parents: HashMap<i64, i64> = rows
        .iter()
        .map(|r| {
            let id = number(r, "id_local");
            (id, if cuts.contains_key(&id) { 0 } else { number(r, "parent") })
        })
        .collect();
    let collections: HashMap<_, _> = rows.iter().map(|r| (number(r, "id_local"), *r)).collect();
    let mut grouped_members: HashMap<i64, Vec<&Row>> = HashMap::new();
    // read strictly: a NULL, text or fractional `collection` names no collection, not collection 0 (or 1 for 1.5)
    for member in &data.members {
        if let Some(collection) = id_of(member, "collection") {
            grouped_members.entry(collection).or_default().push(member);
        }
    }
    match data.members.iter().filter(|m| id_of(m, "collection").is_none()).count() {
        0 => {}
        1 => warnings.push("AgLibraryCollectionImage: 1 record added to no album; its collection is not a collection id".into()),
        n => warnings.push(format!("AgLibraryCollectionImage: {n} records added to no album; their collection is not a collection id")),
    }
    for members in grouped_members.values_mut() {
        members.sort_by(|a, b| text(a, "positionInCollection").cmp(text(b, "positionInCollection")));
    }
    let mut ordered = rows;
    ordered.sort_by_key(|r| {
        let mut depth = 0;
        let mut at = parents.get(&number(r, "id_local")).copied().unwrap_or(0);
        while at != 0 && depth < MAX_DEPTH {
            depth += 1;
            at = parents.get(&at).copied().unwrap_or(0);
        }
        depth
    });
    // Collections whose albums are folders: a collection set, or an earlier import's album when it is a folder.
    let sets: HashSet<i64> = albums
        .iter()
        .filter(|(lr, id)| match catalog.album(**id) {
            Some(album) => album.folder,
            None => collections.get(*lr).is_some_and(|r| text(r, "creationId").contains("group")),
        })
        .map(|(lr, _)| *lr)
        .collect();
    let mut added_folders = HashSet::new();
    for collection in ordered {
        let Some(id) = albums.get(&number(collection, "id_local")).copied() else { continue };
        let mut album = Album::new(id, text(collection, "name"));
        album.folder = text(collection, "creationId").contains("group");
        if text(collection, "creationId").contains("smart") {
            warnings.push(format!("{}: smart rules preserved in archive; imported current membership", album.name));
        }
        if !album.folder {
            // (each photo once, in collection order: two catalogue rows of one file are one photo here, #6125)
            let mut seen = HashSet::new();
            album.photos = grouped_members
                .get(&number(collection, "id_local"))
                .into_iter()
                .flatten()
                .filter_map(|r| ids.get(&image_of(r)?).copied())
                .filter(|id| seen.insert(*id))
                .collect();
        }
        if catalog.album(id).is_some() {
            // Reimport preserves the user's album name/hierarchy, merges only new membership.
            if let Some(old) = catalog.album(id).filter(|a| !a.folder && !a.is_smart()) {
                let mut photos = old.photos.clone();
                let mut seen: HashSet<_> = photos.iter().copied().collect();
                for photo in album.photos {
                    if seen.insert(photo) {
                        photos.push(photo);
                    }
                }
                ops.push(Op::SetAlbumPhotos { id, photos });
            }
        } else {
            let lr_id = number(collection, "id_local");
            if let Some(why) = cuts.get(&lr_id) {
                warnings.push(format!("collection “{}”: {why}; imported at the top level", album.name));
            }
            let (set, moved) = collection_parent(lr_id, &parents, &sets);
            album.parent = set.and_then(|set| albums.get(&set).copied());
            // `AddAlbum` rejects a parent that isn't a folder yet, and that would roll back the whole batch: every
            // album and every catalog-only photo. `collection_parent` already prevents it; this keeps a bug there
            // (or a loop `collection_cuts` missed) from doing so.
            if let Some(parent) = album.parent
                && !added_folders.contains(&parent)
                && !catalog.album(parent).is_some_and(|a| a.folder)
            {
                album.parent = None;
                warnings.push(format!(
                    "{}: its collection set could not be created first; imported at the top level (Lightroom collection {})",
                    album.name,
                    number(collection, "id_local")
                ));
            } else if moved {
                let lr_parent = number(collection, "parent");
                let why = match collections.get(&lr_parent) {
                    None => "its parent collection isn't in the catalog".to_string(),
                    Some(r) => match albums.get(&lr_parent).and_then(|id| catalog.album(*id)) {
                        // a set imported earlier whose album is no longer a folder
                        Some(a) if text(r, "creationId").contains("group") => {
                            format!("its collection set “{}” is the album “{}” in this library, which isn't a folder", text(r, "name"), a.name)
                        }
                        _ => format!("Lightroom keeps it inside “{}”, which isn't a collection set", text(r, "name")),
                    },
                };
                // the set's name in this library: the user may have renamed it since an earlier import
                let to = match (album.parent.and_then(|id| catalog.album(id)), set.and_then(|set| collections.get(&set))) {
                    (Some(a), _) => format!("into “{}”", a.name),
                    (None, Some(r)) => format!("into “{}”", text(r, "name")),
                    (None, None) => "at the top level".to_string(),
                };
                // the Lightroom id tells apart collections that share a name (#2165)
                warnings.push(format!("{}: {why}; imported {to} (Lightroom collection {})", album.name, number(collection, "id_local")));
            }
            if album.folder {
                added_folders.insert(id);
            }
            ops.push(Op::AddAlbum { album });
        }
    }
    ops
}

/// What the catalog row says about the file an XMP packet is merged onto.
#[derive(Clone, Copy)]
struct XmpShape {
    orientation: Orientation,
    stored_aspect: f64,
    /// the record's size is the file's as stored, not the upright one: an offline record, or one kept from an earlier
    /// offline import
    offline: bool,
    /// Lightroom marks the photo untouched: its packet states Lightroom's defaults, and only its metadata applies
    untouched: bool,
    /// the stored image the packet's crop refers to, when the catalog states it
    crop_frame: Option<crate::sidecar::StoredFrame>,
}

/// Returns what merging did and what the packet's develop settings couldn't carry over ([`catalog_notes`]).
fn merge_catalog_xmp(
    p: &mut Photo,
    mut sc: crate::sidecar::SidecarData,
    shape: XmpShape,
    luts: &[crate::cmd::lut_profiles::LutProfile],
    now: &str,
) -> (crate::sidecar::Merged, Vec<String>) {
    let XmpShape { orientation, stored_aspect, offline, untouched, crop_frame } = shape;
    if untouched {
        sc.develop = None;
    }
    // (this packet is the catalog's own copy; the sidecar beside the file may have been read before it)
    sc.beside_file = crate::sidecar::sidecar_read(p).and_then(|(_, beside_file)| beside_file);
    // regions read as drawn on the stored photo turn by the orientation the catalog gives it, whatever the packet's
    // `tiff:Orientation` says: as on a file import, an orientation only the XMP states doesn't turn them (merge_into
    // turns them only with an orientation)
    if sc.stored_regions {
        sc.orientation = Some(orientation);
    }
    // merge_into takes the photo's size as the upright one, and an offline record has the file's, as stored: give it
    // the upright size for the region step, so the stored shape it derives is the file's. The mask fit and merge_into
    // refit the radials by the same size, so it stands for both.
    let upright = offline && sc.stored_regions && orientation.swaps_axes();
    if upright {
        std::mem::swap(&mut p.width, &mut p.height);
    }
    if let Some(crate::sidecar::DevelopPatch::Partial(partial)) = &mut sc.develop {
        strip_xmp_sentinels(partial);
        catalog_xmp_masks(partial, in_photo_frame(orientation, p.develop.orientation), stored_aspect, p);
    }
    // Catalog XMP crops use the same stored frame as the develop row, even when that row is missing,
    // invalid or contains no crop fields. Catalog Upright encoding remains unverified: keep its
    // warning and solve the mode again rather than accepting a sidecar transform.
    sc.upright = None;
    sc.prepare_frame(crop_frame);
    // (an untouched photo takes none of its packet's develop settings, so none are lost)
    let notes = if untouched { Vec::new() } else { catalog_notes(&sc.warnings) };
    let merged = crate::sidecar::merge_into(p, &sc, luts, now);
    if upright {
        std::mem::swap(&mut p.width, &mut p.height);
    }
    (merged, notes)
}

/// When the catalog's packet for `p` was read into it (`read`; [`crate::sidecar::merge_into`] records the profile the
/// photo then had, [`lightcraft_catalog::Photo::sidecar_read_profile`]): the profile the photo has once the import's
/// settings are all in is the one a later sidecar save compares with.
fn profile_after_catalog_read(p: &mut Photo, read: bool) {
    if read && let Some((_, beside_file)) = crate::sidecar::sidecar_read(p) {
        p.sidecar_read_profile = Some(crate::sidecar::read_record(p, beside_file.as_ref()));
    }
}

/// Lightroom's own caption, over the cached packet's (which can lack it or be older, #4043).
fn apply_caption(p: &mut Photo, src: &CatalogPhoto) {
    if !src.caption.is_empty() {
        p.meta.caption = src.caption.clone();
    }
}

/// A new virtual copy without the keywords and caption it was cloned with. Lightroom keeps both per copy: the copy's own
/// row and packet give it its own, so one that has none isn't left with its master's. Where the catalog's weren't read,
/// its master's are the nearest known and stay.
fn leave_masters_text(copy: &mut Photo, data: &CatalogImport) {
    if data.keywords_read {
        copy.meta.keywords.clear();
    }
    if data.captions_read {
        copy.meta.caption.clear();
    }
}

/// The shape that determines whether worker mapping can be reused on the owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shape {
    target: crate::crs::Target,
    width: u32,
    height: u32,
    user: Orientation,
}

impl Shape {
    pub(crate) fn of(p: &Photo) -> Self {
        Self { target: crate::crs::Target::for_photo(p), width: p.width, height: p.height, user: p.develop.orientation }
    }

    fn map_settings(self, src: &CatalogPhoto) -> Result<MappedSettings, String> {
        let shown = self.width.max(1) as f64 / self.height.max(1) as f64;
        let stored = stored_aspect(src);
        let aspect = if stored.is_finite() && stored > 0.0 { stored } else { shown };
        mapped_settings(&src.settings, self.target, aspect, crop_frame(src), self.user)
    }
}

struct Parsed<K, V>(K, Result<V, String>);

impl<K: PartialEq, V> Parsed<K, V> {
    fn get(self, key: K, parse: impl FnOnce() -> Result<V, String>) -> Result<V, String> {
        if self.0 == key { self.1 } else { parse() }
    }
}

fn stored_aspect(src: &CatalogPhoto) -> f64 {
    number(&src.image, "fileWidth") as f64 / number(&src.image, "fileHeight") as f64
}

fn crop_frame(src: &CatalogPhoto) -> Option<crate::sidecar::StoredFrame> {
    let orientation = lightroom_orientation(text(&src.image, "orientation"))?;
    Some(crate::sidecar::StoredFrame { orientation, width: number(&src.image, "fileWidth") as f64, height: number(&src.image, "fileHeight") as f64 })
}

type SidecarKey = (crate::crs::Target, lightcraft_meta::RegionFrame);
type FramedSidecar = Parsed<SidecarKey, CatalogPacket>;

struct CatalogPacket {
    data: crate::sidecar::SidecarData,
    has_edit: bool,
}

impl CatalogPacket {
    fn parse(src: &CatalogPhoto, (target, frame): SidecarKey) -> Result<Self, String> {
        let data = crate::sidecar::parse_sidecar_with(&src.xmp, target, frame)?;
        let has_edit = !src.untouched && src.settings.is_empty() && Self::has_edit(&src.xmp, &data);
        Ok(Self { data, has_edit })
    }

    /// Metadata and deferred or invalid fields leave an earlier row's edits in place.
    fn has_edit(xmp: &str, data: &crate::sidecar::SidecarData) -> bool {
        use crate::import::ImportWarningCode;
        use crate::sidecar::DevelopPatch;

        if matches!(&data.develop, Some(DevelopPatch::Full(_)))
            || matches!(&data.develop, Some(DevelopPatch::Partial(v)) if v.as_object().is_none_or(|o| !o.is_empty()))
        {
            return true;
        }
        let props = lightcraft_meta::parse_xmp(xmp).map(|d| d.properties).unwrap_or_default();
        // (nothing in a packet whose settings are in the pixels already is an edit: `crs:AlreadyApplied`)
        (crate::crs::has_adjustments(&props) && crate::crs::has_saved_upright_transform(&props))
            || (data.develop.is_some()
                && data.warnings.iter().any(|w| match w.code {
                    ImportWarningCode::SkippedXmpMetadata => false,
                    ImportWarningCode::UnmappedXmp => w.fields.iter().any(|field| !crate::crs::gives_nothing(&props, field)),
                    _ => true,
                }))
    }
}

pub(crate) struct MappedPhoto {
    pub(crate) src: CatalogPhoto,
    sidecar: Option<FramedSidecar>,
    settings: Option<Parsed<Shape, MappedSettings>>,
}

impl MappedPhoto {
    pub(crate) fn new(src: CatalogPhoto, shape: Shape, region_frame: lightcraft_meta::RegionFrame) -> Self {
        let key = (shape.target, region_frame);
        let sidecar = (!src.xmp.is_empty()).then(|| Parsed(key, CatalogPacket::parse(&src, key)));
        let settings = (!src.settings.is_empty()).then(|| Parsed(shape, shape.map_settings(&src)));
        Self { src, sidecar, settings }
    }
}

pub(crate) fn catalog_photo(src: &CatalogPhoto, id: PhotoId, now: &str) -> Photo {
    let name = Path::new(&src.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| src.path.clone());
    let mut p = Photo::new(
        id,
        Source::File { path: src.path.clone() },
        &name,
        text(&src.image, "fileFormat"),
        number(&src.image, "fileWidth").max(0) as u32,
        number(&src.image, "fileHeight").max(0) as u32,
        now,
    );
    if ["RAW", "DNG", "ARW", "CR2", "CR3", "CRW", "NEF", "NRW", "RAF", "ORF", "RW2", "PEF"].contains(&p.format.to_uppercase().as_str()) {
        p.kind = lightcraft_catalog::MediaKind::Raw;
    }
    if is_catalog_video(&src.image, Path::new(&src.path)) {
        p.kind = lightcraft_catalog::MediaKind::Video;
    }
    p.sidecar_read_profile = Some(crate::sidecar::NONE_READ.into());
    p
}

struct RowMerge<'a> {
    now: &'a str,
    kept: &'a mut bool,
    warnings: &'a mut Vec<String>,
    notes: &'a mut Vec<String>,
}

fn xmp_shape(p: &Photo, src: &CatalogPhoto, offline: bool) -> XmpShape {
    let crop_frame = crop_frame(src);
    let orientation = crop_frame.map(|frame| frame.orientation).unwrap_or_default();
    // Offline records have the file's stored size. Earlier imports can still carry that size.
    let offline = offline
        || (orientation.swaps_axes()
            && p.width != p.height
            && (i64::from(p.width), i64::from(p.height)) == (number(&src.image, "fileWidth"), number(&src.image, "fileHeight")));
    XmpShape { orientation, stored_aspect: stored_aspect(src), offline, untouched: src.untouched, crop_frame }
}

pub(crate) type CatalogScanRows<'a> = HashMap<String, Vec<&'a CatalogPhoto>>;

/// Predict the packet's conversion, keeping the file's crop for measurement.
pub(crate) fn catalog_scan_settings(
    file: &Photo,
    src: &CatalogPhoto,
    frame: lightcraft_meta::RegionFrame,
    luts: &[crate::cmd::lut_profiles::LutProfile],
    now: &str,
) -> Option<Arc<lightcraft_develop::DevelopSettings>> {
    let mut p = file.clone();
    let key = (crate::crs::Target::for_photo(&p), frame);
    let packet = CatalogPacket::parse(src, key).ok()?;
    packet.data.develop.as_ref()?;
    let shape = xmp_shape(&p, src, false);
    merge_catalog_xmp(&mut p, packet.data, shape, luts, now);
    // Crop geometry from the packet takes effect after measuring.
    Arc::make_mut(&mut p.develop).crop.geometry = file.develop.crop.geometry;
    Some(p.develop)
}

fn apply_row_xmp(
    s: &crate::Session,
    p: &mut Photo,
    src: &CatalogPhoto,
    sidecar: Option<FramedSidecar>,
    offline: bool,
    merge: &mut RowMerge<'_>,
) -> bool {
    let RowMerge { now, kept, warnings, notes } = merge;
    let Some(sidecar) = sidecar else { return false };
    let stored_frame = s.xmp.region_frame;
    let shape = xmp_shape(p, src, offline);
    let before = p.develop.profile.clone();
    let key = (crate::crs::Target::for_photo(p), stored_frame);
    match sidecar.get(key, || CatalogPacket::parse(src, key)) {
        Ok(packet) => {
            let (merged, xmp_notes) = merge_catalog_xmp(p, packet.data, shape, &s.lut_profiles, now);
            notes.extend(xmp_notes);
            **kept = crate::presets::still_kept(**kept, &before, &p.develop.profile, merged.kept_own_profile);
            true
        }
        Err(e) => {
            warnings.push(format!("image {} XMP: {e}", src.source_id));
            false
        }
    }
}

fn apply_row_settings(s: &crate::Session, p: &mut Photo, src: &CatalogPhoto, settings: Parsed<Shape, MappedSettings>, merge: &mut RowMerge<'_>) {
    let RowMerge { now, kept, warnings, notes } = merge;
    let shape = Shape::of(p);
    match settings.get(shape, || shape.map_settings(src)) {
        Ok(MappedSettings { partial, unknown, .. }) if src.untouched => {
            untouched_crop(p, &partial, now);
            notes.extend(unknown.into_iter().filter(|n| n.starts_with("Crop (")));
        }
        Ok(MappedSettings { partial, unknown, preserve_crop }) => {
            // Parsed develop text is authoritative for its mapped settings. Start those at
            // camera defaults after applying XMP, which also carries metadata and spots.
            let base = at_text_defaults(p, preserve_crop).inspect_err(|e| warnings.push(format!("image {} settings: {e}", src.source_id)));
            let mut next = lightcraft_develop::apply_partial(base.as_ref().unwrap_or(&p.develop), &partial, 1.0);
            let fitted = crate::presets::fit_profile(&s.lut_profiles, crate::presets::photo_camera(&p.meta), &p.develop.profile, &mut next);
            **kept = crate::presets::still_kept(**kept, &p.develop.profile, &next.profile, fitted);
            p.develop = Arc::new(next);
            p.edited = Some((*now).to_owned());
            notes.extend(unknown);
        }
        Err(e) => warnings.push(format!("image {} settings: {e}", src.source_id)),
    }
}

fn content_duplicate(
    s: &mut crate::Session,
    path: &str,
    duplicate: &Photo,
    file: Option<&crate::import::FileFacts>,
    now: &str,
    kept: &mut bool,
) -> Photo {
    // Catalogs can contain distinct originals with identical bytes and independent edits.
    // The new record takes only what the bytes determine from the photo with the same
    // bytes, never that photo's own state: not its Recently Deleted (#2589), virtual copy,
    // edits, history, versions, ratings, capture time or the metadata a person writes. Its
    // metadata and capture time are what its own file and XMP sidecar give it, as a file
    // import reads them (copyright, caption, creator…); the catalog's apply on top.
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_owned());
    let mut p = Photo::new(
        s.catalog.alloc_photo_id(),
        Source::File { path: path.to_owned() },
        &name,
        &duplicate.format,
        duplicate.width,
        duplicate.height,
        now,
    );
    p.kind = duplicate.kind;
    p.file_size = duplicate.file_size;
    p.duration = duplicate.duration;
    p.as_shot_wb = duplicate.as_shot_wb;
    p.content_hash = duplicate.content_hash.clone();
    p.embedded_lens = duplicate.embedded_lens.clone();
    // what the file's own probe says when it was read: the other photo may predate the flag
    p.proraw_local_tone = file.map_or(duplicate.proraw_local_tone, |f| f.proraw_local_tone);
    p.preview_only = duplicate.preview_only.clone();
    p.preview_checked = duplicate.preview_checked.clone();
    p.sensor_promoted = duplicate.sensor_promoted;
    let file = file.cloned().unwrap_or_else(|| {
        // (the file wasn't read: only the exposure description, which no command edits;
        // not GPS, which placing a photo on the map does, nor the capture time, which
        // Edit Capture Time does)
        let m = &duplicate.meta;
        let meta = lightcraft_catalog::Meta {
            camera: m.camera.clone(),
            // (its maker too: the camera rule of a profile made for one camera reads which words are the
            // maker's from it, and it names the lens's maker)
            make: m.make.clone(),
            lens: m.lens.clone(),
            lens_make: m.lens_make.clone(),
            focal_mm: m.focal_mm,
            aperture: m.aperture,
            shutter: m.shutter.clone(),
            iso: m.iso,
            focus: m.focus.clone(),
            ..Default::default()
        };
        crate::import::FileFacts { meta, proraw_local_tone: duplicate.proraw_local_tone, ..Default::default() }
    });
    // as a file import of it: its file's metadata and capture time, the import defaults
    // (as-shot white balance, embedded lens corrections, the default preset), its XMP
    // sidecar; the catalog's settings and metadata apply on top
    let look = crate::import::LookDefaults::of(s);
    crate::import::start_from_file(s, look, &mut p, file, now, kept, &mut crate::import::OwnAuto::unread());
    p
}

fn file_scan_failures(files: &crate::import::ImportReport, looks: HashMap<PhotoId, String>) -> HashMap<PhotoId, Unmeasured> {
    let mut failures: HashMap<PhotoId, Unmeasured> = HashMap::new();
    for n in &files.not_measured {
        failures.entry(PhotoId(n.id)).or_default().settings = Some(n.reason.clone());
    }
    for (id, why) in looks {
        failures.entry(id).or_default().look = Some(why);
    }
    failures
}

/// The copy's settings inherit the failure for whichever of the master's states it takes.
fn inherit_scan_failures(
    failures: &mut HashMap<PhotoId, Unmeasured>,
    committed: &HashMap<PhotoId, Unmeasured>,
    master: PhotoId,
    copy: PhotoId,
    took_look: bool,
) {
    if let Some(mut inherited) = failures.get(&master).or_else(|| committed.get(&master)).cloned() {
        if took_look {
            inherited.settings.clone_from(&inherited.look);
        }
        failures.insert(copy, inherited);
    }
}

fn note_unmeasured(
    unmeasured: &mut BTreeMap<PhotoId, Option<String>>,
    p: &Photo,
    already_unmeasured: bool,
    use_import_look: bool,
    failures: &HashMap<PhotoId, Unmeasured>,
    committed: &HashMap<PhotoId, Unmeasured>,
) {
    if !already_unmeasured && !p.is_video() && crate::import::needs_measuring(&p.develop) {
        let failure = failures.get(&p.id).or_else(|| committed.get(&p.id));
        let reason = failure.and_then(|failure| if use_import_look { failure.look.clone() } else { failure.settings.clone() });
        unmeasured.insert(p.id, reason);
    }
}

fn stage_existing(ops: &mut Vec<Op>, before: &Photo, p: &Photo, promoted: bool) {
    // An earlier release could store a capture time that isn't a date (#5001). `SetCaptured` refuses such a
    // time, so an import that set any time over it couldn't be undone.
    let bad_captured = before.captured.as_deref().is_some_and(|c| lightcraft_catalog::dates::normalize_iso(c).is_none());
    if before.kind != p.kind || before.import_look != p.import_look || bad_captured {
        // Repair older imports with existing reversible operations. Removing just the
        // record leaves album/stack membership intact; the enclosing batch is atomic.
        let mut repaired = before.clone();
        repaired.kind = p.kind;
        repaired.import_look.clone_from(&p.import_look);
        if bad_captured {
            repaired.captured = None;
        }
        ops.extend([Op::RemovePhoto { id: p.id }, Op::AddPhoto { photo: Box::new(repaired) }]);
    }
    if promoted {
        ops.push(Op::SetLocal { id: p.id, local: false });
    }
    ops.extend([
        Op::SetRating { id: p.id, rating: p.rating },
        Op::SetFlag { id: p.id, flag: p.flag },
        Op::SetLabel { id: p.id, label: p.label },
        Op::SetMeta { id: p.id, meta: Box::new(p.meta.clone()) },
        Op::SetCaptured { id: p.id, captured: p.captured.clone() },
    ]);
    ops.push(Op::SetDevelop { id: p.id, settings: p.develop.clone(), label: "Lightroom catalog".into(), edited: p.edited.clone() });
    ops.extend(
        (before.sidecar_read_profile != p.sidecar_read_profile)
            .then(|| Op::SetSidecarReadProfile { id: p.id, profile: p.sidecar_read_profile.clone() }),
    );
}

/// The library's photo `id` as a row of this import starts from it. An update of existing photos that reaches one while a
/// slider is dragged on it starts from the settings from before the drag, not from the preview the catalog holds: what the
/// row doesn't set would else keep a value the drag passed through, in the photo and in its History.
fn library_photo(s: &crate::Session, id: PhotoId, update_existing: bool) -> Option<Arc<Photo>> {
    let mut photo = s.catalog.photo(id)?.clone();
    if update_existing && let Some(drag) = s.interaction.as_ref().filter(|i| i.photo == id) {
        let (develop, edited) = drag.committed();
        let record = Arc::make_mut(&mut photo);
        record.develop = develop.clone();
        record.edited = edited.clone();
    }
    Some(photo)
}

/// The History steps of photos the library had before this import, for the settings it gave them (`updated`), as an edit
/// adds them: History shows the settings a photo has, and the ones it had stay listed. A photo that got no other
/// settings than it had gets no step. The one a slider is being dragged on (`drag`) had those from before the drag: the
/// catalog holds the drag's preview.
fn stage_history(
    ops: &mut Vec<Op>,
    catalog: &lightcraft_catalog::Catalog,
    drag: Option<&crate::Interaction>,
    updated: BTreeMap<PhotoId, Arc<lightcraft_develop::DevelopSettings>>,
) {
    for (id, settings) in updated {
        let Some(stored) = catalog.photo(id) else { continue };
        let had = drag.filter(|i| i.photo == id).map_or(&stored.develop, |i| i.committed().0);
        if *had == settings {
            continue;
        }
        let mut push = |label: &str, settings, start| {
            if let Some(step) = history_step(label, settings, start) {
                ops.push(Op::PushHistory { id, step });
            }
        };
        if stored.history.is_empty() {
            push(lightcraft_catalog::IMPORT_STEP, had.clone(), true);
        }
        push("Import Lightroom Catalog", settings, false);
    }
}

/// A History step of this import: one that belongs to no control (like a preset or a paste), as an older catalog's steps
/// have none. It starts from a step read with only its label, so the fields the catalog adds to a step take their
/// defaults here too.
fn history_step(label: &str, settings: Arc<lightcraft_develop::DevelopSettings>, start: bool) -> Option<lightcraft_catalog::HistoryStep> {
    let blank = serde_json::json!({ "label": label, "settings": lightcraft_develop::DevelopSettings::default() });
    let mut step: lightcraft_catalog::HistoryStep = serde_json::from_value(blank).ok()?;
    step.settings = settings;
    step.start = start;
    Some(step)
}

fn photo_at_path(catalog: &lightcraft_catalog::Catalog, path: &str) -> Option<PhotoId> {
    let path = key(path);
    let name = lightcraft_catalog::file_name_index_key(&path)?;
    catalog
        .photos_named_any_case(&name)
        .into_iter()
        .rev()
        .find(|id| catalog.photo(*id).is_some_and(|p| p.copy_of.is_none() && source_path(p).is_some_and(|source| key(source) == path)))
}

#[derive(Default)]
struct RowResults {
    ids: HashMap<i64, PhotoId>,
    copy_master_states: HashMap<i64, Photo>,
    repeated: HashMap<PhotoId, PriorRow>,
    missing_listed: HashSet<String>,
    missing: Vec<String>,
    imported: usize,
    preserved: HashSet<PhotoId>,
    in_trash: HashSet<PhotoId>,
    kept_own_profile: HashMap<PhotoId, bool>,
    unmapped: BTreeMap<i64, Vec<String>>,
    /// The photos this import left converting a negative without a measurement, with the reason when known.
    unmeasured: BTreeMap<PhotoId, Option<String>>,
    /// The settings and import look can have different scan failures. Copies inherit the ones for their starting state.
    scan_failures: HashMap<PhotoId, Unmeasured>,
    /// File reads and original crops needed by later catalog packets and copies.
    scans: HashMap<PhotoId, FileScan>,
    failed: Vec<(String, String)>,
    cloud_only: usize,
}

#[derive(Clone)]
struct FileScan {
    read: Arc<ScanRead>,
    crop: lightcraft_develop::Crop,
}

impl FileScan {
    fn new(read: Arc<ScanRead>, p: &Photo) -> Self {
        Self { read, crop: p.develop.crop }
    }
}

fn measure_catalog_packet(
    s: &crate::Session,
    p: &mut Photo,
    scan: Option<&FileScan>,
    failures: &mut HashMap<PhotoId, Unmeasured>,
    committed: &HashMap<PhotoId, Unmeasured>,
) {
    let Some(scan) = scan.filter(|_| !p.is_video() && crate::import::needs_measuring(&p.develop)) else { return };
    // A packet updates the settings result. Later copies can still take the import look's failure.
    let failure = failures.entry(p.id).or_insert_with(|| committed.get(&p.id).cloned().unwrap_or_default());
    failure.settings = scan.read.fill_catalog(s, Arc::make_mut(&mut p.develop), scan.crop);
}

/// State a later row of the same file needs. Restore the original settings only while the live develop state still
/// matches what the import left, so an edit between batches can take precedence.
struct PriorRow {
    original: StartState,
    /// Whether this was already an unmeasured library photo before the import first handled it.
    already_unmeasured: bool,
    added: bool,
    from_file: bool,
    new_file: bool,
    offline: bool,
    develop: Arc<lightcraft_develop::DevelopSettings>,
    edited: Option<String>,
}

impl PriorRow {
    fn matches(&self, p: &Photo) -> bool {
        self.develop == p.develop && self.edited == p.edited
    }
}

pub(crate) struct LightroomApply {
    /// The source identity, collection rows and report data. The worker owns the photo queue.
    data: CatalogImport,
    pub(crate) index: ImportIndex,
    update_existing: bool,
    copy_masters: HashSet<i64>,
    repeated_paths: HashSet<String>,
    refused: HashSet<i64>,
    rows: RowResults,
}

impl LightroomApply {
    pub(crate) fn new(mut data: CatalogImport, photos: &[CatalogPhoto], update_existing: bool, index: ImportIndex) -> Self {
        let copy_masters = photos.iter().map(|p| number(&p.image, "masterImage")).filter(|id| *id != 0).collect();
        let refused = photos.iter().filter(|p| matches!(p.original, Original::Refused(_))).map(|p| p.source_id).collect();
        let mut seen = HashSet::new();
        let repeated_paths = photos.iter().map(|p| key(&p.path)).filter(|k| !seen.insert(k.clone())).collect();
        data.collection_content.clear();
        Self { data, index, update_existing, copy_masters, repeated_paths, refused, rows: RowResults::default() }
    }

    pub(crate) fn source(&self) -> &str {
        &self.data.source
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.ids.len()
    }

    pub(crate) fn imported(&self) -> usize {
        self.rows.imported
    }

    /// Catch deterministic identity and numbering errors before any photos or history change.
    #[cfg(test)]
    pub(crate) fn set_collections(&mut self, collections: Vec<Row>, members: Vec<Row>) {
        self.data.collections = collections;
        self.data.members = members;
    }

    pub(crate) fn preflight(&self, catalog: &lightcraft_catalog::Catalog) -> crate::Result<()> {
        if !self.data.collections.is_empty() {
            let rows = first_of_each_collection(&self.data, None);
            assign_collection_albums(catalog, &self.data, &rows, &mut self.index.collection_keys())?;
        }
        Ok(())
    }

    pub(crate) fn batch(
        &mut self,
        s: &mut crate::Session,
        photos: Vec<MappedPhoto>,
        (files, CatalogScans { added: reads, duplicates: mut duplicate_reads, look_failures }): (crate::import::ImportReport, CatalogScans),
        missing_sources: &HashSet<String>,
        cloud_only: usize,
    ) -> crate::Result<()> {
        let mut warnings = Vec::new();
        let duplicates: HashMap<_, _> =
            files.duplicates.iter().filter_map(|d| d.existing.map(|id| (key(&d.path), (PhotoId(id), d.file.as_deref())))).collect();
        let mut by_path = HashMap::new();
        let mut ids = HashMap::new();
        let mut indexed_photos = BTreeMap::new();
        let mut ops = Vec::new();
        let now = (s.clock)();
        let mut missing = Vec::new();
        let mut missing_listed = HashSet::new();
        let mut imported = files.imported.len();
        let just_imported: HashSet<PhotoId> = files.imported.iter().copied().map(PhotoId).collect();
        let mut promoted = HashSet::new();
        let mut scan_failures = file_scan_failures(&files, look_failures);
        let mut scans: HashMap<PhotoId, FileScan> =
            reads.into_iter().filter_map(|(id, read)| s.catalog.photo(id).map(|p| (id, FileScan::new(Arc::new(read), p)))).collect();
        let mut unmeasured = BTreeMap::new();
        let mut unmapped = BTreeMap::new();
        let mut preserved = HashSet::new();
        let mut kept_own_profile = HashMap::new();
        let mut in_trash = HashSet::new();
        let mut planned: HashMap<PhotoId, Photo> = HashMap::new();
        // the settings of the photos this import updates, as their last row leaves them
        let mut updated = BTreeMap::new();
        let mut copy_master_states: HashMap<i64, Photo> = HashMap::new();
        let mut repeated_rows: HashMap<PhotoId, PriorRow> = HashMap::new();
        let mut default_denoiser = None;
        let mut added = AddedRecords::default();
        for mut mapped in photos {
            let src = &mapped.src;
            let master = number(&src.image, "masterImage");
            let path = key(&src.path);
            if master == 0 && missing_sources.contains(&path) && !self.rows.missing_listed.contains(&path) && missing_listed.insert(path.clone()) {
                missing.push(src.path.clone());
            }
            // A refused path must not become a library record the app would look at later; its
            // virtual copies go with it. (`masterImage` is 0 for a master, so a refused id of 0, from
            // a malformed catalog, must not refuse every master.)
            if self.refused.contains(&src.source_id) || (master != 0 && self.refused.contains(&master)) {
                continue;
            }
            let identity = identity(&self.data, src);
            let indexed = self
                .index
                .photos
                .get(&identity)
                .copied()
                .map(PhotoId)
                .filter(|id| s.catalog.photo(*id).is_some_and(|p| source_path(p).is_some_and(|source| key(source) == path)));
            let existing_id =
                indexed.or_else(|| if master == 0 { by_path.get(&path).copied().or_else(|| photo_at_path(&s.catalog, &src.path)) } else { None });
            // (set when the record is made from the catalog's own row alone: its size is the file's, as stored)
            let mut offline = false;
            // (the photo kept its own profile over one made for another camera: the import's `keptOwnProfile`. A photo this
            // import's file step made starts from what that step gave it: its default preset or sidecar may have named a
            // profile made for another camera, which the steps below keep unless the catalogue gives it another)
            let mut kept = existing_id
                .and_then(|id| kept_own_profile.get(&id).or_else(|| self.rows.kept_own_profile.get(&id)).copied())
                .unwrap_or_else(|| kept_before_row(existing_id, &kept_own_profile, &files));
            // (whether the library's record had edits before this import: an earlier row of it that edited the photo
            // doesn't make this row keep that row's settings as the photo's own)
            let mut stored_edited = false;
            let mut prior = None;
            // (a record an earlier row of this import added: it isn't in the library yet, only staged)
            // (a later untouched row of it gives it the develop state it was made with, as that row alone would: not the
            // settings, import look, edit time, kept profile or packet read an earlier row gave it. A later edited row
            // composes onto what the earlier rows gave it)
            let mut staged_record = false;
            let mut p = if let Some((staged, was_offline)) = added.staged(existing_id, &s.catalog, &planned, src.untouched, &mut kept) {
                offline = was_offline;
                staged_record = true;
                staged
            } else if let Some(id) = existing_id.and_then(|id| library_photo(s, id, self.update_existing)) {
                if id.deleted {
                    in_trash.insert(id.id);
                }
                prior = self.rows.repeated.get(&id.id).filter(|row| row.matches(&id));
                stored_edited = prior.map_or_else(|| id.edited.is_some(), |row| row.original.edited.is_some() && !row.added);
                // Compose metadata from earlier rows. When a library photo's later row gives it a new
                // edit, start the edit from the original develop state. Untouched rows of new originals
                // also use that state, including a file sidecar read before the catalog's rows.
                let mut p = planned.get(&id.id).cloned().unwrap_or_else(|| (*id).clone());
                if let Some(row) = repeated_rows.get(&id.id).or(prior) {
                    staged_record = row.added;
                    offline = row.offline;
                    let restore = if src.untouched {
                        row.added || row.new_file
                    } else {
                        !row.added
                            && (!src.settings.is_empty()
                                || mapped.sidecar.as_mut().is_some_and(|sidecar| {
                                    let key = (crate::crs::Target::for_photo(&id), s.xmp.region_frame);
                                    if sidecar.0 != key {
                                        *sidecar = Parsed(key, CatalogPacket::parse(src, key));
                                    }
                                    sidecar.1.as_ref().is_ok_and(|packet| packet.has_edit)
                                }))
                    };
                    if restore {
                        row.original.clone().restore(&mut p, &mut kept);
                    }
                }
                p
            } else if master != 0 {
                let master_id = ids
                    .get(&master)
                    .or_else(|| self.rows.ids.get(&master))
                    .copied()
                    .filter(|id| planned.contains_key(id) || s.catalog.photo(*id).is_some())
                    .ok_or_else(|| crate::EngineError::Other(format!("virtual copy {}: missing master", src.source_id)))?;
                // (the master's own row: two master rows of one new file share a record, and `planned` holds the last row's)
                let mut p = copy_master_states
                    .get(&master)
                    .or_else(|| self.rows.copy_master_states.get(&master))
                    .or(planned.get(&master_id))
                    .cloned()
                    .or_else(|| library_photo(s, master_id, self.update_existing).map(|p| (*p).clone()))
                    .ok_or_else(|| crate::EngineError::Other("virtual copy master is unavailable".into()))?;
                p.id = s.catalog.alloc_photo_id();
                p.copy_of = Some(master_id);
                p.copy_name = Some(text(&src.image, "copyName").to_string());
                // the master's earlier edits and its versions are its own: the copy has the catalog's settings
                p.history.clear();
                p.history_cursor = None;
                p.versions.clear();
                // a new copy of a master in Recently Deleted is imported, not trashed with it
                p.deleted = false;
                p.deleted_at = None;
                leave_masters_text(&mut p, &self.data);
                // an untouched copy has its master's import look, not the edits the master was given
                let took_look = back_to_file_import_look(&mut p, src.untouched);
                inherit_scan_failures(&mut scan_failures, &self.rows.scan_failures, master_id, p.id, took_look);
                let scan = scans.get(&master_id).or_else(|| self.rows.scans.get(&master_id)).cloned();
                let turned = scan.as_ref().and_then(|scan| scan.read.turned_look(&p.develop));
                measure_turned_copy(s, &mut p, took_look, turned, &mut scan_failures);
                scans.extend(scan.map(|scan| (p.id, scan)));
                p
            } else if let Some((duplicate, file)) = duplicates.get(&path).and_then(|(id, meta)| s.catalog.photo(*id).cloned().map(|p| (p, *meta))) {
                let mut p = content_duplicate(s, &src.path, &duplicate, file, &now, &mut kept);
                let read = duplicate_reads.remove(&path);
                let failures = crate::import::store_measurement(s, read.as_deref(), &mut p);
                scan_failures.insert(p.id, failures);
                scans.extend(read.map(|read| (p.id, FileScan::new(Arc::from(read), &p))));
                p
            } else {
                offline = true;
                catalog_photo(src, s.catalog.alloc_photo_id(), &now)
            };
            // Offline videos bypass file probing; Lightroom's format still identifies their kind.
            if text(&src.image, "fileFormat").eq_ignore_ascii_case("VIDEO") {
                p.kind = lightcraft_catalog::MediaKind::Video;
            }
            // (a new record a later row may name too: the develop state it is made with, before any row's import look,
            // packet or settings; each row's own untouched mark decides the import look below)
            let repeated = AddedRecords::repeated(&self.repeated_paths, &src.path, existing_id, master);
            let start = (!staged_record && repeated).then(|| StartState::of(&p, kept));
            let from_file = just_imported.contains(&p.id) || prior.is_some_and(|row| row.from_file);
            let new_file = (just_imported.contains(&p.id) && !files.promoted.contains(&p.id.0)) || prior.is_some_and(|row| row.new_file);
            // Earlier rows can change the live photo between batches. Its reporting baseline stays the same even if
            // an intervening edit makes the earlier develop state ineligible for restoration.
            let already_unmeasured = self.rows.repeated.get(&p.id).map_or_else(
                || {
                    !just_imported.contains(&p.id)
                        && s.catalog.photo(p.id).is_some_and(|stored| !stored.local && crate::import::needs_measuring(&stored.develop))
                },
                |row| row.already_unmeasured,
            );
            if repeated {
                repeated_rows.entry(p.id).or_insert_with(|| PriorRow {
                    original: prior.map_or_else(|| StartState::of(&p, kept), |row| row.original.clone()),
                    already_unmeasured,
                    added: staged_record || existing_id.is_none(),
                    from_file,
                    new_file,
                    offline,
                    develop: p.develop.clone(),
                    edited: p.edited.clone(),
                });
            }
            // (a record made from the catalog's row alone starts with nothing kept: what its import look keeps is this import's)
            kept |= offline_import_defaults(s, &mut p, offline && src.untouched);
            ids.insert(src.source_id, p.id);
            indexed_photos.insert(identity, p.id.0);
            let keep_develop = existing_id.is_some() && stored_edited && !self.update_existing;
            // (with the settings, the record of the profile they had when another app's sidecar was read: it describes
            // the settings the photo has, so it stays as it was when the library's own are kept)
            let previous_develop = (p.develop.clone(), p.edited.clone(), p.sidecar_read_profile.clone(), kept);
            // (not an original this import just added: its sidecar's settings are no edits it had before. A record promoted
            // from Local was there before, with its edits.)
            if keep_develop && !new_file {
                preserved.insert(p.id);
            }
            // the catalog's settings replace the photo's, and an untouched photo's are a file import's (one this run just
            // added already has them, its XMP sidecar's settings included). (Its import look is what an earlier import gave
            // it: nothing this one carried, an earlier row's included, is left on it to have been kept.)
            // (not a record an earlier row of this import added: it is this import's own, put back to its start above)
            let reset = !staged_record && existing_id.is_some() && !from_file && self.update_existing && src.untouched;
            kept &= !back_to_library_import_look(&mut p, reset, existing_id.and_then(|id| s.catalog.photo(id)));
            if reset && let Some(row) = repeated_rows.get(&p.id) {
                p.sidecar_read_profile.clone_from(&row.original.sidecar_read_profile);
            }
            let mut notes = Vec::new();
            let mut merge = RowMerge { now: &now, kept: &mut kept, warnings: &mut warnings, notes: &mut notes };
            let read_xmp = apply_row_xmp(s, &mut p, src, mapped.sidecar.take(), offline, &mut merge);
            // Lightroom's own caption, over the cached packet's (which can lack it or be older)
            apply_caption(&mut p, src);
            p.rating = number(&src.image, "rating").clamp(0, 5) as u8;
            p.flag = match number(&src.image, "pick") {
                1 => Flag::Pick,
                -1 => Flag::Reject,
                _ => Flag::None,
            };
            p.label = s.catalog.label_from_name(text(&src.image, "colorLabels"));
            let capture_time = text(&src.image, "captureTime");
            if lightcraft_catalog::dates::normalize_iso(capture_time).is_some() {
                p.captured = Some(capture_time.into());
            } else if !capture_time.is_empty() {
                merge.warnings.push(format!("image {} capture time {capture_time:?} is not a date and was left out", src.source_id));
            }
            if !src.keywords.is_empty() {
                p.meta.keywords = src.keywords.clone();
            }
            if !keep_develop {
                if let Some(settings) = mapped.settings.take() {
                    apply_row_settings(s, &mut p, src, settings, &mut merge);
                }
                note_unmapped(&mut unmapped, src.source_id, notes);
            }
            if keep_develop {
                (p.develop, p.edited, p.sidecar_read_profile, kept) = previous_develop;
            }
            let scan = (read_xmp && !keep_develop && !src.untouched).then(|| scans.get(&p.id).or_else(|| self.rows.scans.get(&p.id))).flatten();
            measure_catalog_packet(s, &mut p, scan, &mut scan_failures, &self.rows.scan_failures);
            profile_after_catalog_read(&mut p, read_xmp && !keep_develop);
            kept_own_profile.insert(p.id, kept);
            s.pin_import_denoisers(&mut p, &mut default_denoiser);
            // Missing files bypass normal-file preparation, including its Local promotion.
            // Import still joins the library, and a virtual copy must inherit that membership.
            let was_local = p.local;
            p.local = false;
            let photo_id = p.id;
            note_unmeasured(&mut unmeasured, &p, already_unmeasured, reset, &scan_failures, &self.rows.scan_failures);
            // A record an earlier release stored with Lightroom's zeroed date keeps it when this import's
            // value is left out too. `SetCaptured` would refuse it and the whole batch, and a new virtual
            // copy cloned from `planned` below would store it through `AddPhoto`, so clear it first. A new
            // record can carry the same value from its file or from the master it was cloned from, and
            // `AddPhoto` does not check it, so clear it there too.
            if let Some(c) = p.captured.as_deref().filter(|c| lightcraft_catalog::dates::normalize_iso(c).is_none()) {
                warnings.push(format!("image {} library capture time {c:?} is not a date and was cleared", src.source_id));
                p.captured = None;
            }
            // Only virtual-copy masters, and library photos more than one row resolves to, need a second owned photo while
            // operations are staged. Keeping every photo here doubled the new-record working set on large catalogs.
            // (an earlier row's staging of the photo, which this row started from: the batch holds it once this row's ops
            // follow its)
            // (a new record of a file a later row names too is kept as well: that row resolves to it through `by_path`)
            if let Some(row) = repeated_rows.get_mut(&p.id) {
                row.develop.clone_from(&p.develop);
                row.edited.clone_from(&p.edited);
            }
            keep_copy_master(&mut copy_master_states, &self.copy_masters, src.source_id, &p);
            let earlier = if self.copy_masters.contains(&src.source_id) || repeated { planned.insert(photo_id, p.clone()) } else { None };
            if let Some(stored) = s.catalog.photo(p.id).cloned() {
                // The photo as the batch has it before this row's ops: what an earlier row of this import staged for it
                // (its ops come before this row's), else the stored record. Every before/after comparison below goes
                // through it, so a field an earlier row set and this row sets back is changed back. (Whether the library
                // keeps its own edits is decided above, from the stored record.)
                let before = earlier.map_or(stored, Arc::new);
                let promoted = was_local && promoted.insert(p.id);
                imported += usize::from(promoted);
                stage_existing(&mut ops, &before, &p, promoted);
                // (a photo this import itself added has no earlier settings to keep in its History)
                if !keep_develop && !new_file && !staged_record {
                    updated.insert(p.id, p.develop.clone());
                }
            } else {
                // (a record an earlier row of this import added is replaced, not counted again)
                imported += usize::from(added.add(&mut ops, p, repeated.then_some(start).flatten(), offline));
            }
            if master == 0 {
                by_path.entry(path).or_insert(photo_id);
            }
        }
        stage_history(&mut ops, &s.catalog, s.interaction.as_ref(), updated);
        if !ops.is_empty() {
            s.prepare_additions(&ops)?;
            s.commit_keeping_wb_in_a_drag("Import Lightroom Catalog", Op::Batch { ops })?;
        }
        self.index.photos.extend(indexed_photos);
        self.data.warnings.extend(warnings);
        self.rows.ids.extend(ids);
        let copy_ids: HashSet<_> = copy_master_states.values().map(|p| p.id).collect();
        scans.retain(|id, _| copy_ids.contains(id) || repeated_rows.contains_key(id));
        self.rows.copy_master_states.extend(copy_master_states);
        self.rows.repeated.extend(repeated_rows);
        self.rows.missing_listed.extend(missing_listed);
        self.rows.missing.extend(missing);
        self.rows.imported += imported;
        self.rows.preserved.extend(preserved);
        self.rows.in_trash.extend(in_trash);
        self.rows.kept_own_profile.extend(kept_own_profile);
        self.rows.unmapped.extend(unmapped);
        self.rows.unmeasured.extend(unmeasured);
        self.rows.scan_failures.extend(scan_failures);
        self.rows.scans.extend(scans);
        self.rows.failed.extend(files.failed);
        self.rows.cloud_only += cloud_only;
        Ok(())
    }

    pub(crate) fn finish(
        &mut self,
        s: &mut crate::Session,
        complete: bool,
        archive_path: Option<&Path>,
        excluded_images: usize,
    ) -> crate::Result<Value> {
        let mut album_count = 0;
        if complete && !self.data.collections.is_empty() {
            let mut index = self.index.collection_keys();
            let mut warnings = Vec::new();
            let rows = first_of_each_collection(&self.data, Some(&mut warnings));
            // Recheck allocation and ownership against the live catalog after the last batch.
            let albums = assign_collection_albums(&s.catalog, &self.data, &rows, &mut index)?;
            let live_ids = self.rows.ids.iter().filter(|(_, id)| s.catalog.photo(**id).is_some()).map(|(src, id)| (*src, *id)).collect();
            let ops = stage_collections(&s.catalog, &self.data, rows, &albums, &live_ids, &mut warnings);
            album_count = albums.len();
            if !ops.is_empty() {
                s.commit_keeping_wb("Import Lightroom Catalog", Op::Batch { ops })?;
            }
            self.index.collections = index.collections;
            self.index.collection_owners = index.collection_owners;
            self.data.warnings.extend(warnings);
        }
        let kept_own_profile = self.rows.kept_own_profile.values().filter(|k| **k).count();
        let mut report = json!({
            "source": self.data.source,
            "photos": self.rows.ids.len(),
            "imported": self.rows.imported,
            "library": s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.to_string_lossy()),
            "collections": album_count,
            "preservedExistingEdits": self.rows.preserved.len(),
            "inRecentlyDeleted": self.rows.in_trash.len(),
            "missing": self.rows.missing,
            "failed": self.rows.failed,
            "warnings": self.data.warnings,
            "skipped": self.data.skipped,
            "unmapped": self.rows.unmapped,
            "archive": archive_path,
            "mapping": self.rows.ids,
            "excludedImages": excluded_images,
            "cloudOnly": self.rows.cloud_only,
        });
        if kept_own_profile > 0 {
            report["keptOwnProfile"] = Value::from(kept_own_profile);
        }
        let not_measured = self.not_measured(&s.catalog);
        if !not_measured.is_empty() {
            report["notMeasured"] = json!(not_measured);
        }
        if !complete {
            report["cancelled"] = Value::Bool(true);
        }
        Ok(report)
    }

    /// The photos the import converts that have no measurement, and why, as a file import reports them.
    fn not_measured(&self, catalog: &lightcraft_catalog::Catalog) -> Vec<crate::import::NotMeasured> {
        self.rows
            .unmeasured
            .iter()
            .filter(|(id, _)| catalog.photo(**id).is_some_and(|p| crate::import::needs_measuring(&p.develop)))
            .map(|(id, why)| {
                let reason = why.clone().unwrap_or_else(|| "the import did not read the scan".into());
                crate::import::NotMeasured { id: id.0, reason }
            })
            .collect()
    }
}

/// Keeps `p`, the state the row `source_id` gave its record, when virtual copies name that row as their master.
fn keep_copy_master(states: &mut HashMap<i64, Photo>, copy_masters: &HashSet<i64>, source_id: i64, p: &Photo) {
    if copy_masters.contains(&source_id) {
        states.insert(source_id, p.clone());
    }
}

/// Records a catalogue import adds (not in the library yet) that a later row naming the same file resolves to (through
/// its path): where in the import's ops each is added, whether it was made from the catalog's row alone (offline), and
/// the develop state it was made with ([`StartState`]). The later row composes onto the record as staged and replaces
/// that op instead of adding another record for the file.
#[derive(Default)]
struct AddedRecords(HashMap<PhotoId, Added>);

/// One of [`AddedRecords`].
struct Added {
    at: usize,
    offline: bool,
    start: StartState,
}

/// The develop state of a record a catalogue import adds as it is made, before any row's import look, settings or
/// packet go on it: its settings, import look, edit time, the profile a sidecar read recorded
/// ([`Photo::sidecar_read_profile`]) and whether it kept its own profile over one made for another camera. Every later
/// untouched row of the same file starts from it, as a record made from that row alone would, and that row's own
/// untouched mark decides whether the import look goes on (an edited later row composes onto the record as staged); not from what an earlier row gave the record (that row's edit time would
/// make a later import skip the catalogue's settings, its kept profile would be counted for a record that no longer has
/// it, and an untouched earlier row's import look would stay under an edited later row's settings).
#[derive(Clone)]
struct StartState {
    develop: Arc<lightcraft_develop::DevelopSettings>,
    import_look: Option<Arc<lightcraft_develop::DevelopSettings>>,
    edited: Option<String>,
    sidecar_read_profile: Option<String>,
    kept: bool,
}

impl StartState {
    fn of(p: &Photo, kept: bool) -> Self {
        Self {
            develop: p.develop.clone(),
            import_look: p.import_look.clone(),
            edited: p.edited.clone(),
            sidecar_read_profile: p.sidecar_read_profile.clone(),
            kept,
        }
    }

    /// Puts `p` (and what it kept, `kept`) back to this state.
    fn restore(self, p: &mut Photo, kept: &mut bool) {
        (p.develop, p.import_look, p.edited, p.sidecar_read_profile, *kept) =
            (self.develop, self.import_look, self.edited, self.sidecar_read_profile, self.kept);
    }
}

impl AddedRecords {
    /// Whether a later row may resolve to the photo a row at `path` stages: the row names a file another row names too,
    /// and is a library photo or a new original (not a virtual copy, found by its catalog identity alone).
    fn repeated(repeated_paths: &HashSet<String>, path: &str, existing_id: Option<PhotoId>, master: i64) -> bool {
        repeated_paths.contains(&key(path)) && (existing_id.is_some() || master == 0)
    }

    /// The record an earlier row added that `existing_id` (a row's lookup) names, as staged in `planned`, and whether it
    /// was made offline. `None` for a photo in the library, or none. The record (and what it kept, `kept`) is put back
    /// to the develop state it was made with ([`StartState`]); its metadata stays as the earlier rows composed it.
    fn staged(
        &self,
        existing_id: Option<PhotoId>,
        library: &lightcraft_catalog::Catalog,
        planned: &HashMap<PhotoId, Photo>,
        untouched: bool,
        kept: &mut bool,
    ) -> Option<(Photo, bool)> {
        let id = existing_id.filter(|id| library.photo(*id).is_none())?;
        let added = self.0.get(&id)?;
        let mut p = planned.get(&id)?.clone();
        // (an edited row composes onto what the earlier rows gave the record, so a reimport of the same catalogue
        // gives the same record; an untouched row's develop state is its own)
        if untouched {
            added.start.clone().restore(&mut p, kept);
        }
        Some((p, added.offline))
    }

    /// Stage the new record `p`: replaces the op that added it when an earlier row did, else adds it (remembered, with
    /// the develop state it was made with, when a later row may name its file: `start`). Returns whether it is a
    /// record of its own.
    fn add(&mut self, ops: &mut Vec<Op>, p: Photo, start: Option<StartState>, offline: bool) -> bool {
        if let Some(op) = self.0.get(&p.id).and_then(|added| ops.get_mut(added.at)) {
            *op = Op::AddPhoto { photo: Box::new(p) };
            return false;
        }
        if let Some(start) = start {
            self.0.insert(p.id, Added { at: ops.len(), offline, start });
        }
        ops.push(Op::AddPhoto { photo: Box::new(p) });
        true
    }
}

/// The collection set a Lightroom collection's album goes into (`None`: the top level), and whether that isn't its
/// Lightroom parent. A LightCraft album nests only in a folder, but Lightroom also keeps a print, book, slideshow or
/// web gallery (or, in an odd catalog, a collection) inside a plain or smart collection, and a parent can be
/// system-only (not imported) or gone from the catalog. Such an album joins the nearest collection set above it.
fn collection_parent(id: i64, parents: &HashMap<i64, i64>, sets: &HashSet<i64>) -> (Option<i64>, bool) {
    let parent = parents.get(&id).copied().unwrap_or(0);
    let mut at = parent;
    let mut seen = HashSet::from([id]);
    while at != 0 && !sets.contains(&at) {
        // `collection_cuts` cuts loops and deep chains; stop at the top level if one got here anyway.
        if seen.len() > MAX_DEPTH || !seen.insert(at) {
            return (None, true);
        }
        at = parents.get(&at).copied().unwrap_or(0);
    }
    ((at != 0).then_some(at), at != parent)
}

/// An import's undo steps as one. The steps a batch takes fold into the import's step while that
/// is still on top of the undo stack; a step taken in between (an edit made while the import runs,
/// or an undo) stays apart, and the import goes on in a new step. Counted by commits, not by the
/// stack's length, which stops growing at its cap.
#[derive(Debug, Default)]
pub(crate) struct ImportSteps {
    /// The undo stack's length and the session's commits right after the import's last step.
    top: Option<(usize, u64)>,
}

impl ImportSteps {
    pub(crate) fn record_top(&mut self, s: &crate::Session) {
        self.top = Some((s.undo.len(), s.commits()));
    }

    /// Run `f`, folding the undo steps it takes into the import's.
    pub(crate) fn run<T>(&mut self, s: &mut crate::Session, f: impl FnOnce(&mut crate::Session) -> crate::Result<T>) -> crate::Result<T> {
        let on_top = self.top == Some((s.undo.len(), s.commits()));
        let commits0 = s.commits();
        let result = f(s)?;
        let taken = usize::try_from(s.commits().wrapping_sub(commits0)).unwrap_or(usize::MAX);
        if taken > 0 {
            s.merge_lightroom_undo(taken.saturating_add(usize::from(on_top)).min(s.undo.len()), on_top);
            self.record_top(s);
        }
        Ok(result)
    }
}

#[cfg(test)]
fn apply(s: &mut crate::Session, data: CatalogImport, update_existing: bool) -> crate::Result<Value> {
    crate::lightroom_job::run_fixture(s, data, update_existing)
}

#[cfg(test)]
struct ApplyPrepared<'a> {
    update_existing: bool,
    files: crate::import::ImportReport,
    index: &'a mut ImportIndex,
    archive_path: Option<PathBuf>,
    missing_sources: &'a HashSet<String>,
    undo0: usize,
}

#[cfg(test)]
struct AppliedImport {
    report: Value,
}

#[cfg(test)]
fn apply_prepared(s: &mut crate::Session, mut data: CatalogImport, context: ApplyPrepared<'_>) -> crate::Result<AppliedImport> {
    let ApplyPrepared { update_existing, files, index, archive_path, missing_sources, undo0 } = context;
    skip_inconsistent_records(&mut data);
    refuse_non_media(&mut data);
    let mut photos = std::mem::take(&mut data.photos);
    photos.sort_by_key(|p| number(&p.image, "masterImage") != 0);
    let mut apply = LightroomApply::new(data, &photos, update_existing, index.clone());
    apply.preflight(&s.catalog)?;
    let photos = photos
        .into_iter()
        .map(|src| {
            let shape = Shape::of(&catalog_photo(&src, PhotoId(0), ""));
            MappedPhoto::new(src, shape, s.xmp.region_frame)
        })
        .collect();
    apply.batch(s, photos, (files, CatalogScans::default()), missing_sources, 0)?;
    let report = apply.finish(s, true, archive_path.as_deref(), 0)?;
    *index = apply.index;
    s.merge_undo(s.undo.len().saturating_sub(undo0), "Import Lightroom Catalog");
    Ok(AppliedImport { report })
}

#[cfg(test)]
pub(crate) mod tests;
