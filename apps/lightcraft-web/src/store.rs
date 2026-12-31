//! Imported originals on the web. There is no filesystem: the bytes of every photo picked or
//! dropped in the browser can be saved in browser storage as `originals/<content hash>`, and the
//! catalog refers to them by a synthetic path `web/<content hash>/<file name>` (so the decoders
//! still see the file's extension).
//!
//! The engine reads files synchronously ([`FileLoader`]/[`FileProbe`]), so the main thread keeps
//! the bytes it needs in a bounded memory cache ([`Originals`]). A miss (e.g. after a reload)
//! queues an asynchronous load from storage ([`Originals::take_wanted`]) and fails for now; the
//! host prefetches the active photo's original so commands that need its pixels (auto tone,
//! export) find it. Render workers read originals from storage themselves. Without browser
//! storage the bytes in memory are the only copy, so an import that won't fit is refused.

use std::collections::HashMap;
#[cfg(any(test, target_arch = "wasm32"))]
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

#[cfg(any(test, target_arch = "wasm32"))]
use lightcraft_engine::catalog::{Aspects, Op, Source};
use lightcraft_engine::files::{load_bytes_decoded, probe_bytes};
use lightcraft_engine::media::{FileLoader, FileProbe};

/// Prefix of the catalog paths of files kept in browser storage.
pub const PATH_PREFIX: &str = "web/";

/// Memory budget for original bytes on the main thread.
const MEM_BUDGET: usize = 768 << 20;

/// Validate a browser File/Blob size before reading or copying its whole ArrayBuffer.
pub fn check_original_size(size: f64) -> Result<(), String> {
    if !size.is_finite() || !(0.0..=9_007_199_254_740_991.0).contains(&size) || size.fract() != 0.0 {
        return Err("invalid original file size".into());
    }
    lightcraft_engine::files::check_buffered_original_size(size as u64)
}

/// Copy a browser buffer into WASM, reporting allocation failure instead of aborting the app.
#[cfg(target_arch = "wasm32")]
pub fn copy_browser_bytes(bytes: &js_sys::Uint8Array) -> Result<Vec<u8>, String> {
    check_original_size(f64::from(bytes.length()))?;
    let len = bytes.length() as usize;
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|e| format!("can't allocate original buffer: {e}"))?;
    out.resize(len, 0);
    bytes.copy_to(&mut out);
    Ok(out)
}

/// Catalog path for a stored original.
pub fn original_path(hash: &str, name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or("photo");
    format!("{PATH_PREFIX}{hash}/{name}")
}

/// The content hash in a path made by [`original_path`].
pub fn hash_of_path(path: &str) -> Option<&str> {
    let (hash, _) = path.strip_prefix(PATH_PREFIX)?.split_once('/')?;
    (!hash.is_empty()).then_some(hash)
}

/// Storage key of an original.
pub fn storage_key(hash: &str) -> String {
    format!("originals/{hash}")
}

/// Hash of a file's bytes (the same as the catalog's `content_hash`).
pub fn content_hash(bytes: &[u8]) -> String {
    lightcraft_preview::hash_bytes(bytes).to_string()
}

#[cfg(any(test, target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Checkpoint {
    library: u64,
    revision: u64,
    photos: usize,
    undo: usize,
    redo: usize,
    commits: u64,
}

#[derive(Default)]
struct Inner {
    /// hash → (bytes, last use).
    bytes: HashMap<String, (Arc<Vec<u8>>, u64)>,
    total: usize,
    clock: u64,
    /// Catalog paths stored since the last [`Originals::take_pending`] (to import on the next frame).
    pending: Vec<String>,
    #[cfg(any(test, target_arch = "wasm32"))]
    unverified: HashSet<String>,
    #[cfg(any(test, target_arch = "wasm32"))]
    checked: Option<Checkpoint>,
    #[cfg(any(test, target_arch = "wasm32"))]
    history_only: bool,
    /// Hashes to load from storage.
    wanted: Vec<String>,
    /// Hashes being loaded.
    loading: std::collections::HashSet<String>,
    failed: std::collections::HashSet<String>,
    selection: (Vec<lightcraft_engine::catalog::PhotoId>, Option<lightcraft_engine::catalog::PhotoId>),
    /// Bounded metadata for newly imported videos; their originals remain browser Blobs.
    probes: HashMap<String, lightcraft_engine::media::ProbeInfo>,
    /// The probe of each stored video met since the page loaded (imported, or loaded from
    /// storage): kept after the import so Reload from Disk can read a clip the byte cache never holds.
    video_probes: HashMap<String, lightcraft_engine::media::ProbeInfo>,
}

