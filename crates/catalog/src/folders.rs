//! The library's folder tree: where on disk the imported photos live.
//!
//! A *folder* here is a folder holding at least one photo of the library (imported, not deleted,
//! not merely browsed in Local; demo scenes have no folder). The tree lists those folders and the
//! ones above them, with how many photos each holds — its subfolders included, like a year in By
//! Date counts its months. The folders made through LightCraft are listed too, empty or not, with
//! the folders above them (see below); no other folder that holds nothing of the library is.
//!
//! Every folder is a row of its own, the ones above the imported photos included
//! (`/Users` → `me` → `Pictures`), so a row is exactly the folder it names. A folder spelled two
//! ways (`/` or `\`, repeated or trailing separators, `.`) is one folder (see
//! [`crate::query::folder_key`]).
//!
//! Each disk is a *volume*, a top-level row of its own: a drive letter (`D:`), a Windows share
//! (`//server/share`), a mounted disk or share (macOS `/Volumes/tokyo`, Linux `/media/me/usb`,
//! `/mnt/disk`, `/run/user/1000/gvfs/smb-share:…`, `/net/host`) or, for everything else, the
//! startup disk (`/`). Only the spelling of the stored paths tells them apart: no disk is
//! touched, so a share that is asleep or gone lists and counts like one that is there, and the
//! sidebar never waits on the network.
//!
//! Limits of reading only the stored spelling of a path: file names are compared as written
//! (Windows folds case, other systems do not), so on a case-insensitive disk `/Volumes/tokyo` and
//! `/Volumes/TOKYO` are two volumes here; and one place reached by two spellings
//! (`/Volumes/Macintosh HD/Users/me` and `/Users/me`, `/media/me/usb` and `/run/media/me/usb`) is
//! two rows. Each row is still consistent: choosing it shows exactly the photos it counts.
//!
//! A folder is otherwise only where photos are, but the library can also keep a
//! [`FolderRecord`] about it (its colour label, and whether it was made through LightCraft),
//! stored under the folder's identity ([`crate::query::folder_key`]). A folder made through
//! LightCraft has a row (count 0) from the start and for good: it is one row before and after it
//! gains photos, and it stays when they leave. If it is renamed or deleted outside LightCraft its
//! row stays, like any folder of the library whose files are missing: choosing it shows nothing.
//! Undoing its creation removes it, and so does Remove from Library ([`Catalog::folders_unmade_ops`];
//! undo brings it back). The row spells the folder as it was made, or as its move or rename put
//! it (the record's key alone would be lower case on Windows). A record follows its folder
//! when the folder is renamed or moved here ([`Catalog::folder_records_follow`]); one about a
//! folder that no longer holds a photo is kept (undo can bring the photos back) and shows again
//! when the folder does.
//!
//! This is the library's own view of its photos; browsing any folder on disk without importing
//! is Local's job (see [`crate::local`]).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::query::{folder_key, folder_rest, folder_within, key_within, split_path};
use crate::{Catalog, ColorLabel, Op, Source};

/// Folder levels kept per photo. No real path comes near it; a deeper one is counted at its
/// ancestor this many levels down, which bounds the tree's depth (and so every walk of it)
/// whatever a catalog holds.
pub const MAX_DEPTH: usize = 64;

/// One row of the library's folder tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FolderNode {
    /// What the row says: the folder's name; for a volume, its name (`nas`, `D:`,
    /// `//server/share`, `/` for the startup disk).
    pub name: String,
    /// The folder the row stands for, written out from the names of the photos' paths (forward
    /// slashes, no verbatim prefix); hand it back to [`crate::Filter::library_folder`] to see its
    /// photos.
    pub path: String,
    /// Photos in this folder or any folder inside it.
    pub count: usize,
    /// Photos directly in this folder.
    pub own: usize,
    /// A disk rather than a folder in one; its `path` is where it is mounted.
    pub volume: bool,
    /// Whether choosing the row (`Filter::library_folder`) shows exactly its `count` photos. Not
    /// so for the startup disk and for folders that hold other disks (`/Volumes`, `/mnt`…): their
    /// path covers those disks' photos too, so choosing them is not offered.
    pub selectable: bool,
    /// The folder's colour label (see [`FolderRecord`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
    pub children: Vec<FolderNode>,
}

/// What the library keeps about one of its folders beyond the photos in it. A record with
/// nothing in it is not kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRecord {
    /// A colour label, as a photo has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
    /// Where the folder is, as it was spelled when it was made through LightCraft
    /// (`folder.create`), if it was: it has a row in the tree before it holds a photo, and keeps
    /// it after the photos are moved elsewhere. Kept as spelled so the row's path has the folder's
    /// own letter case (the record's key is lower case on Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<String>,
}

