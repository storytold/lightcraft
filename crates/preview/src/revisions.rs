//! Persistent per-source render namespaces. Changing one source never sweeps unrelated cache files.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

use crate::{DiskCache, Hash128, Hasher128, PreviewCache};

pub(crate) const FILE: &str = ".lightcraft-render-revisions";
const MAGIC: &[u8] = b"LCREV1\0\0";
const MAX_BYTES: u64 = 64 << 20;

pub(super) struct Revisions {
    base: u64,
    entries: Mutex<HashMap<Hash128, u64>>,
    transaction: Mutex<Journal>,
}

#[derive(Default)]
struct Journal {
    file: Option<std::fs::File>,
    len: u64,
}

impl Revisions {
    pub(super) fn load(disk: Option<&DiskCache>) -> Self {
        let read = || -> std::io::Result<Vec<u8>> {
            let Some(disk) = disk else { return Ok(Vec::new()) };
            let mut bytes = Vec::new();
            std::fs::File::open(disk.dir().join(FILE))?.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let parsed = match read() {
            Ok(bytes) if bytes.is_empty() && disk.is_none() => Some((0, HashMap::new())),
            Ok(bytes) => parse(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some((0, HashMap::new())),
            Err(_) => None,
        };
        // An unreadable index must not bring an earlier namespace back. Until repaired, this
        // instance uses a fresh namespace, so cached pictures of uncertain provenance aren't read.
        let (base, entries) = parsed.unwrap_or_else(|| {
            log::warn!("preview cache: unreadable render revisions; using a fresh namespace");
            (std::collections::hash_map::RandomState::new().build_hasher().finish() | 1, HashMap::new())
        });
        Self { base, entries: Mutex::new(entries), transaction: Mutex::new(Journal::default()) }
    }
}

fn parse(bytes: &[u8]) -> Option<(u64, HashMap<Hash128, u64>)> {
    if bytes.len() as u64 > MAX_BYTES || bytes.len() < 16 || bytes.get(..8)? != MAGIC || !(bytes.len() - 16).is_multiple_of(24) {
        return None;
    }
    let base = u64::from_le_bytes(bytes.get(8..16)?.try_into().ok()?);
    let mut entries = HashMap::new();
    for row in bytes.get(16..)?.as_chunks::<24>().0 {
        let key = Hash128(u128::from_le_bytes(row.get(..16)?.try_into().ok()?));
        let revision = u64::from_le_bytes(row.get(16..)?.try_into().ok()?);
        entries.insert(key, revision);
    }
    Some((base, entries))
}

impl PreviewCache {
    /// Render identity of one source. Zero preserves cache keys of sources never replaced.
    /// This is a memory lookup, including when the cache lives on a removable drive.
    pub fn scope_revision(&self, scope: Hash128) -> u64 {
        let revision = self.scopes.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&scope).copied().unwrap_or(0);
        if self.scopes.base == 0 { revision } else { Hasher128::new().u64(self.scopes.base).u64(revision).finish().0 as u64 | 1 }
    }

    /// Replace one source and advance only its render namespace. Call off the UI thread.
    /// Persist the next revision before changing the source, and publish it only afterwards:
    /// a crash cannot resurrect old keys, and a concurrent render can use only the old namespace
    /// until the replacement is complete. Old jobs may finish into obsolete keys, never current ones.
    /// A failed replacement also advances its namespace, conservatively discarding only that source's
    /// reuse. Unrelated readers and writers remain free to use the cache throughout.
    pub fn update_scope<T>(&self, scope: Hash128, replace: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let mut transaction = self.scopes.transaction.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A reopened library must not read the pending revision until the replacement finishes.
        // Other cache users also take read guards, so this does not block unrelated reads/writes.
        let generation = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if generation.is_none() {
            return Err("render cache is retired".into());
        }
        let revision = self
            .scopes
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&scope)
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("render revision exhausted")?;
        if let Some(disk) = &self.disk {
            if !disk.writable() {
                return Err("render cache folder is unavailable".into());
            }
            if transaction.file.is_none() || transaction.len.saturating_add(24) > MAX_BYTES {
                // Compact once per cache instance, then append only the changed source's record.
                // Keep an owned file handle: subsequent appends never follow a planted path/link.
                let mut next = self.scopes.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                next.insert(scope, revision);
                *transaction = persist(disk, self.scopes.base, &next).map_err(|e| format!("could not save render revisions: {e}"))?;
            } else {
                let len = transaction.len;
                if let Some(file) = transaction.file.as_mut() {
                    let mut append = || -> std::io::Result<()> {
                        // Recover an incomplete append from a previous write/flush failure.
                        file.set_len(len)?;
                        file.seek(SeekFrom::Start(len))?;
                        file.write_all(&scope.0.to_le_bytes())?;
                        file.write_all(&revision.to_le_bytes())?;
                        file.sync_all()
                    };
                    append().map_err(|e| format!("could not save render revision: {e}"))?;
                }
                transaction.len = len + 24;
            }
        }
        let result = replace();
        self.scopes.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(scope, revision);
        result
    }
}

fn persist(disk: &DiskCache, base: u64, entries: &HashMap<Hash128, u64>) -> std::io::Result<Journal> {
    if !disk.writable() {
        return Err(std::io::Error::other("cache folder is unavailable"));
    }
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&base.to_le_bytes());
    for (key, revision) in entries {
        bytes.extend_from_slice(&key.0.to_le_bytes());
        bytes.extend_from_slice(&revision.to_le_bytes());
    }
    if bytes.len() as u64 > MAX_BYTES {
        return Err(std::io::Error::other("render revision index is too large"));
    }
    std::fs::create_dir_all(disk.dir())?;
    let path = disk.dir().join(FILE);
    let tmp = disk.dir().join(format!("{FILE}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let write = || -> std::io::Result<Journal> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        if !disk.writable() {
            return Err(std::io::Error::other("cache folder changed"));
        }
        std::fs::rename(&tmp, &path)?;
        #[cfg(unix)]
        std::fs::File::open(disk.dir())?.sync_all()?;
        Ok(Journal { file: Some(file), len: bytes.len() as u64 })
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
