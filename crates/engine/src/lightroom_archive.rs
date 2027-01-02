//! Bounded, deduplicated persistence for Lightroom import source data.
//!
//! Archives use a deterministic JSON representation wrapped in zlib.  The JSON
//! writer streams through a bounded compressor, so an import cannot first build
//! an unbounded archive buffer.  The catalog reader decodes Lightroom's compressed
//! XMP and history-step and snapshot settings and omits other blob columns, so
//! decoded XMP, settings, history, snapshots, identities, paths, collections &
//! membership remain available for recovery.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use miniz_oxide::deflate::{
    core::{CompressorOxide, create_comp_flags_from_zip_params},
    stream::deflate,
};
use miniz_oxide::{MZFlush, MZStatus};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, SerializeStruct, Serializer};
use serde_json::Value;

use crate::lightroom_catalog::{CatalogImport, CatalogPhoto};

/// Maximum size of one complete archive on disk, including format header.
pub const MAX_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum total size retained in managed archives.
pub const MAX_TOTAL_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum number of managed archives retained.
pub const MAX_MANAGED_ARCHIVES: usize = 8;

/// Why [`store_with`] stored no archive.
#[derive(Debug)]
pub enum StoreError {
    /// The archive would pass [`MAX_ARCHIVE_BYTES`], as JSON or on disk.
    TooBig,
    /// Anything else, such as a folder or file that can't be written.
    Failed(String),
}

impl From<String> for StoreError {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooBig => write!(f, "{TooBig}"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// What [`store_best_effort`] kept.
#[derive(Debug, PartialEq, Eq)]
pub enum Kept {
    /// The whole archive.
    All(Stored),
    /// The archive without some parts: with them it passed [`MAX_ARCHIVE_BYTES`].
    Without(Stored, LeftOut),
    /// No archive: it passed [`MAX_ARCHIVE_BYTES`] even without all that can be left out.
    Nothing,
}

/// What an archive leaves out to stay within [`MAX_ARCHIVE_BYTES`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// The skipped images' records (`skipped_photos`).
    pub skipped_records: bool,
    /// How many of the last skipped images aren't listed in `skipped` with their id and reason, only counted.
    pub skipped_unlisted: usize,
    /// The skipped images altogether: there was no room even to count them (all are `skipped_unlisted`).
    pub skipped_uncounted: bool,
    /// The settings (`text`) of history steps and snapshots.
    pub settings: bool,
}

/// How many skipped images an archive still lists when the whole list makes it too big.
const SKIPPED_LISTED: usize = 1000;
const FORMAT_VERSION: u8 = 1;
const HEADER: &[u8] = b"LC-LRARCH\0\x01Z";
const NAME_PREFIX: &str = "lightroom-import-";
const NAME_SUFFIX: &str = ".lca";
const MAX_SCAN: usize = 1024;
const IO_BUFFER: usize = 16 * 1024;

/// A saved archive. Once it is published it is complete, so cleanup that fails afterwards (a
/// temporary left behind, an old archive that could not be retired) is reported beside it, not
/// as a failure to save it.
#[derive(Debug, PartialEq, Eq)]
pub struct Stored {
    pub path: PathBuf,
    /// What could not be cleaned up after the archive was published, if anything.
    pub cleanup_failed: Option<String>,
}

impl Stored {
    fn new(path: PathBuf, problems: Vec<String>) -> Self {
        Self { path, cleanup_failed: (!problems.is_empty()).then(|| problems.join("; ")) }
    }
}

/// [`store_with`], leaving nothing out.
#[cfg(test)]
pub fn store(directory: &Path, data: &CatalogImport) -> Result<Stored, StoreError> {
    store_with(directory, data, LeftOut::default())
}

/// Store compact source data, without what `leave_out` names, below `directory` and return its managed archive.
///
/// The operation is safe to call before catalog mutation.  It rejects a
/// symlink directory, writes only `lightroom-import-<number>.lca`, compares the
/// complete bounded byte stream with recent managed archives, and retains at
/// most [`MAX_MANAGED_ARCHIVES`] and [`MAX_TOTAL_ARCHIVE_BYTES`].  Legacy
/// `lightroom-import-*.json` files are deliberately ignored and preserved for
/// an explicit caller warning.
fn store_with(directory: &Path, data: &CatalogImport, leave_out: LeftOut) -> Result<Stored, StoreError> {
    prepare_directory(directory)?;
    let mut managed = managed_files(directory)?;
    managed.sort_by_key(|entry| entry.index);

    let temporary = temporary_path(directory)?;
    write_archive(&temporary, data, leave_out).inspect_err(|_| {
        let _ = remove_managed_file(&temporary);
    })?;

    let recent = managed.iter().rev().take(MAX_MANAGED_ARCHIVES);
    for entry in recent {
        let same = match same_bounded(&temporary, &entry.path) {
            Ok(same) => same,
            Err(error) => {
                let _ = remove_managed_file(&temporary);
                return Err(error.to_string().into());
            }
        };
        if same {
            // the matching archive already exists: what is left is cleanup
            let mut problems = Vec::new();
            if let Err(error) = remove_managed_file(&temporary) {
                problems.push(format!("could not remove the temporary {}: {error}", temporary.display()));
            }
            let matched = entry.path.clone();
            problems.extend(prune_existing(&managed, Some(&matched)));
            lightcraft_catalog::safe_file::sync_dir(directory);
            return Ok(Stored::new(matched, problems));
        }
    }

    let index = managed.last().map_or(0, |entry| entry.index.saturating_add(1));
    if managed.last().is_some_and(|entry| entry.index == u64::MAX) {
        let _ = remove_managed_file(&temporary);
        return Err(StoreError::Failed("managed Lightroom archive index is exhausted".into()));
    }
    let destination = match next_destination(directory, index) {
        Ok(path) => path,
        Err(error) => {
            let _ = remove_managed_file(&temporary);
            return Err(error.into());
        }
    };
    let size = match fs::metadata(&temporary) {
        Ok(meta) => meta.len(),
        Err(error) => {
            let _ = remove_managed_file(&temporary);
            return Err(error.to_string().into());
        }
    };
    let new_entry = Managed { index, path: destination.clone(), size };
    let mut after = managed;
    after.push(new_entry);
    after.sort_by_key(|entry| entry.index);
    let retirees = match retirement_set(&after) {
        Ok(retirees) => retirees,
        Err(error) => {
            let _ = remove_managed_file(&temporary);
            return Err(error.into());
        }
    };
    let quarantined = match quarantine(&retirees) {
        Ok(quarantined) => quarantined,
        Err(error) => {
            let _ = remove_managed_file(&temporary);
            return Err(error.into());
        }
    };

    if let Err(error) = publish_new(&temporary, &destination) {
        rollback_quarantine(&quarantined);
        let _ = remove_managed_file(&temporary);
        return Err(error.to_string().into());
    }
    let problems = clean_up_after_publish(&temporary, &quarantined);
    // the archive's name (and the retired ones' removal) survives a power loss or an unplugged drive
    lightcraft_catalog::safe_file::sync_dir(directory);
    Ok(Stored::new(destination, problems))
}

/// Remove the temporary and the quarantined old archives once the new archive is published, and
/// say what could not be removed. Every removal is tried; none of them can unpublish the archive.
fn clean_up_after_publish(temporary: &Path, quarantined: &[(PathBuf, PathBuf)]) -> Vec<String> {
    let mut problems = Vec::new();
    // after a hard link the temporary is a second name of the archive; after the rename fallback it is gone
    match remove_managed_file(temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            problems.push(format!("could not remove the temporary {}: {error}", temporary.display()));
        }
        _ => {}
    }
    problems.extend(retire(quarantined));
    problems
}