impl FolderRecord {
    /// Whether the record says nothing (and so is not kept).
    pub fn is_empty(&self) -> bool {
        self.label.is_none() && self.made.is_none()
    }
}

/// The identity a folder's record is kept under: its [`folder_key`]; `None` for a path that
/// names no folder (empty, relative, `.`).
pub(crate) fn record_key(path: &str) -> Option<String> {
    let key = folder_key(path);
    (split_path(path, true).absolute && !key.is_empty()).then_some(key)
}

/// A folder while the tree is being built (children by identity key).
struct Level {
    name: String,
    path: String,
    own: usize,
    /// How many times collapsed stacks are counted too often by what is straight in here and by each folder below.
    folded: usize,
    volume: bool,
    children: Vec<String>,
}

/// Where a stored folder path lies: its volume and the folder names below it.
struct Placed {
    mount: String,
    volume: String,
    names: Vec<String>,
}

/// A gvfs mount's name made readable: `smb-share:server=tokyo,share=photos` → `photos on tokyo`;
/// any other (`sftp:host=nas`) as it is.
fn mount_name(n: &str) -> String {
    let field = |key: &str| {
        let rest = n.strip_prefix("smb-share:")?;
        rest.split(',').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')).filter(|v| !v.is_empty())
    };
    match (field("share"), field("server")) {
        (Some(share), Some(server)) => format!("{share} on {server}"),
        _ => n.to_string(),
    }
}

/// The volume `dir` lies on and the folder names below it, read the way [`folder_key`] reads a
/// path (so a row and the filter that chooses it never disagree). `None` for a path that is not
/// absolute or names no share.
fn place(dir: &str) -> Option<Placed> {
    let sp = split_path(dir, false);
    let names: Vec<&str> = sp.parts.iter().map(String::as_str).collect();
    let named = |mount: String, volume: &str, used: usize| (mount, volume.to_string(), used);
    let (mount, volume, used) = if sp.prefix.starts_with("//") {
        // `//server/share`: a server alone (no share) is no place to keep photos
        if sp.prefix.ends_with('/') {
            return None;
        }
        named(sp.prefix.clone(), &sp.prefix, 0)
    } else if !sp.prefix.is_empty() {
        named(sp.prefix.clone(), &sp.prefix, 0)
    } else if sp.absolute {
        match names.as_slice() {
            ["Volumes", n, ..] => named(format!("/Volumes/{n}"), n, 2),
            ["run", "media", u, n, ..] => named(format!("/run/media/{u}/{n}"), n, 4),
            ["media", u, n, ..] => named(format!("/media/{u}/{n}"), n, 3),
            ["mnt", n, ..] => named(format!("/mnt/{n}"), n, 2),
            // Linux desktops mount network places per user, naming server and share
            ["run", "user", uid, "gvfs", n, ..] => named(format!("/run/user/{uid}/gvfs/{n}"), &mount_name(n), 5),
            // NFS automounts: Linux `/net/<host>`, macOS `/Network/Servers/<host>`
            ["net", host, ..] => named(format!("/net/{host}"), host, 2),
            ["Network", "Servers", host, ..] => named(format!("/Network/Servers/{host}"), host, 3),
            _ => named("/".to_string(), "/", 0),
        }
    } else {
        return None;
    };
    Some(Placed { mount, volume, names: names.iter().skip(used).take(MAX_DEPTH).map(|n| n.to_string()).collect() })
}

/// The disk or share (`/Volumes/nas`, `D:`, `/` for the startup disk) a file-backed photo is on,
/// from its stored path alone.
pub fn volume_of(p: &crate::Photo) -> Option<String> {
    let Source::File { path } = &p.source else { return None };
    let dir = path.rfind(['/', '\\']).and_then(|i| path.get(..i.max(1)))?;
    place(dir).map(|pl| folder_key(&pl.mount))
}

/// Whether `path` is a whole disk or share (`/`, `C:\`, `\\srv\share`, `/Volumes/nas`), not a
/// folder in one.
pub fn is_disk_root(path: &str) -> bool {
    place(path).is_some_and(|p| p.names.is_empty())
}

/// Whether `path` is the startup disk's root (`/`), whose path also covers every other disk.
pub fn is_startup_disk(path: &str) -> bool {
    place(path).is_some_and(|p| p.names.is_empty() && p.mount == "/")
}