#[cfg(any(test, target_arch = "wasm32"))]
fn source_hash(source: &Source) -> Option<&str> {
    match source {
        Source::File { path } => hash_of_path(path),
        _ => None,
    }
}

/// Only the operations that can bring an original path back into the catalog.
#[cfg(any(test, target_arch = "wasm32"))]
fn keep_history<'a>(op: &'a Op, keep: &mut HashSet<&'a str>) {
    let source = match op {
        Op::AddPhoto { photo } => &photo.source,
        Op::SetFile { source, .. } | Op::Relink { source, .. } => source,
        Op::Batch { ops } => {
            for child in ops {
                keep_history(child, keep);
            }
            return;
        }
        _ => return,
    };
    if let Some(hash) = source_hash(source) {
        keep.insert(hash);
    }
}

impl Inner {
    fn insert(&mut self, hash: &str, bytes: Arc<Vec<u8>>, budget: usize) {
        self.clock += 1;
        self.loading.remove(hash);
        self.failed.remove(hash);
        if let Some((old, _)) = self.bytes.remove(hash) {
            self.total -= old.len();
        }
        // Make room before adding the sizes. A stored original larger than the budget can sit alone.
        let remaining = budget.checked_sub(bytes.len());
        while remaining.is_none_or(|room| self.total > room) {
            let Some(oldest) = self.bytes.iter().min_by_key(|(_, v)| v.1).map(|(h, _)| h.clone()) else { break };
            if let Some(v) = self.bytes.remove(&oldest) {
                self.total -= v.0.len();
            }
        }
        self.total += bytes.len();
        self.bytes.insert(hash.to_string(), (bytes, self.clock));
    }
}

/// Original bytes in memory, shared between the engine hooks and the host (cheap to clone).
#[derive(Clone)]
pub struct Originals {
    inner: Arc<Mutex<Inner>>,
    /// The most a memory-only session keeps (its only copies), and the cap of the evictable cache.
    budget: usize,
    activity: lightcraft_engine::activity::Activity,
}

impl Default for Originals {
    fn default() -> Self {
        Self::new(Default::default())
    }
}

impl Originals {
    /// Share the session's activity stack with asynchronous browser imports.
    pub fn new(activity: lightcraft_engine::activity::Activity) -> Self {
        Self { inner: Arc::default(), budget: MEM_BUDGET, activity }
    }