/// Remove quarantined old archives and say which could not be removed. Every removal is tried, so
/// one stuck archive does not keep the rest.
fn retire(quarantined: &[(PathBuf, PathBuf)]) -> Vec<String> {
    quarantined
        .iter()
        .filter_map(|(old, held)| {
            let error = remove_managed_file(held).err()?;
            Some(format!("could not retire {} (left as {}): {error}", old.display(), held.display()))
        })
        .collect()
}

/// Store source data when possible, so catalog import can still complete. An archive past
/// [`MAX_ARCHIVE_BYTES`] is stored again without the skipped images' records, then with only the first
/// [`SKIPPED_LISTED`] of those images listed, then with none, then without even their count, so they never cost an
/// imported photo anything. Only then do the history-step and snapshot settings go, which can be most of a catalog's
/// data, again first with every skipped image listed. One still too big is not stored at all.
pub fn store_best_effort(directory: &Path, data: &CatalogImport) -> Result<Kept, String> {
    let skipped_records = !data.skipped_photos.is_empty();
    let all = data.skipped.len();
    let unlisted = all.saturating_sub(SKIPPED_LISTED);
    let mut tries = vec![LeftOut::default()];
    for settings in [false, true] {
        for (skipped_unlisted, skipped_uncounted) in [(0, false), (unlisted, false), (all, false), (all, all > 0)] {
            tries.push(LeftOut { skipped_records, skipped_unlisted, skipped_uncounted, settings });
        }
    }
    // what a catalog has nothing of is no try of its own
    tries.dedup();
    for left_out in tries {
        match store_with(directory, data, left_out) {
            Ok(stored) if left_out == LeftOut::default() => return Ok(Kept::All(stored)),
            Ok(stored) => return Ok(Kept::Without(stored, left_out)),
            Err(StoreError::TooBig) => {}
            Err(StoreError::Failed(why)) => return Err(why),
        }
    }
    Ok(Kept::Nothing)
}

#[derive(Clone, Debug)]
struct Managed {
    index: u64,
    path: PathBuf,
    size: u64,
}

fn prepare_directory(directory: &Path) -> Result<(), String> {
    match fs::symlink_metadata(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(directory).map_err(|e| e.to_string())?,
        _ => {}
    }
    require_real_directory(directory)
}

/// Refuse `directory` when it is a symlink or not a folder, so nothing written below it lands
/// outside the library. The archive and the import index (`lightroom_job`) both check it.
pub(crate) fn require_real_directory(directory: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(directory).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is a link or a file, not a folder", directory.display()));
    }
    Ok(())
}

fn managed_files(directory: &Path) -> Result<Vec<Managed>, String> {
    let mut files = Vec::new();
    for (seen, result) in fs::read_dir(directory).map_err(|e| e.to_string())?.enumerate() {
        if seen >= MAX_SCAN {
            return Err(format!("too many entries in archive directory (limit {MAX_SCAN})"));
        }
        let entry = result.map_err(|e| e.to_string())?;
        let Some(index) = parse_managed_name(&entry.file_name()) else { continue };
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        // An empty file is no archive (a complete one has a header): it is the name claimed by a
        // publish without hard links that was interrupted before its rename. It is left alone (it
        // may be another process's claim in progress), but never counts as saved, matched or kept.
        if meta.len() == 0 {
            continue;
        }
        files.push(Managed { index, path: entry.path(), size: meta.len() });
    }
    Ok(files)
}

fn parse_managed_name(name: &std::ffi::OsStr) -> Option<u64> {
    let name = name.to_str()?;
    let digits = name.strip_prefix(NAME_PREFIX)?.strip_suffix(NAME_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn temporary_path(directory: &Path) -> Result<PathBuf, String> {
    let pid = std::process::id();
    for slot in 0..MAX_SCAN {
        let path = directory.join(format!(".lightroom-import-{pid}-{slot}.tmp"));
        match fs::symlink_metadata(&path) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("no safe temporary archive name available".into())
}

fn next_destination(directory: &Path, mut index: u64) -> Result<PathBuf, String> {
    for _ in 0..MAX_SCAN {
        let path = directory.join(format!("{NAME_PREFIX}{index}{NAME_SUFFIX}"));
        match fs::symlink_metadata(&path) {
            Ok(_) => index = index.checked_add(1).ok_or("managed archive index is exhausted")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("no safe managed archive name available".into())
}

fn write_archive(path: &Path, data: &CatalogImport, leave_out: LeftOut) -> Result<(), StoreError> {
    lightcraft_catalog::safe_file::write_atomic_with(path, &mut |raw| {
        let mut bounded = BoundedWriter { inner: raw, total: 0 };
        bounded.write_all(HEADER)?;
        let mut compressor = ZlibWriter::new(&mut bounded);
        serde_json::to_writer(&mut compressor, &ArchiveRef(data, leave_out)).map_err(json_io)?;
        compressor.finish()?;
        Ok(())
    })
    .map(|_| ())
    .map_err(|error| match error.get_ref().is_some_and(|inner| inner.is::<TooBig>()) {
        true => StoreError::TooBig,
        false => StoreError::Failed(format!("could not write Lightroom archive: {error}")),
    })
}

/// A write error from the archive writers keeps its own `io::Error`, so [`TooBig`] can still be told apart.
fn json_io(error: serde_json::Error) -> io::Error {
    io::Error::from(error)
}

struct BoundedWriter<'a> {
    inner: &'a mut dyn Write,
    total: u64,
}

impl Write for BoundedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let next = self.total.checked_add(bytes.len() as u64).ok_or_else(limit_error)?;
        if next > MAX_ARCHIVE_BYTES {
            return Err(limit_error());
        }
        self.inner.write_all(bytes)?;
        self.total = next;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The archive writers' error when the archive would pass [`MAX_ARCHIVE_BYTES`].
#[derive(Debug)]
struct TooBig;

impl std::fmt::Display for TooBig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lightroom archive exceeds {} MiB", MAX_ARCHIVE_BYTES >> 20)
    }
}

impl std::error::Error for TooBig {}

fn limit_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, TooBig)
}

