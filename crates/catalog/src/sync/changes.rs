//! Changes files: what one library sends another.
//!
//! A changes file is JSON lines: the line `LCCHANGES 1`, a [`Header`], one line per photo or album, and an
//! end line with their count and CRC-32. Each object line carries the object's global id, the versions of its
//! fields and the object itself (`null` once it was removed), its ids written as global ids. A file holds
//! every object with a change the library it is written for may not have seen ([`SyncState::export_base`]):
//! everything, unless it is written for a library whose changes were read here. Reading it twice, or reading
//! an older one, changes nothing more.
//!
//! Reading one ([`Merger`]) merges object by object, field by field: the newer version of each field wins,
//! wherever it was made (see [`super::state`]). A photo whose develop settings give way keeps the ones it
//! had in its History. A photo removed elsewhere leaves this library, never the disk.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, BufRead, Read, Write};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::fields::{self, DEVELOP, EXISTS, Fields, IN_ALBUM, KEYWORD, META};
use super::hlc::Hlc;
use super::scope::SHARED;
use super::state::{Entry, FORMAT, Kind, Peer, SyncState, Version, origin_of};
use crate::{Album, AlbumId, Catalog, ColorLabel, Filter, Flag, HistoryStep, Meta, Op, Photo, PhotoId};

/// The first line of a changes file.
pub const MAGIC: &str = "LCCHANGES 1";
/// The longest line read (a photo with many detailed masks is a few megabytes).
pub const MAX_LINE: usize = 64 << 20;
/// The most objects one file may hold.
pub const MAX_OBJECTS: u64 = 10_000_000;

/// Per origin, the newest change seen.
pub type Vv = BTreeMap<String, Hlc>;

/// What a changes file says of itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub format: u32,
    /// The library that wrote it (its replica).
    pub replica: String,
    /// The name it gives itself, for History steps and messages.
    pub name: String,
    /// What it had seen.
    pub vv: Vv,
    /// What it took the reader to have seen: nothing older is in the file.
    pub base: Vv,
    /// It holds only what is shared ([`super::scope`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scoped: bool,
    /// The library that wrote it may have seen changes it doesn't hold: `vv` says more than it holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Serialize, Deserialize)]
struct Trailer {
    end: u64,
    crc: u32,
}

#[derive(Serialize, Deserialize)]
struct Line {
    k: Kind,
    g: String,
    b: Version,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    o: BTreeMap<String, Version>,
    /// The object; `None`: removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r: Option<Value>,
    /// Only to say the album is no longer shared: a library that never had it doesn't take it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    n: bool,
}

/// What writing a changes file did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    pub photos: u64,
    pub albums: u64,
    /// Removals among them.
    pub removed: u64,
    /// Every change since the start, not only what the library it was written for had not seen.
    pub full: bool,
    /// What can't travel yet, and why (smart albums whose rules test other albums).
    pub left_out: Vec<String>,
}

/// What reading a changes file did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub from: String,
    pub objects: u64,
    pub created: u64,
    pub updated: u64,
    pub removed: u64,
    pub unchanged: u64,
    /// Photos whose develop settings gave way to newer ones: the ones they had are in their History.
    pub kept_in_history: u64,
    /// Objects left as they were, and why (at most [`MAX_REASONS`] reasons are listed).
    pub skipped: u64,
    pub reasons: Vec<String>,
    /// Objects whose changes could not be applied: reading the file again later retries them.
    pub failed: u64,
    /// Objects changed on a computer whose clock was ahead of this one's.
    pub ahead: u64,
    /// This library was found to be behind the changes the other one had seen from it (restored from a
    /// backup): its changes from now on take a new origin.
    pub restored: bool,
    /// Every object went in: the next file from that library holds only what is newer.
    pub complete: bool,
    /// The file was written for a library that had seen changes this one hasn't (it was written for
    /// another library): what it left out is still to come, in a file written for this library.
    pub behind: bool,
}

/// The most skip and failure reasons an [`ImportSummary`] lists.
pub const MAX_REASONS: usize = 20;

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Depth of album `id` among folders (bounded, in case a damaged library has a loop).
pub(super) fn depth(cat: &Catalog, id: AlbumId) -> usize {
    let mut d = 0;
    let mut at = cat.album(id).and_then(|a| a.parent);
    while let Some(p) = at {
        d += 1;
        if d > 256 {
            break;
        }
        at = cat.album(p).and_then(|a| a.parent);
    }
    d
}

impl SyncState {
    /// What to write a changes file against: for a library whose changes were read here (`to`, its
    /// replica), what it had seen then, so the file holds only what it may lack; for any other reader,
    /// nothing, so the file holds every change. (A file written for one library and read by another one
    /// leaves out what the first had seen: the reader says so, [`ImportSummary::behind`].)
    ///
    /// `shared_only`: for a file of what is shared only ([`super::scope`]). A file of every change for a
    /// library that may have seen changes it doesn't hold ([`Peer::partial`]) holds every change.
    pub fn export_base(&self, to: Option<&str>, shared_only: bool) -> Vv {
        to.and_then(|r| self.peers.get(r)).filter(|p| shared_only || !p.partial).map(|p| p.vv.clone()).unwrap_or_default()
    }

    fn wanted(&self, e: &Entry, base: &Vv) -> bool {
        let newer = |v: &Version| base.get(&*v.by).is_none_or(|h| v.at > *h);
        newer(&self.base_of(e)) || e.over.values().any(newer)
    }

    fn gid(&self, kind: Kind, id: u64) -> Option<String> {
        self.entries(kind).get(&id).map(|e| e.gid.clone())
    }

