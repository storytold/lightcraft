//! Saved locations (LRC-MAP-LOCATIONS, as Lightroom Classic's Saved Locations): named circles on
//! the map, a centre and a radius, each optionally *private* (photos inside it are exported
//! without their location, as if "Remove location info" were on for them; see
//! [`crate::export::prepare_export`]).
//!
//! They are a library setting, not catalog records: kept in `locations.json` next to the catalog
//! (written atomically on every change, like `prefs.json`), so the catalog's journal format is
//! untouched. Edits take effect at once and are not undo steps (Lightroom Classic's saved
//! location edits aren't part of a photo's history either). The file is hostile input: one that
//! doesn't parse is set aside as `locations.json.corrupt-<time>` and the library opens without
//! saved locations; entries that aren't valid (a NaN, a latitude of 300, an empty name, a radius
//! of 0, a duplicate id, past [`MAX_LOCATIONS`]) are left out and the file is set aside the same
//! way before it is next written, with a warning naming how many were dropped.
//!
//! Locations can be kept in folders, which nest ([`LocationFolder`], at most [`MAX_DEPTH`] levels):
//! a folder has a name, a parent (none: the top level) and whether the list shows it open. Deleting
//! a folder moves what it holds up to its parent; nothing else is deleted with it. In the file, an
//! entry whose folder is missing, or folders whose parents form a loop or nest too deep, go back to
//! the top level (counted like the entries left out).
//!
//! A location record left out (or a damaged file) may have held a private location, so the list is
//! then marked *incomplete* (saved in the file): exports take the location out of every photo that
//! has one, until the person keeps the list (`map.locations.confirm`). A folder left out or put back
//! at the top level loses no location, so it only gives the warning.
//!
//! Commands: `map.locations`, `map.locations.confirm`, `map.location.add`, `.update`, `.remove`,
//! `.photos`, `map.folder.add`, `.update`, `.remove`, `.photos` (`cmd/map.rs`).
//! Counting photos inside each location uses a latitude-sorted index ([`PositionIndex`]): a
//! binary search for the circle's latitude band, then the exact distance for those, so thousands
//! of locations over tens of thousands of photos stay cheap.

use lightcraft_catalog::rules::{GpsCircle, MAX_RADIUS_M, MIN_RADIUS_M, valid_gps};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The file next to the catalog that holds them.
pub const FILE: &str = "locations.json";
/// At most this many saved locations per library (a file with more keeps the first ones).
pub const MAX_LOCATIONS: usize = 10_000;
/// A name is 1…this many characters (after trimming).
pub const MAX_NAME_CHARS: usize = 200;
/// At most this many folders per library.
pub const MAX_FOLDERS: usize = 1_000;
/// Folders nest at most this deep (a folder at the top level is at depth 1).
pub const MAX_DEPTH: usize = 16;
/// The file format written (a newer one is read the same way: unknown fields are ignored). 2 added
/// folders; a version 1 file reads as locations at the top level.
const VERSION: u32 = 2;

/// One saved location: a circle of `radius` metres around `lat, lon` (degrees).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLocation {
    pub id: u64,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    /// Metres, 1 m…1000 km.
    pub radius: f64,
    /// Photos inside are exported without location metadata, and the Info panel's map hides.
    #[serde(default)]
    pub private: bool,
    /// The folder holding it (none: the top level).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<u64>,
}

/// A folder of saved locations and other folders.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationFolder {
    pub id: u64,
    pub name: String,
    /// The folder holding it (none: the top level).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// The list shows what it holds.
    #[serde(default)]
    pub open: bool,
}

impl LocationFolder {
    /// `{id, name, parent, open}` (`parent` null at the top level).
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "parent": self.parent, "open": self.open})
    }
}

impl SavedLocation {
    /// Its circle (always valid: every location is checked when made, changed or loaded).
    pub fn circle(&self) -> GpsCircle {
        GpsCircle { lat: self.lat, lon: self.lon, radius: self.radius }
    }

    /// Whether the GPS position `gps` (as `Meta.gps` stores it) is inside; never for a position
    /// that isn't one.
    pub fn contains(&self, gps: Option<(f64, f64)>) -> bool {
        valid_gps(gps).is_some_and(|(lat, lon)| self.circle().contains(lat, lon))
    }

    /// `{id, name, lat, lon, radius, private, folder}` (`folder` null at the top level).
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "lat": self.lat, "lon": self.lon, "radius": self.radius, "private": self.private, "folder": self.folder})
    }
}

/// A name as a location keeps it: trimmed, control characters out, 1…[`MAX_NAME_CHARS`].
pub fn check_name(name: &str) -> Result<String, String> {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return Err("the name is empty".into());
    }
    if clean.chars().count() > MAX_NAME_CHARS {
        return Err(format!("the name is longer than {MAX_NAME_CHARS} characters"));
    }
    Ok(clean.to_string())
}

/// The centre and radius checked: finite, latitude −90…90, longitude −180…180, radius 1 m…1000 km.
pub fn check_circle(lat: f64, lon: f64, radius: f64) -> Result<(), String> {
    if !(lat.is_finite() && (-90.0..=90.0).contains(&lat)) {
        return Err(format!("lat {lat} isn't a latitude (−90…90)"));
    }
    if !(lon.is_finite() && (-180.0..=180.0).contains(&lon)) {
        return Err(format!("lon {lon} isn't a longitude (−180…180)"));
    }
    if !(radius.is_finite() && (MIN_RADIUS_M..=MAX_RADIUS_M).contains(&radius)) {
        return Err(format!("radius {radius} isn't 1 m to 1000 km (in metres)"));
    }
    Ok(())
}

/// What `map.location.update` changes (what is `None` stays).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocationChange {
    pub name: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub radius: Option<f64>,
    pub private: Option<bool>,
    /// `Some(None)` moves it to the top level, `Some(Some(f))` into folder `f`.
    pub folder: Option<Option<u64>>,
}

/// What `map.folder.update` changes (what is `None` stays).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderChange {
    pub name: Option<String>,
    /// `Some(None)` moves it to the top level, `Some(Some(f))` into folder `f`.
    pub parent: Option<Option<u64>>,
    pub open: Option<bool>,
}