    /// Keep a queued or running import visible until its browser I/O finishes.
    pub fn import_activity(&self, name: &str) -> lightcraft_engine::activity::TaskGuard {
        let guard = self.activity.start("import", "Importing", lightcraft_engine::activity::Cancel::No);
        guard.detail(name);
        guard
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reload a stored original, evicting the least recently used others if needed.
    pub fn insert(&self, hash: &str, bytes: Arc<Vec<u8>>) -> Result<(), String> {
        lightcraft_engine::files::check_buffered_original_size(bytes.len() as u64)?;
        self.lock().insert(hash, bytes, self.cache_budget());
        Ok(())
    }

    /// What originals that can be loaded again may take: the engine's cache share, within the session's budget.
    fn cache_budget(&self) -> usize {
        lightcraft_engine::memory::cache_share(lightcraft_engine::memory::budget()).min(self.budget)
    }

    /// Queue the import only if the bytes can be kept. Without a copy in browser storage,
    /// no import may evict another original, even one still waiting for the next frame.
    pub fn added(&self, name: &str, hash: &str, bytes: Vec<u8>, stored: bool) -> Option<String> {
        let mut g = self.lock();
        if !stored {
            let other = g.total - g.bytes.get(hash).map_or(0, |(old, _)| old.len());
            if other.checked_add(bytes.len())? > self.budget {
                return None;
            }
            #[cfg(any(test, target_arch = "wasm32"))]
            g.unverified.insert(hash.to_owned());
        }
        let budget = if stored { self.cache_budget() } else { self.budget };
        g.insert(hash, Arc::new(bytes), budget);
        let path = original_path(hash, name);
        g.pending.push(path.clone());
        Some(path)
    }

    /// Queue a video whose full original is held by browser storage, not the byte cache.
    pub fn added_video(&self, name: &str, hash: &str, probe: lightcraft_engine::media::ProbeInfo) -> String {
        let path = original_path(hash, name);
        let mut g = self.lock();
        g.failed.remove(hash);
        g.video_probes.insert(hash.to_string(), probe.clone());
        g.probes.insert(hash.to_string(), probe);
        g.pending.push(path.clone());
        path
    }

    /// A stored video was loaded from browser storage: keep its probe for Reload from Disk.
    pub fn video_loaded(&self, hash: &str, probe: lightcraft_engine::media::ProbeInfo) {
        self.lock().video_probes.insert(hash.to_string(), probe);
    }

    /// Bytes for a catalog path, if in memory. A miss for a stored original queues its load.
    pub fn get(&self, path: &str) -> Option<Arc<Vec<u8>>> {
        let hash = hash_of_path(path)?;
        let mut g = self.lock();
        g.clock += 1;
        let clock = g.clock;
        if let Some(v) = g.bytes.get_mut(hash) {
            v.1 = clock;
            return Some(v.0.clone());
        }
        if !g.failed.contains(hash) && !g.loading.contains(hash) && !g.wanted.iter().any(|w| w == hash) {
            g.wanted.push(hash.to_string());
        }
        None
    }

    pub fn contains(&self, path: &str) -> bool {
        hash_of_path(path).is_some_and(|h| self.lock().bytes.contains_key(h))
    }

    /// Ask for the original behind `path` to be loaded into memory (no-op if it's there).
    pub fn prefetch(&self, path: &str) {
        let _ = self.get(path);
    }

    /// Hashes to load from storage (they count as loading until [`Originals::insert`] or
    /// [`Originals::load_failed`]).
    pub fn take_wanted(&self) -> Vec<String> {
        let mut g = self.lock();
        let w = std::mem::take(&mut g.wanted);
        g.loading.extend(w.iter().cloned());
        w
    }

    /// Finish a Blob load whose bytes stay outside the WASM cache.
    pub fn load_finished(&self, hash: &str) {
        self.lock().loading.remove(hash);
    }

    /// Suppress automatic retries until the selection changes or a retry is requested.
    pub fn load_failed(&self, hash: &str) {
        let mut g = self.lock();
        g.loading.remove(hash);
        g.failed.insert(hash.to_string());
    }

    /// Whether this original's most recent storage load failed.
    pub fn has_failed(&self, path: &str) -> bool {
        hash_of_path(path).is_some_and(|hash| self.lock().failed.contains(hash))
    }

    /// A new selection gives previously failed originals another attempt.
    pub fn sync_selection(&self, ids: &[lightcraft_engine::catalog::PhotoId], active: Option<lightcraft_engine::catalog::PhotoId>) {
        let mut g = self.lock();
        if g.selection.0 != ids || g.selection.1 != active {
            g.failed.clear();
            g.selection = (ids.to_vec(), active);
        }
    }

    /// Paths added since the last call.
    pub fn take_pending(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().pending)
    }

    /// Release metadata staged for the just-completed import command.
    pub fn finish_import(&self) {
        self.lock().probes.clear();
    }

