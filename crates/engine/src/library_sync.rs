//! Library sync in the session: changes files written and read (`library.exportChanges`,
//! `library.importChanges`), and the hook that dates every change made here.
//!
//! The merge itself is [`lightcraft_catalog::sync`]. Here: where its data lives (`sync.json` and `sync.log`
//! beside the catalog, written by [`Session::persist`]), which computer this is, and applying what a
//! changes file brings as one undo step.
//!
//! Sync is off until a library first writes or reads a changes file: until then it carries no sync data
//! and the hook does nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use lightcraft_catalog::sync::{self, Before, ImportSummary, SyncState};
use lightcraft_catalog::{AlbumId, Catalog, Op, Store};
use serde_json::{Value, json};

use crate::library::Library;
use crate::{EngineError, Result, Session, UndoEntry};

/// `sync.log` grows to about this before the next save folds it into `sync.json`.
const LOG_FOLD_BYTES: u64 = 8 << 20;

/// What the wall clock says, in milliseconds since the Unix epoch.
pub fn system_ms() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// This computer's id for sync, kept in the settings folder (`device.json`), made the first time. Not a
/// secret: it only tells a library opened here from a copy of it opened on another computer.
fn default_device_id() -> Option<String> {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct DeviceFile {
        id: String,
    }
    let dir = crate::config::config_dir()?;
    let path = dir.join("device.json");
    if let Some(f) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<DeviceFile>(&b).ok()).filter(|f| !f.id.trim().is_empty()) {
        return Some(f.id);
    }
    let id = sync::state::new_id(system_ms());
    let text = serde_json::to_string(&DeviceFile { id: id.clone() }).ok()?;
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| lightcraft_catalog::safe_file::write_atomic(&path, text.as_bytes())) {
        log::warn!("sync: can't keep this computer's id in {}: {e}", path.display());
    }
    Some(id)
}

/// Read a library's sync data, when it has any: `(data, why it couldn't be read)`. A library opened on
/// another computer or from another folder than its data was made in takes a new origin for its changes.
pub(crate) fn load(files: &mut dyn Store, device: &str, place: &str, now_ms: u64) -> (Option<SyncState>, Option<String>) {
    let snapshot = match files.read(sync::SNAPSHOT) {
        Ok(Some(b)) => b,
        Ok(None) => return (None, None),
        Err(e) => return (None, Some(format!("{}: {e}", sync::SNAPSHOT))),
    };
    let log = files.read(sync::LOG).ok().flatten();
    let text = String::from_utf8_lossy(&snapshot);
    let log = log.as_deref().map(String::from_utf8_lossy);
    match SyncState::load(&text, log.as_deref()) {
        Ok(mut s) => {
            if s.rebind(device, place, now_ms) {
                log::info!("sync: library opened on another computer or from another folder: its changes take a new origin");
            }
            (Some(s), None)
        }
        Err(e) => {
            log::error!("sync: {e}");
            (None, Some(e))
        }
    }
}

/// Write what changed in the sync data: appended to `sync.log`, or a whole `sync.json` when that is due.
/// A failure is retried by the next save.
pub(crate) fn persist(lib: &mut Library) {
    let Some(s) = lib.sync.as_mut() else { return };
    if !s.dirty() {
        return;
    }
    if s.wants_save() || lib.sync_log_bytes > LOG_FOLD_BYTES {
        let text = s.save();
        match lib.files.write_atomic(sync::SNAPSHOT, text.as_bytes()) {
            Ok(()) => {
                // (everything the log held is in the snapshot now)
                if let Err(e) = lib.files.write_atomic(sync::LOG, b"") {
                    log::warn!("sync: {}: {e}", sync::LOG);
                }
                lib.sync_log_bytes = 0;
            }
            Err(e) => {
                log::error!("sync: {}: {e}", sync::SNAPSHOT);
                s.save_again();
            }
        }
        return;
    }
    let lines = s.take_log();
    match lib.files.append(sync::LOG, lines.as_bytes()) {
        Ok(()) => lib.sync_log_bytes += lines.len() as u64,
        Err(e) => {
            log::error!("sync: {}: {e}", sync::LOG);
            s.save_again();
        }
    }
}

