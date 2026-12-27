//! Direct, read-only Lightroom Classic catalog import. SQLite pages are read in Rust;
//! Lightroom, Python and a C SQLite runtime are not needed. Original paths stay in place.
//! Raw settings are archived before mutation; mapped edits are approximations, not Adobe renders.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::lightroom_sqlite::{Database, FileSource, LiveTable, Value as SqlValue};
use lightcraft_catalog::{Album, Flag, Op, Photo, PhotoId, Source};
use lightcraft_geom::{Affine, Orientation, Point, Rect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod file_types;
pub use file_types::{FileTypes, parse_file_types, types_only};

type Row = BTreeMap<String, Value>;
const COMMAND: &str = "library.importLightroom";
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
fn charge_entry(used: &mut usize, column: &str, limit: usize, table: &str) -> Result<(), String> {
    *used = used.saturating_add(column.len()).saturating_add(ROW_ENTRY_OVERHEAD);
    if *used > limit {
        return Err(format!("{table}: the rows are too large to import (columns or column names too big)"));
    }
    Ok(())
}
/// Keyword paths kept for the photos of one catalog, all together (a million photos at ~1 KB of paths each still fit).
const MAX_KEYWORD_BYTES: usize = 1 << 30;

fn error(why: impl Into<String>) -> crate::EngineError {
    crate::EngineError::BadParams { cmd: COMMAND.into(), msg: why.into() }
}

fn text<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(Value::as_str).unwrap_or("")
}
/// The record a row's `k` column names: its value as a whole number, or `None` when that is missing, NULL, text, a
/// fraction or out of `i64` range. [`number`] reads a missing, NULL or text value as 0, naming the record whose `id_local` is 0, and
/// truncates a fraction (1.5 names record 1).
fn id_of(r: &Row, k: &str) -> Option<i64> {
    let n = r.get(k)?.as_number()?;
    let f = n.as_f64()?;
    // An integer goes through f64 as [`number`] takes the `id_local` of the record it names, so both get the same key
    // past 2^53 too.
    if n.is_i64() {
        return Some(f as i64);
    }
    // (2^63 is the first value past i64::MAX; a cast would saturate onto a real id)
    (f.fract() == 0.0 && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0).then_some(f as i64)
}
fn number(r: &Row, k: &str) -> i64 {
    r.get(k).and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0) as i64
}

pub(crate) fn number_for_job(r: &Row, k: &str) -> i64 {
    number(r, k)
}
/// The photo a side-table row (captions, develop settings, XMP, keywords, history, snapshots, collection members) belongs to:
/// its `image` as a whole number, or `None` when that is missing, NULL, text, a fraction or outside the 64-bit integer range. [`number`] would read
/// those as 0, giving the row to a photo whose `id_local` is 0, and 2.5 as 2, giving it to photo 2.
fn image_of(r: &Row) -> Option<i64> {
    let n = r.get("image")?.as_number()?;
    let f = n.as_f64()?;
    // An integer goes through f64 as [`number`] takes a photo's `id_local`, so a row and its photo get the same key
    // past 2^53 too (read exactly, the row would miss its rounded photo and be lost without a warning).
    if n.is_i64() {
        return Some(f as i64);
    }
    // (2^63 is the first value past i64::MAX; a cast would saturate onto a real id)
    (f.fract() == 0.0 && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0).then_some(f as i64)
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
fn key(path: &str) -> String {
    let p = path.replace('\\', "/");
    if cfg!(windows) { p.to_lowercase() } else { p }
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
    fn table(&self, name: &str, required: bool, warnings: &mut Vec<String>) -> Result<Vec<Row>, String> {
        self.table_within(name, required, MAX_DECODED_SETTINGS, warnings)
    }

    /// The rows of table `name`. Its compressed settings column ([`compressed_settings`]) is decoded within `budget`
    /// bytes for the whole table: each value is charged its declared length before it is inflated, even one that then
    /// fails to decode. A value that can't be decoded is left out of its row with a warning naming the image (or the
    /// table, when the row names no photo), and those past the budget with one warning for all. Other BLOB columns are
    /// always left out.
    fn table_within(&self, name: &str, required: bool, budget: usize, warnings: &mut Vec<String>) -> Result<Vec<Row>, String> {
        let Some(t) = self.tables.iter().find(|t| t.name == name) else {
            return if required { Err(format!("unsupported Lightroom catalog: missing {name}")) } else { Ok(Vec::new()) };
        };
        let columns = t.column_names.as_ref().ok_or_else(|| format!("cannot read {name} columns"))?;
        let rows = self.db.read_table(t.rootpage, columns.len()).map_err(|e| format!("{name}: {e:?}"))?;
        if rows.len() > 1_000_000 {
            return Err(format!("{name}: more than one million records"));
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
                                Some(image) => (format!("image {image}"), "archived without its settings"),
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
            warnings.push(format!("{over_budget} {what} archived without their settings: more than {} MiB of settings in {name}", budget >> 20));
        }
        Ok(out)
    }

    /// The catalog's `Adobe_storeProviderID` (a UUID), kept by Lightroom in its backups; `None`
    /// when the table or the value is missing or doesn't look like an id.
    fn catalog_id(&self) -> Option<String> {
        let rows = self.table("Adobe_variablesTable", false, &mut Vec::new()).ok()?;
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
        self.table(name, false, warnings).inspect_err(|error| warnings.push(format!("skipping optional Lightroom table {name}: {error}"))).ok()
    }

    fn xmp_table(&self, cancel: &AtomicBool) -> Result<(Vec<Row>, Vec<String>), String> {
        self.xmp_table_within(MAX_XMP_PACKET, MAX_XMP_TOTAL, cancel)
    }

    /// The `Adobe_AdditionalMetadata` rows. A packet past `max_packet` decoded bytes is left off
    /// its row and named in the warnings. Decoded XMP across the whole table is bounded by
    /// `max_total` bytes: each packet is charged before it is inflated, and packets past the
    /// budget are left out without being inflated and reported in one summary warning.
    fn xmp_table_within(&self, max_packet: usize, max_total: usize, cancel: &AtomicBool) -> Result<(Vec<Row>, Vec<String>), String> {
        let Some(t) = self.tables.iter().find(|t| t.name == "Adobe_AdditionalMetadata") else { return Ok((Vec::new(), Vec::new())) };
        let columns = t.column_names.as_ref().ok_or_else(|| "cannot read Adobe_AdditionalMetadata columns".to_string())?;
        let rows = self.db.read_table(t.rootpage, columns.len()).map_err(|e| format!("Adobe_AdditionalMetadata: {e:?}"))?;
        if rows.len() > 1_000_000 {
            return Err("Adobe_AdditionalMetadata: more than one million records".into());
        }
        let mut warnings = Vec::new();
        let mut left = max_total;
        let mut over_budget = 0usize;
        let mut row_bytes = 0usize;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            ensure_read_active(cancel)?;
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
    /// Catalog images left out because their records are incomplete; reported as data (not text)
    /// so each front end can say so in its own language.
    #[serde(default)]
    pub skipped: Vec<SkippedImage>,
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
    /// The image's `Adobe_images.id_local`.
    pub image: i64,
    pub reason: SkipReason,
}

/// Why a catalog image was not imported. Lightroom leaves such records behind and ignores them.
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

pub(crate) fn load_index(path: Option<&Path>) -> crate::Result<ImportIndex> {
    match path {
        Some(path) => {
            let file = match std::fs::File::open(path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ImportIndex::default()),
                Err(e) => return Err(error(e.to_string())),
            };
            if file.metadata().map_err(|e| error(e.to_string()))?.len() > 16 * 1024 * 1024 {
                return Err(error("Lightroom import index exceeds 16 MiB"));
            }
            let mut bytes = Vec::new();
            use std::io::Read;
            file.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes).map_err(|e| error(e.to_string()))?;
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(error("Lightroom import index exceeds 16 MiB"));
            }
            serde_json::from_slice(&bytes).map_err(|e| error(format!("invalid Lightroom import index: {e}")))
        }
        None => Ok(ImportIndex::default()),
    }
}

pub(crate) struct AppliedImport {
    pub(crate) report: Value,
    pub(crate) index: ImportIndex,
}

fn identity(data: &CatalogImport, photo: &CatalogPhoto) -> String {
    // (a backup's photos are recognised by the catalog it was made from, as the catalog's own are)
    if photo.uuid.is_empty() {
        format!("{}:{}", key(data.catalog_path.as_deref().unwrap_or(&data.source)), photo.source_id)
    } else {
        photo.uuid.clone()
    }
}

