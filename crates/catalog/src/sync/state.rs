//! What sync knows of a library: every photo and album's global id, and when each of its fields last
//! changed and where.
//!
//! **Global ids.** A photo or album keeps this library's own id ([`PhotoId`], [`AlbumId`]); sync gives it
//! a global one, `<origin>:<number>`, used only between libraries. What the library held when sync was
//! turned on gets `<genesis>:<its id>`; what is added here later, `<replica>:<its id>`; what came from
//! another library keeps the id it came with. So two libraries never hand out the same global id, and
//! copies of one library agree on everything they held when they were copied.
//!
//! **Versions.** Each field carries the [`Version`] of its last change: a clock reading and the origin
//! that made it. An entry keeps one version for its fields (`base`) and the fields changed since
//! (`over`). The newer version wins a merge, the origin breaking a tie, so every library comes to the
//! same answer whatever order changes reach it in.
//!
//! **Replica.** The origin of changes made here. It is bound to the computer and the folder the library
//! was in; a library opened from another computer or folder (a copy) takes a new one, so a copy and its
//! original never make changes under the same origin.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::fields::{self, EXISTS, Fields, Touched};
use super::hlc::{Clock, Hlc};
use crate::{AlbumId, Catalog, Op, PhotoId};

/// The sync data format this build writes and reads.
pub const FORMAT: u32 = 1;

/// Where a change was made: a library's replica, or a library's start (its genesis).
pub type Origin = Arc<str>;

/// When and where a field last changed. Newer is greater: by clock reading, then by origin.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Version {
    pub at: Hlc,
    pub by: Origin,
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (self.at.0, self.at.1, &*self.by).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (ms, n, by): (u64, u32, String) = Deserialize::deserialize(d)?;
        if by.is_empty() || by.contains(':') {
            return Err(D::Error::custom("bad origin"));
        }
        Ok(Version { at: Hlc(ms, n), by: Arc::from(by) })
    }
}

/// A photo or an album.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    #[serde(rename = "p")]
    Photo,
    #[serde(rename = "a")]
    Album,
}

/// What sync knows of one photo or album.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Its global id.
    #[serde(rename = "g")]
    pub gid: String,
    /// The version of its fields not in `over`; `None`: the library's genesis.
    #[serde(rename = "b", default, skip_serializing_if = "Option::is_none")]
    pub base: Option<Version>,
    /// Fields changed since `base`.
    #[serde(rename = "o", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub over: BTreeMap<String, Version>,
    /// Removed from the library (it stays here so the removal travels).
    #[serde(rename = "x", default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// [`fields::fingerprint`] of its fields as last recorded.
    #[serde(rename = "f", default)]
    pub fp: u64,
    /// An album its owner shared with other computers ([`super::scope`]); its version is field
    /// [`super::scope::SHARED`]'s.
    #[serde(rename = "s", default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
    /// Shared, as last worked out here ([`SyncState::rescope`]).
    #[serde(rename = "q", default, skip_serializing_if = "std::ops::Not::not")]
    pub scoped: bool,
    /// For an album: photos not here (not shared with this library) that were taken out of it, by global
    /// id, and when; kept so that it is passed on, and holds if the photo comes later.
    #[serde(rename = "r", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub far: BTreeMap<String, Version>,
}

