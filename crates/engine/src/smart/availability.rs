//! Cached, worker-checked proxy availability for UI status. Existence alone cannot establish
//! that an older ORF proxy contains sensor pixels, or that a JPEG can actually be decoded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lightcraft_catalog::Photo;

use super::Compatibility;
use crate::availability::{Availability as FileAvailability, Waker};

type ProxyIdentity = (u64, std::time::SystemTime, Compatibility);

#[derive(Clone, Debug, Default)]
struct Validated(Arc<Mutex<HashMap<PathBuf, ProxyIdentity>>>, Arc<AtomicU64>);

impl Validated {
    fn check(&self, path: &Path, compatibility: Compatibility) -> bool {
        let identity = || {
            let metadata = path.metadata().ok()?;
            Some((metadata.len(), metadata.modified().ok()?, compatibility))
        };
        let before = identity();
        let lock = || self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if before.is_some() && lock().get(path).copied() == before {
            return true;
        }
        // Never hold the cache lock while decoding. Only reuse successful validations.
        if super::load_compatible(path, compatibility).is_err() {
            if lock().remove(path).is_some() {
                self.1.fetch_add(1, Ordering::Release);
            }
            return false;
        }
        if let Some(key) = before
            && identity() == before
        {
            let mut entries = lock();
            if entries.len() >= 16384 {
                entries.clear();
            }
            if entries.insert(path.to_owned(), key) != Some(key) {
                self.1.fetch_add(1, Ordering::Release);
            }
        }
        true
    }
}

/// Cached validation is separate for each proxy compatibility policy.
#[derive(Clone, Debug)]
pub struct Availability {
    #[cfg(any(test, not(target_arch = "wasm32")))]
    validated: Validated,
    generation: Arc<AtomicU64>,
    any: FileAvailability,
    preview: FileAvailability,
    sensor: FileAvailability,
    legacy_sensor: FileAvailability,
}

impl Default for Availability {
    fn default() -> Self {
        let validated = Validated::default();
        let generation = validated.1.clone();
        let cache = |compatibility| {
            let files = validated.clone();
            let mut cache = FileAvailability::default();
            cache.set_probe(Arc::new(move |path| files.check(Path::new(path), compatibility)));
            cache
        };
        Self {
            any: cache(Compatibility::Rendered),
            preview: cache(Compatibility::PreviewRaw),
            sensor: cache(Compatibility::SensorRaw),
            legacy_sensor: cache(Compatibility::LegacySensorRaw),
            #[cfg(any(test, not(target_arch = "wasm32")))]
            validated,
            generation,
        }
    }
}

impl Availability {
    /// UI callers only queue requests and read cached answers; workers perform validation.
    pub fn run_in_background(&mut self, wake: Waker) {
        for cache in [&mut self.any, &mut self.preview, &mut self.sensor, &mut self.legacy_sensor] {
            cache.run_in_background(wake.clone());
        }
    }

    pub fn is_background(&self) -> bool {
        self.any.is_background() && self.preview.is_background() && self.sensor.is_background() && self.legacy_sensor.is_background()
    }

    /// Monotonic counter bumped whenever a Smart Preview path is invalidated (rebuilt or removed).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Writes and explicit discards invalidate every interpretation, including in-flight probes.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn invalidate(&self, paths: &[std::path::PathBuf]) {
        if paths.is_empty() {
            return;
        }
        for path in paths {
            self.validated.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(path);
            let path = path.to_string_lossy();
            for cache in [&self.any, &self.preview, &self.sensor, &self.legacy_sensor] {
                cache.invalidate(&path);
            }
        }
        self.generation.fetch_add(1, Ordering::Release);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn validated(&self, path: &Path, compatibility: Compatibility) -> bool {
        self.validated.check(path, compatibility)
    }