fn validate(data: &CatalogImport) -> Result<(), String> {
    let photos: HashMap<_, _> = data.photos.iter().map(|p| (p.source_id, p)).collect();
    if photos.len() != data.photos.len() {
        return Err("duplicate source photo ids".into());
    }
    for photo in &data.photos {
        let master = number(&photo.image, "masterImage");
        if master != 0
            && (master == photo.source_id
                || !photos.contains_key(&master)
                || photos.get(&master).is_some_and(|p| number(&p.image, "masterImage") != 0))
        {
            return Err(format!("invalid virtual copy master for {}", photo.source_id));
        }
    }
    let collections: HashMap<_, _> = data.collections.iter().map(|r| (number(r, "id_local"), r)).collect();
    for id in collections.keys() {
        let mut seen = HashSet::new();
        let mut at = *id;
        while let Some(r) = collections.get(&at) {
            if seen.len() >= 64 || !seen.insert(at) {
                return Err("cyclic or overly deep collection hierarchy".into());
            }
            at = number(r, "parent");
            if at == 0 {
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_for_job(data: &CatalogImport) -> Result<(), String> {
    validate(data)
}

fn bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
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
pub fn read(path: &Path) -> Result<CatalogImport, String> {
    let cancel = AtomicBool::new(false);
    let total = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    read_with_progress(path, &cancel, &total, &done)
}

/// Read a Lightroom Classic catalog for import, counting the tables read in `total` / `done` and
/// stopping when `cancel` is set. Images whose catalog records are incomplete are left out and
/// listed in [`CatalogImport::skipped`] instead of failing the read.
pub fn read_with_progress(path: &Path, cancel: &AtomicBool, total: &AtomicUsize, done: &AtomicUsize) -> Result<CatalogImport, String> {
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
/// relative to itself are taken from where the catalog was before it was backed up.
pub fn read_source(
    path: &Path,
    temp_root: Option<&Path>,
    cancel: &AtomicBool,
    total: &AtomicUsize,
    done: &AtomicUsize,
) -> Result<CatalogImport, String> {
    // 13 catalog tables, the optional IPTC table (captions, #4043) and one validation stage; ImportJob adds one unit
    // per original path.
    total.store(15, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);
    ensure_read_active(cancel)?;
    if crate::lightroom_backup::is_backup(path) {
        let root = temp_root.map_or_else(std::env::temp_dir, Path::to_path_buf);
        let extracted = crate::lightroom_backup::extract(path, &root, cancel)?;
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
/// place and reporting `source` as where it came from.
fn read_file(path: &Path, document: &Path, source: &Path, cancel: &AtomicBool, done: &AtomicUsize) -> Result<CatalogImport, String> {
    let before = std::fs::metadata(path).map_err(|e| e.to_string())?;
    // Preserve the native filename when the catalog path cannot be represented as Unicode.
    let mut wal_path = path.as_os_str().to_os_string();
    wal_path.push("-wal");
    let wal_path = PathBuf::from(wal_path);
    let wal_before = std::fs::metadata(&wal_path).ok().map(|m| (m.len(), m.modified().ok()));
    let main = FileSource::open(path)?;
    let wal = match std::fs::metadata(&wal_path) {
        Ok(_) => bytes(&wal_path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.to_string()),
    };
    let wal_len = committed_wal_len(main.header(), &wal)?;
    ensure_read_active(cancel)?;
    let db = Database::open_file_with_wal(main, &wal[..wal_len]).map_err(|e| format!("invalid SQLite catalog: {e:?}"))?;
    let after = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let wal_after = std::fs::metadata(&wal_path).ok().map(|m| (m.len(), m.modified().ok()));
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() || wal_before != wal_after {
        return Err("catalog changed during reading; close Lightroom and retry".into());
    }
    let reader = Reader { tables: db.live_tables()?, db };
    let mut warnings = Vec::new();
    let table = |name: &str, required: bool, warnings: &mut Vec<String>| -> Result<Vec<Row>, String> {
        ensure_read_active(cancel)?;
        let rows = reader.table(name, required, warnings)?;
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let optional_table = |name: &str, warnings: &mut Vec<String>| -> Result<Vec<Row>, String> {
        ensure_read_active(cancel)?;
        let rows = reader.optional_table(name, warnings);
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let table_if_read = |name: &str, needs: &[&str], warnings: &mut Vec<String>| -> Result<Option<Vec<Row>>, String> {
        ensure_read_active(cancel)?;
        let rows = reader.table_if_read(name, needs, warnings);
        done.fetch_add(1, Ordering::Relaxed);
        Ok(rows)
    };
    let roots: HashMap<_, _> = table("AgLibraryRootFolder", true, &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let folders: HashMap<_, _> = table("AgLibraryFolder", true, &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
    let files: HashMap<_, _> = table("AgLibraryFile", true, &mut warnings)?.into_iter().map(|r| (number(&r, "id_local"), r)).collect();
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
    let (metadata_rows, metadata_warnings) = match reader.xmp_table(cancel) {
        Ok(result) => result,
        Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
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
    let mut keywords: HashMap<i64, Vec<String>> = HashMap::new();
    // each keyword's path is resolved once, however many photos carry it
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
                let mut parts = Vec::new();
                let mut at = tag;
                let mut seen = HashSet::new();
                while at != 0 {
                    // every ancestor visited counts towards the depth, named or not
                    if seen.len() >= 64 || !seen.insert(at) {
                        return Err("cyclic or overly deep keyword hierarchy".into());
                    }
                    let Some(k) = keyword_rows.get(&at) else { break };
                    let name = text(k, "name");
                    if !name.is_empty() {
                        parts.push(name.to_string());
                    }
                    at = number(k, "parent");
                }
                parts.reverse();
                let p = (!parts.is_empty()).then(|| parts.join("|"));
                paths.insert(tag, p.clone());
                p
            }
        };
        if let Some(p) = path {
            keyword_bytes = keyword_bytes.saturating_add(p.len());
            if keyword_bytes > MAX_KEYWORD_BYTES {
                return Err("the catalog's keyword assignments together exceed 1 GiB".into());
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
        keywords_read,
        captions_read,
    };
    // images whose file, folder or root record is gone, or whose path is empty (Lightroom leaves
    // these behind and ignores them); they and their virtual copies are skipped and reported
    // instead of failing the import
    let mut orphans = HashSet::new();
    for image in table("Adobe_images", true, &mut out.warnings)? {
        ensure_read_active(cancel)?;
        let id = number(&image, "id_local");
        // read strictly: a NULL, text or fractional reference names no record, not record 0 (or 1 for 1.5), whose
        // path would merge this image into another photo
        let record = id_of(&image, "rootFile").and_then(|f| files.get(&f)).ok_or(SkipReason::MissingFile).and_then(|file| {
            let folder = id_of(file, "folder").and_then(|f| folders.get(&f)).ok_or(SkipReason::MissingFolder)?;
            let root = id_of(folder, "rootFolder").and_then(|r| roots.get(&r)).ok_or(SkipReason::MissingRoot)?;
            Ok((file, folder, root))
        });
        let (file, folder, root) = match record {
            Ok(found) => found,
            Err(reason) => {
                out.skipped.push(SkippedImage { image: id, reason });
                orphans.insert(id);
                continue;
            }
        };
        let root_id = number(root, "id_local");
        let root_path = root_paths.get(&root_id).map_or("", String::as_str);
        let folder_path = text(folder, "pathFromRoot");
        let name = text(file, "idx_filename");
        if root_path.is_empty() || name.is_empty() {
            out.skipped.push(SkippedImage { image: id, reason: SkipReason::IncompletePath });
            orphans.insert(id);
            continue;
        }
        let (photo_path, original) = original_path(root_path, folder_path, name, document);
        if let Original::Refused(why) = &original
            && !refused_roots.contains(&root_id)
        {
            out.warnings.push(format!("image {id}: {photo_path} is not opened: {why}; listed as missing and not added"));
        }
        let packet = match xmp(metadata.get(&id).and_then(|r| r.get("xmp"))) {
            Ok(s) => s,
            Err(e) => {
                out.warnings.push(format!("image {id}: {e}"));
                String::new()
            }
        };
        out.photos.push(CatalogPhoto {
            source_id: id,
            uuid: text(&image, "id_global").into(),
            path: photo_path,
            image,
            settings: develops.get(&id).map(|d| d.0.clone()).unwrap_or_default(),
            untouched: develops.get(&id).is_some_and(|d| d.1),
            xmp: packet,
            keywords: keywords.remove(&id).unwrap_or_default(),
            history: history.remove(&id).unwrap_or_default(),
            snapshots: snapshots.remove(&id).unwrap_or_default(),
            caption: captions.remove(&id).unwrap_or_default(),
            original,
        });
    }
    drop_copies_of(&mut out, &orphans);
    refuse_non_media(&mut out);
    ensure_read_active(cancel)?;
    reader.db.ensure_unchanged()?;
    let wal_after = std::fs::metadata(&wal_path).ok().map(|m| (m.len(), m.modified().ok()));
    if wal_before != wal_after {
        return Err("catalog changed during reading; close Lightroom and retry".into());
    }
    Ok(out)
}

/// Drop the virtual copies whose master was skipped, adding them to the skipped images: a copy has
/// no original of its own.
fn drop_copies_of(data: &mut CatalogImport, masters: &HashSet<i64>) {
    if masters.is_empty() {
        return;
    }
    let mut skipped = Vec::new();
    data.photos.retain(|p| {
        let master = number(&p.image, "masterImage");
        // 0 marks a master, never a copy
        if master == 0 || !masters.contains(&master) {
            return true;
        }
        skipped.push(SkippedImage { image: p.source_id, reason: SkipReason::MasterSkipped });
        false
    });
    data.skipped.extend(skipped);
}

/// A video the catalog lists with the format `VIDEO` and a video extension. Videos aren't image
/// types, but they become video records (never opened by the system opener), so they pass.
fn is_catalog_video(p: &CatalogPhoto) -> bool {
    const EXTENSIONS: [&str; 12] = ["mp4", "mov", "m4v", "avi", "mts", "m2ts", "3gp", "mkv", "webm", "wmv", "mpg", "mpeg"];
    text(&p.image, "fileFormat").eq_ignore_ascii_case("VIDEO")
        && Path::new(&p.path).extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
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
        .filter(|p| number(&p.image, "masterImage") == 0 && !crate::open_path::is_media(Path::new(&p.path)) && !is_catalog_video(p))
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

fn ensure_read_active(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err("Lightroom import cancelled".into()) } else { Ok(()) }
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
    orientation: Orientation,
    stored_aspect: f64,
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
    // with its aspect: `aspect` is the photo's in LightCraft, which is the shown one for a photo
    // already in the library and only stands in when the catalog has no file size.
    let mask_aspect = if stored_aspect.is_finite() && stored_aspect > 0.0 { stored_aspect } else { aspect };
    let (mut partial, mut unknown) = crate::crs::to_partial_report(&props, Some(&values), target, mask_aspect);
    // The empty placeholders above only mark the crop invalid; they are not fields LightCraft failed to map.
    let placeholders: Vec<&str> =
        CROP_FIELDS.into_iter().zip(crop_fields).filter(|&(_, f)| f == Some(false)).map(|(k, _)| k.trim_start_matches("crs:")).collect();
    unknown.retain(|k| !placeholders.contains(&k.as_str()));
    if invalid_switch && let Some(fields) = partial.as_object_mut() {
        fields.remove("crop");
    }
    // the crop is in the photo's turned frame like the masks, whether the row is edited or untouched
    let frame = in_photo_frame(orientation, user);
    catalog_crop(&mut partial, frame, stored_aspect);
    catalog_masks(&mut partial, frame);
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
/// settings and no file import gives them.
fn file_import_look(p: &Photo) -> Arc<lightcraft_develop::DevelopSettings> {
    let mut look = p.import_defaults();
    look.orientation = p.develop.orientation;
    look.crop.flip_h = p.develop.crop.flip_h;
    look.crop.flip_v = p.develop.crop.flip_v;
    Arc::new(look)
}

/// An untouched record made from the catalog's row alone (`wanted`) has no file to read: it still gets what a file
/// import gives its kind (a raw's sharpening and colour noise reduction, the user's default preset). Only the develop
/// settings and import look: the metadata defaults go to every record alike, not to these alone. Returns whether the
/// record kept its own profile because the default preset's is made for another camera, as a file import says.
fn offline_import_defaults(s: &crate::Session, p: &mut Photo, wanted: bool) -> bool {
    wanted && crate::import::apply_import_look(s, p)
}

/// The file import look a catalogue row of a record made offline gives it: `look`, the one picked for the record as it
/// was made ([`offline_start_look`]), when there is one, else (`untouched`) the one the default presets give it now.
/// Adds what the look kept to `kept`.
fn offline_row_look(s: &crate::Session, p: &mut Photo, untouched: bool, look: Option<ImportLook>, kept: &mut bool) {
    match look {
        Some(look) => look.put_on(p, kept),
        None => *kept |= offline_import_defaults(s, p, untouched),
    }
}

/// The file import look of a record made offline that a later row of the import may name too, picked once from the
/// record as it is made, before any row's packet composes its metadata: every untouched row of the record gives it this
/// look, as that row alone would, and an edited row after one keeps it. Picked again from the composed metadata, a
/// camera an earlier row's packet named would pick another default preset. `p` is left as it was.
fn offline_start_look(s: &crate::Session, p: &mut Photo) -> ImportLook {
    let made = (p.develop.clone(), p.import_look.clone());
    let kept = crate::import::apply_import_look(s, p);
    let look = ImportLook::of(p, kept);
    (p.develop, p.import_look) = made;
    look
}

/// The camera rule for the file import look a catalogue row put on a record made offline, once the row's packet has
/// given the record its camera (an earlier row's packet may have too): a profile in the look made for another camera
/// gives way to the record's own, in its import look and in its settings while they still have it, as a file import
/// of the camera's file fits the default preset to the camera its file names. The look is picked before any packet
/// is read ([`offline_start_look`]), so the preset is the one the record gets with no camera; only its profile follows
/// the camera. Only when the row put the look on (`looked`).
/// The look fitted is the one picked as the record was made (`picked`, when a later row may name its file), not what
/// an earlier row's fit left on it: a later row that names another camera fits the picked look again. With no
/// `picked` (a record of one row), the look it has is that.
/// The settings take the fitted profile only while they still have the one a look or an earlier fit put on them
/// (`from_look`, which this sets to the fitted profile): never a profile a row chose, which can be the same as the one a
/// fit would give. When they take it, `kept` becomes what this fit and the pick kept, not an earlier row's fit; when
/// they don't, `kept` stays as the row left it.
fn fit_offline_look(
    luts: &[crate::cmd::lut_profiles::LutProfile],
    p: &mut Photo,
    picked: Option<&ImportLook>,
    looked: bool,
    from_look: &mut Option<lightcraft_develop::Profile>,
    kept: &mut bool,
) {
    let Some(look) = picked.map_or_else(|| p.import_look.clone(), |picked| picked.import_look.clone()).filter(|_| looked) else {
        return;
    };
    let own = p.camera_defaults();
    let mut fitted = (*look).clone();
    crate::presets::fit_profile(luts, crate::presets::photo_camera(&p.meta), &own.profile, &mut fitted);
    // (what the settings' profile is from: told by what the look and the earlier fits put on, not by the import look,
    // which a fit to the record's own profile leaves as a row's own choice of that profile would)
    if from_look.as_ref() == Some(&p.develop.profile) {
        if p.develop.profile != fitted.profile {
            let mut develop = (*p.develop).clone();
            develop.profile = fitted.profile.clone();
            p.develop = Arc::new(develop);
        }
        *from_look = Some(fitted.profile.clone());
        // (what the settings' profile keeps is this fit's, and the pick's, not an earlier row's fit)
        *kept = picked.map_or(*kept, |picked| picked.kept) || fitted.profile != look.profile;
    }
    p.import_look = if fitted.profile == look.profile { Some(look) } else { (fitted != own).then(|| Arc::new(fitted)) };
}

/// The profile a look or a fit put on `p`'s settings (`from_look`), while they still have it: `None` once a row's
/// packet or settings gave them another (a packet that names a profile, even this one, clears it where it is read).
fn still_on(from_look: Option<lightcraft_develop::Profile>, p: &Photo) -> Option<lightcraft_develop::Profile> {
    from_look.filter(|profile| *profile == p.develop.profile)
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

/// Lightroom's crop in LightCraft's frame. `crs` gives the crop's top-left (`CropLeft`, `CropTop`)
/// and bottom-right (`CropRight`, `CropBottom`) corners on the stored image (before orientation and
/// straightening), normalized to its size, plus a straighten angle that turns the other way to
/// LightCraft's. LightCraft's crop is a rectangle in the oriented image rotated by `angle` about its
/// centre, normalized to the oriented image's size, so the corners go through the orientation and
/// then the rotation; `stored_aspect` (width / height of the stored image) matters once the
/// rectangle turns. On a real catalog this reproduced the frame aspect of all 223 straightened crops
/// in Lightroom's exports within 1%.
fn catalog_crop(partial: &mut Value, orientation: Orientation, stored_aspect: f64) {
    let Some(geometry) = partial.pointer_mut("/crop/geometry").and_then(Value::as_object_mut) else { return };
    let edge = |k: &str| geometry.get("rect").and_then(|r| r.get(k)).and_then(Value::as_f64);
    let (Some(x0), Some(y0), Some(x1), Some(y1)) = (edge("x0"), edge("y0"), edge("x1"), edge("y1")) else { return };
    let lightroom_angle = geometry.get("angle").and_then(Value::as_f64).unwrap_or(0.0);
    if orientation == Orientation::Normal && lightroom_angle == 0.0 {
        return;
    }
    let w = if stored_aspect.is_finite() && stored_aspect > 0.0 { stored_aspect } else { 1.0 };
    let (ow, oh) = if orientation.swaps_axes() { (1.0, w) } else { (w, 1.0) };
    // a mirror turns the straighten the other way too
    let angle = if orientation.to_parts().0 { lightroom_angle } else { -lightroom_angle };
    let to_rotated = Affine::rotate_about(angle.to_radians(), Point::new(ow / 2.0, oh / 2.0));
    let corner = |x: f64, y: f64| {
        let (u, v) = orientation.map(x * w, y, w, 1.0);
        to_rotated.apply(Point::new(u, v))
    };
    let r = Rect::from_points(corner(x0, y0), corner(x1, y1));
    geometry.insert("rect".into(), json!({"x0": r.x0 / ow, "y0": r.y0 / oh, "x1": r.x1 / ow, "y1": r.y1 / oh}));
    geometry.insert("angle".into(), json!(angle));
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
    let cancel = AtomicBool::new(false);
    let prepared = job.prepare(&cancel)?;
    let completion = crate::lightroom_job::commit_prepared(s, prepared)?;
    if s.library.as_ref().is_some_and(|library| library.on_disk) {
        s.persist()?;
    }
    completion.finalization.finish()?;
    Ok(completion.report)
}

#[cfg(test)]
fn apply(s: &mut crate::Session, data: CatalogImport, update_existing: bool) -> crate::Result<Value> {
    let archive_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Interop"));
    let index_path = archive_dir.as_ref().map(|p| p.join("lightroom-index.json"));
    let mut index = load_index(index_path.as_deref())?;
    let archive_path = archive_dir
        .as_ref()
        .map(|dir| crate::lightroom_archive::store(dir, &data).map(|stored| stored.path).map_err(|e| error(e.to_string())))
        .transpose()?;
    let undo0 = s.undo.len();
    let existing: HashMap<_, _> =
        s.catalog.photos().filter(|p| p.copy_of.is_none()).filter_map(|p| source_path(p).map(|path| (key(path), p.id))).collect();
    let paths: Vec<_> = data
        .photos
        .iter()
        .filter(|p| number(&p.image, "masterImage") == 0 && !existing.contains_key(&key(&p.path)) && p.original_is_file())
        .map(|p| p.path.clone())
        .collect();
    let missing_sources: HashSet<String> =
        data.photos.iter().filter(|p| number(&p.image, "masterImage") == 0).filter(|p| !p.original_is_file()).map(|p| key(&p.path)).collect();
    let files = crate::import::import(s, &paths, crate::import::ImportMode::Add)?;
    let applied =
        apply_prepared(s, data, ApplyPrepared { update_existing, files, index: &mut index, archive_path, missing_sources: &missing_sources, undo0 })?;
    if let Some(path) = index_path {
        s.persist()?;
        let bytes = serde_json::to_vec(&applied.index).map_err(|e| error(e.to_string()))?;
        lightcraft_catalog::safe_file::write_atomic(&path, &bytes).map_err(|e| error(e.to_string()))?;
    }
    Ok(applied.report)
}

/// Apply prepared normal-file results and Lightroom metadata in one owner-thread operation.
/// This function does no filesystem work; callers finish its returned index separately.
pub(crate) struct ApplyPrepared<'a> {
    pub(crate) update_existing: bool,
    pub(crate) files: crate::import::ImportReport,
    pub(crate) index: &'a mut ImportIndex,
    pub(crate) archive_path: Option<PathBuf>,
    pub(crate) missing_sources: &'a HashSet<String>,
    pub(crate) undo0: usize,
}

/// The catalog's collections with each id once, in catalog order. A row repeated as it is drops quietly; a different
/// collection with an id an earlier one has is left out with a warning naming both, since two albums can't have one id
/// (#1588: one bad Lightroom record costs that record, not the import). The photos listed under the id go to the first.
fn first_of_each_collection<'a>(data: &'a CatalogImport, warnings: &mut Vec<String>) -> Vec<&'a Row> {
    let mut first: HashMap<i64, &Row> = HashMap::new();
    let mut rows = Vec::new();
    for collection in &data.collections {
        let id = number(collection, "id_local");
        let Some(kept) = first.get(&id) else {
            first.insert(id, collection);
            rows.push(collection);
            continue;
        };
        if *kept != collection {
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

fn stage_collections(
    s: &mut crate::Session,
    data: &CatalogImport,
    index: &mut ImportIndex,
    ids: &HashMap<i64, PhotoId>,
    ops: &mut Vec<Op>,
    warnings: &mut Vec<String>,
) -> crate::Result<usize> {
    let rows = first_of_each_collection(data, warnings);
    let mut albums = HashMap::new();
    // Two collections never share an album. An index that names one album for two gives the second a new one; the
    // counter saturates, so a damaged one hands out an id that's taken, and that stops the import instead.
    let mut assigned = HashSet::new();
    for &collection in &rows {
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
            return Err(error(
                "the Lightroom catalog has no stable identity and its path was previously associated with a catalog; cannot safely match collections",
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
            .find(|id| s.catalog.album(*id).is_some() && !assigned.contains(id));
        let id = match id {
            Some(id) => id,
            None => {
                let id = s.catalog.alloc_album_id();
                if s.catalog.album(id).is_some() || assigned.contains(&id) {
                    return Err(error(format!(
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
    let parents: HashMap<_, _> = rows.iter().map(|r| (number(r, "id_local"), number(r, "parent"))).collect();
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
    let mut ordered = rows.clone();
    ordered.sort_by_key(|r| {
        let mut depth = 0;
        let mut at = number(r, "parent");
        while at != 0 && depth < 64 {
            depth += 1;
            at = parents.get(&at).copied().unwrap_or(0);
        }
        depth
    });
    // Collections whose albums are folders: a collection set, or an earlier import's album when it is a folder.
    let sets: HashSet<i64> = albums
        .iter()
        .filter(|(lr, id)| match s.catalog.album(**id) {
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
        if s.catalog.album(id).is_some() {
            // Reimport preserves the user's album name/hierarchy, merges only new membership.
            if let Some(old) = s.catalog.album(id).filter(|a| !a.folder && !a.is_smart()) {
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
            let (set, moved) = collection_parent(collection, &collections, &sets);
            album.parent = set.and_then(|set| albums.get(&set).copied());
            // `AddAlbum` rejects a parent that isn't a folder yet, and that would roll back the whole batch: every
            // album and every catalog-only photo. `collection_parent` already prevents it; this keeps a bug there
            // (or a cycle `validate` missed) from doing so.
            if let Some(parent) = album.parent
                && !added_folders.contains(&parent)
                && !s.catalog.album(parent).is_some_and(|a| a.folder)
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
                    Some(r) => match albums.get(&lr_parent).and_then(|id| s.catalog.album(*id)) {
                        // a set imported earlier whose album is no longer a folder
                        Some(a) if text(r, "creationId").contains("group") => {
                            format!("its collection set “{}” is the album “{}” in this library, which isn't a folder", text(r, "name"), a.name)
                        }
                        _ => format!("Lightroom keeps it inside “{}”, which isn't a collection set", text(r, "name")),
                    },
                };
                // the set's name in this library: the user may have renamed it since an earlier import
                let to = match (album.parent.and_then(|id| s.catalog.album(id)), set.and_then(|set| collections.get(&set))) {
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
    Ok(albums.len())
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
}

fn merge_catalog_xmp(
    p: &mut Photo,
    xmp: &str,
    frame: lightcraft_meta::RegionFrame,
    shape: XmpShape,
    luts: &[crate::cmd::lut_profiles::LutProfile],
    now: &str,
    fit: &mut dyn FnMut(&mut Photo),
) -> Result<(crate::sidecar::Merged, bool), String> {
    let XmpShape { orientation, stored_aspect, offline, untouched } = shape;
    let mut sc = crate::sidecar::parse_sidecar_with(xmp, crate::crs::Target::for_photo(p), frame)?;
    if untouched {
        sc.develop = None;
    }
    // (whether the packet asks for a profile: our own full settings always carry one, the profile included; a partial
    // packet only when it has a profile group)
    let names_profile = match &sc.develop {
        Some(crate::sidecar::DevelopPatch::Full(_)) => true,
        Some(crate::sidecar::DevelopPatch::Partial(partial)) => crate::presets::carries_profile(partial),
        None => false,
    };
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
    // (the packet's metadata first, its camera included: the settings are fitted to that camera before the packet's
    // settings go on, so a profile the camera rule leaves out falls back to one that fits it)
    crate::sidecar::merge_metadata(p, &sc);
    fit(p);
    let merged = crate::sidecar::merge_settings(p, &sc, luts, now);
    if upright {
        std::mem::swap(&mut p.width, &mut p.height);
    }
    // (the packet's profile took effect: it named one and the camera rule let it on)
    Ok((merged, names_profile && !merged.kept_own_profile))
}

/// When the catalog's packet for `p` was read into it (`read`; [`crate::sidecar::merge_into`] records the profile the
/// photo then had, [`lightcraft_catalog::Photo::sidecar_read_profile`]): the profile the photo has once the import's
/// settings are all in is the one a later sidecar save compares with.
fn profile_after_catalog_read(p: &mut Photo, read: bool) {
    if read && let Some(at_read) = p.sidecar_read_profile.as_mut() {
        *at_read = p.develop.profile.id.clone();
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

/// Turn the read catalog into library records in one undo step and return the import report
/// (added, missing, failed, warnings and skipped images).
pub(crate) fn apply_prepared(s: &mut crate::Session, mut data: CatalogImport, context: ApplyPrepared<'_>) -> crate::Result<AppliedImport> {
    let ApplyPrepared { update_existing, files, index, archive_path, missing_sources, undo0 } = context;
    // nothing but a file type LightCraft reads becomes a record, whichever route got here (#2135)
    refuse_non_media(&mut data);
    validate(&data).map_err(error)?;
    let mut warnings = data.warnings.clone();
    let duplicates: HashMap<_, _> =
        files.duplicates.iter().filter_map(|d| d.existing.map(|id| (key(&d.path), (PhotoId(id), d.file.as_deref())))).collect();
    let mut by_path: HashMap<_, _> =
        s.catalog.photos().filter(|p| p.copy_of.is_none()).filter_map(|p| source_path(p).map(|path| (key(path), p.id))).collect();
    let mut ids = HashMap::new();
    let mut ops = Vec::new();
    let now = (s.clock)();
    let mut missing = Vec::new();
    // (the files `missing` lists: each once, however many rows name it)
    let mut missing_listed = HashSet::new();
    // Normal import counts probed originals; catalog import also adds offline records,
    // distinct originals with identical bytes, and virtual copies.
    let mut imported = files.imported.len();
    // The originals this run just added, with their file's settings and XMP sidecar: `updateExisting` doesn't reset them.
    let just_imported: HashSet<PhotoId> = files.imported.iter().copied().map(PhotoId).collect();
    let mut promoted = HashSet::new();
    let mut unmapped = BTreeMap::new();
    // Photos whose edits were kept: two catalog rows can resolve to one library photo, which counts once.
    let mut preserved = HashSet::new();
    // (per photo: two catalogue rows that resolve to one photo of the library count it once, as it stands after both)
    let mut kept_own_profile: std::collections::HashMap<PhotoId, bool> = std::collections::HashMap::new();
    // Library photos in Recently Deleted that a catalog photo matched: they stay there (only an
    // import of the files themselves brings a photo back, see `OnDeleted`), and the report says so.
    let mut in_trash = HashSet::new();
    // Masters precede their virtual copies.
    let mut photos: Vec<_> = data.photos.iter().collect();
    photos.sort_by_key(|p| number(&p.image, "masterImage") != 0);
    let copy_masters: HashSet<_> = data.photos.iter().map(|p| number(&p.image, "masterImage")).filter(|id| *id != 0).collect();
    let refused: HashSet<_> = data.photos.iter().filter(|p| matches!(p.original, Original::Refused(_))).map(|p| p.source_id).collect();
    let mut planned: HashMap<PhotoId, Photo> = HashMap::new();
    // What each virtual-copy master's own row gave it, by the master's catalogue id: two master rows of one file that
    // isn't in the library make one record, so a copy of the first can't take its master's state from `planned`.
    let mut copy_master_states: HashMap<i64, Photo> = HashMap::new();
    // Files more than one row names: only those rows can resolve to the same library photo (a library photo is found
    // by its file's path, see `existing_id`), so only their photos are kept staged in `planned` for the next row.
    let repeated_paths: HashSet<_> = {
        let mut seen = HashSet::new();
        data.photos.iter().map(|p| key(&p.path)).filter(|k| !seen.insert(k.clone())).collect()
    };
    let mut default_denoiser = None;
    let mut added = AddedRecords::default();
    for src in photos {
        let master = number(&src.image, "masterImage");
        if master == 0 && missing_sources.contains(&key(&src.path)) && missing_listed.insert(key(&src.path)) {
            missing.push(src.path.clone());
        }
        // A refused path must not become a library record the app would look at later; its
        // virtual copies go with it. (`masterImage` is 0 for a master, so a refused id of 0, from
        // a malformed catalog, must not refuse every master.)
        if refused.contains(&src.source_id) || (master != 0 && refused.contains(&master)) {
            continue;
        }
        let indexed = index
            .photos
            .get(&identity(&data, src))
            .copied()
            .map(PhotoId)
            .filter(|id| s.catalog.photo(*id).is_some_and(|p| source_path(p).is_some_and(|path| key(path) == key(&src.path))));
        let existing_id = indexed.or_else(|| if master == 0 { by_path.get(&key(&src.path)).copied() } else { None });
        // (set when the record is made from the catalog's own row alone: its size is the file's, as stored)
        let mut offline = false;
        // (the photo kept its own profile over one made for another camera: the import's `keptOwnProfile`. A photo this
        // import's file step made starts from what that step gave it: its default preset or sidecar may have named a
        // profile made for another camera, which the steps below keep unless the catalogue gives it another)
        // (an earlier row of this import that resolved to the same photo is where this one starts from: what it kept
        // stays kept for a later row with no edit of its own; a later edited row of a library photo, or a later
        // untouched row of an original the file step just added, starts from the file step's value, see
        // `library_row_start`)
        let from_file_step = kept_before_row(existing_id, &kept_own_profile, &files);
        let mut kept = from_file_step;
        // (whether the library's record had edits before this import: an earlier row of it that edited the photo
        // doesn't make this row keep that row's settings as the photo's own)
        let mut stored_edited = false;
        // (a record an earlier row of this import added: it isn't in the library yet, only staged)
        // (a later untouched row of it gives it the develop state it was made with, as that row alone would: not the
        // settings, import look, edit time, kept profile or packet read an earlier row gave it. A later row with an edit
        // of its own starts from that state too, with the file import look an earlier untouched row gave it, as it does
        // once the record is a library photo; a later row with neither composes onto what the earlier rows gave it)
        let mut staged_record = false;
        // (the file import look picked for it as it was made, for an untouched row, or an edited row after one: `staged_look`)
        let mut staged_look = None;
        // (and whether an earlier untouched row gave it that look: a later row that names the camera fits it too, the
        // look picked as the record was made, `staged_picked`)
        let mut staged_looked = false;
        let mut staged_picked = None;
        // (the profile the record's settings have from a look or an earlier row's fit, for a later row that composes
        // onto them: `None` when a row chose the profile they have)
        let mut staged_fitted = None;
        // (whether the settings the record has came from an earlier row whose profile the camera rule left out: a
        // later row that composes onto them still counts it, whatever its fit keeps)
        let mut staged_rejected = false;
        let mut p = if let Some(staged) = added.staged(existing_id, &s.catalog, &planned, src, &mut kept) {
            (offline, staged_look, staged_looked, staged_picked, staged_fitted, staged_rejected) =
                (staged.offline, staged.look, staged.looked, staged.picked, staged.fitted, staged.rejected);
            staged_record = true;
            staged.photo
        } else if let Some(id) = existing_id.and_then(|id| s.catalog.photo(id)) {
            if id.deleted {
                in_trash.insert(id.id);
            }
            stored_edited = id.edited.is_some();
            // an earlier row of this import that resolved to the same photo staged it: this row's metadata (rating,
            // keywords, caption…) composes onto what that row gave it. Its develop state, import look, edit time,
            // sidecar-read profile and kept mark compose too only for a row with no edit of its own; a row with
            // settings text or a develop packet, or an untouched row of an original the file step just added, starts
            // from the stored photo's, as it would alone
            let added_by_files = just_imported.contains(&id.id) && !files.promoted.contains(&id.id.0);
            library_row_start(&planned, id, src, &files, added_by_files, &mut kept)
        } else if master != 0 {
            let master_id = ids.get(&master).copied().ok_or_else(|| error(format!("virtual copy {}: missing master", src.source_id)))?;
            // (the master's own row: two master rows of one new file share a record, and `planned` holds the last row's)
            let mut p = copy_master_states
                .get(&master)
                .or(planned.get(&master_id))
                .cloned()
                .or_else(|| s.catalog.photo(master_id).map(|p| (**p).clone()))
                .ok_or_else(|| error("virtual copy master is unavailable"))?;
            p.id = s.catalog.alloc_photo_id();
            p.copy_of = Some(master_id);
            p.copy_name = Some(text(&src.image, "copyName").to_string());
            // a new copy of a master in Recently Deleted is imported, not trashed with it
            p.deleted = false;
            leave_masters_text(&mut p, &data);
            // an untouched copy has its master's import look, not the edits the master was given
            back_to_file_import_look(&mut p, src.untouched);
            p
        } else if let Some((duplicate, file)) =
            duplicates.get(&key(&src.path)).and_then(|(id, meta)| s.catalog.photo(*id).cloned().map(|p| (p, *meta)))
        {
            // Catalogs can contain distinct originals with identical bytes and independent edits.
            // The new record takes only what the bytes determine from the photo with the same
            // bytes, never that photo's own state: not its Recently Deleted (#2589), virtual copy,
            // edits, history, versions, ratings, capture time or the metadata a person writes. Its
            // metadata and capture time are what its own file and XMP sidecar give it, as a file
            // import reads them (copyright, caption, creator…); the catalog's apply on top.
            let name = Path::new(&src.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| src.path.clone());
            let mut p = Photo::new(
                s.catalog.alloc_photo_id(),
                Source::File { path: src.path.clone() },
                &name,
                &duplicate.format,
                duplicate.width,
                duplicate.height,
                &now,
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
            crate::import::start_from_file(s, look, &mut p, file, &now, &mut kept, &mut crate::import::OwnAuto::unread());
            p
        } else {
            let id = s.catalog.alloc_photo_id();
            let name = Path::new(&src.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| src.path.clone());
            let mut p = Photo::new(
                id,
                Source::File { path: src.path.clone() },
                &name,
                text(&src.image, "fileFormat"),
                number(&src.image, "fileWidth").max(0) as u32,
                number(&src.image, "fileHeight").max(0) as u32,
                &now,
            );
            if ["RAW", "DNG", "ARW", "CR2", "CR3", "CRW", "NEF", "NRW", "RAF", "ORF", "RW2", "PEF"].contains(&p.format.to_uppercase().as_str()) {
                p.kind = lightcraft_catalog::MediaKind::Raw;
            }
            offline = true;
            p
        };
        // Offline videos bypass file probing; Lightroom's format still identifies their kind.
        if text(&src.image, "fileFormat").eq_ignore_ascii_case("VIDEO") {
            p.kind = lightcraft_catalog::MediaKind::Video;
        }
        // (a new record a later row may name too: the develop state it is made with, before any row's import look,
        // packet or settings; each row's own untouched mark decides the import look below)
        let start = (!staged_record && repeated_paths.contains(&key(&src.path))).then(|| StartState::of(&p, kept));
        // (and, made offline, the file import look its untouched rows give it, picked once from it as it is made)
        let start_look = (start.is_some() && offline).then(|| offline_start_look(s, &mut p));
        // (a record made from the catalog's row alone starts with nothing kept: what its import look keeps is this import's)
        let row_look = staged_look.or_else(|| start_look.clone().filter(|_| src.untouched));
        // (whether this row, or an earlier untouched row of the record, put a file import look on a record made offline:
        // fitted to the record's camera below, so a later row whose packet names the camera fits the look picked as it was made)
        let looked = offline && (src.untouched || row_look.is_some() || staged_looked);
        // (the profile the settings have from the file import look this row put on, else from what the earlier rows
        // put on, while nothing after it changes them: a row that chooses a profile keeps it, see `fit_offline_look`)
        let row_put_look = offline && (src.untouched || row_look.is_some());
        offline_row_look(s, &mut p, offline && src.untouched, row_look, &mut kept);
        let mut from_look = row_put_look.then(|| p.develop.profile.clone()).or(staged_fitted);
        ids.insert(src.source_id, p.id);
        index.photos.insert(identity(&data, src), p.id.0);
        let keep_develop = existing_id.is_some() && stored_edited && !update_existing;
        // (with the settings, the record of the profile they had when another app's sidecar was read: it describes
        // the settings the photo has, so it stays as it was when the library's own are kept)
        let previous_develop = (p.develop.clone(), p.edited.clone(), p.sidecar_read_profile.clone());
        // (not an original this import just added: its sidecar's settings are no edits it had before. A record promoted
        // from Local was there before, with its edits.)
        if keep_develop && !existing_id.is_some_and(|id| just_imported.contains(&id) && !files.promoted.contains(&id.0)) {
            preserved.insert(p.id);
        }
        // the catalog's settings replace the photo's, and an untouched photo's are a file import's (one this run just
        // added already has them, its XMP sidecar's settings included). (Its import look is what an earlier import gave
        // it: nothing this one carried, an earlier row's included, is left on it to have been kept.)
        // (not a record an earlier row of this import added: it is this import's own, put back to its start above)
        let reset = !staged_record && existing_id.is_some_and(|id| !just_imported.contains(&id)) && update_existing && src.untouched;
        kept &= !back_to_library_import_look(&mut p, reset, existing_id.and_then(|id| s.catalog.photo(id)));
        let orientation = lightroom_orientation(text(&src.image, "orientation")).unwrap_or_default();
        let stored_aspect = number(&src.image, "fileWidth") as f64 / number(&src.image, "fileHeight") as f64;
        let mut read_xmp = false;
        let picked = staged_picked.as_ref().or(start_look.as_ref());
        let mut fitted_in_read = false;
        // (this row's packet or settings text asked for a profile the camera rule left out)
        let mut row_rejected = false;
        if !src.xmp.is_empty() {
            let stored_frame = s.xmp.region_frame;
            // a record kept from an earlier offline import (or a copy of one) still has the file's size as stored: it
            // is the catalog's own size for the file, and only a turned photo's shown size differs from it
            let stored_sized = offline
                || (orientation.swaps_axes()
                    && p.width != p.height
                    && (i64::from(p.width), i64::from(p.height)) == (number(&src.image, "fileWidth"), number(&src.image, "fileHeight")));
            let shape = XmpShape { orientation, stored_aspect, offline: stored_sized, untouched: src.untouched };
            // (the look is fitted to the camera the packet leaves the record with before its settings are read, so the
            // profile they fall back to fits it; `before` is the profile they then have)
            let mut before = None;
            let mut fit = |p: &mut Photo| {
                fit_offline_look(&s.lut_profiles, p, picked, looked, &mut from_look, &mut kept);
                before = Some(p.develop.profile.clone());
            };
            match merge_catalog_xmp(&mut p, &src.xmp, stored_frame, shape, &s.lut_profiles, &now, &mut fit) {
                Ok((merged, took_profile)) => {
                    read_xmp = true;
                    let before = before.take().unwrap_or_else(|| p.develop.profile.clone());
                    kept = crate::presets::still_kept(kept, &before, &p.develop.profile, merged.kept_own_profile);
                    // (a packet whose profile took effect chose the one the settings have, even the look's own: no fit
                    // replaces it, now or for a later row. One the camera rule left out leaves them on the fitted look,
                    // and what this row kept stays reported)
                    from_look = from_look.filter(|_| !took_profile);
                    fitted_in_read = true;
                    row_rejected = merged.kept_own_profile;
                }
                Err(e) => warnings.push(format!("image {} XMP: {e}", src.source_id)),
            }
        }
        // (a packet that chose another profile)
        from_look = still_on(from_look, &p);
        // (a row whose packet wasn't read: the look fitted to the camera the earlier rows gave the record)
        fit_offline_look(&s.lut_profiles, &mut p, picked, looked && !fitted_in_read, &mut from_look, &mut kept);
        // (the settings are still those of an earlier row whose profile was left out: the fits above measure only the
        // look, and what that row kept stays counted)
        kept |= staged_rejected;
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
        if lightcraft_catalog::dates::iso_seconds(capture_time).is_some() {
            p.captured = Some(capture_time.into());
        } else if !capture_time.is_empty() {
            warnings.push(format!("image {} capture time {capture_time:?} is not a date and was left out", src.source_id));
        }
        if !src.keywords.is_empty() {
            p.meta.keywords = src.keywords.clone();
        }
        if !src.settings.is_empty() && !keep_develop {
            match mapped_settings(
                &src.settings,
                crate::crs::Target::for_photo(&p),
                p.width.max(1) as f64 / p.height.max(1) as f64,
                orientation,
                stored_aspect,
                p.develop.orientation,
            ) {
                Ok(MappedSettings { partial, .. }) if src.untouched => untouched_crop(&mut p, &partial, &now),
                Ok(MappedSettings { partial, unknown, preserve_crop }) => {
                    // Parsed develop text is authoritative for its mapped settings. Start those at
                    // camera defaults after applying XMP, which also carries metadata and spots.
                    let base = at_text_defaults(&p, preserve_crop).inspect_err(|e| warnings.push(format!("image {} settings: {e}", src.source_id)));
                    let mut next = lightcraft_develop::apply_partial(base.as_ref().unwrap_or(&p.develop), &partial, 1.0);
                    let fitted = crate::presets::fit_profile(&s.lut_profiles, crate::presets::photo_camera(&p.meta), &p.develop.profile, &mut next);
                    kept = crate::presets::still_kept(kept, &p.develop.profile, &next.profile, fitted);
                    row_rejected |= fitted;
                    p.develop = Arc::new(next);
                    p.edited = Some(now.clone());
                    if !unknown.is_empty() {
                        unmapped.insert(src.source_id, unknown);
                    }
                }
                Err(e) => warnings.push(format!("image {} settings: {e}", src.source_id)),
            }
        }
        if keep_develop {
            (p.develop, p.edited, p.sidecar_read_profile) = previous_develop;
            // (nothing was carried onto the record's own settings: what it has is what it had, the file step's for a
            // photo that step made)
            kept = from_file_step;
        }
        profile_after_catalog_read(&mut p, read_xmp && !keep_develop);
        kept_own_profile.insert(p.id, kept);
        // (settings text, or settings kept, that gave them another profile)
        let from_look = still_on(from_look, &p);
        s.pin_import_denoisers(&mut p, &mut default_denoiser);
        // Missing files bypass normal-file preparation, including its Local promotion.
        // Import still joins the library, and a virtual copy must inherit that membership.
        let was_local = p.local;
        p.local = false;
        let photo_id = p.id;
        // A record an earlier release stored with Lightroom's zeroed date keeps it when this import's
        // value is left out too. `SetCaptured` would refuse it and the whole batch, and a new virtual
        // copy cloned from `planned` below would store it through `AddPhoto`, so clear it first. A new
        // record can carry the same value from its file or from the master it was cloned from, and
        // `AddPhoto` does not check it, so clear it there too.
        if let Some(c) = p.captured.as_deref().filter(|c| lightcraft_catalog::dates::iso_seconds(c).is_none()) {
            warnings.push(format!("image {} library capture time {c:?} is not a date and was cleared", src.source_id));
            p.captured = None;
        }
        // Only virtual-copy masters, and library photos more than one row resolves to, need a second owned photo while
        // operations are staged. Keeping every photo here doubled the new-record working set on large catalogs.
        // (an earlier row's staging of the photo, which this row started from: the batch holds it once this row's ops
        // follow its)
        // (a new record of a file a later row names too is kept as well: that row resolves to it through `by_path`)
        let repeated = AddedRecords::repeated(&repeated_paths, &src.path, existing_id, master);
        keep_copy_master(&mut copy_master_states, &copy_masters, src.source_id, &p);
        let earlier = if copy_masters.contains(&src.source_id) || repeated { planned.insert(photo_id, p.clone()) } else { None };
        if let Some(stored) = s.catalog.photo(p.id).cloned() {
            // The photo as the batch has it before this row's ops: what an earlier row of this import staged for it
            // (its ops come before this row's), else the stored record. Every before/after comparison below goes
            // through it, so a field an earlier row set and this row sets back is changed back. (Whether the library
            // keeps its own edits is decided above, from the stored record.)
            let before = earlier.map_or(stored, Arc::new);
            if before.kind != p.kind {
                // Repair older imports with existing reversible operations. Removing just the
                // record leaves album/stack membership intact; the enclosing batch is atomic.
                let mut repaired = (*before).clone();
                repaired.kind = p.kind;
                ops.extend([Op::RemovePhoto { id: p.id }, Op::AddPhoto { photo: Box::new(repaired) }]);
            }
            if was_local && promoted.insert(p.id) {
                imported += 1;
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
        } else {
            // (a record an earlier row of this import added is replaced, not counted again)
            let start = repeated.then_some(start).flatten().map(|start| (start, start_look));
            // (a row that set the settings anew started with no earlier row's rejection: `staged` left it out)
            let rejected = staged_rejected || row_rejected;
            let from = SettingsFrom { fitted: from_look, rejected };
            imported += usize::from(added.add(&mut ops, p, start, offline, offline && src.untouched, from));
        }
        by_path.entry(key(&src.path)).or_insert(photo_id);
    }
    let album_count = stage_collections(s, &data, index, &ids, &mut ops, &mut warnings)?;
    if !ops.is_empty() {
        // (the catalog's settings bring their own white balance, an Auto one included: it is stored as it comes, not read from the files here)
        s.prepare_additions(&ops)?;
        s.commit_keeping_wb("Import Lightroom Catalog", Op::Batch { ops })?;
    }
    s.merge_undo(s.undo.len().saturating_sub(undo0), "Import Lightroom Catalog");
    let mut report = json!({"source":data.source,"photos":ids.len(),"imported":imported,"library":s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.to_string_lossy()),"collections":album_count,"preservedExistingEdits":preserved.len(),"inRecentlyDeleted":in_trash.len(),"missing":missing,"failed":files.failed,"warnings":warnings,"skipped":data.skipped,"unmapped":unmapped,"archive":archive_path,"mapping":ids});
    // (photos that kept their own profile, the one the default preset, the sidecar or the catalogue carried being made
    // for another camera, as a file import says)
    let kept_own_profile = kept_own_profile.values().filter(|k| **k).count();
    if kept_own_profile > 0 {
        report["keptOwnProfile"] = Value::from(kept_own_profile);
    }
    Ok(AppliedImport { report, index: index.clone() })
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

/// A record an earlier row of the import added, as [`AddedRecords::staged`] gives it to a later row: whether it was made
/// offline, the file import look picked for it as it was made, which goes on for this row (`look`), and whether an
/// earlier untouched row gave it that look (`looked`). The look picked as it was made, whether or not it goes on for
/// this row, is `picked`: a row that names the camera fits that look to it. For a row that composes onto what the
/// earlier rows gave the record, `fitted` is the profile its settings have from a look or an earlier fit, if they do,
/// and `rejected` whether they came from a row whose profile the camera rule left out.
struct StagedRecord {
    photo: Photo,
    offline: bool,
    look: Option<ImportLook>,
    looked: bool,
    picked: Option<ImportLook>,
    fitted: Option<lightcraft_develop::Profile>,
    rejected: bool,
}

/// One of [`AddedRecords`]: where its op is, whether it was made offline, the develop state it was made with, the file
/// import look picked for it then when it was made offline ([`offline_start_look`]: `look`), and whether an untouched
/// row has given it that look (`looked`), and the profile its settings have from a look or a fit after the last row
/// (`fitted`; `None` when a row chose the profile they have), and whether those settings came from a row whose profile
/// the camera rule left out (`rejected`: a later row that only composes onto them keeps it, one that sets them anew
/// starts without it).
struct Added {
    at: usize,
    offline: bool,
    start: StartState,
    look: Option<ImportLook>,
    looked: bool,
    fitted: Option<lightcraft_develop::Profile>,
    rejected: bool,
}

/// What the settings of a record this import adds offline are from, after a row: the profile a look or a fit put on
/// them, while they still have it (`fitted`), and whether a row whose profile the camera rule left out set them
/// (`rejected`).
struct SettingsFrom {
    fitted: Option<lightcraft_develop::Profile>,
    rejected: bool,
}

/// The file import look of a record this import adds offline, picked once from the record as it is made
/// ([`offline_start_look`]): its settings, its import look, and whether it kept its own profile over one made for
/// another camera. Every untouched row of the record gives it this look, and a later edited row after one keeps it, as
/// a library photo keeps its stored one; it isn't picked again from the record's metadata, which later rows compose (a
/// camera a packet names would pick another default preset).
#[derive(Clone)]
struct ImportLook {
    develop: Arc<lightcraft_develop::DevelopSettings>,
    import_look: Option<Arc<lightcraft_develop::DevelopSettings>>,
    kept: bool,
}

impl ImportLook {
    fn of(p: &Photo, kept: bool) -> Self {
        Self { develop: p.develop.clone(), import_look: p.import_look.clone(), kept }
    }

    /// Puts this look on `p`, with what it kept (`kept`).
    fn put_on(self, p: &mut Photo, kept: &mut bool) {
        (p.develop, p.import_look) = (self.develop, self.import_look);
        *kept |= self.kept;
    }
}

/// The develop state of a record a catalogue import adds as it is made, before any row's import look, settings or
/// packet go on it: its settings, import look, edit time, the profile a sidecar read recorded
/// ([`Photo::sidecar_read_profile`]) and whether it kept its own profile over one made for another camera. Every later
/// untouched row of the same file starts from it, as a record made from that row alone would, and that row's own
/// untouched mark decides whether the import look goes on; so does every later row with an edit of its own, with the
/// file import look an earlier untouched row gave the record put on again, as a library photo keeps its stored one
/// ([`AddedRecords::staged`]); not from what an earlier row gave the record (that row's edit time would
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

/// The photo a catalogue row of library photo `stored` starts from: what an earlier row of this import staged for it
/// (`planned`), else the stored photo. A later row with an edit of its own (settings or a packet) is the whole edit, as
/// it would be alone, so its develop state (and what it kept, `kept`) starts from the stored photo's, not on top of the
/// earlier row's settings, crop or spots; its metadata still composes with the earlier row's (#6298). An untouched later
/// row of an online original the file step just added (`added_by_files`, not promoted from Local) starts from the
/// stored file-import state too, the way an untouched later row of a staged offline record starts from its own (#6300).
/// Whether a row has an edit of its own is [`edits_of_its_own`].
fn library_row_start(
    planned: &HashMap<PhotoId, Photo>,
    stored: &Photo,
    src: &CatalogPhoto,
    files: &crate::import::ImportReport,
    added_by_files: bool,
    kept: &mut bool,
) -> Photo {
    let Some(staged) = planned.get(&stored.id) else { return stored.clone() };
    let mut p = staged.clone();
    if (src.untouched && added_by_files) || edits_of_its_own(src, stored) {
        StartState::of(stored, files.kept_own_profile_photos.contains(&stored.id.0)).restore(&mut p, kept);
    }
    p
}

/// Whether a catalogue row of the photo `p` has an edit of its own: it isn't untouched, and has settings text or a
/// develop packet. Such a row is the whole edit, as it would be alone, so a later row of a photo an earlier row of the
/// same import resolved to starts from the photo's develop state before that row, a library photo's stored one
/// ([`library_row_start`]) or the state a record this import adds was made with ([`AddedRecords::staged`]).
/// A packet with no develop value it can give the photo (only a caption, say, or a slider holding no number) is no edit
/// of its own.
fn edits_of_its_own(src: &CatalogPhoto, p: &Photo) -> bool {
    if src.untouched {
        return false;
    }
    if !src.settings.is_empty() {
        return true;
    }
    // (a packet of bookkeeping alone, such as a digest, maps to no setting and warns of nothing but skipped metadata;
    // an adjustment no setting maps, an Upright transform say, warns of itself; a slider, curve or crop left unset,
    // Lightroom's deferred value, or holding an invalid one warns as unmapped but changes nothing)
    if src.xmp.is_empty() {
        return false;
    }
    let props = lightcraft_meta::parse_xmp(&src.xmp).map(|d| d.properties).unwrap_or_default();
    let nothing = |field: &String| crate::crs::gives_nothing(&props, field);
    crate::sidecar::parse_sidecar(&src.xmp, crate::crs::Target::for_photo(p)).is_ok_and(|sc| match &sc.develop {
        Some(crate::sidecar::DevelopPatch::Full(_)) => true,
        Some(crate::sidecar::DevelopPatch::Partial(v)) => {
            v.as_object().is_none_or(|o| !o.is_empty())
                || sc.warnings.iter().any(|w| match w.code {
                    crate::import::ImportWarningCode::SkippedXmpMetadata => false,
                    crate::import::ImportWarningCode::UnmappedXmp => !w.fields.iter().all(nothing),
                    _ => true,
                })
        }
        None => false,
    })
}

impl AddedRecords {
    /// Whether a later row may resolve to the photo a row at `path` stages: the row names a file another row names too,
    /// and is a library photo or a new original (not a virtual copy, found by its catalog identity alone).
    fn repeated(repeated_paths: &HashSet<String>, path: &str, existing_id: Option<PhotoId>, master: i64) -> bool {
        repeated_paths.contains(&key(path)) && (existing_id.is_some() || master == 0)
    }

    /// The record an earlier row added that `existing_id` (a row's lookup) names, as staged in `planned`. `None` for a
    /// photo in the library, or none. For an untouched row `src` or one with an edit of its own ([`edits_of_its_own`]),
    /// the record (and what it kept, `kept`) is put back to the develop state it was made with ([`StartState`]); its
    /// metadata stays as the earlier rows composed it.
    fn staged(
        &self,
        existing_id: Option<PhotoId>,
        library: &lightcraft_catalog::Catalog,
        planned: &HashMap<PhotoId, Photo>,
        src: &CatalogPhoto,
        kept: &mut bool,
    ) -> Option<StagedRecord> {
        let id = existing_id.filter(|id| library.photo(*id).is_none())?;
        let added = self.0.get(&id)?;
        let mut p = planned.get(&id)?.clone();
        // (an untouched row's develop state is its own, and so is a row's with an edit of its own: it is the whole edit,
        // as alone, and as the same row gives the record once it is a library photo, so a reimport of the same
        // catalogue gives the same record. A row with neither composes onto what the earlier rows gave the record)
        let edited = edits_of_its_own(src, &p);
        // (an untouched row gives the record the file import look picked for it as it was made, as that row alone
        // would; an edited row keeps it when an earlier untouched row gave it, as a library photo keeps its stored one:
        // it goes on again over the start state)
        // (whether or not the look differs from the camera defaults: with no default preset, it is a raw's sharpening
        // and colour noise reduction, which the start state, made before any look, lacks)
        let look = added.look.clone().filter(|_| src.untouched || (edited && added.looked));
        if src.untouched || edited {
            added.start.clone().restore(&mut p, kept);
        }
        // (a row whose develop state is its own starts again from the start state: no earlier fit is on it)
        let fitted = added.fitted.clone().filter(|_| !src.untouched && !edited);
        let rejected = added.rejected && !src.untouched && !edited;
        Some(StagedRecord { photo: p, offline: added.offline, look, looked: added.looked, picked: added.look.clone(), fitted, rejected })
    }

    /// Stage the new record `p`: replaces the op that added it when an earlier row did, else adds it (remembered, with
    /// the develop state it was made with and the file import look picked for it then, when a later row may name its
    /// file: `start`). Whether this row gave it that look (`looked`, an untouched row of a record made offline) is
    /// remembered, for a later edited row to keep it, and so is the profile its settings have from a look or a fit
    /// (`fitted`), for a later row to fit again, with whether they came from a row whose profile was left out
    /// (`rejected`). Returns whether it is a record of its own.
    fn add(
        &mut self,
        ops: &mut Vec<Op>,
        p: Photo,
        start: Option<(StartState, Option<ImportLook>)>,
        offline: bool,
        looked: bool,
        SettingsFrom { fitted, rejected }: SettingsFrom,
    ) -> bool {
        if let Some(added) = self.0.get_mut(&p.id)
            && let Some(op) = ops.get_mut(added.at)
        {
            added.looked |= looked;
            added.fitted = fitted;
            added.rejected = rejected;
            *op = Op::AddPhoto { photo: Box::new(p) };
            return false;
        }
        if let Some((start, look)) = start {
            self.0.insert(p.id, Added { at: ops.len(), offline, start, look, looked, fitted, rejected });
        }
        ops.push(Op::AddPhoto { photo: Box::new(p) });
        true
    }
}

/// The collection set a Lightroom collection's album goes into (`None`: the top level), and whether that isn't its
/// Lightroom parent. A LightCraft album nests only in a folder, but Lightroom also keeps a print, book, slideshow or
/// web gallery (or, in an odd catalog, a collection) inside a plain or smart collection, and a parent can be
/// system-only (not imported) or gone from the catalog. Such an album joins the nearest collection set above it.
fn collection_parent(collection: &Row, collections: &HashMap<i64, &Row>, sets: &HashSet<i64>) -> (Option<i64>, bool) {
    let mut at = number(collection, "parent");
    let mut seen = HashSet::from([number(collection, "id_local")]);
    while at != 0 && !sets.contains(&at) {
        // `validate` rejects cycles and deep chains; stop at the top level if one got here anyway.
        if seen.len() > 64 || !seen.insert(at) {
            return (None, true);
        }
        at = collections.get(&at).map_or(0, |r| number(r, "parent"));
    }
    ((at != 0).then_some(at), at != number(collection, "parent"))
}

#[cfg(test)]
pub(crate) mod tests;