/// What a library that sent changes here had seen, when it sent them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    /// The name it gave itself.
    pub name: String,
    /// The newest change it had seen from each origin.
    pub vv: BTreeMap<String, Hlc>,
    /// When its last changes were read here (local ISO 8601 time).
    pub last: String,
    /// It may have seen changes it doesn't hold (it took only what was shared, from here or elsewhere):
    /// `vv` says more than it holds, and a file of every change for it can't leave out what `vv` covers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// A library's sync data (`sync.json`, with `sync.log` for what changed since).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncState {
    pub(super) format: u32,
    /// The origin of changes made here.
    pub(super) replica: String,
    /// The computer and folder `replica` belongs to.
    pub(super) device: String,
    pub(super) place: String,
    /// The version of what the library held when sync was turned on.
    pub(super) genesis: Version,
    /// The last clock reading handed out or heard of.
    pub(super) clock: Hlc,
    #[serde(default)]
    pub(super) photos: BTreeMap<u64, Entry>,
    #[serde(default)]
    pub(super) albums: BTreeMap<u64, Entry>,
    /// Other global ids of objects here: the same photo or album, added on each side before they met.
    #[serde(default)]
    pub(crate) aliases: BTreeMap<String, (Kind, u64)>,
    /// Objects removed elsewhere before they ever came here: kept so that an older copy of them, heard of
    /// later, doesn't bring them back.
    #[serde(default)]
    pub(super) ghosts: BTreeMap<String, (Kind, Version)>,
    /// Albums heard to be no longer shared before they ever came here, and since when: kept so that an
    /// older, shared copy of them, heard of later, doesn't share them again, and passed on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) unshared: BTreeMap<String, Version>,
    /// The newest change known here from each origin, all changes before it included.
    #[serde(default)]
    pub(super) vv: BTreeMap<String, Hlc>,
    /// Libraries whose changes were read here, by replica.
    #[serde(default)]
    pub(super) peers: BTreeMap<String, Peer>,
    /// This library may have seen changes it doesn't hold: it took only what was shared from another one,
    /// so `vv` covers changes to what wasn't shared then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) partial: bool,
    /// Global id → object here (entries and aliases).
    #[serde(skip)]
    pub(super) index: HashMap<String, (Kind, u64)>,
    /// Entries changed since the last save.
    #[serde(skip)]
    pending: BTreeSet<(Kind, u64)>,
    /// The sync data changed in a way only a whole save records.
    #[serde(skip)]
    pub(super) whole: bool,
    /// While changes from elsewhere are applied, the hook records nothing.
    #[serde(skip)]
    pub(super) quiet: bool,
}

/// A new id for an origin: 16 hex digits, from the standard library's random hashing keys, the clock and
/// a counter. Not a secret, only unlikely to be handed out twice.
pub fn new_id(now_ms: u64) -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(now_ms);
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", h.finish())
}

/// The global id of object `id` of kind `kind` made under `origin`: photos `<origin>:<id>`, albums
/// `<origin>:a<id>`, so that a photo and an album with the same number here never share one.
pub fn gid(origin: &str, kind: Kind, id: u64) -> String {
    match kind {
        Kind::Photo => format!("{origin}:{id}"),
        Kind::Album => format!("{origin}:a{id}"),
    }
}

/// The origin part of a global id.
pub fn origin_of(gid: &str) -> &str {
    gid.rsplit_once(':').map_or(gid, |(o, _)| o)
}

/// What the objects an op touches were before it (see [`SyncState::before`]).
pub struct Before {
    photos: Vec<(PhotoId, Option<Fields>)>,
    albums: Vec<(AlbumId, Option<Fields>)>,
}

pub(super) fn photo_now(cat: &Catalog, id: PhotoId) -> Option<Fields> {
    cat.photo(id).filter(|p| fields::synced_photo(p)).map(|p| fields::photo_fields(p))
}

pub(super) fn album_now(cat: &Catalog, id: AlbumId) -> Option<Fields> {
    cat.album(id).filter(|a| fields::synced_album(a)).map(fields::album_fields)
}

impl SyncState {
    /// Turn sync on for `cat`: everything it holds gets a global id under a new genesis.
    pub fn start(cat: &Catalog, device: &str, place: &str, now_ms: u64) -> SyncState {
        let genesis_id = new_id(now_ms);
        let replica = new_id(now_ms);
        let at = Clock::default().tick(now_ms);
        let genesis = Version { at, by: Arc::from(genesis_id.as_str()) };
        let mut s = SyncState {
            format: FORMAT,
            replica: replica.clone(),
            device: device.into(),
            place: place.into(),
            genesis,
            clock: at,
            photos: BTreeMap::new(),
            albums: BTreeMap::new(),
            aliases: BTreeMap::new(),
            ghosts: BTreeMap::new(),
            unshared: BTreeMap::new(),
            vv: BTreeMap::from([(genesis_id.clone(), at), (replica, at)]),
            peers: BTreeMap::new(),
            partial: false,
            index: HashMap::new(),
            pending: BTreeSet::new(),
            whole: true,
            quiet: false,
        };
        for p in cat.photos().filter(|p| fields::synced_photo(p)) {
            let fp = fields::fingerprint(&fields::photo_fields(p));
            s.photos.insert(
                p.id.0,
                Entry {
                    gid: gid(&genesis_id, Kind::Photo, p.id.0),
                    base: None,
                    over: BTreeMap::new(),
                    gone: false,
                    fp,
                    shared: false,
                    scoped: false,
                    far: BTreeMap::new(),
                },
            );
        }
        for a in cat.albums().filter(|a| fields::synced_album(a)) {
            let fp = fields::fingerprint(&fields::album_fields(a));
            s.albums.insert(
                a.id.0,
                Entry {
                    gid: gid(&genesis_id, Kind::Album, a.id.0),
                    base: None,
                    over: BTreeMap::new(),
                    gone: false,
                    fp,
                    shared: false,
                    scoped: false,
                    far: BTreeMap::new(),
                },
            );
        }
        s.rebuild_index();
        s
    }