/// The library's saved locations, in the order they were made, and their folders.
#[derive(Clone, Debug, Default)]
pub struct SavedLocations {
    list: Vec<SavedLocation>,
    folders: Vec<LocationFolder>,
    /// Changes so far this session.
    revision: u64,
    /// The `revision` of the last change to what the locations and folders hold.
    membership: u64,
    /// The highest id ever given out (saved): a deleted location's id is never reused, so a caller
    /// holding it gets "no such location", not another one.
    last_id: u64,
    /// The same for folders: a deleted folder's id is never reused.
    last_folder_id: u64,
    /// Location records were lost from the saved file, or it was damaged (see
    /// [`LocationsFile::incomplete`]); kept in it. A folder left out or moved doesn't set it.
    incomplete: bool,
}

/// The file's layout. Entries are read one by one ([`SavedLocations::load`]), so a bad one costs
/// only itself.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LocationsFile {
    pub version: u32,
    pub locations: Vec<Value>,
    /// The highest id given out so far (0 in files of older builds).
    #[serde(rename = "lastId")]
    pub last_id: u64,
    /// Any JSON; not an array (a damaged file) is one dropped entry, the locations are kept.
    pub folders: Value,
    /// The highest folder id given out so far (0 in files of older builds).
    #[serde(rename = "lastFolderId")]
    pub last_folder_id: u64,
    /// Set once location records were left out of this file, or it was damaged: its locations may
    /// not be all of the library's, so exports treat every location as unknown, also after
    /// reopening. A folder left out or moved to the top level doesn't set it (no location is lost).
    pub incomplete: bool,
}