struct ZlibWriter<'a, 'b> {
    sink: &'a mut BoundedWriter<'b>,
    compressor: CompressorOxide,
    plain: u64,
}

impl<'a, 'b> ZlibWriter<'a, 'b> {
    fn new(sink: &'a mut BoundedWriter<'b>) -> ZlibWriter<'a, 'b> {
        let flags = create_comp_flags_from_zip_params(6, 15, 0);
        ZlibWriter { sink, compressor: CompressorOxide::new(flags), plain: 0 }
    }

    fn run(&mut self, input: &[u8], flush: MZFlush) -> io::Result<()> {
        let mut rest = input;
        loop {
            let mut output = [0u8; IO_BUFFER];
            let result = deflate(&mut self.compressor, rest, &mut output, flush);
            self.sink.write_all(&output[..result.bytes_written])?;
            match result.status {
                Ok(MZStatus::StreamEnd) => return Ok(()),
                Ok(MZStatus::Ok) => {
                    let consumed = result.bytes_consumed;
                    if consumed > rest.len() {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid compressor progress"));
                    }
                    rest = &rest[consumed..];
                    if rest.is_empty() && flush == MZFlush::None {
                        return Ok(());
                    }
                    if consumed == 0 && result.bytes_written == 0 {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "compressor made no progress"));
                    }
                }
                Ok(status) => {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unsupported compressor status: {status:?}")));
                }
                Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("compression failed: {error:?}"))),
            }
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        self.run(&[], MZFlush::Finish)
    }
}

impl Write for ZlibWriter<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let next = self.plain.checked_add(bytes.len() as u64).ok_or_else(limit_error)?;
        if next > MAX_ARCHIVE_BYTES {
            return Err(limit_error());
        }
        self.run(bytes, MZFlush::None)?;
        self.plain = next;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn same_bounded(left: &Path, right: &Path) -> io::Result<bool> {
    let left_meta = fs::symlink_metadata(left)?;
    let right_meta = fs::symlink_metadata(right)?;
    if left_meta.file_type().is_symlink() || right_meta.file_type().is_symlink() || !left_meta.is_file() || !right_meta.is_file() {
        return Ok(false);
    }
    let left_len = left_meta.len();
    let right_len = right_meta.len();
    if left_len != right_len || left_len > MAX_ARCHIVE_BYTES {
        return Ok(false);
    }
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    let mut left_buf = [0u8; IO_BUFFER];
    let mut right_buf = [0u8; IO_BUFFER];
    loop {
        let left_n = left.read(&mut left_buf)?;
        let right_n = right.read(&mut right_buf)?;
        if left_n != right_n {
            return Ok(false);
        }
        if left_n == 0 {
            return Ok(true);
        }
        if left_buf[..left_n] != right_buf[..right_n] {
            return Ok(false);
        }
    }
}

fn retirement_set(entries: &[Managed]) -> Result<Vec<Managed>, String> {
    retirement_set_protected(entries, None)
}

fn retirement_set_protected(entries: &[Managed], protected: Option<&Path>) -> Result<Vec<Managed>, String> {
    let mut ordered = entries.to_vec();
    ordered.sort_by_key(|entry| entry.index);
    let mut total = ordered.iter().try_fold(0u64, |sum, entry| sum.checked_add(entry.size)).ok_or("archive size overflow")?;
    let mut retirees = Vec::new();
    while ordered.len() > MAX_MANAGED_ARCHIVES || total > MAX_TOTAL_ARCHIVE_BYTES {
        let Some(position) = ordered.iter().position(|entry| protected.is_none_or(|path| entry.path != path)) else {
            return Err("cannot satisfy archive retention limit".into());
        };
        let oldest = ordered.remove(position);
        total = total.saturating_sub(oldest.size);
        retirees.push(oldest);
    }
    Ok(retirees)
}

/// Retire what the retention limits no longer allow, keeping `protected`, and say what could not be
/// retired.
fn prune_existing(entries: &[Managed], protected: Option<&Path>) -> Vec<String> {
    match retirement_set_protected(entries, protected).and_then(|retirees| quarantine(&retirees)) {
        Ok(quarantined) => retire(&quarantined),
        Err(error) => vec![error],
    }
}

fn quarantine(entries: &[Managed]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut moved = Vec::new();
    let pid = std::process::id();
    for (slot, entry) in entries.iter().enumerate() {
        let held = entry.path.with_file_name(format!(".lightroom-retire-{pid}-{slot}.tmp"));
        match fs::symlink_metadata(&held) {
            Ok(_) => {
                rollback_quarantine(&moved);
                return Err(format!("retention temporary path already exists: {}", held.display()));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                rollback_quarantine(&moved);
                return Err(error.to_string());
            }
        }
        let meta = fs::symlink_metadata(&entry.path).map_err(|error| {
            rollback_quarantine(&moved);
            error.to_string()
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            rollback_quarantine(&moved);
            return Err(format!("managed archive changed into non-file: {}", entry.path.display()));
        }
        if let Err(error) = fs::rename(&entry.path, &held) {
            rollback_quarantine(&moved);
            return Err(error.to_string());
        }
        moved.push((entry.path.clone(), held));
    }
    Ok(moved)
}

fn rollback_quarantine(moved: &[(PathBuf, PathBuf)]) {
    for (original, held) in moved.iter().rev() {
        let _ = fs::rename(held, original);
    }
}

/// Never replaces an existing archive (`AlreadyExists`), also on a volume without hard links.
fn publish_new(temporary: &Path, destination: &Path) -> io::Result<()> {
    lightcraft_catalog::safe_file::publish_new(temporary, destination)
        .map_err(|error| io::Error::new(error.kind(), format!("cannot publish archive {}: {error}", destination.display())))
}

fn remove_managed_file(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing to remove non-regular archive path"));
    }
    fs::remove_file(path)
}