    fn wire_over(&self, e: &Entry) -> BTreeMap<String, Version> {
        let mut o: BTreeMap<String, Version> = e
            .over
            .iter()
            .filter_map(|(k, v)| match k.strip_prefix(IN_ALBUM) {
                Some(n) => n.parse::<u64>().ok().and_then(|n| self.gid(Kind::Photo, n)).map(|g| (format!("{IN_ALBUM}{g}"), v.clone())),
                None => Some((k.clone(), v.clone())),
            })
            .collect();
        for (g, v) in &e.far {
            let at = o.entry(format!("{IN_ALBUM}{g}")).or_insert_with(|| v.clone());
            *at = at.clone().max(v.clone());
        }
        o
    }

    fn photo_record(&self, p: &Photo) -> Value {
        let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
        if let Value::Object(m) = &mut v {
            for k in ["id", "history", "history_cursor", "versions", "analysis", "local", "local_baseline", "copy_of"] {
                m.remove(k);
            }
            if let Some(g) = p.copy_of.and_then(|master| self.gid(Kind::Photo, master.0)) {
                m.insert("copy_of".into(), Value::String(g));
            }
        }
        v
    }

    fn album_record(&self, a: &Album) -> Value {
        let mut v = serde_json::to_value(a).unwrap_or(Value::Null);
        if let Value::Object(m) = &mut v {
            for k in ["id", "quick", "parent", "cover", "photos"] {
                m.remove(k);
            }
            if self.albums.get(&a.id.0).is_some_and(|e| e.shared) {
                m.insert(SHARED.into(), Value::Bool(true));
            }
            if let Some(g) = a.parent.and_then(|p| self.gid(Kind::Album, p.0)) {
                m.insert("parent".into(), Value::String(g));
            }
            if let Some(g) = a.cover.and_then(|p| self.gid(Kind::Photo, p.0)) {
                m.insert("cover".into(), Value::String(g));
            }
            let photos: Vec<Value> = a.photos.iter().filter_map(|p| self.gid(Kind::Photo, p.0)).map(Value::String).collect();
            m.insert("photos".into(), Value::Array(photos));
        }
        v
    }

    /// Write a changes file for a library that has seen `base` (see [`Self::export_base`]), naming this one
    /// `name`. `shared_only`: only what is shared ([`super::scope`]); removals still travel, as bare ids.
    pub fn write_changes(&self, cat: &Catalog, base: &Vv, name: &str, shared_only: bool, w: &mut dyn Write) -> io::Result<ExportSummary> {
        let mut sum = ExportSummary { full: base.is_empty(), ..Default::default() };
        let header = Header {
            format: FORMAT,
            replica: self.replica.clone(),
            name: name.into(),
            vv: self.vv.clone(),
            base: base.clone(),
            scoped: shared_only,
            partial: self.partial,
        };
        let scope = shared_only.then(|| self.scope(cat));
        // what goes in: what the reader may lack (with a scope, of what is shared; removals go as bare ids)
        let photo_goes = |id: u64, e: &Entry| self.wanted(e, base) && (e.gone || scope.as_ref().is_none_or(|sc| sc.photos.contains(&id)));
        let head = serde_json::to_string(&header).map_err(other)?;
        writeln!(w, "{MAGIC}")?;
        writeln!(w, "{head}")?;
        let mut crc = crc32fast::Hasher::new();
        crc.update(head.as_bytes());
        crc.update(b"\n");
        let mut n = 0u64;
        let mut put = |line: &Line, w: &mut dyn Write| -> io::Result<()> {
            let text = serde_json::to_string(line).map_err(other)?;
            crc.update(text.as_bytes());
            crc.update(b"\n");
            w.write_all(text.as_bytes())?;
            w.write_all(b"\n")?;
            n += 1;
            Ok(())
        };
        // photos, the ones virtual copies are made from first
        for copies in [false, true] {
            for (id, e) in self.photos.iter().filter(|(id, e)| photo_goes(**id, e)) {
                let photo = cat.photo(PhotoId(*id)).filter(|p| fields::synced_photo(p) && !e.gone);
                if photo.is_some_and(|p| p.copy_of.is_some()) != copies {
                    continue;
                }
                let r = match photo {
                    Some(p) => Some(self.photo_record(p)),
                    None if e.gone => None,
                    // (not here, though not removed: the next scan dates its removal)
                    None => continue,
                };
                sum.photos += 1;
                sum.removed += u64::from(r.is_none());
                put(&Line { k: Kind::Photo, g: e.gid.clone(), b: self.base_of(e), o: self.wire_over(e), r, n: false }, w)?;
            }
        }
        // albums: folders before what they hold; removed ones last, innermost first
        let mut alive: Vec<(usize, u64)> = Vec::new();
        let mut gone: Vec<(usize, u64)> = Vec::new();
        let mut notices = BTreeSet::new();
        let albums: BTreeSet<u64> = match &scope {
            None => self.albums.iter().filter(|(_, e)| self.wanted(e, base)).map(|(id, _)| *id).collect(),
            Some(sc) => {
                let mut go: BTreeSet<u64> = self
                    .albums
                    .iter()
                    .filter(|(id, e)| {
                        if e.gone || sc.albums.contains(id) {
                            self.wanted(e, base)
                        } else {
                            // no longer shared: the others hear of it once
                            !e.shared && e.over.get(SHARED).is_some_and(|v| base.get(&*v.by).is_none_or(|h| v.at > *h))
                        }
                    })
                    .map(|(id, _)| *id)
                    .collect();
                notices = go.iter().copied().filter(|id| !sc.albums.contains(id)).collect();
                // the folders that hold a shared album: with it when it goes, and for their own changes
                for &id in &sc.albums {
                    let goes = go.contains(&id);
                    let mut at = cat.album(AlbumId(id)).and_then(|a| a.parent);
                    let mut steps = 0;
                    while let Some(f) = at
                        && steps < 256
                    {
                        if goes || self.albums.get(&f.0).is_some_and(|e| self.wanted(e, base)) {
                            go.insert(f.0);
                            notices.remove(&f.0);
                        }
                        at = cat.album(f).and_then(|a| a.parent);
                        steps += 1;
                    }
                }
                go
            }
        };
        for (id, e) in albums.iter().filter_map(|id| self.albums.get(id).map(|e| (id, e))) {
            match cat.album(AlbumId(*id)).filter(|a| fields::synced_album(a) && !e.gone) {
                Some(a) if a.smart.is_some() && !fields::rules_sync(a) => {
                    sum.left_out.push(format!("smart album “{}”: its rules test other albums", a.name));
                }
                Some(_) => alive.push((depth(cat, AlbumId(*id)), *id)),
                None if e.gone => gone.push((0, *id)),
                None => {}
            }
        }
        alive.sort();
        for (_, id) in alive {
            if let (Some(e), Some(a)) = (self.albums.get(&id), cat.album(AlbumId(id))) {
                sum.albums += 1;
                let line = Line {
                    k: Kind::Album,
                    g: e.gid.clone(),
                    b: self.base_of(e),
                    o: self.wire_over(e),
                    r: Some(self.album_record(a)),
                    n: notices.contains(&id),
                };
                put(&line, w)?;
            }
        }
        for (_, id) in gone.into_iter().rev() {
            if let Some(e) = self.albums.get(&id) {
                sum.albums += 1;
                sum.removed += 1;
                put(&Line { k: Kind::Album, g: e.gid.clone(), b: self.base_of(e), o: self.wire_over(e), r: None, n: false }, w)?;
            }
        }
        for (g, (kind, v)) in self.ghosts.iter().filter(|(_, (_, v))| base.get(&*v.by).is_none_or(|h| v.at > *h)) {
            put(&Line { k: *kind, g: g.clone(), b: v.clone(), o: BTreeMap::new(), r: None, n: false }, w)?;
        }
        for (g, v) in self.unshared.iter().filter(|(_, v)| base.get(&*v.by).is_none_or(|h| v.at > *h)) {
            put(&Line { k: Kind::Album, g: g.clone(), b: v.clone(), o: BTreeMap::new(), r: None, n: true }, w)?;
        }
        writeln!(w, "{}", serde_json::to_string(&Trailer { end: n, crc: crc.finalize() }).map_err(other)?)?;
        Ok(sum)
    }

