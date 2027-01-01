//! The face index: one embedding per face region, kept in memory and cached beside the library.
//!
//! Embedding a face costs a model run (tens to hundreds of milliseconds), so each region is embedded once and
//! remembered, keyed by its photo and its box. The cache file (`face-embeddings-<model id>.bin` in the library folder,
//! one per model id, so switching back to an earlier model does not start over) belongs to one `<model id>@<sha256>`
//! tag. When an existing file of this format carries a different tag (for instance a changed model hash), it is moved
//! aside to `face-embeddings-<model id>.<hash>[.n].bin` rather than overwritten. Nothing reads or prunes those
//! archives yet (each is about the size of the cache it was, which can grow beyond 1 GiB). A file of an older format or
//! with a damaged header is simply ignored and rebuilt. A file that cannot be opened or read, is over the size cap
//! ([`MAX_FILE`]) or would not fit in the memory that is free (in [`UNKNOWN_MEMORY_LIMIT`] where the system does not
//! say) is a failed load instead: it is left as it is, nothing is written over it (the session's new faces stay in
//! memory and the load is tried again from time to time), and saving also refuses to grow it past the cap.
//! Embeddings are kept out of the catalog on purpose: they are large, rebuildable, and not comparable between models.
//!
//! Each face also keeps the box to cut its picture from (its "view"): the detector's box when the detector found the same
//! face, so every face is shown equally close however loosely or tightly its own region was drawn (a Lightroom box, an
//! older tool's box), else the region's own box.
//!
//! Layout (little-endian): `"LCFE"`, version `3`, tag length `u16`, the tag (`<model id>@<sha256>`), dimension `u32`,
//! then records of `photo u64`, four `i32` (the region's box in ten-thousandths), four `i32` (the view box likewise), and
//! `dim` `f32`. A later record of the same face replaces the earlier one, and one whose numbers are all -0 takes it out
//! (the face was dropped: [`Index::forget_photos`]). Such a record is like no other face, so a version of the app that
//! doesn't know its meaning doesn't use the dropped reading either, nor write it back.

use std::collections::HashMap;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_geom::Rect;

const MAGIC: &[u8; 4] = b"LCFE";
/// 3: each face averaged with its mirror image ([`lightcraft_faces::runtime::Embedder::embed_faces`]). A file of an
/// older version is not read, so its faces are embedded again rather than mixed with the new ones.
const VERSION: u8 = 3;
/// Largest cache file we read (16 GiB: ~8.2M 512-dim faces, streamed rather than loaded into one buffer).
const MAX_FILE: u64 = 16 << 30;
/// Memory one face costs beyond its numbers: the table's slot (key and entry, with spare slots), the `Arc` counts and the
/// allocator's rounding.
const ENTRY_OVERHEAD: u64 = 144;
/// The memory a cache may take when the system does not say how much is free: half of the 8 GB that the merge assumes
/// for a computer whose memory it cannot read ([`crate::merge`]), so a cache that big is still refused rather than
/// loaded without any bound.
const UNKNOWN_MEMORY_LIMIT: u64 = 4 << 30;
/// Why saving is refused after a failed load (the UI shows a toast when this text changes, so every report of it uses
/// this one string).
const LOAD_FAILED_MESSAGE: &str = "face embeddings cache could not be loaded; refusing to overwrite";
/// How long after a failed load the next save tries to load the cache again.
const LOAD_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
/// The cache is written fresh rather than added to when more than one in this many of its records would be outdated
/// (replaced, or taken out).
const OUTDATED_SHARE: u64 = 4;

/// How much of the cache is read at once.
const READ_BLOCK: usize = 256 * 1024;

/// Whether a cache that needs `needed` bytes of memory may be loaded, given the memory `free` (when known).
fn fits_in_memory(needed: u64, free: Option<u64>) -> bool {
    needed <= free.unwrap_or(UNKNOWN_MEMORY_LIMIT)
}

pub(crate) type Key = (u64, [i32; 4]);

/// One face's record: its embedding and its view box (quantized like a key).
type Entry = (Arc<[f32]>, [i32; 4]);

/// Each of the numbers written for a dropped face. (A real embedding has length 1.)
const DROPPED: f32 = -0.0;

fn is_drop(mut numbers: impl Iterator<Item = f32>) -> bool {
    numbers.all(|v| v.to_bits() == DROPPED.to_bits())
}

/// A quantized box as a rectangle again.
fn rect_of(k: [i32; 4]) -> Rect {
    let f = |v: i32| f64::from(v) / 10_000.0;
    Rect { x0: f(k[0]), y0: f(k[1]), x1: f(k[2]), y1: f(k[3]) }
}

/// A region's box as the integer key it is cached under.
pub(crate) fn region_key(r: &Rect) -> [i32; 4] {
    let q = |v: f64| if v.is_finite() { (v.clamp(-1e3, 1e3) * 10_000.0).round() as i32 } else { 0 };
    [q(r.x0), q(r.y0), q(r.x1), q(r.y1)]
}

#[derive(Default)]
pub(crate) struct Index {
    /// Changes even when replacing an existing embedding leaves the entry count unchanged.
    pub generation: u64,
    /// Changes that invalidate previously indexed faces.
    pub edit_generation: u64,
    /// `<model id>@<sha256>` of the model the embeddings belong to.
    pub tag: String,
    pub dim: usize,
    entries: HashMap<Key, Entry>,
    /// What the file doesn't have yet, in order. A dropped face's numbers are all [`DROPPED`].
    unsaved: Vec<(Key, Entry)>,
    /// Faces that could not be embedded this session (so they are not retried on every call).
    skipped: std::collections::HashSet<Key>,
    /// The cache file on disk belongs to this model, so new records can be appended to it.
    file_matches: bool,
    /// The records in the cache file, the outdated ones too.
    file_records: u64,
    /// The cache file is written fresh at the next save (it ends in half a record, or holds faces forgotten before it
    /// could be loaded).
    rewrite: bool,
    /// The mismatched cache could not be moved aside (e.g. the directory is unwritable); saves for the current
    /// model retry the move before writing and return the failure instead of dropping pending records (note that
    /// switching models again via [`Index::reset`] clears any unsaved records of the abandoned model if its own
    /// flush fails).
    archival_blocked: bool,
    /// Loading an existing cache file failed (I/O error, over-limit, or OOM): refuse to overwrite it on save.
    load_failed: bool,
    /// When a save may try the failed load again.
    retry_load_at: Option<web_time::Instant>,
    /// Photos forgotten while the load had failed: dropped again from what a later load brings in.
    forgotten: std::collections::HashSet<u64>,
    /// The size cap, when a test lowers it.
    #[cfg(test)]
    max_file: Option<u64>,
    /// The free memory, when a test sets it.
    #[cfg(test)]
    free_memory: Option<Option<u64>>,
    pub path: Option<PathBuf>,
}

impl Index {
    /// The largest cache file read, and grown to.
    fn max_file(&self) -> u64 {
        #[cfg(test)]
        if let Some(m) = self.max_file {
            return m;
        }
        MAX_FILE
    }

    /// The memory the system can give now, when it says.
    fn free_memory(&self) -> Option<u64> {
        #[cfg(test)]
        if let Some(m) = self.free_memory {
            return m;
        }
        crate::memory::available_ram()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, photo: u64, rect: &Rect) -> Option<&Arc<[f32]>> {
        self.entries.get(&(photo, region_key(rect))).map(|e| &e.0)
    }

    /// The box to cut this face's picture from, once the scan has looked at it.
    pub fn view(&self, photo: u64, rect: &Rect) -> Option<Rect> {
        self.entries.get(&(photo, region_key(rect))).map(|e| rect_of(e.1))
    }

    #[cfg(test)]
    pub fn contains(&self, photo: u64, rect: &Rect) -> bool {
        self.entries.contains_key(&(photo, region_key(rect)))
    }

    /// Whether this face still has to be embedded.
    pub fn needs(&self, photo: u64, rect: &Rect) -> bool {
        let key = (photo, region_key(rect));
        !self.entries.contains_key(&key) && !self.skipped.contains(&key)
    }