/// Whether `path` is a folder of the startup disk that disks are mounted below (`/mnt`, `/media/me`,
/// `/Volumes`…): it is read as a folder of the startup disk because only the names below it are
/// read as disks, yet a walk of it reaches them. Told from the names alone, as the library tells
/// the disk of a photo; an empty folder made through LightCraft there has no photo to show it.
pub fn holds_disks(path: &str) -> bool {
    if !place(path).is_some_and(|p| p.mount == "/") {
        return false;
    }
    // Names that would put a path below it on a disk of its own. Most mount layouts take any
    // name (`x`); a few have fixed names after the start (`gvfs`, `media`, `user`, `Servers`), so
    // each place such a layout can be entered from (`/run`, `/run/user`, `/run/user/<uid>`,
    // `/Network`…) needs its own tail.
    const TAILS: [&str; 6] = ["x/x/x/x/x", "media/x/x/x", "user/x/gvfs/x/x", "x/gvfs/x/x", "gvfs/x/x", "Servers/x/x"];
    let base = path.trim_end_matches(['/', '\\']);
    // the startup disk's own root is a disk root, which the callers refuse on its own
    if base.is_empty() {
        return false;
    }
    TAILS.iter().any(|tail| place(&format!("{base}/{tail}")).is_some_and(|p| p.mount != "/"))
}

/// A folder named by its last two names (`photos/travel`), so two folders called `travel` are
/// told apart; the path itself when it has no names (`/`).
pub fn folder_label(path: &str) -> String {
    let names: Vec<&str> = path.split(['/', '\\']).filter(|n| !n.is_empty()).collect();
    if names.is_empty() { path.to_string() } else { names.iter().skip(names.len().saturating_sub(2)).copied().collect::<Vec<_>>().join("/") }
}

impl Catalog {
    /// What the library keeps about folder `path`, however it is spelled.
    pub fn folder_record(&self, path: &str) -> Option<&FolderRecord> {
        record_key(path).and_then(|k| self.folder_records.get(&k))
    }

    /// The colour label of folder `path`, however it is spelled.
    pub fn folder_color_label(&self, path: &str) -> Option<ColorLabel> {
        self.folder_record(path).and_then(|r| r.label)
    }

    /// The op that gives folder `path` colour label `label` (`None`: takes it off), keeping the
    /// rest of its record. Applying it checks the path.
    pub fn folder_label_op(&self, path: &str, label: Option<ColorLabel>) -> Op {
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.label = label;
        Op::SetFolderRecord { folder: path.to_string(), record: Some(record) }
    }