/// The archive of a catalog import, without what `.1` names.
struct ArchiveRef<'a>(&'a CatalogImport, LeftOut);

impl Serialize for ArchiveRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let LeftOut { skipped_records, skipped_unlisted, skipped_uncounted, settings } = self.1;
        let settings = !settings;
        let skipped = !self.0.skipped.is_empty() && !skipped_uncounted;
        let unlisted = skipped && skipped_unlisted > 0;
        let skipped_photos = skipped && !skipped_records;
        let fields = 7 + [skipped, unlisted, skipped_photos].into_iter().map(usize::from).sum::<usize>();
        let mut out = serializer.serialize_struct("CatalogImportArchive", fields)?;
        out.serialize_field("version", &FORMAT_VERSION)?;
        out.serialize_field("source", &self.0.source)?;
        out.serialize_field("photos", &PhotoSeq(&self.0.photos, settings))?;
        out.serialize_field("collections", &RowSeq(&self.0.collections, None))?;
        out.serialize_field("members", &RowSeq(&self.0.members, None))?;
        out.serialize_field("collection_content", &RowSeq(&self.0.collection_content, None))?;
        out.serialize_field("warnings", &self.0.warnings)?;
        // The images the import left out, with why. Without any, the fields are left out too, so an undamaged catalog
        // archives byte for byte as before and reuses its older copy.
        if skipped {
            let listed = self.0.skipped.len().saturating_sub(skipped_unlisted);
            out.serialize_field("skipped", self.0.skipped.get(..listed).unwrap_or_default())?;
        } else {
            out.skip_field("skipped")?;
        }
        // how many more there were
        if unlisted {
            out.serialize_field("skipped_unlisted", &skipped_unlisted)?;
        } else {
            out.skip_field("skipped_unlisted")?;
        }
        if skipped_photos {
            out.serialize_field("skipped_photos", &PhotoSeq(&self.0.skipped_photos, settings))?;
        } else {
            out.skip_field("skipped_photos")?;
        }
        out.end()
    }
}

/// Photos, with the `text` of their history steps and snapshots only when `.1`.
struct PhotoSeq<'a>(&'a [CatalogPhoto], bool);
impl Serialize for PhotoSeq<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(Some(self.0.len()))?;
        for photo in self.0 {
            out.serialize_element(&PhotoRef(photo, self.1))?;
        }
        out.end()
    }
}

struct PhotoRef<'a>(&'a CatalogPhoto, bool);
impl Serialize for PhotoRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let p = self.0;
        let skip = (!self.1).then_some("text");
        let captioned = !p.caption.is_empty();
        let mut out = serializer.serialize_struct("CatalogPhotoArchive", 10 + usize::from(captioned))?;
        out.serialize_field("source_id", &p.source_id)?;
        out.serialize_field("uuid", &p.uuid)?;
        out.serialize_field("path", &p.path)?;
        out.serialize_field("image", &RowRef(&p.image, None))?;
        out.serialize_field("settings", &p.settings)?;
        out.serialize_field("untouched", &p.untouched)?;
        out.serialize_field("xmp", &p.xmp)?;
        out.serialize_field("keywords", &p.keywords)?;
        out.serialize_field("history", &RowSeq(&p.history, skip))?;
        out.serialize_field("snapshots", &RowSeq(&p.snapshots, skip))?;
        // a caption only Lightroom's IPTC table holds is in no other column: the recovery copy keeps it (#4043). An
        // empty one is left out, so a captionless catalog archives byte for byte as before and reuses its older copy.
        if captioned {
            out.serialize_field("caption", &p.caption)?;
        } else {
            out.skip_field("caption")?;
        }
        out.end()
    }
}

/// Rows, each without the column `.1` names.
struct RowSeq<'a>(&'a [BTreeMap<String, Value>], Option<&'a str>);
impl Serialize for RowSeq<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(Some(self.0.len()))?;
        for row in self.0 {
            out.serialize_element(&RowRef(row, self.1))?;
        }
        out.end()
    }
}