    pub fn skip(&mut self, photo: u64, rect: &Rect) {
        self.skipped.insert((photo, region_key(rect)));
    }

    /// Drop every face of `photo` (its file was replaced, so they were made from other pixels): they are embedded
    /// again, and the next save takes them out of the cache file.
    pub fn forget_photo(&mut self, photo: u64) {
        self.forget_photos(&[photo].into());
    }

    /// [`Self::forget_photo`] for several photos, in one pass over the index however many they are.
    pub fn forget_photos(&mut self, photos: &std::collections::HashSet<u64>) {
        self.generation = self.generation.wrapping_add(1);
        self.edit_generation = self.edit_generation.wrapping_add(1);
        // (a drop still to be written stays: the file has the record it takes out)
        self.unsaved.retain(|(k, entry)| is_drop(entry.0.iter().copied()) || !photos.contains(&k.0));
        let nothing: Arc<[f32]> = vec![DROPPED; self.dim].into();
        let unsaved = &mut self.unsaved;
        self.entries.retain(|k, entry| {
            let dropped = photos.contains(&k.0);
            if dropped {
                unsaved.push((*k, (nothing.clone(), entry.1)));
            }
            !dropped
        });
        self.skipped.retain(|k| !photos.contains(&k.0));
        if self.load_failed {
            self.forgotten.extend(photos);
        }
    }

    #[cfg(test)]
    pub fn insert(&mut self, photo: u64, rect: &Rect, embedding: Vec<f32>) {
        self.insert_with_view(photo, rect, embedding, rect);
    }

    /// Remember a face's embedding and the box to show it by.
    pub fn insert_with_view(&mut self, photo: u64, rect: &Rect, embedding: Vec<f32>, view: &Rect) {
        self.generation = self.generation.wrapping_add(1);
        let entry: Entry = (embedding.into(), region_key(view));
        let key = (photo, region_key(rect));
        if self.entries.insert(key, entry.clone()).is_some() {
            self.edit_generation = self.edit_generation.wrapping_add(1);
        }
        self.unsaved.push((key, entry));
    }

    /// Whether there are embeddings not yet written to the cache file.
    pub fn has_unsaved(&self) -> bool {
        !self.unsaved.is_empty() || self.rewrite || !self.forgotten.is_empty()
    }

