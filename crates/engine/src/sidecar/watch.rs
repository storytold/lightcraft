//! Re-reading XMP sidecars that other apps changed while LightCraft runs (issue #3175; the opt-in
//! `rereadChanged` preference). The host lists the `.xmp` files of the library photos' folders every few
//! seconds (on a worker thread: they may be on a network share) and passes the listing to
//! [`Session::scan_sidecars`], which follows each file's (size, mtime), waits until it has held still for
//! [`SETTLE_SECS`] (sync tools write in several steps), and re-reads the photos it belongs to with
//! `photo.readMetadataFromFile {onlyChanged}`: one undo step, never written back to the sidecar.
//! That read takes each original in full, so the app doesn't do it between two frames: it plans a scan
//! ([`Session::plan_sidecar_scan`]), reads the files on a worker ([`SidecarScan::read_files`]) and commits what
//! came of it ([`Session::finish_sidecar_scan`]).
//!
//! LightCraft's own sidecar writes record their fingerprint ([`Session::note_own_sidecar`]) so they aren't
//! read back. A photo whose own automatic write is still waiting ([`Session::unsaved_sidecars`]) is left
//! alone and reported: what happens when both sides changed is issue #2603's policy.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};

use super::file_path;
use crate::cmd::xmp::{ReadFiles, ReadItem, read_apply, read_plan};
use crate::media::FileProbe;
use crate::{Result, Session};

/// How long a sidecar's (size, mtime) must stay the same before it is read.
pub const SETTLE_SECS: f64 = 3.0;

/// At most this many sidecars are read per scan; the rest wait for the next one (a folder of thousands
/// that arrive together mustn't stall a frame).
const MAX_PER_SCAN: usize = 64;

/// A sidecar's size and modification time (µs since the Unix epoch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fingerprint {
    size: u64,
    mtime_us: u64,
}

#[derive(Clone, Debug)]
struct Watched {
    /// What the last scan saw, and when (the caller's clock, seconds) it first saw exactly that.
    seen: Fingerprint,
    since: f64,
    /// What was last read, or written by LightCraft itself; `None` for a file that appeared after the first scan.
    handled: Option<Fingerprint>,
    /// A skipped photo (pending write) was already mentioned for this `seen`.
    reported: bool,
    /// Since when (the caller's clock) the listings have not shown the file; `None` while they do. An entry
    /// outlives a listing that was taken before the file existed (a worker thread lists, then LightCraft's own
    /// write lands, then the old listing arrives).
    gone_since: Option<f64>,
    /// Reads of this `seen` that failed, and the earliest time (the caller's clock) to try again: the file may
    /// have been unreachable for a moment.
    failures: u32,
    retry_at: f64,
}

/// The sidecars being followed, by path.
#[derive(Debug, Default)]
pub(crate) struct SidecarWatch {
    files: HashMap<String, Watched>,
    /// The first scan only records what is there: sidecars that predate it were not changed "while running".
    primed: bool,
}

/// A scan whose photos have still to be read ([`Session::plan_sidecar_scan`]). Dropped instead of finished, it has
/// dealt with nothing: the next scan finds its sidecars again.
#[derive(Debug)]
pub struct SidecarScan {
    /// The scan's answer so far.
    result: Value,
    /// When it was planned (the caller's clock).
    at: f64,
    /// Each photo to read, with its due sidecars and the version of them it is read for.
    photos: Vec<(u64, Vec<(String, Fingerprint)>)>,
    items: Vec<ReadItem>,
}

impl SidecarScan {
    /// Whether no photo has to be read: [`Session::finish_sidecar_scan`] then needs no files.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Read the planned photos' files. Needs no session: the app does it on a worker thread, with the session's
    /// [`crate::cmd::xmp::read_probe`].
    pub fn read_files(&self, probe: Option<&FileProbe>) -> Vec<ReadFiles> {
        crate::cmd::xmp::read_files(probe, &self.items, &std::sync::atomic::AtomicBool::new(false), &|_| {})
    }
}

/// The `.xmp` files in `folders` with their size and modification time (µs since the Unix epoch): the
/// file-system half of `library.sidecarScan` (the app lists on a worker thread and passes `listing`).
/// A folder that can't be listed is skipped, like a missing file.
pub fn list_sidecars(folders: &[String]) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    for folder in folders {
        let Ok(rd) = std::fs::read_dir(folder) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            if e.file_name().to_string_lossy().starts_with('.') || !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("xmp")) {
                continue;
            }
            if let Some(f) = std::fs::metadata(&path).ok().filter(|m| m.is_file()).and_then(|m| fingerprint(&m)) {
                out.push((path.to_string_lossy().to_string(), f.size, f.mtime_us));
            }
        }
    }
    out
}