    /// Only for a memory-only session, after library.import and any queued import work finish.
    /// A rejected file need not have changed the catalog at all. A duplicate, on the other
    /// hand, may share bytes with an existing photo under a different name.
    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn reclaim(&self, session: &lightcraft_engine::Session, importing: bool) {
        if importing {
            return;
        }
        let mut g = self.lock();
        if !g.pending.is_empty() {
            return;
        }
        let catalog = &session.catalog;
        let stamp = Checkpoint {
            library: session.library_generation(),
            revision: catalog.revision,
            photos: catalog.len(),
            undo: session.undo.len(),
            redo: session.redo.len(),
            commits: session.commits(),
        };
        let previous = g.checked.replace(stamp);
        if g.bytes.is_empty() || (previous == Some(stamp) && g.unverified.is_empty()) {
            return;
        }
        let mut unverified = std::mem::take(&mut g.unverified);
        // In the usual case the new photo paths account for the entire batch. Do not
        // walk a large library on each successful drop, a rating change or an idle frame.
        if let Some(old) = previous
            && old.library == stamp.library
            && old.redo == 0
            && stamp.redo == 0
            && stamp.undo >= old.undo
            // A full stack can discard the last inverse that restores an original
            // without changing length or touching any file. Only rescan for that
            // possibility if history actually holds otherwise unreferenced bytes.
            && (!g.history_only || stamp.commits.wrapping_sub(old.commits) == (stamp.undo - old.undo) as u64)
            && let Some(ids) = catalog.photos_changed_since(old.revision, Aspects::FILE.with(Aspects::PRESENCE))
            && stamp.photos.checked_sub(old.photos) == Some(ids.len())
        {
            for id in &ids {
                if let Some(photo) = catalog.photo(*id)
                    && let Some(hash) = source_hash(&photo.source)
                {
                    unverified.remove(hash);
                }
            }
            if unverified.is_empty() {
                return;
            }
        }
        let mut keep = HashSet::new();
        for photo in catalog.photos() {
            if let Some(hash) = source_hash(&photo.source) {
                keep.insert(hash);
            }
        }
        let catalog_hashes = keep.len();
        for step in session.undo.iter().chain(&session.redo) {
            keep_history(&step.op, &mut keep);
        }
        g.history_only = keep.len() > catalog_hashes;
        g.bytes.retain(|hash, _| keep.contains(hash.as_str()));
        g.total = g.bytes.values().map(|(bytes, _)| bytes.len()).sum();
    }

    /// (originals in memory, bytes).
    pub fn usage(&self) -> (usize, usize) {
        let g = self.lock();
        (g.bytes.len(), g.total)
    }

    /// Engine hooks that decode/probe from memory.
    pub fn hooks(&self) -> (FileLoader, FileProbe) {
        let s = self.clone();
        // (an imported camera profile is not applied on the web, as in the render worker: a raw keeps its own colour,
        // whether it decodes in a worker or inline when workers are unavailable)
        let loader: FileLoader = Arc::new(move |path: &str, max_edge: usize, with: lightcraft_engine::media::RawDecode<'_>| {
            let bytes = s.get(path).ok_or_else(|| format!("{path}: the original is still loading from browser storage"))?;
            load_bytes_decoded(&bytes, max_edge, lightcraft_engine::media::RawDecode { dcp: None, ..with })
        });
        let s = self.clone();
        let probe: FileProbe = Arc::new(move |path: &str| {
            if let Some(hash) = hash_of_path(path) {
                let mut g = s.lock();
                // Explicit imports/reloads may retry; ordinary render reads must not.
                g.failed.remove(hash);
                if let Some(probe) = g.probes.get(hash).or_else(|| g.video_probes.get(hash)).cloned() {
                    return Ok(probe);
                }
            }
            let bytes = s.get(path).ok_or_else(|| format!("{path}: not loaded"))?;
            probe_bytes(path, &bytes)
        });
        (loader, probe)
    }

    /// Install the hooks into a session.
    pub fn install(&self, session: &mut lightcraft_engine::Session) {
        let (l, p) = self.hooks();
        session.media.file_loader = Some(l);
        session.media.file_probe = Some(p);
        let s = self.clone();
        session.media.preview_loader =
            Some(Arc::new(move |path: &str, max_edge: usize| lightcraft_engine::files::embedded_preview_srgb(&s.get(path)?, max_edge)));
    }
}

/// File name part of an export path (the browser download name).
pub fn download_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or("export.png")
}

/// MIME type for a download, by extension.
pub fn mime_for(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("tif" | "tiff") => "image/tiff",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("jxl") => "image/jxl",
        _ => "application/octet-stream",
    }
}

/// `work`'s output, or `None` when `timer` finishes first (the browser host's timer: a storage read
/// that never settles must not hold the loads queued after it).
pub async fn within<T>(work: impl std::future::Future<Output = T>, timer: impl std::future::Future<Output = ()>) -> Option<T> {
    use std::task::Poll;
    let mut work = std::pin::pin!(work);
    let mut timer = std::pin::pin!(timer);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(v) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(v));
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