    /// Start over for `tag` (`dim` numbers per face), loading what the cache file at `path` holds for it. What the
    /// previous model's index had not written yet is written first; when that fails (its cache could not be loaded, or
    /// has reached the size limit) the faces not written are dropped, with a warning in the log.
    pub fn reset(&mut self, tag: &str, dim: usize, path: Option<PathBuf>) {
        self.generation = self.generation.wrapping_add(1);
        self.edit_generation = self.edit_generation.wrapping_add(1);
        if let Err(e) = self.save() {
            log::warn!("dropping {} changes to the face embeddings that could not be saved for {}: {e}", self.unsaved.len(), self.tag);
        }
        self.tag = tag.to_string();
        self.dim = dim;
        self.path = path;
        self.entries.clear();
        self.unsaved.clear();
        self.skipped.clear();
        self.file_matches = false;
        self.file_records = 0;
        self.rewrite = false;
        self.archival_blocked = false;
        self.load_failed = false;
        self.retry_load_at = None;
        self.forgotten.clear();
        if let Some(p) = self.path.clone() {
            // a cache written for another model (or another hash of this one) is moved aside, not
            // overwritten, so switching never destroys the embeddings already made. The header is read
            // bounded (not the whole file) and a failed rename is logged, not swallowed.
            match Self::read_cache_tag(&p) {
                Ok(Some(old)) if old.as_slice() != tag.as_bytes() => {
                    let aside = Self::archive_path_for(&p, &old);
                    match std::fs::rename(&p, &aside) {
                        Ok(()) => log::info!("moved aside a faces cache written for another model: {}", aside.display()),
                        Err(e) => {
                            // the original still holds the old model's embeddings; do not let a later
                            // save overwrite them. Keep the path so a retry can move it once the directory
                            // is writable again, and report the failure instead of dropping records.
                            log::warn!("could not move aside a mismatched faces cache {}; keeping it in place: {e}", p.display());
                            self.archival_blocked = true;
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    // the header could not be read, so it is not known whether the file holds another
                    // model's embeddings: do not let a save overwrite it until a retry can tell
                    log::warn!("could not read the header of the faces cache {}; keeping it in place: {e}", p.display());
                    self.archival_blocked = true;
                }
            }
            self.load(&p);
        }
    }

    /// Read just the cache header (bounded, not the whole file) and return its model tag: `None` when there is no
    /// file or it is not a cache of this format, an error when it could not be read.
    fn read_cache_tag(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
        // a link to a device or a FIFO is refused without blocking
        let f = match lightcraft_catalog::safe_file::open_regular_max(path, u64::MAX) {
            Ok((f, _)) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut buf = Vec::with_capacity(512);
        f.take(512).read_to_end(&mut buf)?;
        Ok(Self::cache_tag(&buf))
    }

    /// A fixed 64-bit FNV-1a hash of a model tag, used to name a cache moved aside.
    fn tag_hash(tag: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in tag {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// First non-existing `face-embeddings-<id>.<hash>[.n].bin` archive path for `tag`.
    fn archive_path_for(path: &Path, tag: &[u8]) -> PathBuf {
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let hash = Self::tag_hash(tag);
        let mut aside = path.with_file_name(format!("{stem}.{hash:016x}.bin"));
        for n in 1u32.. {
            if !aside.exists() {
                break;
            }
            aside = path.with_file_name(format!("{stem}.{hash:016x}.{n}.bin"));
        }
        aside
    }

    /// Retry moving a mismatched cache aside after a failed archival. On success the path is writable
    /// again and the index is no longer blocked; the failure is returned otherwise so the caller keeps the
    /// pending records.
    fn retry_archival(&mut self) -> std::io::Result<()> {
        let Some(p) = self.path.clone() else {
            return Ok(());
        };
        let old = match Self::read_cache_tag(&p)? {
            Some(old) if old.as_slice() != self.tag.as_bytes() => old,
            // no file, or not a cache of this format: nothing to move aside
            None => {
                self.archival_blocked = false;
                return Ok(());
            }
            // the file belongs to this model after all (it could not be read at the switch): it is loaded, with this
            // session's faces kept on top, by the retry of a failed load
            Some(_) => {
                self.archival_blocked = false;
                if !self.load_failed {
                    self.load_failed = true;
                    self.retry_load_at = None;
                }
                return Ok(());
            }
        };
        let aside = Self::archive_path_for(&p, &old);
        match std::fs::rename(&p, &aside) {
            Ok(()) => {
                log::info!("moved aside a faces cache written for another model: {}", aside.display());
                self.archival_blocked = false;
                Ok(())
            }
            // the cache is gone, so there is nothing to archive: let the fresh write proceed
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.archival_blocked = false;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// The model tag a cache file was written for, or `None` when it is not a cache of this format.
    fn cache_tag(bytes: &[u8]) -> Option<Vec<u8>> {
        let rest = bytes.strip_prefix(MAGIC)?;
        let (v, rest) = rest.split_first()?;
        if *v != VERSION {
            return None;
        }
        let (l, rest) = rest.split_at_checked(2)?;
        let taglen = usize::from(u16::from_le_bytes([l[0], l[1]]));
        let (tag, _) = rest.split_at_checked(taglen)?;
        Some(tag.to_vec())
    }

    /// The load failed: nothing of the file is kept, and saving leaves it alone until a later load succeeds.
    fn fail_load(&mut self) {
        self.entries.clear();
        self.file_matches = false;
        self.rewrite = false;
        self.load_failed = true;
        self.retry_load_at = Some(web_time::Instant::now() + LOAD_RETRY);
    }

    fn load(&mut self, path: &Path) {
        let (file, len) = match lightcraft_catalog::safe_file::open_regular_max(path, self.max_file()) {
            Ok(opened) => opened,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                log::warn!("could not open face embeddings cache {}: {e}", path.display());
                self.fail_load();
                return;
            }
        };
        let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
        let mut prefix = [0u8; 7];
        if let Err(e) = reader.read_exact(&mut prefix) {
            if e.kind() != std::io::ErrorKind::UnexpectedEof {
                log::warn!("could not read face embeddings header {}: {e}", path.display());
                self.fail_load();
            }
            return;
        }
        if &prefix[..4] != MAGIC || prefix[4] != VERSION {
            return;
        }
        let tag_len = usize::from(u16::from_le_bytes([prefix[5], prefix[6]]));
        let mut tag_and_dim = vec![0u8; tag_len + 4];
        if let Err(e) = reader.read_exact(&mut tag_and_dim) {
            if e.kind() != std::io::ErrorKind::UnexpectedEof {
                log::warn!("could not read face embeddings header {}: {e}", path.display());
                self.fail_load();
            }
            return;
        }
        let (tag, dim_bytes) = tag_and_dim.split_at(tag_len);
        let dim = u32::from_le_bytes([dim_bytes[0], dim_bytes[1], dim_bytes[2], dim_bytes[3]]) as usize;
        if tag != self.tag.as_bytes() || dim != self.dim || dim == 0 {
            return;
        }
        let record = 8 + 16 + 16 + dim * 4;
        let remaining = len.saturating_sub(7 + tag_len as u64 + 4);
        let faces = remaining / record as u64;
        // every face is held in memory: a cache that does not fit in what is free is left alone, not loaded into swap.
        // Outdated records take none, and saves keep them to OUTDATED_SHARE of the file: what would not fit even with that
        // many is refused before it is read, and the rest once the faces read do not fit.
        let memory = |faces: u64| faces.saturating_mul(dim as u64 * 4 + ENTRY_OVERHEAD);
        let free = self.free_memory();
        let too_big = |faces: u64| {
            let needed = memory(faces);
            if fits_in_memory(needed, free) {
                return false;
            }
            match free {
                Some(free) => log::warn!("face embeddings cache {} needs about {needed} bytes of memory and only {free} are free", path.display()),
                None => log::warn!(
                    "face embeddings cache {} needs about {needed} bytes of memory, more than the {UNKNOWN_MEMORY_LIMIT} allowed when free memory is unknown",
                    path.display()
                ),
            }
            true
        };
        let live = faces - faces / OUTDATED_SHARE;
        if too_big(live) {
            self.fail_load();
            return;
        }
        if let Err(e) = self.entries.try_reserve(usize::try_from(live).unwrap_or(usize::MAX)) {
            log::warn!("face embeddings cache {} is too large for memory: {e}", path.display());
            self.fail_load();
            return;
        }
        // read from the last record to the first: the last one of a face is the one that counts, so an outdated record is
        // known for one before it takes any memory
        let mut dropped = std::collections::HashSet::new();
        let start = 7 + tag_len as u64 + 4;
        let per_block = (READ_BLOCK / record).max(1);
        let mut block = vec![0u8; per_block * record];
        let mut left = faces;
        while left > 0 {
            let n = left.min(per_block as u64);
            left -= n;
            let block = &mut block[..n as usize * record];
            if let Err(e) = reader.seek(std::io::SeekFrom::Start(start + left * record as u64)).and_then(|_| reader.read_exact(block)) {
                log::warn!("could not read face embeddings cache {}: {e}", path.display());
                self.fail_load();
                return;
            }
            for rec in block.rchunks_exact(record) {
                let photo = u64::from_le_bytes([rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7]]);
                let int = |at: usize| i32::from_le_bytes([rec[at], rec[at + 1], rec[at + 2], rec[at + 3]]);
                let key = (photo, [int(8), int(12), int(16), int(20)]);
                let view = [int(24), int(28), int(32), int(36)];
                if self.entries.contains_key(&key) || dropped.contains(&key) {
                    continue;
                }
                let numbers = || rec[40..].as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c));
                // (a damaged record says nothing of an earlier one)
                if !numbers().all(f32::is_finite) {
                    continue;
                }
                if is_drop(numbers()) {
                    dropped.insert(key);
                    continue;
                }
                if self.entries.len() as u64 >= live && too_big(self.entries.len() as u64 + 1) {
                    self.fail_load();
                    return;
                }
                if let Err(e) = self.entries.try_reserve(1) {
                    log::warn!("face embeddings cache {} exhausted memory: {e}", path.display());
                    self.fail_load();
                    return;
                }
                // one allocation, straight from the record's bytes
                self.entries.insert(key, (numbers().collect(), view));
            }
        }
        self.file_matches = true;
        self.file_records = faces;
        // a half-written last record (a crash while appending): written fresh at the next save, so later records are not
        // appended after it and shifted
        self.rewrite = !remaining.is_multiple_of(record as u64);
    }

    /// After a failed load, once its retry time has come: load the cache again, keeping this session's faces on top of
    /// what it holds. Still failed when the cache cannot be loaded yet.
    fn retry_load(&mut self, path: &Path) {
        if !self.load_failed || self.retry_load_at.is_some_and(|t| web_time::Instant::now() < t) {
            return;
        }
        let session = std::mem::take(&mut self.entries);
        let was_rewrite = self.rewrite;
        self.load_failed = false;
        self.retry_load_at = None;
        self.load(path);
        if self.load_failed {
            // `fail_load` cleared what the attempt had read; this session's faces stay
            self.entries = session;
            self.rewrite = was_rewrite;
            return;
        }
        let before = self.entries.len();
        self.entries.retain(|k, _| !self.forgotten.contains(&k.0));
        self.rewrite |= was_rewrite || self.entries.len() != before;
        self.forgotten.clear();
        self.entries.extend(session);
        // the indexed faces changed: person suggestions are cached on these counters
        self.generation = self.generation.wrapping_add(1);
        self.edit_generation = self.edit_generation.wrapping_add(1);
    }

    fn header(&self) -> Vec<u8> {
        let tag = self.tag.as_bytes();
        let mut h = Vec::with_capacity(11 + tag.len());
        h.extend_from_slice(MAGIC);
        h.push(VERSION);
        h.extend_from_slice(&u16::try_from(tag.len()).unwrap_or(0).to_le_bytes());
        h.extend_from_slice(tag);
        h.extend_from_slice(&(self.dim as u32).to_le_bytes());
        h
    }

    fn push_record(&self, buf: &mut Vec<u8>, key: &Key, entry: &Entry) {
        buf.extend_from_slice(&key.0.to_le_bytes());
        key.1.iter().chain(entry.1.iter()).for_each(|k| buf.extend_from_slice(&k.to_le_bytes()));
        entry.0.iter().for_each(|v| buf.extend_from_slice(&v.to_le_bytes()));
    }

    /// Write what was added and dropped since the last save: appended when the file already belongs to this model,
    /// has room and stays mostly current, else the whole index is written fresh (atomically), without the outdated
    /// records. A failure is returned, the records stay pending.
    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.clone() else {
            self.unsaved.clear();
            self.rewrite = false;
            return Ok(());
        };
        if !self.has_unsaved() {
            return Ok(());
        }
        // a blocked archival is retried before writing; the failure is returned so the pending records
        // are kept rather than dropped
        if self.archival_blocked
            && let Err(e) = self.retry_archival()
        {
            // a cache that could not be read at all fails both ways: the load failure is the one reported
            return Err(if self.load_failed { std::io::Error::other(LOAD_FAILED_MESSAGE) } else { e });
        }
        // a cache that could not be loaded is not written over; it is loaded again from time to time
        self.retry_load(&path);
        if self.load_failed {
            return Err(std::io::Error::other(LOAD_FAILED_MESSAGE));
        }
        let rec_bytes = 40 + self.dim * 4;
        let added = self.unsaved.len() as u64;
        let add = added.saturating_mul(rec_bytes as u64);
        let records = self.file_records.saturating_add(added);
        let outdated = records.saturating_sub(self.entries.len() as u64) > records / OUTDATED_SHARE;
        let full = || std::fs::metadata(&path).is_ok_and(|m| m.len().saturating_add(add) > self.max_file());
        let add_to = if self.file_matches && !self.rewrite && !outdated && !full() { open_to_append(&path)? } else { None };
        if let Some(file) = add_to {
            let mut buf = Vec::with_capacity(self.unsaved.len().saturating_mul(rec_bytes));
            for (k, e) in &self.unsaved {
                self.push_record(&mut buf, k, e);
            }
            append(file, &path, &buf, &mut self.rewrite)?;
            self.file_records = records;
        } else {
            let header = self.header();
            let total_bytes = (header.len() as u64).saturating_add((self.entries.len() as u64).saturating_mul(rec_bytes as u64));
            if total_bytes > self.max_file() {
                return Err(std::io::Error::other("face embeddings cache reached size limit"));
            }
            let mut rec = Vec::with_capacity(rec_bytes);
            // a fresh temp file (never a `.part` entry left in the library, which could be a link
            // to a file outside it) renamed over the cache, streamed so a large index isn't doubled in RAM
            lightcraft_catalog::safe_file::write_atomic_nosync_with(&path, &mut |w| {
                let mut w = std::io::BufWriter::with_capacity(64 * 1024, w);
                w.write_all(&header)?;
                for (k, e) in &self.entries {
                    rec.clear();
                    self.push_record(&mut rec, k, e);
                    w.write_all(&rec)?;
                }
                w.flush()
            })?;
            self.file_matches = true;
            self.file_records = self.entries.len() as u64;
            self.rewrite = false;
        }
        self.unsaved.clear();
        Ok(())
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        let _ = self.save();
    }
}

/// The file at `path` to append to. `None` when a fresh write must take its place: it is gone or can't be written to, or
/// it is a link, which is not written through, as the file it leads to may be outside the library.
fn open_to_append(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    match lightcraft_catalog::safe_file::open_regular(path, std::fs::OpenOptions::new().append(true)) {
        Err(e) if matches!(e.kind(), std::io::ErrorKind::InvalidInput | std::io::ErrorKind::PermissionDenied) => Ok(None),
        file => file,
    }
}

/// Append `buf` to `f`, the file at `path`. When the write fails (a full disk), the file is cut back to its old length so
/// the part that got in does not shift what is appended later; when that fails too, `rewrite` is set.
fn append(mut f: std::fs::File, path: &Path, buf: &[u8], rewrite: &mut bool) -> std::io::Result<()> {
    let old_len = f.metadata()?.len();
    let written = f.write_all(buf);
    if written.is_err() {
        drop(f);
        // an append-only handle may not truncate (Windows): cut through a writable one
        let cut = lightcraft_catalog::safe_file::open_regular(path, std::fs::OpenOptions::new().write(true));
        *rewrite |= !cut.is_ok_and(|w| w.is_some_and(|w| w.set_len(old_len).is_ok()));
    }
    written
}

const SCAN_MAGIC: &[u8; 4] = b"LCFS";
const SCAN_VERSION: u8 = 1;
/// The detector a search was made with: a record made by another one is ignored (a better detector may find more).
pub(crate) const SCAN_TAG: &str = "yunet-2023mar";
/// Largest record file we read.
const SCAN_MAX_FILE: u64 = 64 << 20;

/// The photos the detector has already searched for faces, so each is searched once, however many times LightCraft
/// starts. Kept beside the library (`face-scanned.bin`: a header naming the detector, then photo ids, appended to).
/// The focus-point backfill keeps its own record the same way ([`Scanned::new`] with its magic and decoder tag).
pub(crate) struct Scanned {
    set: std::collections::HashSet<u64>,
    unsaved: Vec<u64>,
    path: Option<PathBuf>,
    file_matches: bool,
    /// A photo was taken out ([`Scanned::remove`]): the record is written fresh at the next save.
    rewrite: bool,
    magic: [u8; 4],
    /// What made the record: a file made by anything else is started afresh.
    tag: String,
}

impl Default for Scanned {
    fn default() -> Self {
        Scanned::new(*SCAN_MAGIC, SCAN_TAG)
    }
}

impl Scanned {
    /// An empty record (in memory until [`Scanned::reset`] gives it a path) whose file starts with `magic` and `tag`.
    pub fn new(magic: [u8; 4], tag: &str) -> Scanned {
        Scanned { set: Default::default(), unsaved: Vec::new(), path: None, file_matches: false, rewrite: false, magic, tag: tag.to_string() }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn contains(&self, photo: u64) -> bool {
        self.set.contains(&photo)
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn insert(&mut self, photo: u64) {
        if self.set.insert(photo) {
            self.unsaved.push(photo);
        }
    }

    /// Search `photo` again (its file was replaced).
    pub fn remove(&mut self, photo: u64) {
        if self.set.remove(&photo) {
            self.unsaved.retain(|p| *p != photo);
            self.rewrite = true;
        }
    }

    pub fn has_unsaved(&self) -> bool {
        !self.unsaved.is_empty() || self.rewrite
    }

    /// Start over with the record at `path` (written first: what was not yet saved is not lost).
    pub fn reset(&mut self, path: Option<PathBuf>) {
        let _ = self.save();
        self.set.clear();
        self.unsaved.clear();
        self.file_matches = false;
        self.rewrite = false;
        self.path = path;
        if let Some(p) = self.path.clone() {
            self.load(&p);
        }
    }

    fn header(&self) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&self.magic);
        h.push(SCAN_VERSION);
        let tag = self.tag.as_bytes().get(..usize::from(u16::MAX)).unwrap_or(self.tag.as_bytes());
        h.extend_from_slice(&(tag.len() as u16).to_le_bytes());
        h.extend_from_slice(tag);
        h
    }

    fn load(&mut self, path: &Path) {
        let Ok(bytes) = lightcraft_catalog::safe_file::read_regular(path, SCAN_MAX_FILE) else { return };
        let head = self.header();
        let Some(rest) = bytes.strip_prefix(head.as_slice()) else { return };
        self.file_matches = true;
        // a half-written last id (a crash while appending) is ignored, and the record is written fresh at the next save
        // so later ids are not appended after it and shifted
        let (ids, torn) = rest.as_chunks::<8>();
        self.set.extend(ids.iter().map(|c| u64::from_le_bytes(*c)));
        self.rewrite = !torn.is_empty();
    }

    /// Write what was added since the last save: appended when the file is this detector's, else the whole record
    /// is written fresh (atomically). A failure is returned and the ids stay pending.
    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.clone() else {
            self.unsaved.clear();
            self.rewrite = false;
            return Ok(());
        };
        if self.unsaved.is_empty() && !self.rewrite {
            return Ok(());
        }
        let add_to = if self.file_matches && !self.rewrite { open_to_append(&path)? } else { None };
        if let Some(file) = add_to {
            let buf: Vec<u8> = self.unsaved.iter().flat_map(|id| id.to_le_bytes()).collect();
            append(file, &path, &buf, &mut self.rewrite)?;
        } else {
            let mut buf = self.header();
            buf.extend(self.set.iter().flat_map(|id| id.to_le_bytes()));
            // a fresh temp file (never a `.part` entry left in the library, which could be a link
            // to a file outside it) renamed over the cache
            lightcraft_catalog::safe_file::write_atomic_nosync(&path, &buf)?;
            self.file_matches = true;
            self.rewrite = false;
        }
        self.unsaved.clear();
        Ok(())
    }
}

impl Drop for Scanned {
    fn drop(&mut self) {
        let _ = self.save();
    }
}

/// The matching settings read from a particular version of the models' settings file.
pub(crate) struct MatchingRead {
    pub path: std::path::PathBuf,
    pub stamp: (std::time::SystemTime, u64),
    pub at: std::time::Instant,
    pub basis: (usize, bool),
}

/// What the recognition commands keep between calls: the loaded model and the embeddings made with it.
#[derive(Default)]
pub(crate) struct FacesState {
    pub suggestions: Option<crate::person_suggestions::Suggestions>,
    /// `<model id>@<sha256>` and the loaded model.
    pub embedder: Option<(String, Arc<lightcraft_faces::runtime::Embedder>)>,
    pub index: Index,
    /// When the models folder was last looked at (the per-frame pump trusts a look for a second).
    pub checked: Option<std::time::Instant>,
    /// Whether recognition was switched on when last looked up, and when.
    pub enabled_seen: Option<(std::time::Instant, bool)>,
    pub top_seen: Option<MatchingRead>,
    pub worker: Option<crate::faces_worker::Worker>,
    /// After a failure to load the chosen model, the background pump leaves it alone until then.
    pub retry_at: Option<std::time::Instant>,
    /// Photos the worker is busy with.
    pub in_flight: std::collections::HashSet<lightcraft_catalog::PhotoId>,
    /// Photos still to hand to the worker, and the catalog revision this list was made at.
    pub queue: Vec<lightcraft_catalog::PhotoId>,
    pub queue_stamp: Option<u64>,
    /// When the index was last written to its cache file by the background pump.
    pub saved_at: Option<std::time::Instant>,
    /// Bumped when prepared jobs no longer belong to the current scan.
    pub epoch: u64,
    /// Photos already searched for faces.
    pub scanned: Scanned,
    /// Photos that could not be searched this session (unreadable files): left alone until the next launch.
    pub scan_failed: std::collections::HashSet<u64>,
    /// The scan's row in the activity stack, while photos are left.
    pub task: Option<crate::activity::TaskGuard>,
    /// The most photos left at once since the scan last finished (the row's whole).
    pub peak: u64,
    /// The runs that put the unnamed faces in order, and what the last one worked out.
    pub arrange: crate::faces_arrange::Jobs,
    /// How many of the catalog's revisions were the scan adding the faces it found, not someone's edit.
    pub scan_revisions: u64,
    /// Last error from saving `index` (surfaced to CLI/UI until a later save succeeds or the library changes).
    pub last_save_error: Option<String>,
}

impl FacesState {
    /// Why the index could not be saved: the last failed save, else that its cache could not be loaded (reported before
    /// any save is attempted); `None` when there is no problem.
    pub fn save_error(&self) -> Option<String> {
        self.last_save_error.clone().or_else(|| self.index.load_failed.then(|| LOAD_FAILED_MESSAGE.to_string()))
    }