    /// The made folders (see [`FolderRecord::made`]) at or inside folder `path`: on the disk
    /// `path` is on, or on any disk with `all_disks` (a folder above disks, `/Volumes`, holds
    /// none of their made folders, as it holds none of their photos).
    fn made_within<'a>(&'a self, path: &str, all_disks: bool) -> impl Iterator<Item = (&'a String, &'a FolderRecord)> {
        let root = record_key(path);
        let mount = place(path).map(|p| folder_key(&p.mount));
        self.folder_records.iter().filter(move |(k, r)| {
            let Some(spelled) = &r.made else { return false };
            root.as_deref().is_some_and(|root| key_within(k, root)) && (all_disks || place(spelled).map(|p| folder_key(&p.mount)) == mount)
        })
    }

    /// Whether folder `path` or a folder inside it was made through LightCraft: the tree lists
    /// `path` as a row then, with or without photos.
    pub fn holds_made_folder(&self, path: &str) -> bool {
        self.made_within(path, false).next().is_some()
    }

    /// The ops that make the library forget that folder `path` and the folders inside it were
    /// made through LightCraft (their rows then show only while they hold photos, like any other
    /// folder); a label stays. `all_disks`: also those on other disks (a whole folder of disks
    /// removed from the library). Empty when none was made.
    pub fn folders_unmade_ops(&self, path: &str, all_disks: bool) -> Vec<Op> {
        self.made_within(path, all_disks)
            .map(|(k, r)| {
                let record = FolderRecord { made: None, ..r.clone() };
                Op::SetFolderRecord { folder: k.clone(), record: Some(record) }
            })
            .collect()
    }

    /// The op that records folder `path` as made through LightCraft, so the tree lists it before
    /// it holds a photo, spelled as `path` is. Its inverse (undo) forgets it again. Applying it
    /// checks the path.
    pub fn folder_made_op(&self, path: &str) -> Op {
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.made = Some(path.to_string());
        Op::SetFolderRecord { folder: path.to_string(), record: Some(record) }
    }

    /// The ops that carry the records of folder `from` and the folders inside it over to `to`
    /// (the same place below it), for a folder renamed or moved on disk: commit them with the
    /// photos' relinks so undo puts both back. Records already at or below `to` are left from a
    /// folder that is no longer there and are dropped (undo restores them). Empty when there is
    /// nothing to carry or drop.
    pub fn folder_records_follow(&self, from: &str, to: &str) -> Vec<Op> {
        self.folder_records_carried(from, to, true)
    }

    /// [`Catalog::folder_records_follow`] for a folder located where it already is on disk
    /// (`folder.updateLocation`): nothing arrived at `to`, the library only learned that the
    /// folder is there. So what it knows about folders at or below `to` (other folders of the
    /// library there) stays; a record carried over onto one of them is merged with it: what the
    /// carried record says wins, what it does not say keeps the value already there.
    pub fn folder_records_located(&self, from: &str, to: &str) -> Vec<Op> {
        self.folder_records_carried(from, to, false)
    }

    fn folder_records_carried(&self, from: &str, to: &str, clear_destination: bool) -> Vec<Op> {
        let (Some(root), Some(dest)) = (record_key(from), record_key(to)) else { return Vec::new() };
        // (the same identity under another spelling, a rename of case only on Windows, still
        // rewrites the spelling a made folder is listed under)
        if root == dest && (from == to || !self.holds_made_folder(from)) {
            return Vec::new();
        }
        // a folder located below itself: what is already at or below `to` belongs to the folders
        // of the library there, not to the folder located, so it is neither carried nor cleared
        // (the record of `from` itself still lands at `to`, merged with the one there)
        let nested = !clear_destination && key_within(&dest, &root);
        let carried = |k: &str| key_within(k, &root) && !(nested && key_within(k, &dest));
        let moved: Vec<(String, FolderRecord)> = self
            .folder_records
            .iter()
            .filter(|(k, _)| carried(k))
            .filter_map(|(k, r)| {
                let rest = folder_rest(k, &root)?;
                let base = dest.trim_end_matches('/');
                let path = if rest.is_empty() { dest.clone() } else { format!("{base}/{}", rest.join("/")) };
                let mut record = r.clone();
                // the spelling a made folder is listed under follows too, as `to` spells its place
                if let Some(spelled) = &r.made
                    && let Some(rest) = folder_rest(spelled, from)
                {
                    let base = to.trim_end_matches(['/', '\\']);
                    record.made = Some(if rest.is_empty() { base.to_string() } else { format!("{base}/{}", rest.join("/")) });
                }
                let key = folder_key(&path);
                // located: the record already at that place is about the folder that is there, so it
                // fills what the carried one does not say (one that is being carried away itself is
                // about a folder that was not there)
                if !clear_destination
                    && !carried(&key)
                    && let Some(there) = self.folder_records.get(&key)
                {
                    record.label = record.label.or(there.label);
                    record.made = record.made.or_else(|| there.made.clone());
                }
                Some((key, record))
            })
            .collect();
        // what was known at the old place goes, and so does what is left at the new one (also
        // when the moved folder carries nothing: the folder now there is not the one it was about)
        let stale = self.folder_records.keys().filter(|k| carried(k) || (clear_destination && key_within(k, &dest)));
        let mut ops: Vec<Op> = stale.map(|k| Op::SetFolderRecord { folder: k.clone(), record: None }).collect();
        ops.extend(moved.into_iter().map(|(k, r)| Op::SetFolderRecord { folder: k, record: Some(r) }));
        ops
    }

    /// The library's volumes with their folders and photo counts: volumes by name
    /// (case-insensitive), each folder with its subfolders the same way. A collapsed stack counts once in each folder
    /// that holds photos of it.
    pub fn folder_tree(&self) -> Vec<FolderNode> {
        // photos per containing folder, as spelled (sorted, so the spelling that names a folder
        // never depends on hash order)
        let mut dirs: BTreeMap<&str, usize> = BTreeMap::new();
        fn dir_of(p: &crate::Photo) -> Option<&str> {
            let Source::File { path } = &p.source else { return None };
            // a photo straight in the root has an empty folder part: the root itself
            path.get(..path.rfind(['/', '\\'])?.max(1)).filter(|_| p.in_library())
        }
        for dir in self.photos().filter_map(|p| dir_of(p)) {
            *dirs.entry(dir).or_default() += 1;
        }
        let mut levels: HashMap<String, Level> = HashMap::new();
        let mut roots: Vec<String> = Vec::new();
        // each folder's place in the tree: the volume's key, then the folders' down to its own
        let mut chains: HashMap<&str, Vec<String>> = HashMap::new();
        // folders made through LightCraft count 0 until photos arrive; read after the photos' own
        // spellings, so a folder that has photos is named as they spell it
        let made = self.folder_records.values().filter_map(|r| r.made.as_deref());
        for (dir, n) in dirs.into_iter().chain(made.map(|spelled| (spelled, 0))) {
            let Some(placed) = place(dir) else { continue };
            let vkey = folder_key(&placed.mount);
            if !levels.contains_key(&vkey) {
                levels.insert(
                    vkey.clone(),
                    Level { name: placed.volume.clone(), path: placed.mount.clone(), own: 0, folded: 0, volume: true, children: Vec::new() },
                );
                roots.push(vkey.clone());
            }
            let mut prefix = if placed.mount == "/" { String::new() } else { placed.mount.clone() };
            let mut parent = vkey.clone();
            let mut chain = vec![vkey];
            for name in &placed.names {
                prefix.push('/');
                prefix.push_str(name);
                let key = folder_key(&prefix);
                if !levels.contains_key(&key) {
                    levels.insert(
                        key.clone(),
                        Level { name: name.clone(), path: prefix.clone(), own: 0, folded: 0, volume: false, children: Vec::new() },
                    );
                    if let Some(l) = levels.get_mut(&parent) {
                        l.children.push(key.clone());
                    }
                }
                parent = key;
                chain.push(parent.clone());
            }
            chains.insert(dir, chain);
            if let Some(l) = levels.get_mut(&parent) {
                l.own += n;
            }
        }
        // a collapsed stack is one photo in every folder that holds some of it: of the photos straight in a folder and of
        // the folders below, all but the first that bring it are one too many
        for stack in self.stacks().filter(|s| s.collapsed) {
            let mut seen: std::collections::HashSet<(&str, &str)> = Default::default();
            let mut brought: HashMap<&str, usize> = HashMap::new();
            for chain in stack.photos.iter().filter_map(|id| chains.get(dir_of(self.photo(*id)?)?)) {
                let below = chain.iter().skip(1).map(String::as_str).map(Some).chain([None]);
                for (folder, next) in chain.iter().zip(below) {
                    // (each photo straight in it counts, a folder below once)
                    if next.is_none_or(|next| seen.insert((folder.as_str(), next))) {
                        *brought.entry(folder.as_str()).or_default() += 1;
                    }
                }
            }
            for (folder, times) in brought {
                if let Some(l) = levels.get_mut(folder) {
                    l.folded += times - 1;
                }
            }
        }
        let order = craft_i18n::Collator::new("und");
        let mut tree: Vec<FolderNode> = roots.iter().filter_map(|k| build(k, &levels, &self.folder_records, &order)).collect();
        sort(&mut tree, &order);
        // a folder that holds another disk's mount covers that disk's photos too
        let mounts: Vec<String> = tree.iter().filter(|v| v.path != "/").map(|v| v.path.clone()).collect();
        mark_selectable(&mut tree, &mounts);
        tree
    }
}