struct RowRef<'a>(&'a BTreeMap<String, Value>, Option<&'a str>);
impl Serialize for RowRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_map(None)?;
        for (key, value) in self.0.iter().filter(|(key, _)| Some(key.as_str()) != self.1) {
            out.serialize_entry(key, value)?;
        }
        out.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lightroom_catalog::{CatalogImport, CatalogPhoto};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn tempdir() -> PathBuf {
        let path = std::env::temp_dir().join(format!("lightcraft-lr-archive-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn data(source: String) -> CatalogImport {
        CatalogImport {
            source,
            catalog_id: None,
            catalog_path: None,
            photos: Vec::new(),
            collections: Vec::new(),
            members: Vec::new(),
            collection_content: Vec::new(),
            warnings: Vec::new(),
            skipped: Vec::new(),
            skipped_photos: Vec::new(),
            keywords_read: true,
            captions_read: true,
        }
    }

    fn rich_data() -> CatalogImport {
        let photo = CatalogPhoto {
            source_id: 7,
            uuid: "uuid-7".into(),
            path: "/photos/one.raw".into(),
            image: BTreeMap::from([("rating".into(), serde_json::json!(5)), ("opaque_blob".into(), serde_json::json!([1, 2, 3, 4]))]),
            settings: "s = { Exposure2012 = 0.75 }".into(),
            untouched: false,
            xmp: "<xmp>decoded</xmp>".into(),
            keywords: vec!["Trips|Goa".into()],
            history: vec![BTreeMap::from([("text".into(), serde_json::json!("step")), ("curve".into(), serde_json::json!([0, 128, 255]))])],
            snapshots: vec![BTreeMap::from([("name".into(), serde_json::json!("before"))])],
            original: crate::lightroom_catalog::Original::Local,
            caption: "Only in IPTC".into(),
        };
        CatalogImport {
            source: "source.lrcat".into(),
            catalog_id: None,
            catalog_path: None,
            photos: vec![photo],
            collections: vec![BTreeMap::from([("name".into(), serde_json::json!("Keepers"))])],
            members: vec![BTreeMap::from([("image".into(), serde_json::json!(7))])],
            collection_content: vec![BTreeMap::from([("rule".into(), serde_json::json!("rating > 3"))])],
            warnings: vec!["one warning".into()],
            skipped: Vec::new(),
            skipped_photos: Vec::new(),
            keywords_read: true,
            captions_read: true,
        }
    }

    fn managed_count(path: &Path) -> usize {
        fs::read_dir(path).unwrap().filter_map(Result::ok).filter(|entry| parse_managed_name(&entry.file_name()).is_some()).count()
    }

    #[test]
    fn deduplicates_identical_deterministic_archives() {
        let path = tempdir();
        let input = data("catalog.lrcat".into());
        let first = store(&path, &input).unwrap().path;
        let second = store(&path, &input).unwrap().path;
        assert_eq!(first, second);
        assert_eq!(managed_count(&path), 1);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn dedup_returns_archive_that_retention_keeps() {
        let path = tempdir();
        let input = data("catalog.lrcat".into());
        let first = store(&path, &input).unwrap().path;
        for index in 1..MAX_MANAGED_ARCHIVES {
            let filler = path.join(format!("lightroom-import-{index}.lca"));
            File::create(filler).unwrap().set_len(19 * 1024 * 1024).unwrap();
        }
        let reused = store(&path, &input).unwrap().path;
        assert_eq!(reused, first);
        assert!(reused.is_file());
        assert!(managed_count(&path) <= MAX_MANAGED_ARCHIVES);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn caps_managed_archive_count_and_preserves_unrelated_files() {
        let path = tempdir();
        let human = path.join("notes.txt");
        let legacy = path.join("lightroom-import-0.json");
        fs::write(&human, b"keep").unwrap();
        fs::write(&legacy, b"legacy").unwrap();
        for index in 0..(MAX_MANAGED_ARCHIVES + 3) {
            let input = data(format!("catalog-{index}.lrcat"));
            store(&path, &input).unwrap();
        }
        assert!(managed_count(&path) <= MAX_MANAGED_ARCHIVES);
        assert_eq!(fs::read(&human).unwrap(), b"keep");
        assert_eq!(fs::read(&legacy).unwrap(), b"legacy");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn rejects_oversize_before_creating_archive() {
        let path = tempdir();
        let input = data("x".repeat((MAX_ARCHIVE_BYTES as usize) + 1));
        assert!(matches!(store(&path, &input), Err(StoreError::TooBig)), "an oversize archive is told apart by its error");
        assert_eq!(managed_count(&path), 0);
        fs::remove_dir_all(path).unwrap();
    }

    /// 5,000 photos with 8 KiB of history settings each: about 40 MiB of JSON.
    fn large_catalog(history: bool) -> CatalogImport {
        let mut input = data("catalog.lrcat".into());
        input.photos = (0..5_000)
            .map(|index| {
                let bulk = format!("history-{index}-{}", "x".repeat(8 * 1024));
                CatalogPhoto {
                    source_id: index,
                    uuid: format!("photo-{index}"),
                    path: format!("/photos/{index}.raw"),
                    image: BTreeMap::new(),
                    settings: if history { String::new() } else { bulk.clone() },
                    untouched: false,
                    xmp: String::new(),
                    keywords: Vec::new(),
                    history: vec![BTreeMap::from([
                        ("name".into(), serde_json::json!("Exposure")),
                        ("text".into(), serde_json::json!(if history { bulk.as_str() } else { "s = {}" })),
                    ])],
                    snapshots: vec![BTreeMap::from([("name".into(), serde_json::json!("Before")), ("text".into(), serde_json::json!("s = {}"))])],
                    original: crate::lightroom_catalog::Original::Local,
                    caption: String::new(),
                }
            })
            .collect();
        input
    }

    #[test]
    fn an_archive_too_big_with_its_history_settings_is_kept_without_them() {
        let path = tempdir();
        let kept = store_best_effort(&path, &large_catalog(true)).unwrap();
        let Kept::Without(archive, LeftOut { settings: true, skipped_records: false, skipped_unlisted: 0, .. }) = kept else {
            panic!("the archive should be kept without settings, not {kept:?}")
        };
        let decoded = crate::lightroom_fixture::read_archive(&archive.path);
        let photos = decoded["photos"].as_array().unwrap();
        assert_eq!(photos.len(), 5_000, "every photo is still archived");
        assert_eq!(photos[7]["uuid"], serde_json::json!("photo-7"));
        assert_eq!(photos[7]["history"], serde_json::json!([{"name": "Exposure"}]), "history steps keep everything but their settings");
        assert_eq!(photos[7]["snapshots"], serde_json::json!([{"name": "Before"}]), "and so do snapshots");
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1, "the first, too big try leaves nothing behind");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn large_catalog_is_best_effort_and_does_not_abort_import() {
        let path = tempdir();
        assert_eq!(store_best_effort(&path, &large_catalog(false)).unwrap(), Kept::Nothing, "too big even without history settings");
        assert_eq!(managed_count(&path), 0);
        fs::remove_dir_all(path).unwrap();
    }

    /// `skipped` left out of the import, with their records.
    fn skip(input: &mut CatalogImport, skipped: Vec<CatalogPhoto>) {
        use crate::lightroom_catalog::{SkipReason, SkippedImage};
        input.skipped = skipped.iter().map(|p| SkippedImage { image: Some(p.source_id), reason: SkipReason::MissingFile }).collect();
        input.skipped_photos = skipped;
    }

    /// The records of skipped images never cost the imported photos their archive, or their history settings: they are
    /// the first to go when it is too big, and the images are still listed with why.
    #[test]
    fn skipped_images_records_are_the_first_to_go_from_an_archive_too_big() {
        // about 24 MiB of photos, and 16 MiB of skipped images' records
        let mut bulky_skipped = large_catalog(false);
        let skipped = bulky_skipped.photos.split_off(3_000);
        skip(&mut bulky_skipped, skipped);
        // photos too big with their history settings, and skipped images' records too big on their own
        let mut bulky_both = large_catalog(true);
        skip(&mut bulky_both, large_catalog(false).photos);
        for (input, settings) in [(bulky_skipped, true), (bulky_both, false)] {
            let path = tempdir();
            let kept = store_best_effort(&path, &input).unwrap();
            let Kept::Without(archive, left_out) = kept else { panic!("some parts should be left out: {kept:?}") };
            assert_eq!(left_out, LeftOut { skipped_records: true, settings: !settings, ..LeftOut::default() });
            let decoded = crate::lightroom_fixture::read_archive(&archive.path);
            assert_eq!(decoded["photos"].as_array().unwrap().len(), input.photos.len(), "every photo is archived");
            assert_eq!(decoded["photos"][7]["settings"], serde_json::json!(input.photos[7].settings));
            assert_eq!(decoded["photos"][7]["history"][0].get("text").is_some(), settings, "history settings go only when they must");
            assert_eq!(decoded["skipped"], serde_json::json!(input.skipped), "every skipped image is still listed with its reason");
            assert!(decoded.get("skipped_photos").is_none(), "without its records");
            fs::remove_dir_all(path).unwrap();
        }
    }

    /// Skipped images whose list alone makes the archive too big (6-digit ids, no records) cost the photos nothing
    /// either: the archive lists the first of them and counts the rest, and the import's own list stays whole.
    #[test]
    fn a_list_of_skipped_images_that_makes_the_archive_too_big_is_shortened() {
        use crate::lightroom_catalog::{SkipReason, SkippedImage};
        let size = |input: &CatalogImport| serde_json::to_vec(&ArchiveRef(input, LeftOut::default())).unwrap().len() as u64;
        // photos that just fit with their history settings, and others that fit only without them
        for settings in [true, false] {
            let mut input = large_catalog(true);
            let each = size(&input) / input.photos.len() as u64;
            input.photos.truncate(((MAX_ARCHIVE_BYTES - 100 * 1024) / each) as usize);
            if !settings {
                // as much again in what is never left out
                let bulk = "x".repeat(8 * 1024);
                input.photos.iter_mut().for_each(|p| p.settings.clone_from(&bulk));
            }
            let mut fits = input.clone();
            if !settings {
                fits.photos.iter_mut().for_each(|p| p.history.iter_mut().for_each(|row| drop(row.remove("text"))));
            }
            input.skipped = (0..30_000).map(|i| SkippedImage { image: Some(100_000 + i), reason: SkipReason::MissingFile }).collect();
            fits.skipped.clone_from(&input.skipped);
            assert!(size(&fits) > MAX_ARCHIVE_BYTES, "the list alone is too much");
            fits.skipped.clear();
            assert!(size(&fits) < MAX_ARCHIVE_BYTES, "and without it the rest fits");

            let path = tempdir();
            let kept = store_best_effort(&path, &input).unwrap();
            let Kept::Without(archive, left_out) = kept else { panic!("a part should be left out: {kept:?}") };
            assert_eq!((left_out.skipped_records, left_out.settings), (false, !settings), "history settings go only when they must");
            let decoded = crate::lightroom_fixture::read_archive(&archive.path);
            assert_eq!(decoded["photos"].as_array().unwrap().len(), input.photos.len(), "every photo is archived");
            assert_eq!(decoded["photos"][7]["history"][0].get("text").is_some(), settings);
            let listed = decoded["skipped"].as_array().unwrap();
            assert!(!listed.is_empty() && listed.len() < input.skipped.len());
            assert_eq!(listed[..], serde_json::json!(input.skipped).as_array().unwrap()[..listed.len()], "the first ones");
            assert_eq!(decoded["skipped_unlisted"], serde_json::json!(input.skipped.len() - listed.len()), "and how many more");
            assert_eq!(left_out.skipped_unlisted, input.skipped.len() - listed.len());
            fs::remove_dir_all(path).unwrap();
        }
    }

    /// Even a short list goes when the photos leave no room for it, before any photo's history settings do.
    #[test]
    fn an_archive_with_no_room_for_a_list_of_skipped_images_only_counts_them() {
        use crate::lightroom_catalog::{SkipReason, SkippedImage};
        let size = |input: &CatalogImport| serde_json::to_vec(&ArchiveRef(input, LeftOut::default())).unwrap().len();
        let mut input = large_catalog(true);
        input.photos.truncate(1);
        let room = MAX_ARCHIVE_BYTES as usize - size(&input) - 1024;
        input.photos[0].settings = "x".repeat(room);
        input.skipped = (0..500).map(|i| SkippedImage { image: Some(100_000 + i), reason: SkipReason::MissingFile }).collect();
        let path = tempdir();
        let kept = store_best_effort(&path, &input).unwrap();
        let Kept::Without(archive, left_out) = kept else { panic!("the list should be left out: {kept:?}") };
        assert_eq!(left_out, LeftOut { skipped_unlisted: input.skipped.len(), ..LeftOut::default() });
        let decoded = crate::lightroom_fixture::read_archive(&archive.path);
        assert_eq!(decoded["skipped"], serde_json::json!([]));
        assert_eq!(decoded["skipped_unlisted"], serde_json::json!(input.skipped.len()));
        assert!(decoded["photos"][0]["history"][0].get("text").is_some(), "history settings are kept");
        fs::remove_dir_all(path).unwrap();
    }

    /// Photos that leave no room even for the count of skipped images are still archived, with their history settings
    /// when those fit.
    #[test]
    fn an_archive_with_no_room_to_count_skipped_images_goes_without_them() {
        use crate::lightroom_catalog::{SkipReason, SkippedImage};
        for settings in [true, false] {
            let mut input = large_catalog(true);
            input.photos.truncate(1);
            let fits = LeftOut { settings: !settings, ..LeftOut::default() };
            let size = serde_json::to_vec(&ArchiveRef(&input, fits)).unwrap().len();
            input.photos[0].settings = "x".repeat(MAX_ARCHIVE_BYTES as usize - size - 16);
            input.skipped = vec![SkippedImage { image: Some(100_000), reason: SkipReason::MissingFile }];
            let path = tempdir();
            let kept = store_best_effort(&path, &input).unwrap();
            let Kept::Without(archive, left_out) = kept else { panic!("the photos should be kept: {kept:?}") };
            assert_eq!(left_out, LeftOut { skipped_unlisted: 1, skipped_uncounted: true, ..fits });
            let decoded = crate::lightroom_fixture::read_archive(&archive.path);
            assert_eq!(decoded["photos"][0]["settings"], serde_json::json!(input.photos[0].settings));
            assert_eq!(decoded["photos"][0]["history"][0].get("text").is_some(), settings, "history settings go only when they must");
            assert!(decoded.get("skipped").is_none() && decoded.get("skipped_unlisted").is_none());
            fs::remove_dir_all(path).unwrap();
        }
    }

    /// Only the size limit leads to a smaller archive or none: any other failure is reported as such.
    #[test]
    fn a_write_failure_is_not_taken_for_an_oversize_archive() {
        let path = tempdir();
        let file = path.join("not-a-folder");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(store(&file, &rich_data()), Err(StoreError::Failed(_))), "a folder that can't be made");
        let folder = path.join("Interop");
        {
            let _full = lightcraft_catalog::safe_file::fail_writes_after(0);
            assert!(matches!(store(&folder, &rich_data()), Err(StoreError::Failed(_))), "a full disk while writing");
            assert!(store_best_effort(&folder, &rich_data()).is_err(), "a failure is an error, not a skipped archive");
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "a failed write leaves nothing behind");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn archive_roundtrips_zlib_payload_and_preserves_numeric_arrays() {
        let path = tempdir();
        let archive = store(&path, &rich_data()).unwrap().path;
        let bytes = fs::read(archive).unwrap();
        assert!(bytes.starts_with(HEADER));
        assert_eq!(crate::lightroom_fixture::ARCHIVE_HEADER, HEADER, "the fixture reads archives with this module's header");
        let json = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&bytes[HEADER.len()..], MAX_ARCHIVE_BYTES as usize).unwrap();
        let decoded: Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded["version"], serde_json::json!(FORMAT_VERSION));
        assert_eq!(decoded["source"], serde_json::json!("source.lrcat"));
        assert_eq!(decoded["photos"].as_array().unwrap().len(), 1);
        assert_eq!(decoded["photos"][0]["source_id"], serde_json::json!(7));
        assert_eq!(decoded["photos"][0]["uuid"], serde_json::json!("uuid-7"));
        assert_eq!(decoded["photos"][0]["path"], serde_json::json!("/photos/one.raw"));
        assert_eq!(decoded["photos"][0]["settings"], serde_json::json!("s = { Exposure2012 = 0.75 }"));
        assert_eq!(decoded["photos"][0]["xmp"], serde_json::json!("<xmp>decoded</xmp>"));
        assert_eq!(decoded["photos"][0]["keywords"], serde_json::json!(["Trips|Goa"]));
        assert_eq!(decoded["photos"][0]["image"]["rating"], serde_json::json!(5));
        assert_eq!(decoded["photos"][0]["image"]["opaque_blob"], serde_json::json!([1, 2, 3, 4]));
        assert_eq!(decoded["photos"][0]["history"].as_array().unwrap().len(), 1);
        assert_eq!(decoded["photos"][0]["history"][0]["curve"], serde_json::json!([0, 128, 255]));
        assert_eq!(decoded["photos"][0]["snapshots"].as_array().unwrap().len(), 1);
        // the caption from Lightroom's IPTC table, read back as the photo had it (#4043)
        let photo: CatalogPhoto = serde_json::from_value(decoded["photos"][0].clone()).unwrap();
        assert_eq!(photo.caption, "Only in IPTC");
        assert_eq!(decoded["collections"].as_array().unwrap().len(), 1);
        assert_eq!(decoded["collections"][0]["name"], serde_json::json!("Keepers"));
        assert_eq!(decoded["members"].as_array().unwrap().len(), 1);
        assert_eq!(decoded["members"][0]["image"], serde_json::json!(7));
        assert_eq!(decoded["collection_content"].as_array().unwrap().len(), 1);
        assert_eq!(decoded["warnings"], serde_json::json!(["one warning"]));
        fs::remove_dir_all(path).unwrap();
    }

    /// An archive written before captions were archived has no `caption` field. A captionless catalog still archives
    /// without one, so storing it again reuses that copy (deduplication compares bytes) instead of adding one that
    /// retires another, and it reads back with an empty caption (#4043).
    #[test]
    fn a_captionless_catalog_reuses_its_archive_from_before_captions() {
        let path = tempdir();
        let mut input = rich_data();
        input.photos[0].caption.clear();
        // the copy an earlier build wrote: this archive's JSON without the caption field it did not know, recompressed
        let written = store(&path, &rich_data()).unwrap().path;
        let json = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&fs::read(&written).unwrap()[HEADER.len()..], MAX_ARCHIVE_BYTES as usize)
            .unwrap();
        let json = String::from_utf8(json).unwrap().replace(r#","caption":"Only in IPTC""#, "");
        assert!(!json.contains("caption"), "the earlier format has no caption field");
        assert!(!json.contains("skipped"), "nor any for skipped images, which this catalog has none of");
        fs::remove_file(&written).unwrap();
        let older = path.join("lightroom-import-0.lca");
        let mut bytes = Vec::new();
        {
            let mut sink = BoundedWriter { inner: &mut bytes, total: 0 };
            sink.write_all(HEADER).unwrap();
            let mut compressor = ZlibWriter::new(&mut sink);
            compressor.write_all(json.as_bytes()).unwrap();
            compressor.finish().unwrap();
        }
        fs::write(&older, bytes).unwrap();
        let decoded = crate::lightroom_fixture::read_archive(&older);
        let photo: CatalogPhoto = serde_json::from_value(decoded["photos"][0].clone()).unwrap();
        assert_eq!(photo.caption, "", "an archive without captions reads as captionless");
        assert_eq!(photo.uuid, "uuid-7");
        assert_eq!(store(&path, &input).unwrap().path, older);
        assert_eq!(managed_count(&path), 1);
        // a caption still makes a new copy that keeps it
        input.photos[0].caption = "Only in IPTC".into();
        let captioned = store(&path, &input).unwrap().path;
        assert_ne!(captioned, older);
        assert_eq!(crate::lightroom_fixture::read_archive(&captioned)["photos"][0]["caption"], serde_json::json!("Only in IPTC"));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retention_enforces_aggregate_byte_cap_with_small_synthetic_entries() {
        let mut entries: Vec<_> = (0..MAX_MANAGED_ARCHIVES as u64)
            .map(|index| Managed { index, path: PathBuf::from(format!("lightroom-import-{index}.lca")), size: 20 * 1024 * 1024 })
            .collect();
        entries.push(Managed { index: 8, path: PathBuf::from("lightroom-import-8.lca"), size: 20 * 1024 * 1024 });
        let retirees = retirement_set(&entries).unwrap();
        assert_eq!(retirees.len(), 3);
        assert_eq!(retirees.iter().map(|entry| entry.index).collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    #[test]
    fn retention_failure_preserves_old_archive() {
        let path = tempdir();
        let old = path.join("lightroom-import-0.lca");
        let held = path.join(format!(".lightroom-retire-{}-0.tmp", std::process::id()));
        fs::write(&old, b"old archive").unwrap();
        fs::write(&held, b"occupied").unwrap();
        let entry = Managed { index: 0, path: old.clone(), size: 11 };
        assert!(quarantine(&[entry]).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"old archive");
        fs::remove_dir_all(path).unwrap();
    }

    /// Cleanup after publishing tries every removal and reports each failure; it never fails the
    /// archive, which is already published.
    #[test]
    fn cleanup_after_publish_reports_what_it_could_not_remove_and_removes_the_rest() {
        let path = tempdir();
        let temporary = path.join(".lightroom-import-new.tmp");
        fs::write(&temporary, b"second name").unwrap();
        // a held name that is no longer a regular file can't be removed; the next one still is
        let (stuck, held_stuck) = (path.join("lightroom-import-0.lca"), path.join(".lightroom-retire-test-0.tmp"));
        let (gone, held_gone) = (path.join("lightroom-import-1.lca"), path.join(".lightroom-retire-test-1.tmp"));
        fs::create_dir(&held_stuck).unwrap();
        fs::write(&held_gone, b"old").unwrap();
        let problems = clean_up_after_publish(&temporary, &[(stuck.clone(), held_stuck.clone()), (gone, held_gone.clone())]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with(&format!("could not retire {} (left as {})", stuck.display(), held_stuck.display())), "{problems:?}");
        assert!(!temporary.exists() && !held_gone.exists());
        let stored = Stored::new(path.join("lightroom-import-2.lca"), problems);
        assert!(stored.cleanup_failed.is_some_and(|note| note.contains("could not retire")));
        fs::remove_dir_all(path).unwrap();
    }

    /// Reusing a matching archive retires the old ones the same way: one that can't be removed is
    /// named, and the ones after it are still removed and named when they fail too.
    #[test]
    fn retire_tries_every_archive_and_names_each_one_it_could_not_remove() {
        let path = tempdir();
        let held = |slot: usize| path.join(format!(".lightroom-retire-test-{slot}.tmp"));
        let old = |slot: usize| path.join(format!("lightroom-import-{slot}.lca"));
        fs::create_dir(held(0)).unwrap();
        fs::write(held(1), b"old").unwrap();
        fs::create_dir(held(2)).unwrap();
        let quarantined: Vec<_> = (0..3).map(|slot| (old(slot), held(slot))).collect();
        let problems = retire(&quarantined);
        assert_eq!(problems.len(), 2, "{problems:?}");
        for (problem, slot) in problems.iter().zip([0, 2]) {
            assert!(problem.starts_with(&format!("could not retire {} (left as {})", old(slot).display(), held(slot).display())), "{problems:?}");
        }
        assert!(!held(1).exists());
        fs::remove_dir_all(path).unwrap();
    }

    /// The folder is synced once the archive has its name (and old ones are retired), so a power
    /// loss can't leave the archive the import reports without that name; also when a matching
    /// archive is reused and old ones are retired. (Unix only: Windows can't open a folder to sync
    /// it, so `sync_dir` does nothing there and counts nothing.)
    #[cfg(unix)]
    #[test]
    fn the_archive_folder_is_synced_after_publishing_and_after_reuse() {
        let path = tempdir();
        let _no_links = lightcraft_catalog::safe_file::without_hard_links();
        let syncs = lightcraft_catalog::safe_file::syncs_on_this_thread;
        // what writing the temporary alone syncs (the file and its folder)
        let scratch = path.join(".scratch.tmp");
        let before = syncs();
        write_archive(&scratch, &rich_data(), LeftOut::default()).unwrap();
        let writing = syncs() - before;
        fs::remove_file(scratch).unwrap();
        let before = syncs();
        let first = store(&path, &rich_data()).unwrap().path;
        assert_eq!(syncs() - before, writing + 1, "published: the folder is synced after the name is given");
        let before = syncs();
        assert_eq!(store(&path, &rich_data()).unwrap().path, first);
        assert_eq!(syncs() - before, writing + 1, "reused: the folder is synced after the cleanup");
        fs::remove_dir_all(path).unwrap();
    }

    /// Issue #3114: a library on exFAT (no hard links) aborted every Lightroom import here.
    #[test]
    fn publishes_on_a_volume_without_hard_links() {
        let path = tempdir();
        let _no_links = lightcraft_catalog::safe_file::without_hard_links();
        let fallbacks = lightcraft_catalog::safe_file::fallback_publishes_on_this_thread;
        let before = fallbacks();
        let first = store(&path, &rich_data()).unwrap().path;
        assert!(fallbacks() > before, "the archive was published by the fallback, not a hard link");
        assert!(fs::read(&first).unwrap().starts_with(HEADER));
        // retention and dedup still work: a new archive gets the next name, the same data reuses it
        let second = store(&path, &data("other.lrcat".into())).unwrap().path;
        assert_ne!(first, second);
        assert_eq!(store(&path, &rich_data()).unwrap().path, first);
        let mut names: Vec<_> = fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["lightroom-import-0.lca", "lightroom-import-1.lca"], "no temporary left behind");
        fs::remove_dir_all(path).unwrap();
    }

    /// A publish without hard links that died after claiming the name leaves an empty file there:
    /// it is not an archive, so it is not reused, not kept in place of a real one, and not replaced.
    #[test]
    fn an_empty_file_left_by_an_interrupted_publish_is_not_an_archive() {
        let path = tempdir();
        let claimed = path.join("lightroom-import-0.lca");
        File::create(&claimed).unwrap();
        let stored = store(&path, &rich_data()).unwrap();
        assert_ne!(stored.path, claimed, "the empty file is not taken for the archive");
        assert!(fs::read(&stored.path).unwrap().starts_with(HEADER));
        assert!(claimed.exists(), "a claim in progress is left alone");
        assert!(managed_files(&path).unwrap().iter().all(|entry| entry.size > 0));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn publishing_without_hard_links_never_replaces_an_existing_archive() {
        let path = tempdir();
        let existing = path.join("lightroom-import-0.lca");
        let temporary = path.join(".lightroom-import-new.tmp");
        fs::write(&existing, b"old archive").unwrap();
        fs::write(&temporary, b"new archive").unwrap();
        let _no_links = lightcraft_catalog::safe_file::without_hard_links();
        let error = publish_new(&temporary, &existing).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(error.to_string().contains("lightroom-import-0.lca"), "{error}");
        assert_eq!(fs::read(&existing).unwrap(), b"old archive");
        assert_eq!(fs::read(&temporary).unwrap(), b"new archive", "the temporary is kept for the caller to remove");
        // a free name takes the fallback: the temporary is renamed (a hard link would leave it in place)
        let fresh = path.join("lightroom-import-1.lca");
        publish_new(&temporary, &fresh).unwrap();
        assert_eq!(fs::read(&fresh).unwrap(), b"new archive");
        assert!(!temporary.exists(), "published by rename, not by a hard link");
        fs::remove_dir_all(path).unwrap();
    }
}