fn fingerprint(m: &std::fs::Metadata) -> Option<Fingerprint> {
    let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(Fingerprint { size: m.len(), mtime_us: u64::try_from(mtime.as_micros()).ok()? })
}

/// Seconds on a clock the scans share when the caller gives none (the web has no clock: 0).
pub(crate) fn now_secs() -> f64 {
    #[cfg(not(target_arch = "wasm32"))]
    return std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    #[cfg(target_arch = "wasm32")]
    0.0
}

impl Session {
    /// The folders whose sidecars [`Session::scan_sidecars`] follows: where the library's photos (not their
    /// virtual copies) live. Empty with the preference off.
    pub fn sidecar_watch_folders(&self) -> Vec<String> {
        if !self.xmp.reread_changed {
            return Vec::new();
        }
        let folders: std::collections::BTreeSet<&str> = self
            .catalog
            .photos()
            .filter(|p| p.copy_of.is_none())
            .filter_map(|p| file_path(p))
            .filter_map(|f| Path::new(f).parent()?.to_str())
            .collect();
        folders.into_iter().map(str::to_string).collect()
    }

    /// Remember a sidecar LightCraft just wrote, so the scan doesn't read it back as another app's change.
    pub(crate) fn note_own_sidecar(&mut self, path: &Path) {
        if !self.xmp.reread_changed {
            return;
        }
        let Some(f) = std::fs::metadata(path).ok().and_then(|m| fingerprint(&m)) else { return };
        let w = Watched { seen: f, since: 0.0, handled: Some(f), reported: false, gone_since: None, failures: 0, retry_at: 0.0 };
        self.sidecar_watch.files.insert(path.to_string_lossy().to_string(), w);
    }