    /// Read `sync.json` and replay `sync.log` after it (a torn last line, from a crash, is left out).
    pub fn load(snapshot: &str, log: Option<&str>) -> Result<SyncState, String> {
        #[derive(Deserialize)]
        struct Head {
            format: u32,
        }
        let head: Head = serde_json::from_str(snapshot).map_err(|e| format!("sync.json: {e}"))?;
        if head.format > FORMAT {
            return Err(format!("sync.json was written by a newer LightCraft (sync format {}); update LightCraft", head.format));
        }
        let mut s: SyncState = serde_json::from_str(snapshot).map_err(|e| format!("sync.json: {e}"))?;
        if let Some(log) = log {
            s.replay(log);
        }
        s.rebuild_index();
        Ok(s)
    }

    /// The whole sync data, for `sync.json`. What [`Self::take_log`] would have written is in it.
    pub fn save(&mut self) -> String {
        self.pending.clear();
        self.whole = false;
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Whether there is something to write: entries for `sync.log`, or a whole save.
    pub fn dirty(&self) -> bool {
        !self.pending.is_empty() || self.whole
    }

    /// Whether only a whole save records what changed (a new replica, changes read from elsewhere).
    pub fn wants_save(&self) -> bool {
        self.whole
    }

    /// A save failed: the next one writes everything again.
    pub fn save_again(&mut self) {
        self.whole = true;
    }

    /// The lines to append to `sync.log` for the entries changed since the last save or log.
    pub fn take_log(&mut self) -> String {
        let mut out = String::new();
        for (kind, id) in std::mem::take(&mut self.pending) {
            let entry = match kind {
                Kind::Photo => self.photos.get(&id),
                Kind::Album => self.albums.get(&id),
            };
            if let Some(e) = entry
                && let Ok(line) = serde_json::to_string(&LogLine { k: kind, i: id, e: e.clone(), c: self.clock })
            {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out
    }

    fn replay(&mut self, log: &str) {
        // a line without its newline is a torn append: everything before it stands
        let complete = log.rfind('\n').map_or("", |i| &log[..i]);
        for line in complete.lines().filter(|l| !l.trim().is_empty()) {
            let Ok(r) = serde_json::from_str::<LogLine>(line) else {
                log::warn!("sync.log: a damaged line was skipped");
                continue;
            };
            match r.k {
                Kind::Photo => self.photos.insert(r.i, r.e),
                Kind::Album => self.albums.insert(r.i, r.e),
            };
            if r.c > self.clock {
                self.clock = r.c;
            }
        }
        let clock = self.clock;
        let own = self.vv.entry(self.replica.clone()).or_default();
        *own = (*own).max(clock);
    }

    pub(super) fn rebuild_index(&mut self) {
        self.index.clear();
        for (id, e) in &self.photos {
            self.index.insert(e.gid.clone(), (Kind::Photo, *id));
        }
        for (id, e) in &self.albums {
            self.index.insert(e.gid.clone(), (Kind::Album, *id));
        }
        for (gid, at) in &self.aliases {
            self.index.insert(gid.clone(), *at);
        }
    }

    /// The origin of changes made here.
    pub fn replica(&self) -> &str {
        &self.replica
    }

    /// Whether this library holds changes made here that a library whose changes were read here hasn't seen
    /// yet (false while there is none to sync with).
    pub fn unsynced(&self) -> bool {
        let mine = self.vv.get(&self.replica).copied().unwrap_or_default();
        self.peers.values().any(|p| p.vv.get(&self.replica).copied().unwrap_or_default() < mine)
    }

    /// The last clock reading handed out or heard of: when this library last changed, or last heard of a
    /// change (milliseconds since the Unix epoch).
    pub fn last_change_ms(&self) -> u64 {
        self.clock.0
    }

    /// Libraries whose changes were read here, by replica.
    pub fn peers(&self) -> &BTreeMap<String, Peer> {
        &self.peers
    }

    /// The library was opened on another computer or from another folder than its replica's (a copy, or
    /// a moved library): changes made here from now on take a new origin. Returns whether it did. An empty
    /// `device` is a computer not known yet (the host names it later): only the folder is compared.
    pub fn rebind(&mut self, device: &str, place: &str, now_ms: u64) -> bool {
        if (device.is_empty() || self.device == device) && self.place == place {
            return false;
        }
        self.new_replica(now_ms);
        if !device.is_empty() {
            self.device = device.into();
        }
        self.place = place.into();
        true
    }

    pub(super) fn new_replica(&mut self, now_ms: u64) {
        self.replica = new_id(now_ms);
        self.vv.insert(self.replica.clone(), self.clock);
        self.whole = true;
    }

    pub(super) fn tick(&mut self, now_ms: u64) -> Version {
        let mut c = Clock::new(self.clock);
        let at = c.tick(now_ms);
        self.clock = at;
        self.vv.insert(self.replica.clone(), at);
        Version { at, by: Arc::from(self.replica.as_str()) }
    }

    pub(super) fn observe(&mut self, at: Hlc, now_ms: u64) -> bool {
        let mut c = Clock::new(self.clock);
        let ahead = c.observe(at, now_ms);
        self.clock = c.last();
        ahead
    }

    pub(crate) fn entries(&self, kind: Kind) -> &BTreeMap<u64, Entry> {
        match kind {
            Kind::Photo => &self.photos,
            Kind::Album => &self.albums,
        }
    }

    pub(super) fn entries_mut(&mut self, kind: Kind) -> &mut BTreeMap<u64, Entry> {
        match kind {
            Kind::Photo => &mut self.photos,
            Kind::Album => &mut self.albums,
        }
    }

    pub(super) fn mark(&mut self, kind: Kind, id: u64) {
        self.pending.insert((kind, id));
    }

    /// The version of field `field` of `e`.
    pub(super) fn version_of(&self, e: &Entry, field: &str) -> Version {
        e.over.get(field).or(e.base.as_ref()).unwrap_or(&self.genesis).clone()
    }

    /// The base version of `e`, spelled out.
    pub(super) fn base_of(&self, e: &Entry) -> Version {
        e.base.clone().unwrap_or_else(|| self.genesis.clone())
    }

    /// Whether changes are being applied from elsewhere (the hook then records nothing).
    pub fn set_quiet(&mut self, quiet: bool) {
        self.quiet = quiet;
    }

    // ---- the hook: what a change made here changed

    /// What the objects `op` touches are now, before it is applied: `None` when it touches nothing synced.
    pub fn before(&self, cat: &Catalog, op: &Op) -> Option<Before> {
        if self.quiet {
            return None;
        }
        let t = Touched::of(op);
        if t.is_empty() {
            return None;
        }
        Some(Before {
            photos: t.photos.iter().map(|id| (*id, photo_now(cat, *id))).collect(),
            albums: t.albums.iter().map(|id| (*id, album_now(cat, *id))).collect(),
        })
    }

    /// Record what the op seen by [`Self::before`] changed, once it is applied: every field it changed is
    /// dated now, as changed here.
    pub fn after(&mut self, cat: &Catalog, before: Before, now_ms: u64) {
        let mut at = None;
        let mut albums = false;
        for (id, was) in before.photos {
            let now = photo_now(cat, id);
            self.record(Kind::Photo, id.0, was, now, &mut at, now_ms);
        }
        for (id, was) in before.albums {
            let now = album_now(cat, id);
            // moved out of a shared folder: it stays shared, on its own now, until its owner says otherwise
            // (its folder there, which the others don't know, couldn't hold it)
            let left = match (&was, cat.album(id), self.albums.get(&id.0)) {
                (Some(w), Some(a), Some(e)) if !e.shared => {
                    let from = w.get("parent").and_then(serde_json::Value::as_u64).map(AlbumId);
                    from != a.parent && self.shared_above(cat, from) && !self.shared_above(cat, a.parent)
                }
                _ => false,
            };
            self.record(Kind::Album, id.0, was, now, &mut at, now_ms);
            if left && let (Some(v), Some(e)) = (at.clone(), self.albums.get_mut(&id.0)) {
                e.shared = true;
                e.over.insert(super::scope::SHARED.into(), v);
            }
            albums = true;
        }
        // (what is shared changes only with albums)
        if albums {
            self.rescope(cat, now_ms, &BTreeSet::new());
        }
    }

    fn record(&mut self, kind: Kind, id: u64, was: Option<Fields>, now: Option<Fields>, at: &mut Option<Version>, now_ms: u64) {
        let changed = match (&was, &now) {
            (None, None) => return,
            (Some(a), Some(b)) => fields::changed(a, b),
            _ => BTreeSet::new(),
        };
        if was.is_some() && now.is_some() && changed.is_empty() {
            return;
        }
        let v = match at {
            Some(v) => v.clone(),
            None => {
                let v = self.tick(now_ms);
                *at = Some(v.clone());
                v
            }
        };
        let gid = self.entries(kind).get(&id).map_or_else(|| gid(&self.replica, kind, id), |e| e.gid.clone());
        let fp = now.as_ref().map_or(0, fields::fingerprint);
        let entry = self.entries_mut(kind).entry(id).or_insert_with(|| Entry {
            gid: gid.clone(),
            base: None,
            over: BTreeMap::new(),
            gone: false,
            fp: 0,
            shared: false,
            scoped: false,
            far: BTreeMap::new(),
        });
        match (was.is_some(), now.is_some()) {
            // added (or back): every field is new
            (false, true) => {
                entry.base = Some(v);
                entry.over.clear();
                entry.gone = false;
            }
            (true, false) => {
                entry.over.insert(EXISTS.into(), v);
                entry.gone = true;
            }
            _ => {
                for k in changed {
                    entry.over.insert(k, v.clone());
                }
            }
        }
        entry.fp = fp;
        self.index.insert(gid, (kind, id));
        self.mark(kind, id);
    }

    /// Bring the sync data up to the library as it is: what changed without the hook seeing it (an older
    /// LightCraft edited the library, or a crash came between the catalog's save and this one's) is dated
    /// now, every field of it, as nothing tells which fields changed. Returns how many objects that was.
    pub fn scan(&mut self, cat: &Catalog, now_ms: u64) -> usize {
        let mut seen: Vec<(Kind, u64, Option<u64>)> = Vec::new();
        for p in cat.photos().filter(|p| fields::synced_photo(p)) {
            let fp = fields::fingerprint(&fields::photo_fields(p));
            if self.photos.get(&p.id.0).is_none_or(|e| e.gone || e.fp != fp) {
                seen.push((Kind::Photo, p.id.0, Some(fp)));
            }
        }
        for a in cat.albums().filter(|a| fields::synced_album(a)) {
            let fp = fields::fingerprint(&fields::album_fields(a));
            if self.albums.get(&a.id.0).is_none_or(|e| e.gone || e.fp != fp) {
                seen.push((Kind::Album, a.id.0, Some(fp)));
            }
        }
        for (id, e) in &self.photos {
            if !e.gone && cat.photo(PhotoId(*id)).is_none_or(|p| !fields::synced_photo(p)) {
                seen.push((Kind::Photo, *id, None));
            }
        }
        for (id, e) in &self.albums {
            if !e.gone && cat.album(AlbumId(*id)).is_none_or(|a| !fields::synced_album(a)) {
                seen.push((Kind::Album, *id, None));
            }
        }
        if seen.is_empty() {
            return 0;
        }
        let v = self.tick(now_ms);
        let n = seen.len();
        for (kind, id, fp) in seen {
            let gid = self.entries(kind).get(&id).map_or_else(|| gid(&self.replica, kind, id), |e| e.gid.clone());
            let entry = self.entries_mut(kind).entry(id).or_insert_with(|| Entry {
                gid: gid.clone(),
                base: None,
                over: BTreeMap::new(),
                gone: false,
                fp: 0,
                shared: false,
                scoped: false,
                far: BTreeMap::new(),
            });
            match fp {
                Some(fp) => {
                    entry.base = Some(v.clone());
                    entry.over.clear();
                    entry.gone = false;
                    entry.fp = fp;
                }
                None => {
                    entry.over.insert(EXISTS.into(), v.clone());
                    entry.gone = true;
                    entry.fp = 0;
                }
            }
            self.index.insert(gid, (kind, id));
            self.mark(kind, id);
        }
        self.rescope(cat, now_ms, &BTreeSet::new());
        n
    }

    /// Set the fingerprints of `photos` and `albums` to what they are now (after changes from elsewhere
    /// were applied to them).
    pub fn settle(&mut self, cat: &Catalog, photos: &[PhotoId], albums: &[AlbumId]) {
        for id in photos {
            let fp = photo_now(cat, *id).as_ref().map_or(0, fields::fingerprint);
            if let Some(e) = self.photos.get_mut(&id.0) {
                e.fp = fp;
            }
        }
        for id in albums {
            let fp = album_now(cat, *id).as_ref().map_or(0, fields::fingerprint);
            if let Some(e) = self.albums.get_mut(&id.0) {
                e.fp = fp;
            }
        }
    }

    /// The global id of photo `id` here, if sync knows it.
    pub fn photo_gid(&self, id: PhotoId) -> Option<&str> {
        self.photos.get(&id.0).map(|e| e.gid.as_str())
    }

    /// The photo or album here a global id stands for.
    pub fn local(&self, gid: &str) -> Option<(Kind, u64)> {
        self.index.get(gid).copied()
    }
}

/// One line of `sync.log`: an entry as it is now, and the clock.
#[derive(Serialize, Deserialize)]
struct LogLine {
    k: Kind,
    i: u64,
    e: Entry,
    c: Hlc,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Photo, Source};

    fn library(n: u64) -> Catalog {
        let mut c = Catalog::new();
        for i in 1..=n {
            let p = Photo::new(PhotoId(i), Source::Demo { scene: 0 }, &format!("p{i}.jpg"), "JPEG", 10, 10, "2026-10-01T00:00:00");
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        c
    }

    fn edit(s: &mut SyncState, c: &mut Catalog, op: Op, now: u64) {
        let b = s.before(c, &op);
        c.apply(op).unwrap();
        if let Some(b) = b {
            s.after(c, b, now);
        }
    }

    #[test]
    fn an_edit_dates_only_the_fields_it_changed() {
        let mut c = library(2);
        let mut s = SyncState::start(&c, "d", "/lib", 1_000);
        edit(&mut s, &mut c, Op::SetRating { id: PhotoId(1), rating: 4 }, 2_000);
        let e = &s.photos[&1];
        assert_eq!(e.over.keys().collect::<Vec<_>>(), ["rating"]);
        assert!(s.version_of(e, "rating") > s.version_of(e, "flag"), "the rating is newer than the rest");
        assert!(s.photos[&2].over.is_empty(), "the other photo is untouched");
    }

    #[test]
    fn undoing_is_an_edit_too() {
        let mut c = library(1);
        let mut s = SyncState::start(&c, "d", "/lib", 1_000);
        edit(&mut s, &mut c, Op::SetRating { id: PhotoId(1), rating: 4 }, 2_000);
        let first = s.version_of(&s.photos[&1], "rating");
        // the inverse op, as undo applies it
        edit(&mut s, &mut c, Op::SetRating { id: PhotoId(1), rating: 0 }, 2_000);
        assert!(s.version_of(&s.photos[&1], "rating") > first);
    }

    #[test]
    fn changes_the_hook_missed_are_caught_up() {
        let mut c = library(3);
        let mut s = SyncState::start(&c, "d", "/lib", 1_000);
        c.apply(Op::SetRating { id: PhotoId(2), rating: 5 }).unwrap(); // no hook
        c.apply(Op::RemovePhoto { id: PhotoId(3) }).unwrap();
        assert_eq!(s.scan(&c, 5_000), 2);
        assert!(s.photos[&2].base.as_ref().is_some_and(|b| *b > s.genesis), "dated after the start");
        assert!(s.photos[&3].gone);
        assert_eq!(s.scan(&c, 6_000), 0, "nothing left to catch up");
    }

    #[test]
    fn the_log_brings_back_what_the_snapshot_missed() {
        let mut c = library(2);
        let mut s = SyncState::start(&c, "d", "/lib", 1_000);
        let snap = s.save();
        edit(&mut s, &mut c, Op::SetRating { id: PhotoId(1), rating: 3 }, 2_000);
        let log = s.take_log();
        let torn = format!("{log}{{\"k\":\"p\",\"i\":2,");
        let back = SyncState::load(&snap, Some(&torn)).unwrap();
        assert_eq!(back.photos, s.photos);
        assert_eq!(back.clock, s.clock);
    }

    #[test]
    fn a_copy_elsewhere_takes_a_new_origin() {
        let c = library(1);
        let mut s = SyncState::start(&c, "d", "/lib", 1_000);
        let before = s.replica.clone();
        assert!(!s.rebind("d", "/lib", 2_000));
        assert!(s.rebind("other", "/lib", 2_000));
        assert_ne!(s.replica, before);
    }
}