impl Session {
    /// Keep this computer's sync id in the settings folder, so that a library copied to another
    /// computer is told apart from its original. Hosts with a file system select it; without it a
    /// session has none (tests stay hermetic).
    pub fn with_default_sync_device(mut self) -> Self {
        self.sync_device = default_device_id().unwrap_or_default();
        // a library opened before the computer was known: its data may belong to another computer
        let now = (self.sync_clock)();
        if let Some(lib) = self.library.as_mut()
            && let Some(s) = lib.sync.as_mut()
            && s.rebind(&self.sync_device, &lib.dir.display().to_string(), now)
        {
            log::info!("sync: library opened on another computer: its changes take a new origin");
        }
        self
    }

    /// What the objects `op` touches are before it, for the sync hook (nothing when sync is off).
    pub(crate) fn sync_before(&self, op: &Op) -> Option<Before> {
        self.library.as_ref()?.sync.as_ref()?.before(&self.catalog, op)
    }

    /// Date the fields the op seen by [`Self::sync_before`] changed.
    pub(crate) fn sync_after(&mut self, before: Option<Before>) {
        let Some(before) = before else { return };
        let now = (self.sync_clock)();
        if let Some(s) = self.library.as_mut().and_then(|l| l.sync.as_mut()) {
            s.after(&self.catalog, before, now);
        }
    }