    /// Remember the sidecars that LightCraft itself moved or copied next to `files` (the photos' new paths): a
    /// rename, a move to another folder, an undo of one, an import that places a photo with its sidecars. The
    /// packets are the ones the library already has (or deliberately left alone): reading them again as another
    /// app's change could put an older sidecar over edits that were never written. Only the library photos at
    /// those paths count, and only the names each of them reads (not the stem sidecar a sibling owns).
    pub(crate) fn note_own_sidecars_of<'a>(&mut self, files: impl IntoIterator<Item = &'a str>) {
        if !self.xmp.reread_changed {
            return;
        }
        let files: HashSet<&str> = files.into_iter().collect();
        let ids: Vec<u64> = self
            .catalog
            .photos()
            .filter(|p| p.copy_of.is_none())
            .filter(|p| file_path(p).is_some_and(|f| files.contains(f)))
            .map(|p| p.id.0)
            .collect();
        self.note_own_sidecars_of_photos(&ids);
    }

    /// [`Session::note_own_sidecars_of`] for the library's photos stored in `dir` or below (a folder renamed or
    /// moved on disk, or put back).
    pub(crate) fn note_own_sidecars_under(&mut self, dir: &str) {
        if !self.xmp.reread_changed {
            return;
        }
        let ids: Vec<u64> = self
            .catalog
            .photos()
            .filter(|p| p.copy_of.is_none())
            .filter(|p| file_path(p).is_some_and(|f| Path::new(f).starts_with(dir)))
            .map(|p| p.id.0)
            .collect();
        self.note_own_sidecars_of_photos(&ids);
    }

    /// Remember the sidecars of the photos `ids` (just imported: the import read their sidecars), by the names
    /// each photo reads: a photo that does not own its stem sidecar (`a.JPG` beside `a.CR3`) never has it noted.
    pub(crate) fn note_own_sidecars_of_photos(&mut self, ids: &[u64]) {
        if !self.xmp.reread_changed {
            return;
        }
        let ids: Vec<lightcraft_catalog::PhotoId> = ids.iter().map(|id| lightcraft_catalog::PhotoId(*id)).collect();
        let lookups = self.sidecar_lookups(&ids);
        let mut paths = Vec::new();
        for (id, lookup) in ids.iter().zip(lookups) {
            if let Some(f) = self.catalog.photo(*id).and_then(|p| file_path(p)) {
                paths.extend(lookup.candidates(f));
            }
        }
        for c in paths {
            self.note_own_sidecar(&c);
        }
    }

    /// One pass of the sidecar watch over `listing` (path, size, mtime µs), at `at` seconds on the caller's
    /// clock. Reads the photos of the sidecars that changed and then held still for [`SETTLE_SECS`].
    /// → `{updated: [id], unchanged, failed: [{id, error}], skipped: [id] (newly left alone), waiting}`
    pub fn scan_sidecars(&mut self, listing: &[(String, u64, u64)], at: f64) -> Result<Value> {
        let scan = self.plan_sidecar_scan(listing, at)?;
        let files = scan.read_files(self.media.file_probe.as_ref());
        self.finish_sidecar_scan(scan, files)
    }

    /// The first half of [`Session::scan_sidecars`]: follow what the listing says and pick the photos to read. No
    /// file-system calls, and nothing in the library changes.
    pub fn plan_sidecar_scan(&mut self, listing: &[(String, u64, u64)], at: f64) -> Result<SidecarScan> {
        let mut scan = SidecarScan {
            result: json!({"updated": [], "unchanged": 0, "failed": [], "skipped": [], "waiting": 0}),
            at,
            photos: Vec::new(),
            items: Vec::new(),
        };
        if !self.xmp.reread_changed {
            self.sidecar_watch = SidecarWatch::default();
            return Ok(scan);
        }
        let primed = self.sidecar_watch.primed;
        let w = &mut self.sidecar_watch;
        w.primed = true;
        let listed: HashSet<&str> = listing.iter().map(|(p, ..)| p.as_str()).collect();
        // a file the listings stop showing is forgotten after a while, not at once: the listing may be older than
        // the sidecar LightCraft wrote or moved meanwhile ([`Session::note_own_sidecar`]). One that was read or
        // written is kept (a few bytes): a folder that was away and comes back unchanged is not news, while a
        // different (size, mtime) still settles and is read.
        // A file that comes back after the listings did not show it has not been seen to hold still: settling
        // starts again (unless it is the version already handled).
        let mut returned: HashSet<String> = HashSet::new();
        w.files.retain(|p, e| {
            if listed.contains(p.as_str()) {
                if e.gone_since.take().is_some() {
                    returned.insert(p.clone());
                }
                return true;
            }
            let away = at - *e.gone_since.get_or_insert(at);
            e.handled.is_some() || away <= 2.0 * SETTLE_SECS
        });
        let mut due: Vec<&str> = Vec::new();
        let mut waiting = 0;
        for (path, size, mtime_us) in listing {
            let f = Fingerprint { size: *size, mtime_us: *mtime_us };
            let entry = w.files.entry(path.clone()).or_insert_with(|| Watched {
                seen: f,
                since: at,
                handled: (!primed).then_some(f),
                reported: false,
                gone_since: None,
                failures: 0,
                retry_at: 0.0,
            });
            if entry.seen != f {
                *entry = Watched { seen: f, since: at, handled: entry.handled, reported: false, gone_since: None, failures: 0, retry_at: 0.0 };
            }
            if entry.handled == Some(f) {
                continue;
            }
            if returned.contains(path) {
                entry.since = at;
            }
            if at - entry.since >= SETTLE_SECS && at >= entry.retry_at {
                due.push(path);
            } else {
                waiting += 1;
            }
        }
        scan.result["waiting"] = json!(waiting);
        due.sort_unstable();
        if due.is_empty() {
            return Ok(scan);
        }

        // the photos behind the due sidecars, by the names each reads (a raw owns `a.xmp`, its JPEG reads
        // `a.JPG.xmp`): only photos in a due folder are looked at
        let due_set: HashSet<&str> = due.iter().copied().collect();
        let dirs: HashSet<&Path> = due.iter().filter_map(|p| Path::new(p).parent()).collect();
        let near: Vec<(lightcraft_catalog::PhotoId, &str)> = self
            .catalog
            .photos()
            .filter(|p| p.copy_of.is_none())
            .filter_map(|p| Some((p.id, file_path(p)?)))
            .filter(|(_, f)| Path::new(f).parent().is_some_and(|d| dirs.contains(d)))
            .collect();
        let lookups = self.sidecar_lookups(&near.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        let mut photos: Vec<(lightcraft_catalog::PhotoId, Vec<&str>)> = Vec::new();
        for ((id, orig), lookup) in near.iter().zip(lookups) {
            let paths: Vec<&str> = lookup.candidates(orig).filter_map(|c| c.to_str().and_then(|c| due_set.get(c).copied())).collect();
            if !paths.is_empty() {
                photos.push((*id, paths));
            }
        }
        photos.sort_unstable_by_key(|(id, _)| id.0);

        let mut skipped = Vec::new();
        // paths with a skipped photo stay due (and are mentioned once)
        let mut held: HashSet<&str> = HashSet::new();
        for (id, paths) in &photos {
            if self.unsaved_sidecars.contains(id) {
                held.extend(paths.iter().copied());
                if paths.iter().any(|p| self.sidecar_watch.files.get(*p).is_some_and(|w| !w.reported)) {
                    skipped.push(id.0);
                }
            }
        }
        // the limit counts what can be read: paths that are held must not use it up
        let chosen: HashSet<&str> = due.iter().copied().filter(|p| !held.contains(p)).take(MAX_PER_SCAN).collect();
        let mut to_read: HashSet<&str> = HashSet::new();
        for (id, paths) in photos.iter().filter(|(id, _)| !self.unsaved_sidecars.contains(id)) {
            let versions: Vec<(String, Fingerprint)> =
                paths.iter().filter(|p| chosen.contains(*p)).filter_map(|p| Some((p.to_string(), self.sidecar_watch.files.get(*p)?.seen))).collect();
            if !versions.is_empty() {
                to_read.extend(paths.iter().copied());
                scan.photos.push((id.0, versions));
            }
        }
        for path in &due {
            if let Some(w) = self.sidecar_watch.files.get_mut(*path) {
                if held.contains(path) {
                    w.reported = true;
                } else if chosen.contains(path) && !to_read.contains(path) {
                    // no photo of the library reads it: this version is dealt with
                    w.handled = Some(w.seen);
                }
            }
        }
        scan.result["skipped"] = json!(skipped);
        if !scan.photos.is_empty() {
            let ids: Vec<u64> = scan.photos.iter().map(|(id, _)| *id).collect();
            scan.items = read_plan(self, &json!({"ids": ids}))?;
        }
        Ok(scan)
    }

    /// The second half of [`Session::scan_sidecars`]: commit what [`SidecarScan::read_files`] read, as one undo step
    /// that is not written back, and remember which versions of the sidecars are dealt with. A photo edited while its
    /// files were read is in `failed`, and its sidecar is read again later. Must run inside a command
    /// (`Session::execute_fn`): that is what keeps auto-write off the sidecars just read.
    pub fn finish_sidecar_scan(&mut self, scan: SidecarScan, files: Vec<ReadFiles>) -> Result<Value> {
        let SidecarScan { mut result, at, photos, .. } = scan;
        if photos.is_empty() {
            return Ok(result);
        }
        let r = read_apply(self, &json!({"onlyChanged": true}), files);
        // a read that failed (the file unreachable for a moment, a partial copy) is tried again, later each time
        let failed: HashSet<u64> = match &r {
            Ok(r) => r["failed"].as_array().into_iter().flatten().filter_map(|e| e["id"].as_u64()).collect(),
            Err(_) => photos.iter().map(|(id, _)| *id).collect(),
        };
        let retry: HashSet<&str> =
            photos.iter().filter(|(id, _)| failed.contains(id)).flat_map(|(_, versions)| versions.iter().map(|(path, _)| path.as_str())).collect();
        let versions: HashMap<&str, Fingerprint> = photos.iter().flat_map(|(_, v)| v.iter().map(|(path, f)| (path.as_str(), *f))).collect();
        for (path, version) in versions {
            // (LightCraft wrote the sidecar itself while the files were read: that version is the one it knows)
            let Some(w) = self.sidecar_watch.files.get_mut(path).filter(|w| w.seen == version) else { continue };
            if retry.contains(path) {
                w.failures += 1;
                w.retry_at = at + (SETTLE_SECS * f64::from(1u32 << w.failures.min(7))).min(300.0);
            } else {
                w.handled = Some(version);
            }
        }
        let r = r?;
        let ids = |k: &str| r[k].as_array().into_iter().flatten().filter_map(|e| e["id"].as_u64()).collect::<Vec<_>>();
        result["updated"] = json!(ids("read"));
        result["unchanged"] = json!(ids("unchanged").len());
        result["failed"] = r["failed"].clone();
        Ok(result)
    }
}