impl SavedLocations {
    pub fn list(&self) -> &[SavedLocation] {
        &self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Bumped by every change (and by loading a library's).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Changed with what the locations and folders hold (their places, sizes and folders), not by
    /// a folder opened or closed: what counts of photos inside are cached under.
    pub fn membership_revision(&self) -> u64 {
        self.membership
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.membership = self.revision;
    }

    /// Whether the saved file lost entries: its locations may not be all of the library's.
    pub fn is_incomplete(&self) -> bool {
        self.incomplete
    }

    /// The person checked the list and keeps it as it is (`map.locations.confirm`): exports go by
    /// its private locations again.
    pub(crate) fn confirm(&mut self) {
        self.incomplete = false;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn get(&self, id: u64) -> Option<&SavedLocation> {
        self.list.iter().find(|l| l.id == id)
    }

    /// The first private location the position `gps` is inside.
    pub fn private_at(&self, gps: Option<(f64, f64)>) -> Option<&SavedLocation> {
        valid_gps(gps)?;
        self.list.iter().find(|l| l.private && l.contains(gps))
    }

    fn next_id(&self) -> u64 {
        self.list.iter().map(|l| l.id).max().unwrap_or(0).max(self.last_id).saturating_add(1)
    }

    /// `folder` names an existing folder (or the top level).
    fn check_folder(&self, folder: Option<u64>) -> Result<(), String> {
        match folder {
            Some(f) if self.folder(f).is_none() => Err(format!("no location folder {f}")),
            _ => Ok(()),
        }
    }

    /// Add a location (checked) in `folder` (none: the top level); returns it with its new id.
    pub fn add(&mut self, name: &str, lat: f64, lon: f64, radius: f64, private: bool, folder: Option<u64>) -> Result<SavedLocation, String> {
        if self.list.len() >= MAX_LOCATIONS {
            return Err(format!("a library holds at most {MAX_LOCATIONS} saved locations"));
        }
        let name = check_name(name)?;
        check_circle(lat, lon, radius)?;
        self.check_folder(folder)?;
        let id = self.next_id();
        if id == u64::MAX {
            return Err("no location id left".into());
        }
        let l = SavedLocation { id, name, lat, lon, radius, private, folder };
        self.last_id = id;
        self.list.push(l.clone());
        self.changed();
        Ok(l)
    }

    /// Change location `id` (checked as a whole: nothing changes when any part is refused).
    pub fn update(&mut self, id: u64, c: &LocationChange) -> Result<SavedLocation, String> {
        let Some(cur) = self.get(id) else { return Err(format!("no saved location {id}")) };
        let mut next = cur.clone();
        if let Some(n) = &c.name {
            next.name = check_name(n)?;
        }
        next.lat = c.lat.unwrap_or(next.lat);
        next.lon = c.lon.unwrap_or(next.lon);
        next.radius = c.radius.unwrap_or(next.radius);
        next.private = c.private.unwrap_or(next.private);
        next.folder = c.folder.unwrap_or(next.folder);
        check_circle(next.lat, next.lon, next.radius)?;
        self.check_folder(next.folder)?;
        if let Some(slot) = self.list.iter_mut().find(|l| l.id == id) {
            *slot = next.clone();
            self.changed();
        }
        Ok(next)
    }

    /// Remove location `id`; `None` when there is none.
    pub fn remove(&mut self, id: u64) -> Option<SavedLocation> {
        let i = self.list.iter().position(|l| l.id == id)?;
        self.changed();
        Some(self.list.remove(i))
    }

    /// The folders, in the order they were made.
    pub fn folders(&self) -> &[LocationFolder] {
        &self.folders
    }

    pub fn folder(&self, id: u64) -> Option<&LocationFolder> {
        self.folders.iter().find(|f| f.id == id)
    }

    /// How deep folder `id` is (1 at the top level); `None` for no such folder, a loop, or deeper
    /// than [`MAX_DEPTH`] (the walk stops there, so a long chain in a hostile file stays cheap).
    fn depth(&self, id: u64) -> Option<usize> {
        let mut at = Some(id);
        for depth in 1..=MAX_DEPTH {
            let f = self.folder(at?)?;
            if f.parent.is_none() {
                return Some(depth);
            }
            at = f.parent;
        }
        None
    }

    /// How many levels the folders inside `id` add below it (0 when it holds none).
    fn height(&self, id: u64) -> usize {
        // breadth-first over the children, never deeper than MAX_DEPTH (a loop can't keep it going)
        let mut level = std::collections::HashSet::from([id]);
        for h in 0..MAX_DEPTH {
            level = self.folders.iter().filter(|f| f.parent.is_some_and(|p| level.contains(&p))).map(|f| f.id).collect();
            if level.is_empty() {
                return h;
            }
        }
        MAX_DEPTH
    }

    /// Folder `id` and every folder inside it, at any depth.
    pub fn subtree(&self, id: u64) -> std::collections::HashSet<u64> {
        let mut children: std::collections::HashMap<u64, Vec<u64>> = std::collections::HashMap::new();
        for f in &self.folders {
            if let Some(p) = f.parent {
                children.entry(p).or_default().push(f.id);
            }
        }
        let mut out = std::collections::HashSet::from([id]);
        let mut todo = vec![id];
        while let Some(at) = todo.pop() {
            for &c in children.get(&at).map_or(&[][..], Vec::as_slice) {
                if out.insert(c) {
                    todo.push(c);
                }
            }
        }
        out
    }

    /// The locations in folder `id` or in any folder inside it.
    pub fn locations_in(&self, id: u64) -> Vec<&SavedLocation> {
        let tree = self.subtree(id);
        self.list.iter().filter(|l| l.folder.is_some_and(|f| tree.contains(&f))).collect()
    }

    /// `parent` can hold folder `id` (none: a new one): it exists, isn't `id` or inside it, and
    /// the result nests at most [`MAX_DEPTH`] deep.
    fn check_parent(&self, id: Option<u64>, parent: Option<u64>) -> Result<(), String> {
        let Some(p) = parent else { return Ok(()) };
        let depth = self.depth(p).ok_or_else(|| format!("no location folder {p}"))?;
        if let Some(id) = id
            && self.subtree(id).contains(&p)
        {
            return Err("a folder can't go inside itself or a folder it holds".into());
        }
        if depth + 1 + id.map_or(0, |i| self.height(i)) > MAX_DEPTH {
            return Err(format!("folders nest at most {MAX_DEPTH} deep"));
        }
        Ok(())
    }

    /// Add a folder (checked) in `parent` (none: the top level), open; returns it with its new id.
    pub fn add_folder(&mut self, name: &str, parent: Option<u64>) -> Result<LocationFolder, String> {
        if self.folders.len() >= MAX_FOLDERS {
            return Err(format!("a library holds at most {MAX_FOLDERS} location folders"));
        }
        let name = check_name(name)?;
        self.check_parent(None, parent)?;
        let id = self.folders.iter().map(|f| f.id).max().unwrap_or(0).max(self.last_folder_id).saturating_add(1);
        if id == u64::MAX {
            return Err("no folder id left".into());
        }
        let f = LocationFolder { id, name, parent, open: true };
        self.folders.push(f.clone());
        self.last_folder_id = id;
        self.changed();
        Ok(f)
    }

    /// Change folder `id` (checked as a whole: nothing changes when any part is refused).
    pub fn update_folder(&mut self, id: u64, c: &FolderChange) -> Result<LocationFolder, String> {
        let Some(cur) = self.folder(id) else { return Err(format!("no location folder {id}")) };
        let mut next = cur.clone();
        if let Some(n) = &c.name {
            next.name = check_name(n)?;
        }
        if let Some(parent) = c.parent {
            self.check_parent(Some(id), parent)?;
            next.parent = parent;
        }
        next.open = c.open.unwrap_or(next.open);
        // opened or closed only: what it holds is the same
        let holds_the_same = next.parent == cur.parent;
        if let Some(slot) = self.folders.iter_mut().find(|f| f.id == id) {
            *slot = next.clone();
            self.revision = self.revision.wrapping_add(1);
            if !holds_the_same {
                self.membership = self.revision;
            }
        }
        Ok(next)
    }

    /// Remove folder `id`: what it holds (locations and folders) moves up to its parent.
    pub fn remove_folder(&mut self, id: u64) -> Option<LocationFolder> {
        let i = self.folders.iter().position(|f| f.id == id)?;
        let gone = self.folders.remove(i);
        for l in self.list.iter_mut().filter(|l| l.folder == Some(id)) {
            l.folder = gone.parent;
        }
        for f in self.folders.iter_mut().filter(|f| f.parent == Some(id)) {
            f.parent = gone.parent;
        }
        self.changed();
        Some(gone)
    }

    /// The locations and folders of a file's entries, and how many entries were left out (not a
    /// valid location or folder, a duplicate id, past [`MAX_LOCATIONS`] / [`MAX_FOLDERS`]) or put
    /// back at the top level (a missing folder, a loop, nested past [`MAX_DEPTH`]).
    pub(crate) fn load(file: LocationsFile, revision: u64) -> (SavedLocations, usize) {
        // a link that isn't a folder id (or null) is taken off before the entry is read, so the
        // entry itself (a private location, say) is kept, at the top level
        fn drop_bad_link(v: &mut Value, key: &str) -> bool {
            let bad = v.get(key).is_some_and(|l| !l.is_null() && l.as_u64().is_none());
            if bad && let Some(o) = v.as_object_mut() {
                o.remove(key);
            }
            bad
        }
        let last_id = file.last_id;
        let mut dropped = 0usize;
        let mut lost = 0usize;
        let mut folders: Vec<LocationFolder> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let items = match file.folders {
            Value::Array(items) => items,
            Value::Null => Vec::new(),
            _ => {
                dropped += 1;
                Vec::new()
            }
        };
        for mut v in items {
            let bad_link = drop_bad_link(&mut v, "parent");
            let ok = serde_json::from_value::<LocationFolder>(v).ok().and_then(|mut f| {
                f.name = check_name(&f.name).ok()?;
                (f.id > 0 && f.id < u64::MAX && folders.len() < MAX_FOLDERS && seen.insert(f.id)).then_some(f)
            });
            match ok {
                Some(f) => {
                    folders.push(f);
                    dropped += usize::from(bad_link);
                }
                None => dropped += 1,
            }
        }
        // never hand out the id of a folder that is in the file (also when its lastFolderId is lower)
        let last_folder_id = folders.iter().map(|f| f.id).max().unwrap_or(0).max(file.last_folder_id);
        let mut s = SavedLocations {
            list: Vec::new(),
            folders,
            revision: revision.wrapping_add(1),
            membership: revision.wrapping_add(1),
            last_id: 0,
            last_folder_id,
            incomplete: file.incomplete,
        };
        dropped += s.repair_parents();
        let mut seen = std::collections::HashSet::new();
        for mut v in file.locations {
            let bad_link = drop_bad_link(&mut v, "folder");
            let ok = serde_json::from_value::<SavedLocation>(v).ok().and_then(|mut l| {
                l.name = check_name(&l.name).ok()?;
                check_circle(l.lat, l.lon, l.radius).ok()?;
                (l.id > 0 && l.id < u64::MAX && s.list.len() < MAX_LOCATIONS && seen.insert(l.id)).then_some(l)
            });
            match ok {
                Some(mut l) => {
                    if l.folder.is_some_and(|f| s.folder(f).is_none()) {
                        l.folder = None;
                        dropped += 1;
                    }
                    dropped += usize::from(bad_link);
                    s.list.push(l);
                }
                None => {
                    dropped += 1;
                    lost += 1;
                }
            }
        }
        s.last_id = s.list.iter().map(|l| l.id).max().unwrap_or(0).max(last_id);
        // only lost location records make exports unknown; a folder repaired or rejected loses none
        s.incomplete |= lost > 0;
        (s, dropped)
    }

    /// Parents that don't hold: a missing folder, a loop or nesting past [`MAX_DEPTH`] puts the
    /// folder back at the top level; returns how many were. Each folder is checked after the ones
    /// above it, so only the folder where a chain breaks is cut, not the ones that hold it, however
    /// the folders are ordered in the file.
    fn repair_parents(&mut self) -> usize {
        use std::collections::{HashMap, HashSet};
        let index: HashMap<u64, usize> = self.folders.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        // the depth of each folder once checked (1 at the top level)
        let mut depth: HashMap<u64, usize> = HashMap::new();
        let mut cut = 0usize;
        let mut cut_at = |folders: &mut [LocationFolder], i: usize| {
            if let Some(f) = folders.get_mut(i) {
                f.parent = None;
                cut += 1;
            }
        };
        for start in 0..self.folders.len() {
            // the folders from `start` up to the first one already checked (or the top)
            let mut chain: Vec<usize> = Vec::new();
            let mut on_chain = HashSet::new();
            let mut at = start;
            let mut base = 0usize;
            while let Some(f) = self.folders.get(at) {
                let id = f.id;
                if let Some(d) = depth.get(&id) {
                    base = *d;
                    break;
                }
                if !on_chain.insert(id) {
                    // a loop: cut it here; the folders above this one are walked from their own turn
                    if let Some(pos) = chain.iter().position(|&i| i == at) {
                        chain.truncate(pos + 1);
                    }
                    cut_at(&mut self.folders, at);
                    break;
                }
                chain.push(at);
                match f.parent {
                    None => break,
                    Some(p) => match index.get(&p) {
                        Some(&pi) => at = pi,
                        None => {
                            cut_at(&mut self.folders, at);
                            break;
                        }
                    },
                }
            }
            let mut d = base;
            for &i in chain.iter().rev() {
                d += 1;
                if d > MAX_DEPTH {
                    cut_at(&mut self.folders, i);
                    d = 1;
                }
                if let Some(f) = self.folders.get(i) {
                    depth.insert(f.id, d);
                }
            }
        }
        cut
    }

    /// The file's bytes for these locations and folders.
    pub(crate) fn to_file(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Out<'a> {
            version: u32,
            locations: &'a [SavedLocation],
            #[serde(rename = "lastId")]
            last_id: u64,
            folders: &'a [LocationFolder],
            #[serde(rename = "lastFolderId")]
            last_folder_id: u64,
            incomplete: bool,
        }
        let out = Out {
            version: VERSION,
            locations: &self.list,
            last_id: self.last_id,
            folders: &self.folders,
            last_folder_id: self.last_folder_id,
            incomplete: self.incomplete,
        };
        serde_json::to_vec_pretty(&out).unwrap_or_default()
    }

    /// Replace them all (a library opened, or one with none).
    pub(crate) fn replace(&mut self, other: SavedLocations) {
        let revision = self.revision.max(other.revision).wrapping_add(1);
        *self = SavedLocations { revision, membership: revision, ..other };
    }
}

/// Photo positions sorted by latitude, to find those inside a circle quickly: a binary search for
/// the circle's latitude band ([`GpsCircle::lat_range`]), then the exact distance for each
/// position in it.
#[derive(Clone, Debug, Default)]
pub struct PositionIndex {
    /// `(lat, lon, id)`, by latitude.
    by_lat: Vec<(f64, f64, u64)>,
}

impl PositionIndex {
    /// From `(id, gps)` pairs; positions that aren't ones are left out.
    pub fn new<I: IntoIterator<Item = (u64, Option<(f64, f64)>)>>(items: I) -> PositionIndex {
        let mut by_lat: Vec<(f64, f64, u64)> = items.into_iter().filter_map(|(id, gps)| valid_gps(gps).map(|(lat, lon)| (lat, lon, id))).collect();
        by_lat.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
        PositionIndex { by_lat }
    }

    /// Positions held.
    pub fn len(&self) -> usize {
        self.by_lat.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_lat.is_empty()
    }

    fn band(&self, c: &GpsCircle) -> &[(f64, f64, u64)] {
        let (south, north) = c.lat_range();
        let from = self.by_lat.partition_point(|p| p.0 < south);
        let to = self.by_lat.partition_point(|p| p.0 <= north);
        self.by_lat.get(from..to.max(from)).unwrap_or(&[])
    }

    /// How many positions are inside `c`.
    pub fn count(&self, c: &GpsCircle) -> usize {
        self.band(c).iter().filter(|p| c.contains(p.0, p.1)).count()
    }

    /// The ids of the positions inside `c` (by latitude, south first).
    pub fn inside(&self, c: &GpsCircle) -> Vec<u64> {
        self.band(c).iter().filter(|p| c.contains(p.0, p.1)).map(|p| p.2).collect()
    }

    /// The ids of the positions inside any of `circles`, each once. A position already found isn't
    /// measured again, so overlapping circles cost a lookup, not a distance, per position shared.
    pub fn inside_any(&self, circles: &[GpsCircle]) -> std::collections::HashSet<u64> {
        let mut found = std::collections::HashSet::new();
        for c in circles {
            for p in self.band(c) {
                if !found.contains(&p.2) && c.contains(p.0, p.1) {
                    found.insert(p.2);
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_update_remove_check_every_value() {
        let mut s = SavedLocations::default();
        let home = s.add("  Home ", 48.85, 2.29, 300.0, true, None).unwrap();
        assert_eq!((home.id, home.name.as_str(), home.private), (1, "Home", true));
        let r0 = s.revision();
        for (name, lat, lon, radius) in [
            ("", 0.0, 0.0, 100.0),
            ("   ", 0.0, 0.0, 100.0),
            ("x", 90.5, 0.0, 100.0),
            ("x", f64::NAN, 0.0, 100.0),
            ("x", 0.0, 180.01, 100.0),
            ("x", 0.0, 0.0, 0.5),
            ("x", 0.0, 0.0, 1_000_000.5),
            ("x", 0.0, 0.0, f64::INFINITY),
        ] {
            assert!(s.add(name, lat, lon, radius, false, None).is_err(), "{name:?} {lat} {lon} {radius}");
        }
        assert!(s.add(&"n".repeat(MAX_NAME_CHARS + 1), 0.0, 0.0, 10.0, false, None).is_err());
        assert_eq!(s.add(&"é".repeat(MAX_NAME_CHARS), 0.0, 0.0, 10.0, false, None).unwrap().name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(s.add("tab\there\n", 0.0, 0.0, 10.0, false, None).unwrap().name, "tabhere");
        assert!(s.revision() > r0);
        // an update is checked as a whole: a bad radius leaves the name alone too
        let c = LocationChange { name: Some("Flat".into()), radius: Some(-1.0), ..Default::default() };
        assert!(s.update(home.id, &c).is_err());
        assert_eq!(s.get(home.id).unwrap().name, "Home");
        let c = LocationChange { name: Some("Flat".into()), lon: Some(-179.5), private: Some(false), ..Default::default() };
        let u = s.update(home.id, &c).unwrap();
        assert_eq!((u.name.as_str(), u.lon, u.private, u.radius), ("Flat", -179.5, false, 300.0));
        assert!(s.update(999, &LocationChange::default()).is_err());
        assert_eq!(s.remove(home.id).map(|l| l.name), Some("Flat".into()));
        assert!(s.remove(home.id).is_none());
        // ids are never reused while a higher one exists
        let next = s.add("Next", 1.0, 1.0, 10.0, false, None).unwrap();
        assert!(s.list().iter().filter(|l| l.id == next.id).count() == 1);
    }

    #[test]
    fn loading_keeps_good_entries_and_counts_the_rest() {
        let file: LocationsFile = serde_json::from_value(json!({
            "version": 1,
            "locations": [
                {"id": 1, "name": "Home", "lat": 48.8, "lon": 2.3, "radius": 200.0, "private": true},
                {"id": 1, "name": "Duplicate", "lat": 1.0, "lon": 1.0, "radius": 10.0},
                {"id": 2, "name": "", "lat": 1.0, "lon": 1.0, "radius": 10.0},
                {"id": 3, "name": "Too far north", "lat": 300.0, "lon": 1.0, "radius": 10.0},
                {"id": 4, "name": "Zero", "lat": 1.0, "lon": 1.0, "radius": 0.0},
                {"id": 0, "name": "No id", "lat": 1.0, "lon": 1.0, "radius": 10.0},
                {"id": "5", "name": "Text id", "lat": 1.0, "lon": 1.0, "radius": 10.0},
                "not an object",
                null,
                {"id": 6, "name": "Fiji", "lat": -17.0, "lon": 179.99, "radius": 50000.0, "extra": [1, 2]},
            ]
        }))
        .unwrap();
        let (s, dropped) = SavedLocations::load(file, 0);
        assert_eq!(s.list().iter().map(|l| l.id).collect::<Vec<_>>(), vec![1, 6]);
        assert_eq!(dropped, 8);
        assert!(s.get(1).unwrap().private && !s.get(6).unwrap().private);
        // written back and read again: the same
        let again: LocationsFile = serde_json::from_slice(&s.to_file()).unwrap();
        assert_eq!(again.version, VERSION);
        let (t, d) = SavedLocations::load(again, 0);
        assert_eq!((t.list(), d), (s.list(), 0));
    }

    #[test]
    fn a_file_with_too_many_keeps_the_first_ones() {
        let locations: Vec<Value> = (1..=MAX_LOCATIONS as u64 + 5)
            .map(|i| json!({"id": i, "name": format!("L{i}"), "lat": (i % 170) as f64 - 85.0, "lon": (i % 360) as f64 - 180.0, "radius": 1000.0}))
            .collect();
        let (mut s, dropped) = SavedLocations::load(LocationsFile { version: 1, locations, ..LocationsFile::default() }, 0);
        assert_eq!((s.len(), dropped), (MAX_LOCATIONS, 5));
        assert!(s.add("One more", 0.0, 0.0, 10.0, false, None).is_err());
    }

    /// A caller still holding a deleted folder's id gets "no such folder", never another folder,
    /// in this session or after the file is read again.
    #[test]
    fn a_deleted_folders_id_is_never_given_again() {
        let mut s = SavedLocations::default();
        let gone = s.add_folder("Trips", None).unwrap().id;
        s.remove_folder(gone).unwrap();
        let kept = s.add_folder("Home", None).unwrap().id;
        assert_ne!(kept, gone);
        s.remove_folder(kept).unwrap();
        let (mut t, _) = SavedLocations::load(serde_json::from_slice(&s.to_file()).unwrap(), 0);
        let next = t.add_folder("Work", None).unwrap().id;
        assert!(next != gone && next != kept, "{next} reuses {gone} or {kept}");
        // a file of an older build has no lastFolderId: deleting its folder still retires the id
        let old = json!({"id": 7, "name": "Trips"});
        let (mut u, _) = SavedLocations::load(LocationsFile { version: 1, folders: Value::Array(vec![old]), ..LocationsFile::default() }, 0);
        u.remove_folder(7).unwrap();
        assert_ne!(u.add_folder("Work", None).unwrap().id, 7);
    }

    #[test]
    fn the_index_counts_like_checking_every_photo() {
        // a spread of positions, the poles and both sides of the antimeridian included
        let mut items = Vec::new();
        let mut id = 0;
        for lat in (-90..=90).step_by(3) {
            for lon in (-180..=180).step_by(7) {
                id += 1;
                items.push((id, Some((f64::from(lat), f64::from(lon)))));
            }
        }
        items.push((id + 1, Some((f64::NAN, 0.0))));
        items.push((id + 2, None));
        let idx = PositionIndex::new(items.clone());
        assert_eq!(idx.len(), items.len() - 2);
        let circles = [
            GpsCircle::new(48.0, 2.0, 400_000.0).unwrap(),
            GpsCircle::new(0.0, 179.5, 1_000_000.0).unwrap(),
            GpsCircle::new(0.0, -180.0, 900_000.0).unwrap(),
            GpsCircle::new(88.0, 45.0, 600_000.0).unwrap(),
            GpsCircle::new(-90.0, 0.0, 1_000_000.0).unwrap(),
            GpsCircle::new(10.0, 10.0, 1.0).unwrap(),
        ];
        for c in circles {
            let brute: Vec<u64> = items.iter().filter(|(_, g)| valid_gps(*g).is_some_and(|(a, b)| c.contains(a, b))).map(|(i, _)| *i).collect();
            let mut got = idx.inside(&c);
            got.sort();
            assert_eq!(got, brute, "{c:?}");
            assert_eq!(idx.count(&c), brute.len());
        }
        // overlapping circles: each position inside any of them, once
        let union: std::collections::HashSet<u64> = circles.iter().flat_map(|c| idx.inside(c)).collect();
        assert_eq!(idx.inside_any(&circles), union);
        // the circle around the south pole holds every position at −90 whatever its longitude
        let south = GpsCircle::new(-90.0, 0.0, 1_000_000.0).unwrap();
        assert!(idx.count(&south) >= (-180..=180).step_by(7).count() * 3);
        // across the antimeridian: positions on both sides
        let fiji = GpsCircle::new(0.0, 179.5, 1_000_000.0).unwrap();
        let lons: Vec<f64> = idx.band(&fiji).iter().filter(|p| fiji.contains(p.0, p.1)).map(|p| p.1).collect();
        assert!(lons.iter().any(|l| *l > 170.0) && lons.iter().any(|l| *l < -170.0), "{lons:?}");
    }

    /// A deleted location's id is never given out again, also after the file is written and read back.
    #[test]
    fn ids_of_deleted_locations_are_not_reused() {
        let mut s = SavedLocations::default();
        let home = s.add("Home", 48.86, 2.33, 500.0, false, None).unwrap();
        s.remove(home.id);
        let park = s.add("Park", 48.85, 2.29, 500.0, false, None).unwrap();
        assert_ne!(park.id, home.id, "not reused");
        s.remove(park.id);
        let file: LocationsFile = serde_json::from_slice(&s.to_file()).unwrap();
        let (mut back, _) = SavedLocations::load(file, 0);
        let next = back.add("Office", 48.87, 2.35, 500.0, false, None).unwrap();
        assert!(next.id > park.id, "not reused after a reopen either: {} vs {}", next.id, park.id);
    }

    #[test]
    fn private_at_finds_the_private_location_holding_a_position() {
        let mut s = SavedLocations::default();
        s.add("Park", 48.85, 2.29, 2000.0, false, None).unwrap();
        let home = s.add("Home", 48.86, 2.33, 500.0, true, None).unwrap();
        assert_eq!(s.private_at(Some((48.8601, 2.3302))).map(|l| l.id), Some(home.id));
        assert!(s.private_at(Some((48.85, 2.29))).is_none(), "inside a public location only");
        assert!(s.private_at(None).is_none());
        assert!(s.private_at(Some((f64::NAN, 2.33))).is_none());
    }

    #[test]
    fn folders_nest_and_never_hold_themselves() {
        let mut s = SavedLocations::default();
        let europe = s.add_folder("Europe", None).unwrap();
        let france = s.add_folder("France", Some(europe.id)).unwrap();
        let paris = s.add_folder("Paris", Some(france.id)).unwrap();
        assert!(paris.open, "a new folder shows what it holds");
        let eiffel = s.add("Eiffel", 48.858, 2.294, 300.0, false, Some(paris.id)).unwrap();
        let alone = s.add("Alone", 1.0, 1.0, 10.0, false, None).unwrap();
        assert!(s.add("Nowhere", 1.0, 1.0, 10.0, false, Some(999)).is_err(), "an unknown folder");
        // what a folder holds, at any depth
        assert_eq!(s.locations_in(europe.id).iter().map(|l| l.id).collect::<Vec<_>>(), vec![eiffel.id]);
        assert!(s.locations_in(paris.id).iter().all(|l| l.id != alone.id));
        // a folder can't go inside itself or what it holds; nothing changes when refused
        for into in [europe.id, france.id, paris.id] {
            let c = FolderChange { name: Some("Moved".into()), parent: Some(Some(into)), ..Default::default() };
            assert!(s.update_folder(europe.id, &c).is_err(), "into {into}");
        }
        assert_eq!(s.folder(europe.id).map(|f| (f.name.as_str(), f.parent)), Some(("Europe", None)));
        // moving a location and a folder, and back to the top level
        let c = LocationChange { folder: Some(Some(europe.id)), ..Default::default() };
        assert_eq!(s.update(alone.id, &c).unwrap().folder, Some(europe.id));
        // opening or closing a folder changes nothing it holds (what counts of photos inside are cached under)
        let (r, m) = (s.revision(), s.membership_revision());
        s.update_folder(europe.id, &FolderChange { open: Some(false), ..Default::default() }).unwrap();
        assert!(s.revision() != r && s.membership_revision() == m, "closed: the same membership");
        let c = FolderChange { parent: Some(None), open: Some(false), ..Default::default() };
        let moved = s.update_folder(paris.id, &c).unwrap();
        assert_ne!(s.membership_revision(), m, "moved: the membership changed");
        assert_eq!((moved.parent, moved.open), (None, false));
        assert!(s.locations_in(europe.id).iter().all(|l| l.id != eiffel.id), "Paris left Europe with its locations");
    }

    #[test]
    fn folders_nest_at_most_max_depth() {
        let mut s = SavedLocations::default();
        let mut parent = None;
        for i in 0..MAX_DEPTH {
            parent = Some(s.add_folder(&format!("Level {i}"), parent).unwrap().id);
        }
        assert!(s.add_folder("Too deep", parent).is_err());
        // a two-level folder can't go where it would end past the limit either
        let top = s.add_folder("Top", None).unwrap();
        s.add_folder("Child", Some(top.id)).unwrap();
        let at = s.folders().iter().find(|f| f.name == format!("Level {}", MAX_DEPTH - 2)).map(|f| f.id);
        let c = FolderChange { parent: Some(at), ..Default::default() };
        assert!(s.update_folder(top.id, &c).is_err());
    }

    #[test]
    fn removing_a_folder_moves_what_it_holds_up() {
        let mut s = SavedLocations::default();
        let outer = s.add_folder("Outer", None).unwrap();
        let inner = s.add_folder("Inner", Some(outer.id)).unwrap();
        let deep = s.add_folder("Deep", Some(inner.id)).unwrap();
        let a = s.add("A", 1.0, 1.0, 10.0, false, Some(inner.id)).unwrap();
        let b = s.add("B", 2.0, 2.0, 10.0, false, Some(deep.id)).unwrap();
        assert_eq!(s.remove_folder(inner.id).map(|f| f.id), Some(inner.id));
        assert_eq!(s.get(a.id).and_then(|l| l.folder), Some(outer.id), "its location moved up");
        assert_eq!(s.folder(deep.id).and_then(|f| f.parent), Some(outer.id), "its folder moved up");
        assert_eq!(s.get(b.id).and_then(|l| l.folder), Some(deep.id), "deeper ones stay where they are");
        assert_eq!(s.len(), 2, "no location was deleted");
        assert!(s.remove_folder(inner.id).is_none());
    }

    #[test]
    fn loading_folders_repairs_what_is_damaged() {
        let file: LocationsFile = serde_json::from_value(json!({
            "version": 2,
            "folders": [
                {"id": 1, "name": "Kept", "open": true},
                {"id": 2, "name": "Inside", "parent": 1},
                {"id": 3, "name": "Loop A", "parent": 4},
                {"id": 4, "name": "Loop B", "parent": 3},
                {"id": 5, "name": "Orphan", "parent": 99},
                {"id": 6, "name": ""},
                {"id": 2, "name": "Duplicate"},
                {"id": 7, "name": "Bad parent", "parent": "1"},
                "not a folder",
            ],
            "locations": [
                {"id": 1, "name": "In Inside", "lat": 1.0, "lon": 1.0, "radius": 10.0, "folder": 2},
                {"id": 2, "name": "In nothing", "lat": 1.0, "lon": 1.0, "radius": 10.0, "folder": 42},
                {"id": 3, "name": "Top", "lat": 1.0, "lon": 1.0, "radius": 10.0},
                {"id": 4, "name": "Private", "lat": 1.0, "lon": 1.0, "radius": 10.0, "private": true, "folder": "17"},
            ]
        }))
        .unwrap();
        let (s, dropped) = SavedLocations::load(file, 0);
        let parent = |id: u64| s.folder(id).map(|f| f.parent);
        assert_eq!((parent(1), parent(2), parent(5)), (Some(None), Some(Some(1)), Some(None)));
        // the loop is broken: neither is inside itself any more
        assert!([3, 4].iter().all(|&id| !s.subtree(id).iter().any(|&f| f != id && s.subtree(f).contains(&id))));
        assert_eq!(s.get(1).and_then(|l| l.folder), Some(2));
        assert_eq!(s.get(2).and_then(|l| l.folder), None, "a missing folder: back at the top level");
        // a link that isn't an id: the entry is kept (still private), at the top level
        assert!(s.get(4).is_some_and(|l| l.private && l.folder.is_none()), "the private location is kept");
        assert_eq!(parent(7), Some(None), "the folder is kept");
        // left out: the empty name, the duplicate, the non-object; repaired: the loop, the orphan,
        // the location, and the two links that weren't ids
        assert_eq!(dropped, 3 + 1 + 1 + 1 + 2);
        // written back and read again: the same, nothing to repair
        let (t, d) = SavedLocations::load(serde_json::from_slice(&s.to_file()).unwrap(), 0);
        assert_eq!((t.list(), t.folders(), d), (s.list(), s.folders(), 0));
    }

    /// A file's chain of folders as long as a library holds: the first [`MAX_DEPTH`] levels stay
    /// nested, the rest are cut back so nothing ends deeper.
    #[test]
    fn a_chain_of_folders_past_max_depth_is_cut_back() {
        let folders: Vec<Value> =
            (1..=MAX_FOLDERS as u64).map(|i| json!({"id": i, "name": format!("F{i}"), "parent": (i > 1).then_some(i - 1)})).collect();
        let (s, _) = SavedLocations::load(LocationsFile { version: 2, folders: json!(folders), ..LocationsFile::default() }, 0);
        assert_eq!(s.folders().len(), MAX_FOLDERS);
        assert!(s.folders().iter().all(|f| s.depth(f.id).is_some()), "every folder within the limit");
        assert_eq!(s.depth(MAX_DEPTH as u64), Some(MAX_DEPTH), "the levels within the limit keep their parents");
    }

    /// Only the folder where a chain breaks is put back at the top level, whatever order the file
    /// lists the folders in: those that hold it keep their places (and the warning counts one).
    #[test]
    fn repairing_folders_cuts_only_where_the_chain_breaks_whatever_the_order() {
        // A in B, B in C, C in a folder that is gone: listed from the bottom up
        let file: LocationsFile = serde_json::from_value(json!({
            "version": 2,
            "folders": [
                {"id": 1, "name": "A", "parent": 2},
                {"id": 2, "name": "B", "parent": 3},
                {"id": 3, "name": "C", "parent": 99},
            ]
        }))
        .unwrap();
        let (s, dropped) = SavedLocations::load(file, 0);
        let parent = |id: u64| s.folder(id).map(|f| f.parent);
        assert_eq!((parent(1), parent(2), parent(3)), (Some(Some(2)), Some(Some(3)), Some(None)));
        assert_eq!(dropped, 1);
        // a chain one level too deep, deepest first: one folder is cut
        let n = MAX_DEPTH as u64 + 2;
        let folders: Vec<Value> = (1..=n).rev().map(|i| json!({"id": i, "name": format!("F{i}"), "parent": (i > 1).then_some(i - 1)})).collect();
        let (s, dropped) = SavedLocations::load(LocationsFile { version: 2, folders: json!(folders), ..LocationsFile::default() }, 0);
        assert_eq!(dropped, 1, "one cut is enough");
        assert!(s.folders().iter().all(|f| s.depth(f.id).is_some()));
        assert_eq!(s.folders().iter().filter(|f| f.parent.is_none()).count(), 2, "the top and the folder cut");
    }

    /// A folder id in the file is never given out again, even when `lastFolderId` is lower.
    #[test]
    fn a_low_last_folder_id_does_not_give_out_a_folders_id_again() {
        let file: LocationsFile = serde_json::from_value(json!({
            "version": 2,
            "folders": [{"id": 49, "name": "A"}, {"id": 50, "name": "B"}],
            "lastFolderId": 0
        }))
        .unwrap();
        let (mut s, _) = SavedLocations::load(file, 0);
        s.remove_folder(50);
        assert_eq!(s.add_folder("C", None).unwrap().id, 51);
    }

    #[test]
    fn a_version_1_file_reads_as_locations_at_the_top_level() {
        let file: LocationsFile =
            serde_json::from_value(json!({"version": 1, "locations": [{"id": 1, "name": "Home", "lat": 48.8, "lon": 2.3, "radius": 200.0}]}))
                .unwrap();
        let (s, dropped) = SavedLocations::load(file, 0);
        assert_eq!((s.len(), s.folders().len(), dropped), (1, 0, 0));
        assert_eq!(s.get(1).and_then(|l| l.folder), None);
    }

    /// A folders value that isn't a list costs only itself: the private location stays, and no
    /// location was lost, so the file isn't marked incomplete.
    #[test]
    fn a_damaged_folders_value_keeps_the_locations() {
        let file: LocationsFile = serde_json::from_value(json!({
            "version": 1,
            "locations": [{"id": 1, "name": "Home", "lat": 48.85, "lon": 2.35, "radius": 500.0, "private": true}],
            "folders": "oops"
        }))
        .unwrap();
        let (s, dropped) = SavedLocations::load(file, 0);
        assert_eq!(s.len(), 1);
        assert!(dropped > 0 && !s.is_incomplete());
    }

    /// A folder repaired (its parent missing) keeps every location: the file isn't marked incomplete.
    #[test]
    fn a_repaired_folder_link_does_not_mark_the_file_incomplete() {
        let file: LocationsFile = serde_json::from_value(json!({
            "version": 1,
            "locations": [{"id": 1, "name": "Home", "lat": 48.85, "lon": 2.35, "radius": 500.0, "private": true}],
            "folders": [{"id": 5, "name": "Trips", "parent": 99}]
        }))
        .unwrap();
        let (s, dropped) = SavedLocations::load(file, 0);
        assert_eq!((s.len(), dropped), (1, 1));
        assert!(!s.is_incomplete());
    }

    /// A folder whose parent is missing goes to the top level; its child stays inside it,
    /// whichever record comes first.
    #[test]
    fn a_missing_parent_keeps_the_child_link_in_either_order() {
        let child = json!({"id": 2, "name": "Child", "parent": 1});
        let parent = json!({"id": 1, "name": "Parent", "parent": 99});
        for folders in [json!([child.clone(), parent.clone()]), json!([parent.clone(), child.clone()])] {
            let file: LocationsFile = serde_json::from_value(json!({"version": 2, "locations": [], "folders": folders})).unwrap();
            let (s, dropped) = SavedLocations::load(file, 0);
            let at = |id: u64| s.folder(id).map(|f| f.parent);
            assert_eq!((at(1), at(2), dropped), (Some(None), Some(Some(1)), 1), "{folders}");
        }
    }

    /// A loop is broken on the loop itself: a folder hanging off it stays where it was, whichever
    /// record comes first.
    #[test]
    fn a_loop_keeps_the_folder_hanging_off_it_in_either_order() {
        let child = json!({"id": 3, "name": "Child", "parent": 1});
        let a = json!({"id": 1, "name": "A", "parent": 2});
        let b = json!({"id": 2, "name": "B", "parent": 1});
        for folders in [json!([child.clone(), a.clone(), b.clone()]), json!([a.clone(), b.clone(), child.clone()])] {
            let file: LocationsFile = serde_json::from_value(json!({"version": 2, "locations": [], "folders": folders})).unwrap();
            let (s, dropped) = SavedLocations::load(file, 0);
            assert_eq!((s.folder(3).map(|f| f.parent), dropped), (Some(Some(1)), 1), "{folders}");
            assert!(s.folders().iter().all(|f| s.depth(f.id).is_some()), "no loop left: {folders}");
        }
    }
}