    /// The name a library gives itself in the changes files it writes: its folder's.
    fn sync_name(&self) -> String {
        self.library
            .as_ref()
            .and_then(|l| l.dir.file_name().map(|n| n.to_string_lossy().into_owned()))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "LightCraft library".into())
    }

    /// The open library's sync data, sync turned on first when it isn't yet.
    fn sync_state(&mut self, now: u64) -> Result<&mut SyncState> {
        let device = self.sync_device.clone();
        let lib = self.library.as_mut().ok_or_else(|| EngineError::Other("open a library first".into()))?;
        if let Some(why) = &lib.sync_problem {
            return Err(EngineError::Other(format!("this library's sync data can't be read ({why}); it was left as it is")));
        }
        let place = lib.dir.display().to_string();
        Ok(lib.sync.get_or_insert_with(|| SyncState::start(&self.catalog, &device, &place, now)))
    }

    /// `library.exportChanges`: write a changes file at `path` for the library whose replica (or name) is
    /// `for_library`, or for any library (every change). `shared_only`: only what is shared with other
    /// computers (what network sync sends; see [`sync::scope`]).
    pub fn export_changes(&mut self, path: &str, for_library: Option<&str>, shared_only: bool) -> Result<Value> {
        self.check_write_target(path).map_err(EngineError::Other)?;
        let now = (self.sync_clock)();
        let name = self.sync_name();
        self.sync_state(now)?;
        let Session { library, catalog, .. } = self;
        let lib = library.as_mut().ok_or_else(|| EngineError::Other("open a library first".into()))?;
        let s = lib.sync.as_mut().ok_or_else(|| EngineError::Other("sync is off".into()))?;
        let to = match for_library {
            Some(x) => Some(peer_named(s, x)?),
            None => None,
        };
        let late = s.scan(catalog, now);
        let base = s.export_base(to.as_deref(), shared_only);
        let mut summary = None;
        let bytes = lightcraft_catalog::safe_file::write_atomic_with(Path::new(path), &mut |w| {
            summary = Some(s.write_changes(catalog, &base, &name, shared_only, w)?);
            Ok(())
        })
        .map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
        persist(lib);
        let mut r = serde_json::to_value(summary.unwrap_or_default()).unwrap_or(Value::Null);
        r["path"] = json!(path);
        r["bytes"] = json!(bytes);
        r["for"] = json!(to);
        r["sharedOnly"] = json!(shared_only);
        r["datedNow"] = json!(late);
        Ok(r)
    }

    /// `library.importChanges`: read the changes file at `path` into the open library, as one undo step.
    /// `preview`: only say what it would do.
    pub fn import_changes(&mut self, path: &str, preview: bool) -> Result<Value> {
        let open = || std::fs::File::open(path).map(std::io::BufReader::new).map_err(|e| EngineError::Other(format!("{path}: {e}")));
        let header = sync::check_changes(&mut open()?).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
        let now = (self.sync_clock)();
        let now_iso = (self.clock)();
        let was_on = self.library.as_ref().is_some_and(|l| l.sync.is_some());
        self.sync_state(now)?;
        let mut state = self.library.as_mut().and_then(|l| l.sync.take()).ok_or_else(|| EngineError::Other("sync is off".into()))?;
        let kept = preview.then(|| state.clone());
        let late = state.scan(&self.catalog, now);
        let mut reader = open()?;
        let scoped = header.scoped;
        let mut merger = state.merger(&self.catalog, header, now, &now_iso);
        let mut forward = Vec::new();
        let mut inverse = Vec::new();
        let mut broken = None;
        for line in sync::object_lines(&mut reader) {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    broken = Some(e);
                    break;
                }
            };
            let (ops, token) = match merger.object(&self.catalog, &line) {
                Ok(x) => x,
                Err(e) => {
                    broken = Some(e);
                    break;
                }
            };
            if preview || ops.is_empty() {
                merger.applied(token);
                continue;
            }
            let op = Op::Batch { ops };
            match self.apply_through(op.clone(), Catalog::apply_new) {
                Ok(inv) => {
                    forward.push(op);
                    inverse.push(inv);
                    merger.applied(token);
                }
                Err(e) => merger.failed(token, e.to_string()),
            }
        }
        let (photos, albums) = merger.touched();
        let (photos, albums) = (photos.to_vec(), albums.to_vec());
        let mut summary: ImportSummary = merger.finish();
        if let Some(e) = &broken {
            // (the file changed between the check and the reading): what was read stands, the rest is to come
            summary.complete = false;
            summary.reasons.push(format!("the file could not be read to its end: {e}"));
        }
        match kept {
            Some(original) => {
                if let Some(lib) = self.library.as_mut() {
                    lib.sync = was_on.then_some(original);
                }
            }
            None => {
                state.settle(&self.catalog, &photos, &albums);
                // what became shared here travels on; what just came, shared, its sender passes on
                let came: BTreeSet<(sync::Kind, u64)> = if scoped {
                    photos.iter().map(|p| (sync::Kind::Photo, p.0)).chain(albums.iter().map(|a| (sync::Kind::Album, a.0))).collect()
                } else {
                    BTreeSet::new()
                };
                state.rescope(&self.catalog, now, &came);
                if !forward.is_empty() {
                    self.pending_log.extend(forward);
                    inverse.reverse();
                    self.undo.push(UndoEntry {
                        label: "Import Changes".into(),
                        op: Op::Batch { ops: inverse },
                        folder: None,
                        retry_inverse: Vec::new(),
                        retry_sidecars: Vec::new(),
                    });
                    self.commits = self.commits.wrapping_add(1);
                    if self.undo.len() > 1000 {
                        let mut dropped = self.undo.remove(0);
                        self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
                    }
                    for mut dropped in self.redo.drain(..) {
                        self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
                    }
                }
                if let Some(lib) = self.library.as_mut() {
                    lib.sync = Some(state);
                    persist(lib);
                }
            }
        }
        let mut r = serde_json::to_value(&summary).unwrap_or(Value::Null);
        r["path"] = json!(path);
        r["preview"] = json!(preview);
        r["datedNow"] = json!(late);
        Ok(r)
    }

    /// `album.setShared`: share album `id` with the other computers (with what it holds, everything under it
    /// for a folder), or stop sharing it. Turns sync on for the library the first time.
    pub fn set_album_shared(&mut self, id: AlbumId, on: bool) -> Result<Value> {
        let album = self.catalog.album(id).ok_or_else(|| EngineError::Other(format!("no album {}", id.0)))?;
        if album.quick {
            return Err(EngineError::Other("the Quick Collection stays on each computer".into()));
        }
        let now = (self.sync_clock)();
        self.sync_state(now)?;
        let Session { library, catalog, .. } = self;
        let lib = library.as_mut().ok_or_else(|| EngineError::Other("open a library first".into()))?;
        let s = lib.sync.as_mut().ok_or_else(|| EngineError::Other("sync is off".into()))?;
        s.scan(catalog, now);
        let changed = s.set_shared(catalog, id, on, now).map_err(EngineError::Other)?;
        let scope = s.scope(catalog);
        let through = s.shared_albums(catalog).get(&id).is_some_and(|own| !own);
        persist(lib);
        Ok(json!({"id": id.0, "shared": on, "changed": changed, "throughFolder": through, "albums": scope.albums(), "photos": scope.photos()}))
    }

    /// The albums shared with other computers, each saying whether its owner shared it itself (`false`: a
    /// folder above it is). Empty while the library doesn't sync. Cheap enough to ask every frame.
    pub fn shared_albums(&self) -> BTreeMap<AlbumId, bool> {
        self.library.as_ref().and_then(|l| l.sync.as_ref()).map(|s| s.shared_albums(&self.catalog)).unwrap_or_default()
    }

    /// `library.sharing`: what is shared with other computers.
    pub fn sharing(&self) -> Value {
        let Some(s) = self.library.as_ref().and_then(|l| l.sync.as_ref()) else {
            return json!({"albums": [], "sharedAlbums": 0, "sharedPhotos": 0});
        };
        let scope = s.scope(&self.catalog);
        let albums: Vec<Value> = s
            .shared_albums(&self.catalog)
            .iter()
            .filter_map(|(id, own)| self.catalog.album(*id).map(|a| json!({"id": id.0, "name": a.name, "folder": a.folder, "own": own})))
            .collect();
        json!({"albums": albums, "sharedAlbums": scope.albums(), "sharedPhotos": scope.photos()})
    }

    /// The photos shared with other computers (none while the library doesn't sync).
    pub(crate) fn shared_scope(&self) -> Option<sync::Scope> {
        self.library.as_ref().and_then(|l| l.sync.as_ref()).map(|s| s.scope(&self.catalog))
    }

    /// `library.syncInfo`: whether the open library syncs, and the libraries whose changes it read.
    pub fn sync_info(&self) -> Value {
        let Some(lib) = self.library.as_ref() else { return json!({"enabled": false}) };
        match &lib.sync {
            Some(s) => {
                let peers: Vec<Value> = s.peers().iter().map(|(id, p)| json!({"replica": id, "name": p.name, "last": p.last})).collect();
                json!({"enabled": true, "replica": s.replica(), "name": self.sync_name(), "libraries": peers})
            }
            None => json!({"enabled": false, "problem": lib.sync_problem}),
        }
    }
}

/// The replica of the library `x` names (its replica, or the name it gave itself, when only one has it).
fn peer_named(s: &SyncState, x: &str) -> Result<String> {
    if s.peers().contains_key(x) {
        return Ok(x.to_string());
    }
    let named: Vec<&String> = s.peers().iter().filter(|(_, p)| p.name == x).map(|(id, _)| id).collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(EngineError::Other(format!("no library “{x}” has sent changes here (leave `for` out to write every change)"))),
        _ => Err(EngineError::Other(format!("several libraries are called “{x}”: give its replica id (`library.syncInfo`)"))),
    }
}