    /// A build just validated this file. Keep an existing positive answer live.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn confirm(&self, path: &Path, compatibility: Compatibility) {
        let cache = self.cache_for(compatibility);
        let path = path.to_string_lossy();
        if cache.is_gone(&path) {
            cache.invalidate(&path);
        }
    }

    pub fn exists(&self, dir: &Path, photo: &Photo) -> bool {
        super::PreviewPath::new(dir, photo)
            .load_candidates()
            .any(|(path, compatibility)| self.cache_for(compatibility).exists(&path.to_string_lossy()) == Some(true))
    }

    /// Current `(len, modified)` identity of the highest-priority valid proxy for `photo`.
    /// Reads only in-memory caches in background mode; in planning mode checks headers and
    /// metadata without decoding JPEG pixels (#5986).
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn current_identity(&self, dir: &Path, photo: &Photo) -> Option<(u64, std::time::SystemTime)> {
        if self.is_background() {
            return self.identity(dir, photo);
        }
        for (path, compatibility) in super::PreviewPath::new(dir, photo).load_candidates() {
            if self.cache_for(compatibility).is_gone(&path.to_string_lossy()) {
                continue;
            }
            let meta = |p: &Path| {
                let m = p.metadata().ok()?;
                Some((m.len(), m.modified().ok()?))
            };
            let before = meta(&path);
            let cached = {
                let entries = self.validated.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                entries.get(&path).filter(|key| key.2 == compatibility && Some((key.0, key.1)) == before).map(|key| (key.0, key.1))
            };
            if let Some(id) = cached {
                return Some(id);
            }
            if before.is_some() && super::compatible_header(&path, compatibility) && meta(&path) == before {
                return before;
            }
        }
        None
    }

    #[cfg(all(not(test), target_arch = "wasm32"))]
    pub(crate) fn current_identity(&self, _dir: &Path, _photo: &Photo) -> Option<(u64, std::time::SystemTime)> {
        None
    }

    /// The cached `(len, modified)` identity of the first validated proxy file for `photo`.
    /// Skips candidates already recorded as gone and stops before a lower-priority cached fallback
    /// if a higher-priority candidate is not known gone. Reads only in-memory caches (no disk I/O).
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn identity(&self, dir: &Path, photo: &Photo) -> Option<(u64, std::time::SystemTime)> {
        for (path, compatibility) in super::PreviewPath::new(dir, photo).load_candidates() {
            if self.cache_for(compatibility).is_gone(&path.to_string_lossy()) {
                continue;
            }
            let cached = {
                let entries = self.validated.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                entries.get(&path).filter(|key| key.2 == compatibility).map(|key| (key.0, key.1))
            };
            if let Some(id) = cached {
                return Some(id);
            }
            return None;
        }
        None
    }

    #[cfg(all(not(test), target_arch = "wasm32"))]
    pub(crate) fn identity(&self, _dir: &Path, _photo: &Photo) -> Option<(u64, std::time::SystemTime)> {
        None
    }

    fn cache_for(&self, compatibility: Compatibility) -> &FileAvailability {
        match compatibility {
            Compatibility::Rendered => &self.any,
            Compatibility::PreviewRaw => &self.preview,
            Compatibility::SensorRaw => &self.sensor,
            Compatibility::LegacySensorRaw => &self.legacy_sensor,
        }
    }

    #[cfg(test)]
    pub(crate) fn checked_missing(&self, dir: &Path, photo: &Photo) -> bool {
        super::PreviewPath::new(dir, photo)
            .load_candidates()
            .all(|(path, compatibility)| self.cache_for(compatibility).is_gone(&path.to_string_lossy()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, mpsc};
    use std::time::{Duration, Instant};

    /// Every interpretation is validated off the caller's thread.
    #[test]
    fn every_proxy_interpretation_is_checked_on_a_worker() {
        let mut availability = Availability::default();
        let dir = crate::tests::TestDir::new("smart-proxy-worker");
        let caller = std::thread::current().id();
        let calls = Arc::new(Mutex::new(Vec::new()));
        for (cache, expected) in [(&mut availability.any, None), (&mut availability.preview, Some(false)), (&mut availability.sensor, Some(true))] {
            let calls = calls.clone();
            let probe = cache.probe();
            cache.set_probe(Arc::new(move |path| {
                calls.lock().unwrap().push((expected, std::thread::current().id()));
                probe(path)
            }));
        }
        let (wake, receive) = mpsc::channel();
        availability.run_in_background(Arc::new(move || {
            let _ = wake.send(());
        }));
        for (format, preview_only) in [("JPEG", false), ("DNG", true), ("DNG", false)] {
            let mut p =
                Photo::new(lightcraft_catalog::PhotoId(1), lightcraft_catalog::Source::File { path: "offline".into() }, "offline", format, 8, 8, "");
            p.kind = if format == "JPEG" { lightcraft_catalog::MediaKind::Image } else { lightcraft_catalog::MediaKind::Raw };
            p.preview_only = preview_only.then(|| "old decoder".into());
            let preview = crate::smart::PreviewPath::new(&dir, &p);
            let path = preview.write_path();
            let image = lightcraft_raster::Rgb32f::filled(8, 8, [0.2; 3]);
            let info = preview.expected_raw().map(|raw| lightcraft_pipeline::SourceInfo { raw, ..Default::default() });
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let valid = crate::smart::encode(&image, info.as_ref()).unwrap();
            let invalid = if let Some(info) = &info {
                crate::smart::encode(&image, Some(&lightcraft_pipeline::SourceInfo { raw: !info.raw, ..Default::default() })).unwrap()
            } else {
                let mut bytes = valid.clone();
                let jpeg = bytes.iter().enumerate().filter(|&(_, byte)| *byte == b'\n').nth(1).unwrap().0 + 1;
                let end = bytes.len() - 2;
                bytes[jpeg + 2..end].fill(0);
                bytes
            };
            std::fs::write(path, invalid).unwrap();
            assert!(crate::smart::is_valid(path), "the proxy has valid framing");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !availability.checked_missing(&dir, &p) {
                assert!(!availability.exists(&dir, &p), "the worker rejects incompatible facts or damaged JPEG pixels");
                let remaining = deadline.checked_duration_since(Instant::now()).expect("the worker rejects the invalid proxy");
                receive.recv_timeout(remaining).unwrap();
            }
            std::fs::write(path, valid).unwrap();
            availability.invalidate(&[path.to_path_buf()]);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !availability.exists(&dir, &p) {
                let remaining = deadline.checked_duration_since(Instant::now()).expect("the real proxy is validated on a worker");
                receive.recv_timeout(remaining).unwrap();
            }
        }
        let calls = calls.lock().unwrap();
        for expected in [None, Some(false), Some(true)] {
            assert!(calls.iter().any(|(kind, _)| *kind == expected));
        }
        assert!(calls.iter().all(|(_, thread)| *thread != caller));
    }

    #[test]
    fn cached_legacy_identity_does_not_hide_a_rebuilt_target_candidate() {
        let availability = Availability::default();
        let dir = crate::tests::TestDir::new("smart-proxy-identity-priority");
        let mut p = Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "offline.DNG".into() },
            "offline.DNG",
            "DNG",
            16,
            16,
            "",
        );
        p.kind = lightcraft_catalog::MediaKind::Raw;
        let preview = crate::smart::PreviewPath::new(&dir, &p);
        let mut candidates = preview.load_candidates();
        let (target, target_compat) = candidates.next().unwrap();
        let (legacy, _) = candidates.last().unwrap();
        assert_ne!(target, legacy);

        let facts = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, crate::smart::encode(&lightcraft_raster::Rgb32f::filled(8, 8, [0.2; 3]), Some(&facts)).unwrap()).unwrap();
        let legacy_id = availability.current_identity(&dir, &p).expect("legacy proxy header checks when target is absent");

        // Write a higher-priority target proxy and invalidate it without touching the legacy entry.
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, crate::smart::encode(&lightcraft_raster::Rgb32f::filled(16, 16, [0.6; 3]), Some(&facts)).unwrap()).unwrap();
        availability.invalidate(std::slice::from_ref(&target));
        assert_eq!(availability.identity(&dir, &p), None, "unvalidated target must not fall through to cached legacy identity");

        let target_id = availability.current_identity(&dir, &p).expect("planning check sees the rebuilt target header first");
        assert_ne!(target_id, legacy_id);
        assert_eq!(availability.identity(&dir, &p), None, "header-only planning check does not mark pixels validated");
        assert!(availability.validated(&target, target_compat));
        assert_eq!(availability.identity(&dir, &p), Some(target_id), "cached lookup now returns the validated target identity");
    }

    #[test]
    fn negative_recheck_evicts_cached_shard_and_falls_back_to_flat_proxy() {
        let mut availability = Availability::default();
        let dir = crate::tests::TestDir::new("smart-proxy-negative-recheck");
        let mut p = Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "offline.DNG".into() },
            "offline.DNG",
            "DNG",
            16,
            16,
            "",
        );
        p.kind = lightcraft_catalog::MediaKind::Raw;
        let preview = crate::smart::PreviewPath::new(&dir, &p);
        let mut candidates = preview.load_candidates();
        let (target, target_compat) = candidates.next().unwrap();
        let (legacy, legacy_compat) = candidates.next().unwrap();
        assert_ne!(target, legacy);

        let facts = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&target, crate::smart::encode(&lightcraft_raster::Rgb32f::filled(16, 16, [0.8; 3]), Some(&facts)).unwrap()).unwrap();
        std::fs::write(&legacy, crate::smart::encode(&lightcraft_raster::Rgb32f::filled(8, 8, [0.2; 3]), Some(&facts)).unwrap()).unwrap();
        assert!(availability.validated(&target, target_compat));
        assert!(availability.validated(&legacy, legacy_compat));
        let legacy_meta = legacy.metadata().unwrap();
        let legacy_id = (legacy_meta.len(), legacy_meta.modified().unwrap());

        // Remove the shard so a negative recheck evicts its cached identity and bumps generation.
        std::fs::remove_file(&target).unwrap();
        let gen_before = availability.generation();
        assert!(!availability.validated(&target, target_compat));
        assert!(availability.generation() > gen_before, "failed recheck must bump generation");
        let (wake, receive) = mpsc::channel();
        availability.run_in_background(Arc::new(move || {
            let _ = wake.send(());
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        let target_str = target.to_string_lossy().into_owned();
        while !availability.cache_for(target_compat).is_gone(&target_str) {
            let _ = availability.cache_for(target_compat).exists(&target_str);
            let remaining = deadline.checked_duration_since(Instant::now()).expect("worker marks removed shard gone");
            receive.recv_timeout(remaining).unwrap();
        }
        assert_eq!(availability.identity(&dir, &p), Some(legacy_id), "gone shard must skip to the valid flat fallback");
    }

    #[test]
    fn planning_identity_uses_header_only_without_decoding_jpeg_pixels() {
        let availability = Availability::default();
        let dir = crate::tests::TestDir::new("smart-proxy-header-only");
        let mut p = Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "offline.DNG".into() },
            "offline.DNG",
            "DNG",
            8,
            8,
            "",
        );
        p.kind = lightcraft_catalog::MediaKind::Raw;
        let preview = crate::smart::PreviewPath::new(&dir, &p);
        let (target, target_compat) = preview.load_candidates().next().unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let facts = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
        let mut bytes = crate::smart::encode(&lightcraft_raster::Rgb32f::filled(8, 8, [0.4; 3]), Some(&facts)).unwrap();
        // Keep valid framing and facts header, corrupt only the JPEG payload bytes.
        let nl1 = bytes.iter().position(|&b| b == b'\n').unwrap();
        let nl2 = nl1 + 1 + bytes[nl1 + 1..].iter().position(|&b| b == b'\n').unwrap();
        let header: serde_json::Value = serde_json::from_slice(&bytes[nl1 + 1..nl2]).unwrap();
        let tail = header.get("tail").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
        let jpeg = nl2 + 1;
        let end = bytes.len() - tail - 2;
        bytes[jpeg + 2..end].fill(0);
        std::fs::write(&target, &bytes).unwrap();
        assert!(crate::smart::compatible_header(&target, target_compat));
        assert!(availability.current_identity(&dir, &p).is_some(), "planning identity reads header without decoding JPEG");
        assert!(!availability.validated(&target, target_compat), "full validation still rejects corrupt JPEG pixels");
        assert_eq!(availability.identity(&dir, &p), None);
    }
}