    /// Start reading the objects of a changes file whose header is `header` (checked whole by
    /// [`check_changes`] first). `now_iso` dates the develop edits it makes. Nothing is changed in `cat`
    /// (new ids are counted on from its own): to see what a file would do, merge it into a copy of the
    /// sync data and leave its ops unapplied.
    pub fn merger<'a>(&'a mut self, cat: &Catalog, header: Header, now_ms: u64, now_iso: &str) -> Merger<'a> {
        let summary = ImportSummary { from: header.name.clone(), ..Default::default() };
        Merger {
            next_photo: cat.next_photo.max(1),
            next_album: cat.next_album.max(1),
            s: self,
            header,
            now_ms,
            now_iso: now_iso.into(),
            by_content: None,
            summary,
            photos: Vec::new(),
            albums: Vec::new(),
        }
    }
}

/// Read one line of at most [`MAX_LINE`] bytes, without its line break. `None` at the end.
fn read_line(r: &mut dyn BufRead, buf: &mut Vec<u8>) -> Result<Option<String>, String> {
    buf.clear();
    let n = (&mut *r).take(MAX_LINE as u64 + 1).read_until(b'\n', buf).map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE {
        return Err("a line is too long for a changes file".into());
    }
    while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        buf.pop();
    }
    String::from_utf8(std::mem::take(buf)).map(Some).map_err(|_| "not text".to_string())
}

/// Read a changes file through and check it whole before anything of it is applied: its first line, its
/// header, that every object line is one, and the count and checksum at its end. A file cut short (copied
/// in part) or changed is refused.
pub fn check_changes(r: &mut dyn BufRead) -> Result<Header, String> {
    let mut buf = Vec::new();
    if read_line(r, &mut buf)?.as_deref() != Some(MAGIC) {
        return Err("not a LightCraft changes file".into());
    }
    let head = read_line(r, &mut buf)?.ok_or("the file ends after its first line")?;
    let header: Header = serde_json::from_str(&head).map_err(|e| format!("damaged header: {e}"))?;
    if header.format > FORMAT {
        return Err(format!("written by a newer LightCraft (changes format {}); update LightCraft on this computer", header.format));
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(head.as_bytes());
    crc.update(b"\n");
    let mut n = 0u64;
    loop {
        let Some(line) = read_line(r, &mut buf)? else {
            return Err("the file ends early: it was copied or written only in part".into());
        };
        if line.starts_with("{\"end\"") {
            let t: Trailer = serde_json::from_str(&line).map_err(|e| format!("damaged end line: {e}"))?;
            if t.end != n || t.crc != crc.finalize() {
                return Err("the file was changed or damaged since it was written".into());
            }
            if read_line(r, &mut buf)?.is_some() {
                return Err("something follows the end of the changes".into());
            }
            return Ok(header);
        }
        serde_json::from_str::<Line>(&line).map_err(|e| format!("damaged object line {}: {e}", n + 1))?;
        crc.update(line.as_bytes());
        crc.update(b"\n");
        n += 1;
        if n > MAX_OBJECTS {
            return Err("too many objects for a changes file".into());
        }
    }
}

/// The objects of a changes file, after [`check_changes`] passed: its header is skipped, its end line left out.
pub fn object_lines(r: &mut dyn BufRead) -> impl Iterator<Item = Result<String, String>> + '_ {
    let mut buf = Vec::new();
    let mut skip = 2;
    std::iter::from_fn(move || {
        loop {
            match read_line(r, &mut buf) {
                Ok(Some(_)) if skip > 0 => skip -= 1,
                Ok(Some(line)) if line.starts_with("{\"end\"") => return None,
                Ok(Some(line)) => return Some(Ok(line)),
                Ok(None) => return None,
                Err(e) => return Some(Err(e)),
            }
        }
    })
}