/// The node for `key` with everything below it (at most [`MAX_DEPTH`] deep).
fn build(key: &str, levels: &HashMap<String, Level>, records: &BTreeMap<String, FolderRecord>, order: &craft_i18n::Collator) -> Option<FolderNode> {
    let l = levels.get(key)?;
    let mut children: Vec<FolderNode> = l.children.iter().filter_map(|k| build(k, levels, records, order)).collect();
    sort(&mut children, order);
    let count = (l.own + children.iter().map(|c| c.count).sum::<usize>()).saturating_sub(l.folded);
    Some(FolderNode {
        name: l.name.clone(),
        path: l.path.clone(),
        count,
        own: l.own,
        volume: l.volume,
        selectable: true,
        label: records.get(key).and_then(|r| r.label),
        children,
    })
}

fn mark_selectable(nodes: &mut [FolderNode], mounts: &[String]) {
    for n in nodes {
        n.selectable = !(n.volume && n.path == "/") && (n.volume || !mounts.iter().any(|m| folder_within(m, &n.path)));
        mark_selectable(&mut n.children, mounts);
    }
}

/// Names in the Unicode root order, as people read them: an accented letter beside its plain one (`C`, `Č`, `D`),
/// any case, and runs of digits by value (`Trip 2` before `Trip 10`). Code points put every accented first letter
/// after `z` (#6157).
fn sort(v: &mut [FolderNode], order: &craft_i18n::Collator) {
    order.sort_by_key(v, |n| &n.name);
}
