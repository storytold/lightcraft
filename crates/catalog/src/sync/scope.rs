//! Sharing: which albums and photos travel to the computers a library syncs with over the network.
//!
//! Nothing is shared until its owner says so. An album is shared when its owner shares it
//! ([`SyncState::set_shared`]), or when a folder above it is. A photo is shared while a shared album (not
//! a smart album, whose photos are worked out on each computer) holds it, and so is the photo a shared
//! virtual copy is made from. The folders above a shared album travel too, to hold it; the rest of what
//! they hold stays here. An album moved out of a shared folder stays shared, on its own, until its owner
//! says otherwise.
//!
//! Sharing is a field of the album, like its name: it travels, and the newer change wins, so the
//! computers come to the same answer. An album that stops being shared tells the others so, and stays
//! as it is on them; nothing is removed anywhere.
//!
//! What wasn't shared doesn't travel, though its changes are dated like any other: a computer that
//! hears of the dates without the changes would take an object shared later for one it already has.
//! So a library that holds an object dates it when it becomes shared there ([`SyncState::rescope`]),
//! whoever shared it: the object then travels, whole, to every computer that lacks it.

use std::collections::{BTreeMap, BTreeSet};

use super::changes::depth;
use super::fields;
use super::state::{Entry, Kind, SyncState};
use crate::{AlbumId, Catalog, PhotoId};

/// The album field that says whether its owner shared it.
pub const SHARED: &str = "shared";
/// The field dated when an object becomes shared in a library that holds it.
pub const IN_SCOPE: &str = "scope";

/// What is shared.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    pub(super) albums: BTreeSet<u64>,
    pub(super) photos: BTreeSet<u64>,
}

impl Scope {
    /// How many albums are shared (folders above them, which travel only to hold them, aren't counted).
    pub fn albums(&self) -> usize {
        self.albums.len()
    }

    /// How many photos are shared.
    pub fn photos(&self) -> usize {
        self.photos.len()
    }

    pub fn has_album(&self, id: AlbumId) -> bool {
        self.albums.contains(&id.0)
    }

    pub fn has_photo(&self, id: PhotoId) -> bool {
        self.photos.contains(&id.0)
    }
}

impl SyncState {
    /// Share album `id` (and what it holds, and everything under it for a folder), or stop sharing it.
    /// The change is dated now, so it travels. `Ok(false)`: it already was so. `Err`: the album takes no
    /// part in sync (the Quick Collection, or an album sync hasn't seen yet: [`Self::scan`] first).
    pub fn set_shared(&mut self, cat: &Catalog, id: AlbumId, on: bool, now_ms: u64) -> Result<bool, String> {
        match self.albums.get(&id.0) {
            None => return Err("this album doesn't take part in sync".into()),
            Some(e) if e.gone => return Err("this album was removed".into()),
            Some(e) if e.shared == on => return Ok(false),
            Some(_) => {}
        }
        let v = self.tick(now_ms);
        if let Some(e) = self.albums.get_mut(&id.0) {
            e.shared = on;
            e.over.insert(SHARED.into(), v);
        }
        self.mark(Kind::Album, id.0);
        self.rescope(cat, now_ms, &BTreeSet::new());
        Ok(true)
    }

    /// The albums shared, each saying whether its owner shared it itself (`false`: a folder above it is).
    /// Cheap: photos aren't looked at.
    pub fn shared_albums(&self, cat: &Catalog) -> BTreeMap<AlbumId, bool> {
        let mut out = BTreeMap::new();
        for (id, e, parent) in self.albums_outermost_first(cat) {
            let above = parent.is_some_and(|p| out.contains_key(&p));
            if e.shared || above {
                out.insert(AlbumId(id), e.shared);
            }
        }
        out
    }

    /// What is shared.
    pub fn scope(&self, cat: &Catalog) -> Scope {
        let mut s = Scope { albums: self.shared_albums(cat).keys().map(|a| a.0).collect(), photos: BTreeSet::new() };
        for &id in &s.albums {
            let Some(a) = cat.album(AlbumId(id)).filter(|a| a.smart.is_none()) else { continue };
            for p in &a.photos {
                if self.photos.get(&p.0).is_some_and(|e| !e.gone) && cat.photo(*p).is_some_and(|ph| fields::synced_photo(ph)) {
                    s.photos.insert(p.0);
                }
            }
        }
        // a virtual copy needs the photo it is made from
        let masters: Vec<u64> = s
            .photos
            .iter()
            .filter_map(|id| cat.photo(PhotoId(*id)).and_then(|p| p.copy_of))
            .map(|m| m.0)
            .filter(|m| self.photos.get(m).is_some_and(|e| !e.gone))
            .collect();
        s.photos.extend(masters);
        s
    }

    /// Date what became shared here since this was last done, so that it travels whole to the computers
    /// that lack it. `came`: objects whose lines just came in a file of what is shared; they need no date
    /// (the computer they came from passes them on). Returns how many objects were dated.
    pub fn rescope(&mut self, cat: &Catalog, now_ms: u64, came: &BTreeSet<(Kind, u64)>) -> usize {
        let scope = self.scope(cat);
        let mut changed: Vec<(Kind, u64, bool)> = Vec::new();
        for (kind, set) in [(Kind::Photo, &scope.photos), (Kind::Album, &scope.albums)] {
            for (id, e) in self.entries(kind) {
                let now = set.contains(id);
                if now != e.scoped {
                    changed.push((kind, *id, now && !came.contains(&(kind, *id))));
                }
            }
        }
        if changed.is_empty() {
            return 0;
        }
        let dated = changed.iter().filter(|(_, _, date)| *date).count();
        let v = (dated > 0).then(|| self.tick(now_ms));
        for (kind, id, date) in changed {
            if let Some(e) = self.entries_mut(kind).get_mut(&id) {
                e.scoped = !e.scoped;
                if date && let Some(v) = &v {
                    e.over.insert(IN_SCOPE.into(), v.clone());
                }
            }
            self.mark(kind, id);
        }
        dated
    }

    /// Whether folder `at` or one above it is shared.
    pub(super) fn shared_above(&self, cat: &Catalog, mut at: Option<AlbumId>) -> bool {
        let mut steps = 0;
        while let Some(f) = at
            && steps < 256
        {
            if self.albums.get(&f.0).is_some_and(|e| e.shared && !e.gone) {
                return true;
            }
            at = cat.album(f).and_then(|a| a.parent);
            steps += 1;
        }
        false
    }

    /// The albums sync knows that are in the library, folders before what they hold, with their folder.
    fn albums_outermost_first<'a>(&'a self, cat: &'a Catalog) -> Vec<(u64, &'a Entry, Option<AlbumId>)> {
        let mut out: Vec<(usize, u64, &Entry, Option<AlbumId>)> = self
            .albums
            .iter()
            .filter(|(_, e)| !e.gone)
            .filter_map(|(id, e)| cat.album(AlbumId(*id)).filter(|a| fields::synced_album(a)).map(|a| (depth(cat, a.id), *id, e, a.parent)))
            .collect();
        out.sort_by_key(|(d, id, _, _)| (*d, *id));
        out.into_iter().map(|(_, id, e, p)| (id, e, p)).collect()
    }
}