/// What one object of a changes file does to the sync data once its ops went in ([`Merger::applied`]).
#[derive(Debug, Default)]
pub struct Token {
    set: Option<(Kind, u64, Entry)>,
    /// Albums its ops change on the side (a photo removed leaves the albums that held it).
    albums: Vec<AlbumId>,
    alias: Option<(String, Kind, u64)>,
    ghost: Option<(String, Kind, Version)>,
    /// An album not here, no longer shared since then.
    unshared: Option<(String, Version)>,
    outcome: Outcome,
}

#[derive(Debug, Default, PartialEq)]
enum Outcome {
    #[default]
    Unchanged,
    Created,
    Updated {
        history: bool,
    },
    Removed,
    Skipped(String),
}

/// Reads the objects of one changes file into a library (see [`SyncState::merger`]).
pub struct Merger<'a> {
    s: &'a mut SyncState,
    header: Header,
    now_ms: u64,
    now_iso: String,
    next_photo: u64,
    next_album: u64,
    /// Photos here by content (hash, size), for photos that came to both libraries apart.
    by_content: Option<HashMap<(String, u64), Vec<u64>>>,
    summary: ImportSummary,
    photos: Vec<PhotoId>,
    albums: Vec<AlbumId>,
}

impl Merger<'_> {
    /// The ops that bring one object line into the library (none: nothing to do), and what to record once
    /// they went in. `Err`: the line can't be read, and nothing of it is.
    pub fn object(&mut self, cat: &Catalog, text: &str) -> Result<(Vec<Op>, Token), String> {
        let line: Line = serde_json::from_str(text).map_err(|e| format!("damaged object line: {e}"))?;
        self.summary.objects += 1;
        let mut ahead = false;
        for v in std::iter::once(&line.b).chain(line.o.values()) {
            ahead |= self.s.observe(v.at, self.now_ms);
        }
        self.summary.ahead += u64::from(ahead);
        let r = match line.k {
            Kind::Photo => self.photo(cat, line),
            Kind::Album => self.album(cat, line),
        };
        Ok(r.unwrap_or_else(|why| (Vec::new(), Token { outcome: Outcome::Skipped(why), ..Default::default() })))
    }

    /// The ops of `token`'s object went in: record it.
    pub fn applied(&mut self, token: Token) {
        let Token { set, albums, alias, ghost, unshared, outcome } = token;
        self.albums.extend(albums);
        if let Some((g, v)) = unshared {
            self.s.unshared.insert(g, v);
        }
        if let Some((kind, id, e)) = set {
            if kind == Kind::Album {
                self.s.unshared.remove(&e.gid);
            }
            self.s.index.insert(e.gid.clone(), (kind, id));
            self.s.entries_mut(kind).insert(id, e);
            self.s.mark(kind, id);
            match kind {
                Kind::Photo => self.photos.push(PhotoId(id)),
                Kind::Album => self.albums.push(AlbumId(id)),
            }
        }
        if let Some((gid, kind, id)) = alias {
            self.s.index.insert(gid.clone(), (kind, id));
            self.s.aliases.insert(gid, (kind, id));
        }
        if let Some((gid, kind, v)) = ghost {
            self.s.ghosts.insert(gid, (kind, v));
        }
        let sum = &mut self.summary;
        match outcome {
            Outcome::Unchanged => sum.unchanged += 1,
            Outcome::Created => sum.created += 1,
            Outcome::Updated { history } => {
                sum.updated += 1;
                sum.kept_in_history += u64::from(history);
            }
            Outcome::Removed => sum.removed += 1,
            Outcome::Skipped(why) => {
                sum.skipped += 1;
                if sum.reasons.len() < MAX_REASONS {
                    sum.reasons.push(why);
                }
            }
        }
    }

    /// The ops of `token`'s object were refused: nothing of it is recorded, and the file stays to be read
    /// again.
    pub fn failed(&mut self, _token: Token, why: String) {
        self.summary.failed += 1;
        if self.summary.reasons.len() < MAX_REASONS {
            self.summary.reasons.push(why);
        }
    }

    /// The photos and albums the file changed here so far.
    pub fn touched(&self) -> (&[PhotoId], &[AlbumId]) {
        (&self.photos, &self.albums)
    }

    /// Done reading: when every object went in, this library has seen what the other one had, and the next
    /// file from it need only hold what is newer.
    pub fn finish(self) -> ImportSummary {
        let Merger { s, header, now_ms, now_iso, mut summary, .. } = self;
        summary.complete = summary.failed == 0;
        summary.behind = header.base.iter().any(|(o, h)| s.vv.get(o).copied().unwrap_or_default() < *h);
        let own = header.vv.get(&s.replica).copied().unwrap_or_default();
        if own > s.vv.get(&s.replica).copied().unwrap_or_default() {
            // the other library has seen changes from here that this one doesn't hold
            summary.restored = true;
            s.new_replica(now_ms);
        }
        if summary.complete {
            // what wasn't shared with the other library, and so not with this one, is covered all the same
            s.partial |= header.scoped || header.partial;
            for (o, h) in &header.vv {
                let known = s.vv.get(o).copied().unwrap_or_default();
                let assumed = header.base.get(o).copied().unwrap_or_default();
                if known >= assumed && *h > known && *o != s.replica {
                    s.vv.insert(o.clone(), *h);
                }
            }
        }
        if header.replica != s.replica {
            s.peers.insert(header.replica.clone(), Peer { name: header.name.clone(), vv: header.vv.clone(), last: now_iso, partial: header.partial });
        }
        s.whole = true;
        summary
    }

    fn alloc(&mut self, kind: Kind) -> u64 {
        let n = match kind {
            Kind::Photo => &mut self.next_photo,
            Kind::Album => &mut self.next_album,
        };
        let id = *n;
        *n = n.saturating_add(1);
        id
    }

    /// The photo here a global id stands for, if it is in the library (not removed).
    fn photo_here_id(&self, gid: &str) -> Option<PhotoId> {
        match self.s.local(gid) {
            Some((Kind::Photo, p)) if self.s.photos.get(&p).is_some_and(|e| !e.gone) => Some(PhotoId(p)),
            _ => None,
        }
    }

    /// The origins of the global ids of object `id` here.
    fn origins(&self, kind: Kind, id: u64) -> BTreeSet<&str> {
        let own = self.s.entries(kind).get(&id).map(|e| origin_of(&e.gid));
        let aliases = self.s.aliases.iter().filter(|(_, at)| **at == (kind, id)).map(|(g, _)| origin_of(g));
        own.into_iter().chain(aliases).collect()
    }

    /// The version of the object's being there (or not) in a line.
    fn presence(line: &Line) -> Version {
        line.o.get(EXISTS).unwrap_or(&line.b).clone()
    }

    fn ghost_wins(&self, line: &Line) -> bool {
        self.s.ghosts.get(&line.g).is_some_and(|(_, v)| *v >= Self::presence(line))
    }

    /// A removal heard of for an object that never came here: remember it.
    fn ghost(&self, line: &Line) -> Token {
        let v = Self::presence(line);
        let newer = self.s.ghosts.get(&line.g).is_none_or(|(_, g)| v > *g);
        Token { ghost: newer.then(|| (line.g.clone(), line.k, v)), ..Default::default() }
    }

    /// Merge the versions of one object: the newer of each field's, and which fields take the other
    /// library's value (`None`: the value is left out there, as a default is). Fields in `hold` are left as
    /// they are here (what can't be read in this library).
    fn merge(
        &self,
        e: &Entry,
        here: &Fields,
        there: &Fields,
        line: &Line,
        over: &BTreeMap<String, Version>,
        hold: &BTreeSet<String>,
    ) -> (BTreeMap<String, Option<Value>>, Entry) {
        let lb = self.s.base_of(e);
        let lv = |k: &str| e.over.get(k).unwrap_or(&lb).clone();
        let rv = |k: &str| over.get(k).unwrap_or(&line.b).clone();
        let mut win = BTreeMap::new();
        let keys: BTreeSet<&String> = here.keys().chain(there.keys()).chain(e.over.keys()).chain(over.keys()).collect();
        for k in &keys {
            if k.as_str() != EXISTS && !hold.contains(*k) && rv(k) > lv(k) && fields::value_of(here, k) != fields::value_of(there, k) {
                win.insert((*k).clone(), there.get(*k).cloned());
            }
        }
        let base = lb.clone().max(line.b.clone());
        let mut kept = BTreeMap::new();
        for k in keys {
            let v = if hold.contains(k) { lv(k) } else { lv(k).max(rv(k)) };
            if v != base {
                kept.insert(k.clone(), v);
            }
        }
        let base = (base != self.s.genesis || e.base.is_some()).then_some(base);
        (win, Entry { gid: e.gid.clone(), base, over: kept, gone: false, fp: e.fp, shared: e.shared, scoped: e.scoped, far: e.far.clone() })
    }

    // ---- photos

    fn photo_here(&self, r: &Value, id: u64, strict: bool) -> Result<Photo, String> {
        let mut r = r.clone();
        let m = r.as_object_mut().ok_or("not a photo")?;
        m.insert("id".into(), Value::from(id));
        if let Some(g) = m.remove("copy_of") {
            match g.as_str().and_then(|g| self.s.local(g)) {
                Some((Kind::Photo, master)) => {
                    m.insert("copy_of".into(), Value::from(master));
                }
                _ if strict => return Err("a virtual copy of a photo this library doesn't have".into()),
                _ => {}
            }
        }
        serde_json::from_value(r).map_err(|e| format!("not a photo: {e}"))
    }

    /// The photo here a line stands for: by its global id, or a photo with the same file that no id from the
    /// same origin names yet (both libraries added the same photo apart).
    fn find_photo(&mut self, cat: &Catalog, line: &Line) -> (Option<u64>, bool) {
        if let Some((Kind::Photo, id)) = self.s.local(&line.g) {
            return (Some(id), false);
        }
        let Some(r) = &line.r else { return (None, false) };
        let (Some(hash), Some(size)) = (r.get("content_hash").and_then(Value::as_str), r.get("file_size").and_then(Value::as_u64)) else {
            return (None, false);
        };
        if size == 0 || r.get("copy_of").is_some() {
            return (None, false);
        }
        let index = self.by_content.get_or_insert_with(|| {
            let mut m: HashMap<(String, u64), Vec<u64>> = HashMap::new();
            for p in cat.photos().filter(|p| fields::synced_photo(p) && p.copy_of.is_none()) {
                if let Some(h) = &p.content_hash {
                    m.entry((h.clone(), p.file_size)).or_default().push(p.id.0);
                }
            }
            m
        });
        let candidates = index.get(&(hash.to_string(), size)).cloned().unwrap_or_default();
        let origin = origin_of(&line.g);
        let found =
            candidates.into_iter().find(|id| !self.origins(Kind::Photo, *id).contains(origin) && self.s.photos.get(id).is_some_and(|e| !e.gone));
        (found, found.is_some())
    }

    fn photo(&mut self, cat: &Catalog, line: Line) -> Result<(Vec<Op>, Token), String> {
        let (here, matched) = self.find_photo(cat, &line);
        let alias = matched.then(|| here.map(|id| (line.g.clone(), Kind::Photo, id))).flatten();
        let Some(id) = here else {
            if line.r.is_none() {
                return Ok((Vec::new(), self.ghost(&line)));
            }
            if self.ghost_wins(&line) {
                return Ok((Vec::new(), Token::default()));
            }
            let id = self.alloc(Kind::Photo);
            return self.create_photo(&line, id);
        };
        let e = self.s.photos.get(&id).cloned().ok_or("a photo sync knows nothing of")?;
        let mut token = Token { alias, ..Default::default() };
        let presence = Self::presence(&line);
        let local = cat.photo(PhotoId(id)).filter(|p| fields::synced_photo(p) && !e.gone);
        match (&line.r, local) {
            (None, None) => {
                let mut e = e;
                if presence > self.s.version_of(&e, EXISTS) {
                    e.over.insert(EXISTS.into(), presence);
                    token.set = Some((Kind::Photo, id, e));
                }
                Ok((Vec::new(), token))
            }
            (None, Some(_)) => {
                if presence <= self.s.version_of(&e, EXISTS) {
                    return Ok((Vec::new(), token));
                }
                let mut e = e;
                e.over.insert(EXISTS.into(), presence);
                e.gone = true;
                e.fp = 0;
                token.set = Some((Kind::Photo, id, e));
                token.albums = cat.albums_of(PhotoId(id));
                token.outcome = Outcome::Removed;
                Ok((vec![cat.delete_photos_permanently_ops(&[PhotoId(id)])], token))
            }
            (Some(_), None) => {
                // removed here (or a Local record): back only when it is newer there
                if presence <= self.s.version_of(&e, EXISTS) || cat.photo(PhotoId(id)).is_some() {
                    return Ok((Vec::new(), token));
                }
                let (ops, mut t) = self.create_photo(&line, id)?;
                t.alias = token.alias;
                Ok((ops, t))
            }
            (Some(r), Some(local)) => {
                let there = self.photo_here(r, id, false)?;
                let over = line.o.clone();
                let (win, entry) = self.merge(&e, &fields::photo_fields(local), &fields::photo_fields(&there), &line, &over, &BTreeSet::new());
                let changed = entry != e;
                token.outcome = if win.is_empty() { Outcome::Unchanged } else { Outcome::Updated { history: false } };
                let ops = self.photo_ops(local, &win)?;
                if let Outcome::Updated { history } = &mut token.outcome {
                    // (an unedited photo has nothing of its own to keep)
                    *history = local.is_edited() && win.keys().any(|k| k.starts_with("dev/"));
                }
                if changed || !ops.is_empty() {
                    token.set = Some((Kind::Photo, id, entry));
                }
                Ok((if ops.is_empty() { ops } else { vec![Op::Batch { ops }] }, token))
            }
        }
    }

    fn create_photo(&mut self, line: &Line, id: u64) -> Result<(Vec<Op>, Token), String> {
        let r = line.r.as_ref().ok_or("nothing to add")?;
        let photo = self.photo_here(r, id, true)?;
        let e = Entry {
            gid: line.g.clone(),
            base: Some(line.b.clone()),
            over: line.o.clone(),
            gone: false,
            fp: 0,
            shared: false,
            scoped: false,
            far: BTreeMap::new(),
        };
        Ok((
            vec![Op::AddPhoto { photo: Box::new(photo) }],
            Token { set: Some((Kind::Photo, id, e)), outcome: Outcome::Created, ..Default::default() },
        ))
    }

    /// The ops that give photo `p` the values of `win`.
    fn photo_ops(&self, p: &Photo, win: &BTreeMap<String, Option<Value>>) -> Result<Vec<Op>, String> {
        let id = p.id;
        let bad = |k: &str| format!("photo {}: an unreadable {k}", p.file_name);
        let mut ops = Vec::new();
        let mut meta = false;
        let mut develop = false;
        for (k, v) in win {
            let v = v.clone().unwrap_or(Value::Null);
            match k.as_str() {
                "rating" => {
                    let rating = v.as_u64().filter(|r| *r <= 5).ok_or_else(|| bad(k))? as u8;
                    ops.push(Op::SetRating { id, rating });
                }
                "flag" => ops.push(Op::SetFlag { id, flag: serde_json::from_value::<Flag>(v).map_err(|_| bad(k))? }),
                "label" => ops.push(Op::SetLabel { id, label: serde_json::from_value::<Option<ColorLabel>>(v).map_err(|_| bad(k))? }),
                "deleted" => ops.push(Op::SetDeleted { id, deleted: v.as_bool().ok_or_else(|| bad(k))? }),
                "captured" => ops.push(Op::SetCaptured { id, captured: serde_json::from_value(v).map_err(|_| bad(k))? }),
                _ if k.starts_with(META) || k.starts_with(KEYWORD) => meta = true,
                _ if k.starts_with("dev/") => develop = true,
                _ => {}
            }
        }
        if meta {
            let mut m = serde_json::to_value(&p.meta).map_err(|e| e.to_string())?;
            let obj = m.as_object_mut().ok_or("metadata is not an object")?;
            let mut keywords: Vec<String> = p.meta.keywords.clone();
            for (k, v) in win {
                if let Some(name) = k.strip_prefix(META) {
                    match v {
                        Some(v) => obj.insert(name.to_string(), v.clone()),
                        None => obj.remove(name),
                    };
                } else if let Some(word) = k.strip_prefix(KEYWORD) {
                    let on = v.as_ref().and_then(Value::as_bool).unwrap_or(false);
                    keywords.retain(|w| w != word);
                    if on {
                        keywords.push(word.to_string());
                    }
                }
            }
            obj.insert("keywords".into(), serde_json::to_value(&keywords).map_err(|e| e.to_string())?);
            let meta: Meta = serde_json::from_value(m).map_err(|_| bad("metadata"))?;
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        if develop {
            let mut d = serde_json::to_value(&*p.develop).map_err(|e| e.to_string())?;
            for (k, v) in win.iter().filter(|(k, _)| k.starts_with("dev/")) {
                fields::set_pointer(&mut d, &k[DEVELOP.len()..], v.clone())?;
            }
            let settings: lightcraft_develop::DevelopSettings = serde_json::from_value(d).map_err(|_| bad("develop setting"))?;
            let settings = Arc::new(settings);
            let label = format!("Changes from {}", self.header.name);
            // the settings giving way stay in the History, a step back
            if p.history.last().is_none_or(|s| *s.settings != *p.develop) {
                ops.push(Op::PushHistory { id, step: HistoryStep { label: format!("Before {label}"), settings: p.develop.clone() } });
            }
            ops.push(Op::SetDevelop { id, settings: settings.clone(), label: label.clone(), edited: Some(self.now_iso.clone()) });
            ops.push(Op::PushHistory { id, step: HistoryStep { label, settings } });
        }
        Ok(ops)
    }

    // ---- albums

    /// An album line's album in this library's ids, and the fields that can't be read here (an album or
    /// photo it names that isn't here).
    fn album_here(&self, r: &Value, id: u64) -> Result<(Album, BTreeSet<String>), String> {
        let mut r = r.clone();
        let m = r.as_object_mut().ok_or("not an album")?;
        let mut hold = BTreeSet::new();
        m.insert("id".into(), Value::from(id));
        let parent = m.remove("parent");
        let cover = m.remove("cover");
        let photos = m.remove("photos");
        m.remove(SHARED);
        let mut a: Album = serde_json::from_value(r).map_err(|e| format!("not an album: {e}"))?;
        a.quick = false;
        a.parent = match parent.as_ref().and_then(Value::as_str) {
            Some(g) => match self.s.local(g) {
                Some((Kind::Album, p)) => Some(AlbumId(p)),
                _ => {
                    hold.insert("parent".to_string());
                    None
                }
            },
            None => None,
        };
        a.cover = match cover.as_ref().and_then(Value::as_str) {
            Some(g) => match self.photo_here_id(g) {
                Some(p) => Some(p),
                None => {
                    hold.insert("cover".to_string());
                    None
                }
            },
            None => None,
        };
        a.photos =
            photos.as_ref().and_then(Value::as_array).into_iter().flatten().filter_map(|g| g.as_str().and_then(|g| self.photo_here_id(g))).collect();
        if a.smart.as_deref().is_some_and(|f: &Filter| !f.albums_tested().is_empty()) {
            return Err(format!("smart album “{}”: its rules test other albums", a.name));
        }
        Ok((a, hold))
    }

    /// A line's field versions in this library's ids (photos it doesn't have are left out).
    fn local_over(&self, line: &Line) -> BTreeMap<String, Version> {
        line.o
            .iter()
            .filter_map(|(k, v)| match k.strip_prefix(IN_ALBUM) {
                Some(g) => self.photo_here_id(g).map(|p| (format!("{IN_ALBUM}{}", p.0), v.clone())),
                None => Some((k.clone(), v.clone())),
            })
            .collect()
    }

    fn find_album(&self, cat: &Catalog, line: &Line) -> (Option<u64>, bool) {
        if let Some((Kind::Album, id)) = self.s.local(&line.g) {
            return (Some(id), false);
        }
        let Some(r) = &line.r else { return (None, false) };
        let Ok((there, hold)) = self.album_here(r, 0) else { return (None, false) };
        if hold.contains("parent") {
            return (None, false);
        }
        let origin = origin_of(&line.g);
        let found = cat
            .albums()
            .filter(|a| fields::synced_album(a) && self.s.albums.get(&a.id.0).is_some_and(|e| !e.gone))
            .find(|a| {
                a.name == there.name
                    && a.folder == there.folder
                    && a.smart.is_some() == there.smart.is_some()
                    && a.parent == there.parent
                    && !self.origins(Kind::Album, a.id.0).contains(origin)
            })
            .map(|a| a.id.0);
        (found, found.is_some())
    }

    fn album(&mut self, cat: &Catalog, line: Line) -> Result<(Vec<Op>, Token), String> {
        let (here, matched) = self.find_album(cat, &line);
        let alias = matched.then(|| here.map(|id| (line.g.clone(), Kind::Album, id))).flatten();
        let Some(id) = here else {
            if line.n {
                let v = line.o.get(SHARED).unwrap_or(&line.b).clone();
                let newer = self.s.unshared.get(&line.g).is_none_or(|was| v > *was);
                return Ok((Vec::new(), Token { unshared: newer.then(|| (line.g.clone(), v)), ..Default::default() }));
            }
            if line.r.is_none() {
                return Ok((Vec::new(), self.ghost(&line)));
            }
            if self.ghost_wins(&line) {
                return Ok((Vec::new(), Token::default()));
            }
            let id = self.alloc(Kind::Album);
            return self.create_album(&line, id);
        };
        let e = self.s.albums.get(&id).cloned().ok_or("an album sync knows nothing of")?;
        let mut token = Token { alias, ..Default::default() };
        let presence = Self::presence(&line);
        let local = cat.album(AlbumId(id)).filter(|a| fields::synced_album(a) && !e.gone);
        match (&line.r, local) {
            // only that it is no longer shared (passed on by a library that never had it)
            (None, Some(_)) if line.n => {
                let v = line.o.get(SHARED).unwrap_or(&line.b).clone();
                if e.shared && v > self.s.version_of(&e, SHARED) {
                    let mut e = e;
                    e.shared = false;
                    e.over.insert(SHARED.into(), v);
                    token.set = Some((Kind::Album, id, e));
                }
                Ok((Vec::new(), token))
            }
            (None, None) => Ok((Vec::new(), token)),
            (None, Some(a)) => {
                if presence <= self.s.version_of(&e, EXISTS) {
                    return Ok((Vec::new(), token));
                }
                if cat.albums().any(|c| c.parent == Some(a.id)) {
                    token.outcome = Outcome::Skipped(format!("folder “{}” was removed there, but holds albums here", a.name));
                    return Ok((Vec::new(), token));
                }
                let mut e = e;
                e.over.insert(EXISTS.into(), presence);
                e.gone = true;
                e.fp = 0;
                token.set = Some((Kind::Album, id, e));
                token.outcome = Outcome::Removed;
                Ok((vec![Op::RemoveAlbum { id: a.id }], token))
            }
            (Some(_), None) => {
                if presence <= self.s.version_of(&e, EXISTS) || cat.album(AlbumId(id)).is_some() {
                    return Ok((Vec::new(), token));
                }
                let (ops, mut t) = self.create_album(&line, id)?;
                t.alias = token.alias;
                Ok((ops, t))
            }
            (Some(r), Some(local)) => {
                let (there, hold) = self.album_here(r, id)?;
                let over = self.local_over(&line);
                let was = e.clone();
                let e = self.with_far(e, &line, r);
                let (mut here_f, mut there_f) = (fields::album_fields(local), fields::album_fields(&there));
                here_f.insert(SHARED.into(), Value::Bool(e.shared));
                there_f.insert(SHARED.into(), Value::Bool(record_shared(r)));
                let (mut win, mut entry) = self.merge(&e, &here_f, &there_f, &line, &over, &hold);
                if let Some(v) = win.remove(SHARED) {
                    entry.shared = v.as_ref().and_then(Value::as_bool).unwrap_or(false);
                }
                let changed = entry != was;
                let ops = album_ops(local, &there, &win)?;
                token.outcome = if ops.is_empty() { Outcome::Unchanged } else { Outcome::Updated { history: false } };
                if changed || !ops.is_empty() {
                    token.set = Some((Kind::Album, id, entry));
                }
                Ok((if ops.is_empty() { ops } else { vec![Op::Batch { ops }] }, token))
            }
        }
    }

    /// `e` with the photos not here that album line `line` (its record `r`) says were taken out of it
    /// (see [`Entry::far`]); the ones that are here now move to its field versions.
    fn with_far(&self, mut e: Entry, line: &Line, r: &Value) -> Entry {
        let listed: BTreeSet<&str> = r.get("photos").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        for (k, v) in &line.o {
            if let Some(g) = k.strip_prefix(IN_ALBUM)
                && !listed.contains(g)
                && self.photo_here_id(g).is_none()
            {
                let at = e.far.entry(g.to_string()).or_insert_with(|| v.clone());
                *at = at.clone().max(v.clone());
            }
        }
        let here: Vec<(String, PhotoId)> = e.far.keys().filter_map(|g| self.photo_here_id(g).map(|p| (g.clone(), p))).collect();
        for (g, p) in here {
            if let Some(v) = e.far.remove(&g) {
                let key = format!("{IN_ALBUM}{}", p.0);
                let mine = self.s.version_of(&e, &key);
                e.over.insert(key, mine.max(v));
            }
        }
        e
    }

    fn create_album(&mut self, line: &Line, id: u64) -> Result<(Vec<Op>, Token), String> {
        let r = line.r.as_ref().ok_or("nothing to add")?;
        let (album, _) = self.album_here(r, id)?;
        let mut over = self.local_over(line);
        over.retain(|k, _| !k.starts_with(IN_ALBUM) || album.photos.iter().any(|p| *k == format!("{IN_ALBUM}{}", p.0)));
        let blank = Entry {
            gid: line.g.clone(),
            base: Some(line.b.clone()),
            over,
            gone: false,
            fp: 0,
            shared: record_shared(r),
            scoped: false,
            far: BTreeMap::new(),
        };
        let mut e = self.with_far(blank, line, r);
        if let Some(v) = self.s.unshared.get(&line.g)
            && *v > *line.o.get(SHARED).unwrap_or(&line.b)
        {
            e.shared = false;
            e.over.insert(SHARED.into(), v.clone());
        }
        Ok((vec![Op::AddAlbum { album }], Token { set: Some((Kind::Album, id, e)), outcome: Outcome::Created, ..Default::default() }))
    }
}