#[cfg(test)]
pub(crate) fn png_bytes(w: usize, h: usize) -> Vec<u8> {
    let bytes: Vec<u8> = (0..w * h).flat_map(|i| [(i * 7) as u8, 128, 200, 255]).collect();
    let img = lightcraft_raster::Rgba8::from_bytes(w, h, &bytes).unwrap();
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn poll_once<T>(f: impl std::future::Future<Output = T>) -> std::task::Poll<T> {
        let mut f = std::pin::pin!(f);
        f.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    }

    #[test]
    fn a_read_that_never_settles_gives_way_to_its_timer() {
        let ready = std::future::ready(7);
        assert_eq!(poll_once(within(ready, std::future::pending::<()>())), std::task::Poll::Ready(Some(7)));
        assert_eq!(poll_once(within(std::future::pending::<u8>(), std::future::ready(()))), std::task::Poll::Ready(None));
        assert_eq!(poll_once(within(std::future::pending::<u8>(), std::future::pending::<()>())), std::task::Poll::Pending);
    }

    #[test]
    fn a_video_loaded_from_storage_can_be_probed_again() {
        let originals = Originals::default();
        let path = original_path("stored-video", "clip.mov");
        assert!(originals.hooks().1(&path).is_err(), "nothing is known about the clip yet");
        let mut probe = probe_bytes("tiny.png", &png_bytes(4, 4)).unwrap();
        probe.kind = lightcraft_engine::catalog::MediaKind::Video;
        originals.video_loaded("stored-video", probe);
        assert_eq!(originals.hooks().1(&path).unwrap().kind, lightcraft_engine::catalog::MediaKind::Video);
    }

    #[test]
    fn paths() {
        let p = original_path("abc123", "C:\\x\\a.png");
        assert_eq!(p, "web/abc123/a.png");
        assert_eq!(hash_of_path(&p), Some("abc123"));
        assert_eq!(hash_of_path("mem/1/a.png"), None);
        assert_eq!(storage_key("abc"), "originals/abc");
    }

    #[test]
    fn miss_queues_a_load_once() {
        let s = Originals::default();
        assert!(s.get("web/h1/a.png").is_none());
        assert!(s.get("web/h1/a.png").is_none());
        assert_eq!(s.take_wanted(), vec!["h1".to_string()]);
        assert!(s.get("web/h1/a.png").is_none(), "still loading");
        assert!(s.take_wanted().is_empty());
        s.insert("h1", Arc::from(vec![1u8, 2])).unwrap();
        assert_eq!(&*s.get("web/h1/b.jpg").unwrap(), &[1, 2]);
    }

    #[test]
    fn failed_originals_wait_for_selection_change_or_explicit_retry() {
        use lightcraft_engine::catalog::PhotoId;
        let s = Originals::default();
        s.sync_selection(&[PhotoId(1)], Some(PhotoId(1)));
        s.prefetch("web/h1/a.png");
        assert_eq!(s.take_wanted(), ["h1"]);
        s.load_failed("h1");
        for _ in 0..30 {
            s.sync_selection(&[PhotoId(1)], Some(PhotoId(1)));
            s.prefetch("web/h1/a.png");
            assert!(s.get("web/h1/a.png").is_none());
            assert!(s.take_wanted().is_empty());
        }
        assert!(s.has_failed("web/h1/a.png"));
        s.sync_selection(&[PhotoId(1)], Some(PhotoId(2)));
        s.prefetch("web/h1/a.png");
        assert_eq!(s.take_wanted(), ["h1"], "changing the active photo permits a retry");
        s.load_failed("h1");
        let (_, probe) = s.hooks();
        assert!(probe("web/h1/a.png").is_err(), "an explicit reload queues the missing original");
        s.prefetch("web/h1/a.png");
        assert_eq!(s.take_wanted(), ["h1"]);
        s.load_failed("h1");
        s.insert("h1", Arc::new(vec![1])).unwrap();
        assert!(!s.has_failed("web/h1/a.png"), "successful replacement clears the failure");
    }

    #[test]
    fn a_successful_blob_load_does_not_record_a_failure() {
        let s = Originals::default();
        s.prefetch("web/video/clip.mp4");
        assert_eq!(s.take_wanted(), ["video"]);
        s.load_finished("video");
        assert!(!s.has_failed("web/video/clip.mp4"));
        assert!(s.lock().loading.is_empty());
    }

    #[test]
    fn caching_an_original_moves_its_buffer_without_another_full_copy() {
        let s = Originals::default();
        let bytes = vec![1u8, 2, 3];
        let address = bytes.as_ptr();
        s.added("a.png", "h1", bytes, true).unwrap();
        let cached = s.get("web/h1/a.png").unwrap();
        assert_eq!(cached.as_ptr(), address);
    }

    #[test]
    fn memory_only_import_refuses_the_new_file_and_keeps_every_accepted_original() {
        let s = Originals { budget: 4, ..Originals::default() };
        assert!(s.added("large.jpg", "large", vec![0; 5], false).is_none(), "even the first file has to fit");
        let a = s.added("a.jpg", "a", vec![1, 2], false).unwrap();
        let b = s.added("b.jpg", "b", vec![3, 4], false).unwrap();
        let copy = s.added("copy.jpg", "a", vec![1, 2], false).unwrap();
        assert!(s.added("c.jpg", "c", vec![5], false).is_none());
        assert_eq!(s.usage(), (2, 4));
        assert_eq!(s.take_pending(), vec![a.clone(), b.clone(), copy.clone()], "only accepted imports reach the catalog");
        assert_eq!(s.get(&a).as_deref().map(Vec::as_slice), Some([1, 2].as_slice()));
        assert_eq!(s.get(&copy), s.get(&a));
        assert_eq!(s.get(&b).as_deref().map(Vec::as_slice), Some([3, 4].as_slice()));
        assert!(s.take_wanted().is_empty(), "no accepted original needs a reload");
    }

    #[test]
    fn rejected_memory_import_releases_its_budget_only_after_the_queue_and_import_finish() {
        let s = Originals { budget: 4, ..Originals::default() };
        let mut session = lightcraft_engine::Session::new();
        s.install(&mut session);
        s.reclaim(&session, false);
        let bad = s.added("broken.png", "broken", vec![0; 4], false).unwrap();
        s.reclaim(&session, false);
        assert!(s.contains(&bad), "waiting behind a dialog");
        let paths = s.take_pending();
        s.reclaim(&session, true);
        assert!(s.contains(&bad), "still being imported");
        let _ = session.execute("library.import", &json!({"paths": paths}));
        assert!(session.catalog.is_empty());
        s.reclaim(&session, false);
        assert_eq!(s.usage(), (0, 0));
        assert!(s.added("next.jpg", "next", vec![1; 4], false).is_some());
    }

    #[test]
    fn a_shared_original_survives_a_refused_alias_and_undoable_removal() {
        let bytes = png_bytes(20, 30);
        let hash = content_hash(&bytes);
        let s = Originals { budget: bytes.len(), ..Originals::default() };
        let mut session = lightcraft_engine::Session::new();
        s.install(&mut session);
        let path = s.added("first.png", &hash, bytes.clone(), false).unwrap();
        let paths = s.take_pending();
        let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
        let id = r["imported"][0].as_u64().unwrap();
        s.reclaim(&session, false);
        s.added("unsupported.xyz", &hash, bytes.clone(), false).unwrap();
        let paths = s.take_pending();
        let _ = session.execute("library.import", &json!({"paths": paths}));
        s.reclaim(&session, false);
        assert_eq!(s.get(&path).as_deref().map(Vec::as_slice), Some(bytes.as_slice()));
        session.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        s.reclaim(&session, false);
        assert!(s.contains(&path));
        session.execute("photo.deletePermanently", &json!({"ids": [id]})).unwrap();
        s.reclaim(&session, false);
        assert!(s.contains(&path), "Undo can restore the only catalog reference");
        session.undo_step().unwrap();
        s.reclaim(&session, false);
        assert_eq!(s.get(&path).as_deref().map(Vec::as_slice), Some(bytes.as_slice()));
        session.redo_step().unwrap();
        session.undo.clear();
        s.reclaim(&session, false);
        assert_eq!(s.usage(), (0, 0), "the last reference is gone");
    }

    #[test]
    fn replacing_the_oldest_undo_at_capacity_frees_the_last_copy() {
        let bytes = png_bytes(20, 30);
        let hash = content_hash(&bytes);
        let s = Originals { budget: bytes.len(), ..Originals::default() };
        let mut session = lightcraft_engine::Session::new();
        s.install(&mut session);
        let path = s.added("only.png", &hash, bytes, false).unwrap();
        let paths = s.take_pending();
        let report = session.execute("library.import", &json!({"paths": paths})).unwrap();
        let id = report["imported"][0].as_u64().unwrap();
        session.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        session.undo.clear();
        s.reclaim(&session, false);
        assert!(s.contains(&path), "Recently Deleted still owns its original");
        session.execute("photo.deletePermanently", &json!({"ids": [id]})).unwrap();
        for _ in session.undo.len()..1000 {
            session.commit("Unrelated", Op::Batch { ops: Vec::new() }).unwrap();
        }
        s.reclaim(&session, false);
        assert!(s.contains(&path), "the oldest step can still restore this photo");
        let full = session.undo.len();
        session.commit("Replace oldest", Op::Batch { ops: Vec::new() }).unwrap();
        assert_eq!(session.undo.len(), full);
        s.reclaim(&session, true);
        assert!(s.contains(&path), "defer reclamation while another import is active");
        s.reclaim(&session, false);
        assert_eq!(s.usage(), (0, 0));
        assert!(s.added("new.jpg", "new", vec![0; s.budget], false).is_some());
    }

    #[test]
    fn stored_originals_can_still_be_evicted_and_reloaded() {
        let s = Originals { budget: 4, ..Originals::default() };
        let a = s.added("a.jpg", "a", vec![1, 2], true).unwrap();
        let b = s.added("b.jpg", "b", vec![3, 4], true).unwrap();
        s.prefetch(&a);
        let c = s.added("c.jpg", "c", vec![5, 6], true).unwrap();
        assert!(s.contains(&a) && s.contains(&c), "the recent file and the new one stay");
        assert!(s.get(&b).is_none());
        assert_eq!(s.take_wanted(), vec!["b"]);
        s.insert("b", Arc::new(vec![3, 4])).unwrap();
        assert_eq!(s.get(&b).as_deref().map(Vec::as_slice), Some([3, 4].as_slice()));
        assert_eq!(s.usage(), (2, 4));
        let large = s.added("large.jpg", "large", vec![7; 5], true).unwrap();
        assert_eq!(s.usage(), (1, 5));
        assert!(s.contains(&large));
    }

    #[test]
    fn import_and_render_from_memory() {
        let store = Originals::default();
        let mut session = lightcraft_engine::Session::new();
        store.install(&mut session);
        let bytes = png_bytes(40, 30);
        let hash = content_hash(&bytes);
        let path = store.added("tiny.png", &hash, bytes, false).unwrap();
        assert_eq!(store.take_pending(), vec![path.clone()]);
        let r = session.execute("library.import", &json!({"paths": [path]})).unwrap();
        let id = lightcraft_engine::catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let p = session.catalog.photo(id).unwrap();
        assert_eq!((p.width, p.height), (40, 30));
        assert_eq!(p.file_name, "tiny.png");
        assert_eq!(p.content_hash.as_deref(), Some(hash.as_str()), "storage key = catalog content hash");
        let out = session.render_now(id, 20, 20).unwrap();
        assert_eq!(out.image.width, 20);
    }

    /// CodeRabbit on #1063: without web workers a render runs inline and handed the selected camera profile to this
    /// loader, which applied it, so the picture differed from the worker's (which keeps the raw's own colour, the
    /// documented web behaviour). The loader now ignores it.
    #[test]
    fn the_web_loader_keeps_a_raws_own_colour_with_a_camera_profile() {
        use lightcraft_raw::*;
        let (w, h) = (32usize, 24usize);
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16((0..w * h).map(|i| 256 + ((i % w) * 300 + (i / w) * 200) as u16).collect()),
            cfa: Cfa::bayer("RGGB"),
            bits: 14,
            black: BlackLevel::uniform(256.0),
            white: vec![16000.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::new(0, 0, w, h),
            orientation: Orientation::Normal,
            color: ColorData {
                illuminant: [21, 0],
                color_matrix: [Some(lightcraft_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])), None],
                as_shot_neutral: Some([0.5, 1.0, 0.7]),
                ..Default::default()
            },
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Default::default(),
            lens_metadata: Default::default(),
        };
        let dng = write_dng(&raw, &DngWriteOptions::default()).unwrap();
        // our own numbers: a matrix that swaps the camera's red and blue
        let swap = lightcraft_color::Mat3([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]).mul(&lightcraft_color::Mat3([
            [3.2406, -1.5372, -0.4986],
            [-0.9689, 1.8758, 0.0415],
            [0.0557, -0.2040, 1.0570],
        ]));
        let profile = dcp::DcpProfile {
            name: "Swap".into(),
            camera_model: "LightCraft Test Camera".into(),
            color: ColorData { illuminant: [21, 0], color_matrix: [Some(swap), None], ..Default::default() },
            default_black_render: 0,
        };
        assert_ne!(
            lightcraft_engine::files::load_bytes_with(&dng, 64, Some(&profile)).unwrap().0.data,
            lightcraft_engine::files::load_bytes_with(&dng, 64, None).unwrap().0.data,
            "the profile changes a raw's colour where it is applied"
        );
        let store = Originals::default();
        store.insert("h1", Arc::from(dng)).unwrap();
        let (loader, _) = store.hooks();
        let with = loader("web/h1/a.dng", 64, lightcraft_engine::media::RawDecode { dcp: Some(&profile), ..Default::default() }).unwrap();
        let without = loader("web/h1/a.dng", 64, Default::default()).unwrap();
        assert_eq!(with.0.data, without.0.data, "the web loader leaves it out");
    }

    #[test]
    fn download_names() {
        assert_eq!(download_name("dir/x-lightcraft.png"), "x-lightcraft.png");
        assert_eq!(download_name("y.png"), "y.png");
        assert_eq!(mime_for("a.JPG"), "image/jpeg");
        assert_eq!(mime_for("a"), "application/octet-stream");
        assert_eq!(download_name(""), "export.png");
    }

    #[test]
    fn original_sizes_are_not_limited_by_the_application_cache_budget() {
        let budget = lightcraft_engine::memory::budget() as f64;
        for size in [0.0, 257.0 * 1048576.0, budget / 2.0 + 1.0, budget + 1.0] {
            assert!(check_original_size(size).is_ok(), "{size}");
        }
        for size in [isize::MAX as f64 + 4096.0, f64::MAX, f64::INFINITY, f64::NAN, -1.0, 1.5, 9_007_199_254_740_992.0] {
            assert!(check_original_size(size).is_err(), "{size}");
        }
    }

    #[test]
    fn video_import_uses_staged_metadata_without_buffering_the_original() {
        let originals = Originals::default();
        let mut session = lightcraft_engine::Session::new();
        originals.install(&mut session);
        let mut probe = probe_bytes("tiny.png", &png_bytes(40, 30)).unwrap();
        probe.kind = lightcraft_engine::catalog::MediaKind::Video;
        probe.format = "MP4".into();
        probe.file_size = 5 << 30;
        probe.duration = Some(60.0);
        probe.content_hash = Some("large-video".into());
        let path = originals.added_video("large.mp4", "large-video", probe);
        assert_eq!(originals.take_pending(), vec![path.clone()]);
        let report = session.execute("library.import", &json!({"paths": [path.clone()]})).unwrap();
        let id = lightcraft_engine::catalog::PhotoId(report["imported"][0].as_u64().unwrap());
        let photo = session.catalog.photo(id).unwrap();
        assert!(photo.is_video());
        assert_eq!(photo.file_size, 5 << 30);
        assert_eq!(photo.duration, Some(60.0));
        assert_eq!(originals.usage(), (0, 0), "the clip does not enter the whole-buffer cache");
        originals.finish_import();
        assert!(originals.lock().probes.is_empty(), "staged metadata is released after the import");
        // Reload from Disk probes the stored clip again: its probe outlives the import
        let reprobed = originals.hooks().1(&path).unwrap();
        assert_eq!((reprobed.kind, reprobed.file_size), (lightcraft_engine::catalog::MediaKind::Video, 5 << 30));
        assert_eq!(originals.usage(), (0, 0), "nor does a reload buffer it");
    }

    #[test]
    fn browser_import_holds_the_sessions_activity_row() {
        let session = lightcraft_engine::Session::new();
        let originals = Originals::new(session.activity.clone());
        let guard = originals.import_activity("clip.mp4");
        let rows = session.activity.list();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "import");
        assert!(!rows[0].cancellable);
        drop(guard);
        assert!(session.activity.list().is_empty());
    }
}