    /// Another library is being opened: what was learned about the old one is saved when it can be (faces whose save
    /// fails are dropped, with a warning in the log), and nothing of it is kept (photo ids are only unique within a
    /// library). The index is reloaded for the new library.
    pub fn library_changed(&mut self) {
        self.suggestions = None;
        self.arrange.reset();
        self.index.reset("", 0, None);
        self.scanned.reset(None);
        self.scan_failed.clear();
        self.model_changed();
        self.saved_at = None;
        self.last_save_error = None;
    }

    /// Stop using the old recogniser immediately. The next pump must check the new choice
    /// even if it just checked the old one or was waiting to retry a missing model.
    pub fn model_changed(&mut self) {
        self.embedder = None;
        self.checked = None;
        self.enabled_seen = None;
        self.retry_at = None;
        self.reset_scan();
    }

    /// Discard the reserve before any more of the old scan's files are opened. Keep the
    /// same pool so work already running still counts towards the memory limit.
    pub fn reset_scan(&mut self) {
        self.queue.clear();
        self.queue_stamp = None;
        self.in_flight.clear();
        self.task = None;
        self.peak = 0;
        self.invalidate_jobs();
    }

    /// An edit moved a reserved file or changed its library membership. Rebuild just the
    /// bounded reserve from the new catalog, keeping the backlog and the progress row.
    pub fn requeue_reserve(&mut self) {
        self.queue.extend(self.in_flight.drain());
        self.invalidate_jobs();
    }