/// Whether an album's record says its owner shared it.
fn record_shared(r: &Value) -> bool {
    r.get(SHARED).and_then(Value::as_bool).unwrap_or(false)
}

/// The ops that give album `a` the values of `win` (`there`: the album as the other library has it).
fn album_ops(a: &Album, there: &Album, win: &BTreeMap<String, Option<Value>>) -> Result<Vec<Op>, String> {
    let id = a.id;
    let mut ops = Vec::new();
    if win.contains_key("name") {
        ops.push(Op::RenameAlbum { id, name: there.name.clone() });
    }
    if win.contains_key("parent") {
        ops.push(Op::MoveAlbum { id, parent: there.parent });
    }
    if win.contains_key("order") {
        ops.push(Op::SetAlbumOrder { id, order: there.order });
    }
    if win.contains_key("cover") {
        ops.push(Op::SetAlbumCover { id, cover: there.cover });
    }
    if win.contains_key("rules") {
        let rules = there.smart.clone().ok_or_else(|| format!("album “{}”: no rules to take", a.name))?;
        ops.push(Op::SetAlbumRules { id, rules });
    }
    let members: Vec<(PhotoId, bool)> = win
        .iter()
        .filter_map(|(k, v)| {
            k.strip_prefix(IN_ALBUM).and_then(|n| n.parse::<u64>().ok()).map(|n| (PhotoId(n), v.as_ref().and_then(Value::as_bool).unwrap_or(false)))
        })
        .collect();
    if !members.is_empty() {
        let on = |p: &PhotoId| members.iter().any(|(m, on)| m == p && *on);
        let off = |p: &PhotoId| members.iter().any(|(m, on)| m == p && !*on);
        // what stays keeps its place; what comes in takes the place it has there
        let mut photos: Vec<PhotoId> = a.photos.iter().copied().filter(|p| !off(p)).collect();
        for p in there.photos.iter().chain(members.iter().map(|(m, _)| m)) {
            if on(p) && !photos.contains(p) {
                photos.push(*p);
            }
        }
        ops.push(Op::SetAlbumPhotos { id, photos });
    }
    Ok(ops)
}