    fn invalidate_jobs(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(worker) = &self.worker {
            worker.set_epoch(self.epoch);
        }
    }

    /// Photo `id`'s file was replaced by other content: the faces made from the old pixels are dropped and the photo is
    /// searched again (issue #1524). What a worker is still making from the old file is dropped when it comes back.
    pub fn content_replaced(&mut self, id: lightcraft_catalog::PhotoId) {
        self.index.forget_photo(id.0);
        self.scanned.remove(id.0);
        self.scan_failed.remove(&id.0);
    }

    /// The user turned these photos (Rotate Left/Right): their faces were read from the picture as it was turned before,
    /// so what was read is dropped, to be read again (issue #6620). A photo already searched for faces stays searched,
    /// unlike in [`Self::content_replaced`]: having no boxes may mean that the user removed them.
    pub fn turned(&mut self, photos: &std::collections::HashSet<u64>) {
        if photos.is_empty() {
            return;
        }
        self.index.forget_photos(photos);
        self.scan_failed.retain(|id| !photos.contains(id));
        // A scan under way would only come back to these photos when it has done the whole backlog (the queue is made
        // again only when it is empty), so they go to the end of the queue, which is taken first. A photo with the
        // worker is queued when its result comes back, if that was made for the old turn or leaves a face unread. With
        // no scan under way the queue is left alone: the changed catalog revision makes it again.
        if !self.queue.is_empty() || !self.in_flight.is_empty() {
            self.queue.retain(|id| !photos.contains(&id.0));
            let mut ids: Vec<_> = photos.iter().map(|&id| lightcraft_catalog::PhotoId(id)).filter(|id| !self.in_flight.contains(id)).collect();
            ids.sort_unstable_by(|a, b| b.cmp(a));
            self.queue.extend(ids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64) -> Rect {
        Rect { x0: x, y0: 0.1, x1: x + 0.2, y1: 0.4 }
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lc-faceindex-{name}-{}.bin", std::process::id()))
    }

    #[test]
    fn embeddings_survive_a_save_and_load_and_append() {
        let path = temp("roundtrip");
        let _ = std::fs::remove_file(&path);
        let mut a = Index::default();
        a.reset("m@abc", 3, Some(path.clone()));
        a.insert(7, &rect(0.1), vec![1.0, 0.0, 0.5]);
        a.insert(8, &rect(0.3), vec![0.0, 1.0, 0.25]);
        a.save().unwrap();
        a.insert(9, &rect(0.5), vec![0.5, 0.5, 0.5]);
        a.save().unwrap(); // appended
        let mut b = Index::default();
        b.reset("m@abc", 3, Some(path.clone()));
        assert_eq!(b.len(), 3);
        assert_eq!(b.get(8, &rect(0.3)).map(|e| e.to_vec()), Some(vec![0.0, 1.0, 0.25]));
        assert!(b.contains(9, &rect(0.5)) && !b.contains(9, &rect(0.6)) && !b.contains(1, &rect(0.5)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn another_model_a_damaged_file_or_a_torn_tail_are_handled() {
        let path = temp("other");
        let _ = std::fs::remove_file(&path);
        let mut a = Index::default();
        a.reset("m@abc", 3, Some(path.clone()));
        a.insert(1, &rect(0.1), vec![1.0, 0.0, 0.0]);
        a.insert(2, &rect(0.2), vec![0.0, 1.0, 0.0]);
        a.save().unwrap();
        // another model: nothing is loaded, and saving replaces the file for the new model
        let mut other = Index::default();
        other.reset("n@def", 4, Some(path.clone()));
        assert_eq!(other.len(), 0);
        other.insert(5, &rect(0.1), vec![1.0, 0.0, 0.0, 0.0]);
        other.save().unwrap();
        let mut again = Index::default();
        again.reset("n@def", 4, Some(path.clone()));
        assert_eq!(again.len(), 1);
        // capture the bytes before the switch moves the old model's file aside
        let bytes = std::fs::read(&path).unwrap();
        let mut old = Index::default();
        old.reset("m@abc", 3, Some(path.clone()));
        assert_eq!(old.len(), 0, "the old model's records are gone");
        // a torn last record loses only that record
        std::fs::write(&path, &bytes[..bytes.len() - 5]).unwrap();
        let mut torn = Index::default();
        torn.reset("n@def", 4, Some(path.clone()));
        assert_eq!(torn.len(), 0);
        // garbage of every kind is ignored
        for junk in [Vec::new(), b"LCFE".to_vec(), b"LCFE\x01\xff\xff".to_vec(), vec![0xff; 200], b"LCFE\x02\x00\x00".to_vec()] {
            std::fs::write(&path, &junk).unwrap();
            let mut j = Index::default();
            j.reset("n@def", 4, Some(path.clone()));
            assert_eq!(j.len(), 0);
        }
        // and a missing file is fine
        let _ = std::fs::remove_file(&path);
        let mut m = Index::default();
        m.reset("n@def", 4, Some(path.clone()));
        assert_eq!(m.len(), 0);
    }

    #[test]
    fn non_finite_boxes_and_vectors_do_not_break_the_keys() {
        assert_eq!(region_key(&Rect { x0: f64::NAN, y0: f64::INFINITY, x1: 1e300, y1: -1e300 }), [0, 0, 10_000_000, -10_000_000]);
        let path = temp("nan");
        let _ = std::fs::remove_file(&path);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        a.insert(1, &rect(0.1), vec![f32::NAN, 1.0]);
        a.save().unwrap();
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path.clone()));
        assert_eq!(b.len(), 0, "a non-finite vector is not loaded back");
        let _ = std::fs::remove_file(path);
    }

    /// The faces and the search of a photo whose file was replaced are dropped from the files too, not only from memory:
    /// they don't come back at the next launch (issue #1524).
    #[test]
    fn a_forgotten_photo_stays_forgotten_after_reloading() {
        let dir = std::env::temp_dir().join(format!("lc-faces-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (emb, scan) = (dir.join("face-embeddings.bin"), dir.join("face-scanned.bin"));
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(emb.clone()));
        a.insert(1, &rect(0.1), vec![1.0, 0.0]);
        a.insert(2, &rect(0.1), vec![0.0, 1.0]);
        a.save().unwrap();
        a.forget_photo(1);
        assert!(a.has_unsaved());
        a.save().unwrap();
        a.insert(3, &rect(0.1), vec![1.0, 1.0]);
        a.save().unwrap();
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(emb));
        assert!(!b.contains(1, &rect(0.1)) && b.contains(2, &rect(0.1)) && b.contains(3, &rect(0.1)));
        let mut s = Scanned::default();
        s.reset(Some(scan.clone()));
        s.insert(1);
        s.insert(2);
        s.save().unwrap();
        s.remove(1);
        assert!(s.has_unsaved());
        s.save().unwrap();
        s.insert(3);
        s.save().unwrap();
        let mut t = Scanned::default();
        t.reset(Some(scan));
        assert!(!t.contains(1) && t.contains(2) && t.contains(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Turning a photo drops its faces, and the save after it only adds to the file, however many other faces that holds.
    /// What was dropped stays dropped, also when it is dropped again before a save, and a face read again counts.
    #[test]
    fn dropping_faces_adds_to_the_file_and_outlives_a_reload() {
        let path = temp("append-dropped");
        let _ = std::fs::remove_file(&path);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        for photo in 0..20 {
            a.insert(photo, &rect(0.1), vec![1.0, 0.0]);
        }
        a.save().unwrap();
        let before = std::fs::read(&path).unwrap();
        a.forget_photos(&[3, 4].into());
        a.forget_photos(&[3, 4].into());
        a.insert(4, &rect(0.1), vec![0.5, 0.5]);
        a.save().unwrap();
        let after = std::fs::read(&path).unwrap();
        assert!(after.starts_with(&before), "the save added to the file");
        // an older version skips a record with a number that isn't finite, and would go on using the dropped one
        let record = 40 + 2 * 4;
        let added = after[before.len()..].chunks_exact(record).flat_map(|r| r[40..].as_chunks::<4>().0);
        assert!(added.map(|v| f32::from_le_bytes(*v)).all(f32::is_finite));
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path.clone()));
        assert!(!b.contains(3, &rect(0.1)));
        assert_eq!(b.get(4, &rect(0.1)).map(|e| e.to_vec()), Some(vec![0.5, 0.5]));
        assert_eq!(b.len(), 19);
        let _ = std::fs::remove_file(path);
    }

    /// A link put in the place of the cache is replaced by the next save, not written through to the file it leads to.
    #[test]
    fn a_save_does_not_write_through_a_link() {
        let dir = scratch("link");
        let (path, bytes) = small_cache(&dir, 12);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        let elsewhere = dir.join("elsewhere.bin");
        std::fs::rename(&path, &elsewhere).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&elsewhere, &path);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&elsewhere, &path);
        if let Err(e) = linked {
            lightcraft_testkit::skip!(System, "can't create a symbolic link here: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        a.forget_photo(3);
        a.save().unwrap();
        assert!(std::fs::read(&elsewhere).unwrap() == bytes, "the file the link leads to is untouched");
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path.clone()));
        assert_eq!((b.len(), b.contains(3, &rect(0.1))), (11, false));
        assert!(!std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A damaged record (not finite) doesn't take out the reading before it.
    #[test]
    fn a_damaged_record_leaves_the_reading_before_it() {
        let dir = scratch("damaged");
        let (path, bytes) = small_cache(&dir, 12);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        a.insert(3, &rect(0.1), vec![f32::NAN, 1.0]);
        a.save().unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > bytes.len() as u64, "added, not written fresh");
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path.clone()));
        assert_eq!((b.len(), b.contains(3, &rect(0.1))), (12, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache that another program removed is made again by the next save, with every face.
    #[test]
    fn a_cache_that_is_gone_is_written_fresh() {
        let dir = scratch("gone");
        let (path, _) = small_cache(&dir, 12);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        std::fs::remove_file(&path).unwrap();
        a.forget_photo(3);
        a.save().unwrap();
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path.clone()));
        assert_eq!((b.len(), b.contains(3, &rect(0.1))), (11, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Outdated records don't pile up, however often photos are turned, and make room when the file is full.
    #[test]
    fn outdated_records_leave_the_file() {
        let dir = scratch("outdated");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("faces.bin");
        let size = || std::fs::metadata(&path).unwrap().len();
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        for photo in 0..8 {
            a.insert(photo, &rect(0.1), vec![1.0, 0.0]);
        }
        a.save().unwrap();
        let fresh = size();
        a.forget_photo(1);
        a.save().unwrap();
        assert!(size() > fresh);
        a.max_file = Some(size());
        a.insert(1, &rect(0.1), vec![0.0, 1.0]);
        a.save().unwrap();
        assert_eq!(size(), fresh, "the full file was written without its outdated records");
        a.max_file = None;
        for _ in 0..50 {
            a.forget_photo(1);
            a.insert(1, &rect(0.1), vec![0.0, 1.0]);
            a.save().unwrap();
            assert!(size() < fresh * 2);
        }
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path.clone()));
        assert_eq!((b.len(), b.get(1, &rect(0.1)).map(|e| e.to_vec())), (8, Some(vec![0.0, 1.0])));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The memory a cache needs is what its faces take: those of photos turned and read again don't count twice.
    #[test]
    fn outdated_records_do_not_count_against_the_memory() {
        let dir = scratch("outdatedmemory");
        let (path, bytes) = small_cache(&dir, 12);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        a.forget_photo(3);
        a.insert(3, &rect(0.1), vec![0.0, 1.0]);
        a.save().unwrap();
        drop(a);
        assert!(std::fs::metadata(&path).unwrap().len() > bytes.len() as u64, "the file has outdated records");
        let per_face = 2 * 4 + ENTRY_OVERHEAD;
        for (room_for, loaded) in [(12, 12), (11, 0)] {
            let mut b = Index::default();
            b.free_memory = Some(Some(room_for * per_face));
            b.reset("m@abc", 2, Some(path.clone()));
            assert_eq!((b.len(), b.load_failed), (loaded, loaded == 0), "room for {room_for}");
        }
        // a face taken out and not read again needs no room either
        let (path, _) = small_cache(&dir, 12);
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        a.forget_photo(3);
        a.save().unwrap();
        assert_eq!(a.file_records, 13, "taken out by a record of its own");
        drop(a);
        for (room_for, loaded) in [(11, 11), (10, 0)] {
            let mut b = Index::default();
            b.free_memory = Some(Some(room_for * per_face));
            b.reset("m@abc", 2, Some(path.clone()));
            assert_eq!((b.len(), b.load_failed), (loaded, loaded == 0), "room for {room_for}");
            assert!(!b.contains(3, &rect(0.1)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A torn last record (a crash or a full disk while appending) does not shift the records appended after it
    /// (issue #2129).
    #[test]
    fn records_appended_after_a_torn_tail_stay_aligned() {
        let dir = std::env::temp_dir().join(format!("lc-faces-torn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (emb, scan) = (dir.join("face-embeddings.bin"), dir.join("face-scanned.bin"));
        let junk = |p: &Path| {
            let mut f = std::fs::OpenOptions::new().append(true).open(p).unwrap();
            f.write_all(&[0x3f; 5]).unwrap();
        };
        let mut a = Index::default();
        a.reset("m@abc", 3, Some(emb.clone()));
        a.insert(7, &rect(0.1), vec![1.0, 0.0, 0.5]);
        a.save().unwrap();
        drop(a);
        junk(&emb);
        let mut b = Index::default();
        b.reset("m@abc", 3, Some(emb.clone()));
        b.insert(9, &rect(0.5), vec![0.5, 0.25, 0.125]);
        b.save().unwrap();
        drop(b);
        let mut c = Index::default();
        c.reset("m@abc", 3, Some(emb));
        assert_eq!(c.len(), 2);
        assert_eq!(c.get(7, &rect(0.1)).map(|e| e.to_vec()), Some(vec![1.0, 0.0, 0.5]));
        assert_eq!(c.get(9, &rect(0.5)).map(|e| e.to_vec()), Some(vec![0.5, 0.25, 0.125]));
        let mut s = Scanned::default();
        s.reset(Some(scan.clone()));
        s.insert(42);
        s.save().unwrap();
        drop(s);
        junk(&scan);
        let mut t = Scanned::default();
        t.reset(Some(scan.clone()));
        t.insert(43);
        t.save().unwrap();
        drop(t);
        let mut u = Scanned::default();
        u.reset(Some(scan));
        assert!(u.contains(42) && u.contains(43) && u.len() == 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_tags_archives_the_old_cache_without_overwriting_earlier_archives() {
        let dir = std::env::temp_dir().join(format!("lc-faces-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let emb = dir.join("face-embeddings-m.bin");

        let mut a = Index::default();
        a.reset("m@v1", 3, Some(emb.clone()));
        a.insert(1, &rect(0.1), vec![1.0, 0.0, 0.0]);
        a.save().unwrap();
        let v1_bytes = std::fs::read(&emb).unwrap();

        // First switch: m@v1 -> m@v2 archives m@v1 with its original contents.
        a.reset("m@v2", 3, Some(emb.clone()));
        let archive0 = dir.join(format!("face-embeddings-m.{:016x}.bin", Index::tag_hash(b"m@v1")));
        assert_eq!(std::fs::read(&archive0).unwrap(), v1_bytes);
        a.insert(2, &rect(0.2), vec![0.0, 1.0, 0.0]);
        a.save().unwrap();

        // Switch back to m@v1 and write a smaller/different cache, then switch to m@v2 again:
        // the second archive of m@v1 must pick `.1.bin` and leave the first archive intact.
        a.reset("m@v1", 3, Some(emb.clone()));
        a.insert(3, &rect(0.3), vec![0.0, 0.0, 1.0]);
        a.save().unwrap();
        let v1_second = std::fs::read(&emb).unwrap();
        assert_ne!(v1_second, v1_bytes);

        a.reset("m@v2", 3, Some(emb.clone()));
        let archive1 = dir.join(format!("face-embeddings-m.{:016x}.1.bin", Index::tag_hash(b"m@v1")));
        assert_eq!(std::fs::read(&archive0).unwrap(), v1_bytes, "first archive must stay untouched");
        assert_eq!(std::fs::read(&archive1).unwrap(), v1_second, "second switch picks .1.bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_index_spanning_multiple_read_buffers_loads_and_appends() {
        let dir = std::env::temp_dir().join(format!("lc-faces-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("face-embeddings.bin");
        let dim = 64;
        let count = 1_000usize; // ~296 KB: spans multiple 64 KiB BufReader chunks
        let mut a = Index::default();
        a.reset("m@abc", dim, Some(path.clone()));
        for i in 0..count {
            a.insert(i as u64, &rect(0.1), vec![i as f32; dim]);
        }
        a.save().unwrap();
        drop(a);

        let mut b = Index::default();
        b.reset("m@abc", dim, Some(path.clone()));
        assert_eq!(b.len(), count);
        b.insert(count as u64, &rect(0.2), vec![42.0; dim]);
        b.save().unwrap();
        drop(b);

        let mut c = Index::default();
        c.reset("m@abc", dim, Some(path));
        assert_eq!(c.len(), count + 1);
        assert_eq!(c.get(0, &rect(0.1)).map(|e| e[0]), Some(0.0));
        assert_eq!(c.get((count - 1) as u64, &rect(0.1)).map(|e| e[0]), Some((count - 1) as f32));
        assert_eq!(c.get(count as u64, &rect(0.2)).map(|e| e[0]), Some(42.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_archival_keeps_pending_records_and_retries_on_later_save() {
        let dir = std::env::temp_dir().join(format!("lc-faces-archival-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let emb = dir.join("face-embeddings-m.bin");

        let mut a = Index::default();
        a.reset("m@v1", 3, Some(emb.clone()));
        a.insert(1, &rect(0.1), vec![1.0, 0.0, 0.0]);
        a.save().unwrap();
        let v1_bytes = std::fs::read(&emb).unwrap();

        // Block renaming `emb` while still allowing `read_cache_tag` to read it (`FILE_SHARE_READ` = 1 on Windows; read-only dir on Unix).
        #[cfg(windows)]
        let lock = {
            use std::os::windows::fs::OpenOptionsExt;
            Some(std::fs::OpenOptions::new().read(true).share_mode(1).open(&emb).unwrap())
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            // root ignores directory permission bits: then nothing blocks the rename, so the test cannot run
            let probe = dir.join("probe");
            if std::fs::File::create(&probe).is_ok() {
                let _ = std::fs::remove_file(&probe);
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
                let _ = std::fs::remove_dir_all(&dir);
                lightcraft_testkit::skip!(System, "running as root: a read-only folder can still be written");
                return;
            }
        }

        a.reset("m@v2", 3, Some(emb.clone()));
        assert!(a.archival_blocked);
        // With nothing pending yet, save() is a no-op and does not error.
        a.save().unwrap();

        // Once records are pending, save() returns Err and keeps both the old cache and unsaved records.
        a.insert(2, &rect(0.2), vec![0.0, 1.0, 0.0]);
        assert!(a.save().is_err());
        assert!(a.has_unsaved());
        assert_eq!(std::fs::read(&emb).unwrap(), v1_bytes, "old cache must not be overwritten");

        // Unblock archival: next save() moves v1 aside and writes v2.
        #[cfg(windows)]
        drop(lock);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        a.save().unwrap();
        assert!(!a.archival_blocked);
        assert!(!a.has_unsaved());
        let archive = dir.join(format!("face-embeddings-m.{:016x}.bin", Index::tag_hash(b"m@v1")));
        assert_eq!(std::fs::read(&archive).unwrap(), v1_bytes);

        let mut verify = Index::default();
        verify.reset("m@v2", 3, Some(emb));
        assert_eq!(verify.get(2, &rect(0.2)).map(|e| e.to_vec()), Some(vec![0.0, 1.0, 0.0]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_load_refuses_to_overwrite_existing_path() {
        let dir = std::env::temp_dir().join(format!("lc-faces-load-failed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A directory at the cache path fails `open_regular_max` (non-NotFound error).
        let blocked = dir.join("face-embeddings.bin");
        std::fs::create_dir_all(&blocked).unwrap();

        let mut a = Index::default();
        a.reset("m@abc", 2, Some(blocked.clone()));
        assert!(a.load_failed);
        a.insert(1, &rect(0.1), vec![1.0, 0.0]);
        assert!(a.save().is_err());
        assert!(blocked.is_dir(), "existing entry must remain untouched");
        drop(a);
        assert!(blocked.is_dir(), "Drop must not overwrite after failed load");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache of `n` two-number faces, and the bytes it holds.
    fn small_cache(dir: &Path, n: u64) -> (PathBuf, Vec<u8>) {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("face-embeddings.bin");
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        for i in 0..n {
            a.insert(i, &rect(0.1), vec![i as f32, 1.0]);
        }
        a.save().unwrap();
        drop(a);
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-faces-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_cache_over_the_limit_is_kept_and_not_written_over() {
        let dir = scratch("overlimit");
        let (path, bytes) = small_cache(&dir, 4);
        let mut a = Index::default();
        a.max_file = Some(bytes.len() as u64 - 1);
        a.reset("m@abc", 2, Some(path.clone()));
        assert!(a.load_failed && a.len() == 0);
        a.insert(99, &rect(0.5), vec![1.0, 2.0]);
        assert!(a.save().is_err());
        drop(a);
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the file is as it was");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cache_that_does_not_fit_in_free_memory_is_kept_and_not_loaded() {
        let dir = scratch("nomemory");
        let (path, bytes) = small_cache(&dir, 4);
        // 4 faces of 2 numbers: they fit in a megabyte, but not in 100 bytes
        let mut tight = Index::default();
        tight.free_memory = Some(Some(100));
        tight.reset("m@abc", 2, Some(path.clone()));
        assert!(tight.load_failed && tight.len() == 0);
        tight.insert(99, &rect(0.5), vec![1.0, 2.0]);
        assert!(tight.save().is_err());
        drop(tight);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let mut roomy = Index::default();
        roomy.free_memory = Some(Some(1 << 20));
        roomy.reset("m@abc", 2, Some(path.clone()));
        assert!(!roomy.load_failed);
        assert_eq!(roomy.len(), 4);
        // where the system does not say, the cache is held to UNKNOWN_MEMORY_LIMIT (this one is far below it)
        let mut unknown = Index::default();
        unknown.free_memory = Some(None);
        unknown.reset("m@abc", 2, Some(path));
        assert_eq!(unknown.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_past_the_limit_is_refused_and_keeps_the_pending_faces() {
        let dir = scratch("pastlimit");
        let (path, bytes) = small_cache(&dir, 2);
        let rec = 40 + 2 * 4;
        // room for one more record only: an append of two is refused, whole
        let mut a = Index::default();
        a.max_file = Some(bytes.len() as u64 + rec);
        a.reset("m@abc", 2, Some(path.clone()));
        assert_eq!(a.len(), 2);
        a.insert(10, &rect(0.5), vec![1.0, 2.0]);
        a.insert(11, &rect(0.6), vec![1.0, 2.0]);
        assert!(a.save().is_err());
        assert!(a.has_unsaved());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // one fits
        a.unsaved.pop();
        a.save().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes.len() as u64 + rec);
        // a full rewrite that would pass the limit is refused too, and the file is as it was
        a.insert(12, &rect(0.7), vec![1.0, 2.0]);
        a.forget_photo(0);
        assert!(a.save().is_err() && a.has_unsaved());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes.len() as u64 + rec);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_with_nothing_to_write_is_fine_after_a_failed_load() {
        let dir = scratch("noop");
        std::fs::create_dir_all(&dir).unwrap();
        let blocked = dir.join("face-embeddings.bin");
        std::fs::create_dir_all(&blocked).unwrap();
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(blocked));
        assert!(a.load_failed && !a.has_unsaved());
        a.save().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_load_is_tried_again_and_the_new_faces_are_kept_on_top() {
        let dir = scratch("retry");
        let (path, _) = small_cache(&dir, 3);
        let aside = dir.join("aside.bin");
        std::fs::rename(&path, &aside).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        assert!(a.load_failed);
        a.insert(50, &rect(0.5), vec![5.0, 5.0]);
        a.insert(1, &rect(0.1), vec![9.0, 9.0]);
        a.forget_photo(2);
        // not yet time to try again
        assert!(a.save().is_err());
        // the cache comes back readable
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();
        assert!(a.save().is_err(), "the retry waits for its time");
        a.retry_load_at = Some(web_time::Instant::now());
        let (generation, edit_generation) = (a.generation, a.edit_generation);
        a.save().unwrap();
        assert!(!a.load_failed);
        assert_ne!(a.generation, generation, "the indexed faces changed");
        assert_ne!(a.edit_generation, edit_generation, "the indexed faces changed");
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path));
        assert_eq!(b.len(), 3, "photos 0 and 1 and 50; 2 was forgotten");
        assert_eq!(b.get(0, &rect(0.1)).map(|e| e.to_vec()), Some(vec![0.0, 1.0]));
        assert_eq!(b.get(1, &rect(0.1)).map(|e| e.to_vec()), Some(vec![9.0, 9.0]));
        assert_eq!(b.get(50, &rect(0.5)).map(|e| e.to_vec()), Some(vec![5.0, 5.0]));
        assert!(!b.contains(2, &rect(0.1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_photo_forgotten_after_a_failed_load_is_pending_work() {
        let dir = scratch("forgotten-pending");
        let (path, _) = small_cache(&dir, 3);
        let aside = dir.join("aside.bin");
        std::fs::rename(&path, &aside).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        let mut a = Index::default();
        a.reset("m@abc", 2, Some(path.clone()));
        assert!(a.load_failed);
        a.forget_photo(2);
        assert!(a.has_unsaved(), "the deletion has to reach the cache once it loads");
        assert!(a.save().is_err(), "the cache is not written over while it cannot be loaded");
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();
        a.retry_load_at = Some(web_time::Instant::now());
        a.save().unwrap();
        assert!(!a.has_unsaved());
        let mut b = Index::default();
        b.reset("m@abc", 2, Some(path));
        assert!(!b.contains(2, &rect(0.1)));
        assert!(b.contains(1, &rect(0.1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where the system does not say how much memory is free, a cache is held to a fixed bound: a large one still loads.
    #[test]
    fn unknown_free_memory_is_bounded() {
        let per_face = 512 * 4 + ENTRY_OVERHEAD;
        assert!(fits_in_memory(600_000 * per_face, None));
        assert!(!fits_in_memory(10 << 30, None));
        assert!(fits_in_memory(10 << 30, Some(16 << 30)));
        assert!(!fits_in_memory(2, Some(1)));
    }

    #[test]
    fn a_turned_photo_is_read_before_the_backlog_while_a_scan_is_under_way() {
        use lightcraft_catalog::PhotoId;
        let mut f = FacesState::default();
        f.index.reset("m@abc", 3, None);
        f.index.insert(2, &rect(0.1), vec![1.0, 0.0, 0.5]);
        // the end of the queue is taken first; 4 is with the worker
        f.queue = vec![PhotoId(1), PhotoId(2), PhotoId(3)];
        f.in_flight.insert(PhotoId(4));
        f.turned(&[2, 4].into_iter().collect());
        assert!(f.index.get(2, &rect(0.1)).is_none(), "what was read at the old turn is dropped");
        assert_eq!(
            f.queue,
            vec![PhotoId(1), PhotoId(3), PhotoId(2)],
            "the turned photo is taken first, and once; the one with the worker waits for its result"
        );
        // with no scan under way the queue is made again from the catalog, not by this
        let mut idle = FacesState::default();
        idle.turned(&[2].into_iter().collect());
        assert!(idle.queue.is_empty());
    }

    #[test]
    fn a_save_error_is_cleared_with_the_library() {
        let mut f = FacesState { last_save_error: Some("disk full".into()), ..FacesState::default() };
        f.library_changed();
        assert!(f.last_save_error.is_none());
    }
}
