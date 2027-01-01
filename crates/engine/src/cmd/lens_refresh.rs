//! Lens profiles looked up again when the lens database appears or changes. A photo's lens data is
//! stored when it is imported ([`Photo::embedded_lens`]), so photos imported before the database was there say "no
//! profile" until something reads their file again. When the database arrives (downloaded on the user's request) or is updated,
//! and when "Enable Lens Corrections" is ticked on a photo without a profile, every library raw that has no profile
//! but whose lens the database knows by name is probed again and gets what Reload from Disk would give it: the
//! profile, and the correction switched on where its settings are still what import gave it (an edited photo keeps
//! its settings).
//!
//! Split like [`super::recheck`] so the app probes on a worker thread: [`missing`] lists what to probe (no
//! file-system calls), [`probe`] reads the files without the session, [`apply`] applies the results as LightCraft's
//! own bookkeeping (journaled, not an undo step). Agents and tests use `library.refreshLensProfiles`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize};

use lightcraft_catalog::{Aspects, Catalog, Op, Photo, PhotoId, Source};
use lightcraft_develop::LensSource;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::media::{FileProbe, ProbeInfo};
use crate::{Result, Session};

// A pending replacement can also carry one ordinary miss for another database.
const REPLACEMENT_PENDING: &str = "replacement-pending:";

// The merge flag is a fact about the file, independent of database coverage. Keep
// it with the lens checks so changing the file invalidates both, even on relink.
const MERGED: &str = "merged-dng:";
const SINGLE: &str = "single-dng:";
// A lookup or merge check found another file than the record describes. This is not a merge
// flag: it only keeps sweeps from reading that file again to look for one.
const CHANGED: &str = "changed-dng:";

fn panorama_check(checked: &str) -> (Option<bool>, &str) {
    if let Some(rest) = checked.strip_prefix(MERGED) {
        (Some(true), rest)
    } else if let Some(rest) = checked.strip_prefix(SINGLE) {
        (Some(false), rest)
    } else {
        (None, checked.strip_prefix(CHANGED).unwrap_or(checked))
    }
}

/// What the stamp says about the file itself, ahead of its lookup stamps.
fn file_mark(checked: &str) -> &str {
    let (_, stamps) = panorama_check(checked);
    checked.strip_suffix(stamps).unwrap_or_default()
}

pub(crate) fn import_check(panorama: Option<bool>) -> String {
    match panorama {
        Some(true) => MERGED,
        Some(false) => SINGLE,
        None => "",
    }
    .to_string()
}

fn lens_checks(checked: &str) -> (Option<&str>, &str) {
    let (_, checked) = panorama_check(checked);
    match checked.strip_prefix(REPLACEMENT_PENDING) {
        Some(stamps) => {
            let (pending, miss) = stamps.split_once('|').unwrap_or((stamps, ""));
            (Some(pending), miss)
        }
        None => (None, checked),
    }
}

fn lens_check_value(pending: Option<&str>, miss: &str) -> String {
    match pending {
        Some(stamp) if !miss.is_empty() && miss != stamp => format!("{REPLACEMENT_PENDING}{stamp}|{miss}"),
        Some(stamp) => format!("{REPLACEMENT_PENDING}{stamp}"),
        None => miss.to_string(),
    }
}

pub(crate) fn without_lens_miss(checked: &str, same_bytes: bool) -> Option<String> {
    if checked.is_empty() {
        return None;
    }
    let mark = if same_bytes { file_mark(checked) } else { "" };
    let (pending, _) = lens_checks(checked);
    let next = mark.to_string() + &lens_check_value(pending, "");
    (next != checked).then_some(next)
}

/// Reload knows the file it is switching to. Keep any queued replacement, but
/// only carry a previous miss across a read that leaves the lookup inputs intact.
pub(super) fn reloaded_check(checked: &str, panorama: Option<bool>, changed: bool) -> String {
    let (pending, miss) = lens_checks(checked);
    import_check(panorama) + &lens_check_value(pending, if changed { "" } else { miss })
}

/// A photo to probe again, and its file when listed (a result for a photo moved meanwhile is dropped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub id: PhotoId,
    pub path: String,
    /// The database it is looked up in ([`crate::lens_profiles::stamp`]): what the photo is stamped with when its
    /// file gives no profile or cannot complete a partial one ([`Photo::lens_checked`]); empty = not stamped.
    pub checked: String,
    /// What a lookup of this file keys on when it is listed ([`lookup_key`]): a result read before that changed
    /// (a reload of the photo or of a virtual copy) is stale and stamps nothing.
    pub lookup: String,
    /// A routine retry for a partial automatic profile can fill a gap but must never remove an existing correction.
    pub complete_only: bool,
    /// A legacy DNG check alone cannot replace a working single-frame profile.
    pub verify_panorama: bool,
    /// A replacement lookup, which can replace or remove a database profile.
    pub replacement: bool,
    /// Listed by a library-wide sweep nobody asked for by photo (`ids` `None`). While the library's format upgrade is
    /// deferred, [`apply`] leaves such a photo alone when its lens data needs that upgrade to be saved, so the sweep
    /// never makes a save write the upgrade (or fail trying); it is listed again once the library is upgraded.
    pub automatic: bool,
}

/// A sweep can depend on the whole family. An explicit read only visits copies of the probed file.
#[derive(Default)]
struct Copies {
    by_original: HashMap<PhotoId, Vec<PhotoId>>,
    by_file: HashMap<PhotoId, HashMap<String, Vec<PhotoId>>>,
}

impl Copies {
    fn new(cat: &Catalog) -> Self {
        let mut copies = Self::default();
        for p in cat.photos() {
            if let Some(original) = p.copy_of {
                copies.by_original.entry(original).or_default().push(p.id);
                if let Some(path) = source_file(p) {
                    copies.by_file.entry(original).or_default().entry(path.to_string()).or_default().push(p.id);
                }
            }
        }
        copies
    }

    fn other_ids(&self, p: &Photo, file: Option<&str>) -> impl Iterator<Item = PhotoId> + '_ {
        let original = p.copy_of.unwrap_or(p.id);
        let siblings = match file {
            Some(path) => self.by_file.get(&original).and_then(|files| files.get(path)),
            None => self.by_original.get(&original),
        };
        let id = p.id;
        p.copy_of.into_iter().chain(siblings.into_iter().flatten().copied()).filter(move |&sibling| sibling != id)
    }
}

fn source_file(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

/// Explicit lookups can also read and stamp photos browsed under Local (#6010).
fn lookup_file(p: &Photo, automatic: bool) -> Option<&str> {
    if automatic { p.library_file() } else { source_file(p).filter(|_| !p.deleted && p.develops_raw()) }
}

/// Replacements, explicit lookups and panorama checks only use photos sharing the file.
/// A probe of a relinked copy can finish in a later batch than the original.
/// Duplicating existing lookup inputs leaves the key unchanged.
fn lookup_key(cat: &Catalog, p: &Photo, copies: &Copies, item: &Missing) -> String {
    // Ordinary explicit reads protect existing profiles when applying the result to each photo.
    let automatic = item.automatic;
    let include_profile = automatic || item.replacement;
    let whole_family = automatic && !item.replacement && !item.verify_panorama;
    let inputs = lookup_inputs(p, automatic, include_profile);
    let path = lookup_file(p, automatic);
    let mut distinct: Vec<_> = copies
        .other_ids(p, if whole_family { None } else { path })
        .filter_map(|id| cat.photo(id))
        .filter(|copy| whole_family || lookup_file(copy, automatic) == path)
        .map(|copy| lookup_inputs(copy, automatic, include_profile))
        .filter(|copy| *copy != inputs)
        .collect();
    distinct.sort_unstable();
    distinct.dedup();
    let mut key = inputs;
    for copy in distinct {
        key.push(';');
        key.push_str(&copy);
    }
    key
}

fn lookup_inputs(p: &Photo, automatic: bool, include_profile: bool) -> String {
    let m = &p.meta;
    format!(
        "{:?}|{:?}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        lookup_file(p, automatic),
        p.content_hash,
        p.file_size,
        m.camera,
        m.lens_make,
        m.lens,
        m.focal_mm,
        panorama_check(&p.lens_checked).0,
        (include_profile && p.embedded_lens.is_some()).then(|| crate::media::lens_key(p))
    )
}

fn partial(p: &Photo) -> bool {
    p.embedded_lens.as_deref().is_some_and(|l| l.source == LensSource::Database && l.warp.is_some() != l.vignette.is_some())
}

fn database_profile(p: &Photo) -> bool {
    p.embedded_lens.as_deref().is_some_and(|l| l.source == LensSource::Database)
}

// Before the merge flag was read a DNG could have acquired even a complete
// profile. Don't use the current database's coverage as evidence about that file.
fn unchecked_dng(p: &Photo) -> bool {
    database_profile(p) && p.format.eq_ignore_ascii_case("dng") && file_mark(&p.lens_checked).is_empty()
}

/// A name match can rule out a second correction without opening the raw. The fit itself depends on the shot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Coverage {
    Unknown,
    Known,
    WarpAndVignette,
}

pub(crate) fn coverage(db: &lightcraft_lensdb::LensDb, camera: &str, lens_make: &str, lens: &str) -> Coverage {
    match crate::lens_profiles::profile_for(db, camera, lens_make, lens) {
        Some(p) if !p.vignetting.is_empty() && ((p.rectilinear && !p.distortion.is_empty()) || !p.tca.is_empty()) => Coverage::WarpAndVignette,
        Some(_) => Coverage::Known,
        // A compact with several possible lenses needs its file's lens specification to pick one.
        None if lens.is_empty() && crate::lens_profiles::has_built_in_lens(db, camera) => Coverage::Known,
        None => Coverage::Unknown,
    }
}

/// Library raws with a file, no lens profile and a lens the database `db` knows by name, or no lens name and a camera
/// whose built-in lens it knows. Explicit `ids` also allow Local photos and read each file once per virtual-copy
/// family, preferring an eligible original that shares the file. With `again` (the database's files
/// were replaced, or an agent asked for every photo), also list raws with database profiles and raws whose file named no lens at import.
///
/// A library-wide listing (`ids` `None`, not `again`) leaves out the photos whose file was already read against
/// this database and gave no profile ([`Photo::lens_checked`], issue #3767): knowing a lens by name here doesn't
/// mean the file's lookup finds a profile (a Nikon DSLR's lens specification needs a profile named exactly by it,
/// a shot needs a focal length, a profile a usable calibration, ...), and such a file would otherwise be read again
/// every time a library opens. Photos asked for by id (Enable Lens Corrections ticked) are read regardless.
/// A sweep checks old DNG database profiles once for a panorama merge. It also
/// retries automatic profiles with only warp or only shading if the database offers both. A failed
/// fit is remembered just like a miss. File corrections and manually chosen profiles never enter this retry.
/// No file-system calls.
pub fn missing(cat: &Catalog, db: &lightcraft_lensdb::LensDb, ids: Option<&[PhotoId]>, again: bool) -> Vec<Missing> {
    missing_with(cat, ids, again, &crate::lens_profiles::stamp(db), |camera, lens_make, lens| coverage(db, camera, lens_make, lens))
}

/// [`missing`], with `checked` the database's stamp ([`crate::lens_profiles::stamp`]) and `known(camera, lens_make, lens)` saying
/// whether the database knows a lens by name, or for an empty `lens` the camera's built-in lens. `known` is asked once
/// per distinct (camera, lens maker, lens) triple in a call, hit or miss, and its answer reused for every photo with that
/// triple, virtual copies included: each search scores every lens in the database, and a large library shares a handful
/// of triples (#3999). The answers live only for this call, so the next call (a database loaded or replaced meanwhile) asks
/// again.
pub(crate) fn missing_with(
    cat: &Catalog,
    ids: Option<&[PhotoId]>,
    again: bool,
    checked: &str,
    known: impl FnMut(&str, &str, &str) -> Coverage,
) -> Vec<Missing> {
    list_missing(cat, ids, again, false, checked, &Copies::new(cat), known)
}

fn list_missing<'a>(
    cat: &'a Catalog,
    ids: Option<&[PhotoId]>,
    again: bool,
    resume_pending: bool,
    checked: &str,
    copies: &Copies,
    mut known: impl FnMut(&str, &str, &str) -> Coverage,
) -> Vec<Missing> {
    let mut triples: HashMap<(&str, &str, &str), Coverage> = HashMap::new();
    let requested = ids.map(|ids| ids.iter().copied().collect::<HashSet<_>>());
    let automatic = requested.is_none();
    let sweep = automatic && !again;
    let mut database_files = HashMap::new();
    let mut candidate = |p: &'a Photo, path: &'a str| {
        let (camera, lens_make, lens) = (p.meta.camera.as_str(), p.meta.lens_make.trim(), p.meta.lens.trim());
        let (pending, miss) = lens_checks(&p.lens_checked);
        let resume = resume_pending && pending == Some(checked);
        // An ordinary read can leave an old database profile on a same-file copy even if the root has none.
        let replacement = (again || resume)
            && (database_profile(p)
                || (p.embedded_lens.is_none() && (pending.is_some() || lens.is_empty()))
                || *database_files.entry((p.copy_of.unwrap_or(p.id), path)).or_insert_with(|| {
                    copies
                        .other_ids(p, Some(path))
                        .filter_map(|id| cat.photo(id))
                        .any(|copy| lookup_file(copy, automatic) == Some(path) && database_profile(copy))
                }));
        if sweep && !replacement && (miss == checked || panorama_check(&p.lens_checked).0 == Some(true)) {
            return None;
        }
        let mut coverage = || *triples.entry((camera, lens_make, lens)).or_insert_with(|| known(camera, lens_make, lens));
        let eligible = replacement
            || match &p.embedded_lens {
                None => coverage() != Coverage::Unknown,
                Some(_) => sweep && partial(p) && coverage() == Coverage::WarpAndVignette,
            };
        eligible.then_some(replacement)
    };

    let mut seen_originals = HashSet::new();
    let mut seen_files = HashSet::new();
    cat.photos()
        .filter(|p| requested.as_ref().is_none_or(|ids| ids.contains(&p.id)))
        .filter_map(|requested| {
            let original = requested.copy_of.and_then(|id| cat.photo(id)).map(|p| &**p);
            let mut verify_panorama = false;
            let (p, path, replacement) = if sweep
                && requested.copy_of.is_some()
                && unchecked_dng(requested)
                && original.is_none_or(|p| lookup_file(p, true) != lookup_file(requested, true))
            {
                // A relinked copy has its own merge flag. Probe each distinct
                // file once, even if several copies now point to it.
                let path = lookup_file(requested, true)?;
                if !seen_files.insert((requested.copy_of.unwrap_or(requested.id), path)) {
                    return None;
                }
                verify_panorama = true;
                (&**requested, path, false)
            } else if automatic {
                let p = original.unwrap_or(requested);
                if !p.develops_raw() || !seen_originals.insert(p.id) {
                    return None;
                }
                let path = lookup_file(p, true)?;
                if let Some(replacement) = candidate(p, path) {
                    (p, path, replacement)
                } else if sweep
                    && (unchecked_dng(p)
                        || copies
                            .other_ids(p, Some(path))
                            .filter_map(|id| cat.photo(id))
                            .any(|copy| lookup_file(copy, true) == Some(path) && unchecked_dng(copy)))
                {
                    verify_panorama = true;
                    (p, path, false)
                } else {
                    return None;
                }
            } else {
                let path = lookup_file(requested, false)?;
                let file = (requested.copy_of.unwrap_or(requested.id), path);
                if seen_files.contains(&file) {
                    return None;
                }
                let preferred = original
                    .filter(|p| lookup_file(p, false) == Some(path) && super::convert::shares_reload_source(requested, p))
                    .and_then(|p| candidate(p, path).map(|replacement| (p, replacement)));
                let (p, replacement) = preferred.or_else(|| candidate(requested, path).map(|replacement| (&**requested, replacement)))?;
                seen_files.insert(file);
                (p, path, replacement)
            };
            let mut item = Missing {
                id: p.id,
                path: path.to_string(),
                checked: checked.to_string(),
                lookup: String::new(),
                complete_only: sweep && !verify_panorama && !replacement && p.embedded_lens.is_some(),
                verify_panorama,
                replacement,
                automatic,
            };
            item.lookup = lookup_key(cat, p, copies, &item);
            Some(item)
        })
        .collect()
}

type Probed = (Missing, std::result::Result<ProbeInfo, String>);

/// A lens refresh planned once, with bounded reads and journal commits.
pub struct Plan {
    remaining: std::vec::IntoIter<Missing>,
    copies: Copies,
    revision: u64,
}

impl Plan {
    /// An automatic desktop sweep can resume unfinished replacements for this database. Explicit plans only queue
    /// work in memory.
    pub fn new(s: &mut Session, db: &lightcraft_lensdb::LensDb, ids: Option<&[PhotoId]>, again: bool) -> Result<Self> {
        let copies = Copies::new(&s.catalog);
        let checked = crate::lens_profiles::stamp(db);
        let items =
            list_missing(&s.catalog, ids, again, ids.is_none(), &checked, &copies, |camera, lens_make, lens| coverage(db, camera, lens_make, lens));
        if again && ids.is_none() {
            // Record the queue before any worker starts so even batches never handed to a
            // worker stay eligible when this library is opened again.
            for batch in items.chunks(crate::import::batch_size()) {
                let ops: Vec<_> = batch
                    .iter()
                    .filter(|item| item.replacement)
                    .filter_map(|item| {
                        let p = s.catalog.photo(item.id)?;
                        let (_, miss) = lens_checks(&p.lens_checked);
                        let pending = file_mark(&p.lens_checked).to_string() + &lens_check_value(Some(&checked), miss);
                        (p.lens_checked != pending).then_some(Op::SetLensChecked { id: item.id, checked: pending })
                    })
                    .collect();
                if !ops.is_empty() {
                    s.apply_system(Op::Batch { ops })?;
                }
            }
        }
        Ok(Self { remaining: items.into_iter(), copies, revision: s.catalog.revision })
    }

    pub fn len(&self) -> usize {
        self.remaining.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub(crate) fn next_batch(&mut self) -> Vec<Missing> {
        self.remaining.by_ref().take(crate::import::batch_size()).collect()
    }

    /// Hand off the next batch, advancing only if the worker actually started.
    pub fn try_start_batch<E>(&mut self, start: impl FnOnce(Vec<Missing>) -> std::result::Result<(), E>) -> std::result::Result<(), E> {
        let count = self.len().min(crate::import::batch_size());
        start(self.remaining.as_slice()[..count].to_vec())?;
        self.remaining.by_ref().take(count).for_each(drop);
        Ok(())
    }

    pub fn apply(&mut self, s: &mut Session, mut results: Vec<Probed>) -> Result<Vec<PhotoId>> {
        // A copy can be created, removed or relinked while the worker reads.
        if s.catalog.revision != self.revision
            && s.catalog.photos_changed_since(self.revision, Aspects::PRESENCE.with(Aspects::FILE)).is_none_or(|ids| !ids.is_empty())
        {
            self.copies = Copies::new(&s.catalog);
        }
        // A newer replacement can take over the queue without changing a photo's profile yet.
        results.retain(|(item, _)| {
            !item.automatic
                || !item.replacement
                || s.catalog.photo(item.id).and_then(|p| lens_checks(&p.lens_checked).0) == Some(item.checked.as_str())
        });
        let found = apply_with_copies(s, results, &self.copies);
        self.revision = s.catalog.revision;
        found
    }
}

/// Probe each listed photo's file as Reload would. Doesn't touch the session.
pub fn probe(probe: &FileProbe, list: Vec<Missing>) -> Vec<Probed> {
    probe_batch(probe, list, &AtomicUsize::new(0), &AtomicBool::new(false))
}

/// Probe a batch off the session, counting attempts and stopping between files. Unread files
/// return errors just like failed reads, so neither can be marked as checked.
pub fn probe_batch(probe: &FileProbe, list: Vec<Missing>, done: &AtomicUsize, cancel: &AtomicBool) -> Vec<Probed> {
    let paths: Vec<String> = list.iter().map(|x| x.path.clone()).collect();
    list.into_iter().zip(crate::import::probe_all(Some(probe), &paths, done, cancel)).collect()
}

/// Apply [`probe`]'s results: each photo and its copies that share the file get the lens data it gives now, in one batch
/// that is journaled but isn't an undo step: a profile found (or a different one from a replaced database), a
/// database profile the database no longer gives removed, and the lens's name where the catalog had none. A file read
/// whole that gave no profile or could not complete a partial one stamps its photos with the database it was read against ([`Missing::checked`]); a
/// result that couldn't be read stamps nothing (it is tried again next time). An [`Missing::automatic`] result whose
/// lens data the library's journal can't hold before its deferred format upgrade is skipped whole (no lens data, name
/// or stamp). Returns the photos that gained or
/// changed a profile.
pub fn apply(s: &mut Session, results: Vec<Probed>) -> Result<Vec<PhotoId>> {
    let copies = Copies::new(&s.catalog);
    apply_with_copies(s, results, &copies)
}

fn apply_with_copies(s: &mut Session, results: Vec<Probed>, copies: &Copies) -> Result<Vec<PhotoId>> {
    let mut ops = Vec::new();
    let mut found = Vec::new();
    let mut changed = Vec::new();
    for (item, info) in results {
        let Ok(info) = info else { continue };
        // The listed photo must still use the probed path and be eligible for this lookup.
        let path = Some(item.path.as_str());
        let Some(root) = s.catalog.photo(item.id).filter(|p| lookup_file(p, item.automatic) == path) else {
            continue;
        };
        // The file's lookup inputs changed while it was read, so it can't vouch for the new one.
        let stale = !item.lookup.is_empty() && lookup_key(&s.catalog, root, copies, &item) != item.lookup;
        let fresh = !stale && info.preview_only.is_none();
        // Explicit reads must still match the catalog. Retries of working profiles also require a full read.
        if (!item.automatic && stale) || ((item.complete_only || item.replacement || item.verify_panorama) && !fresh) {
            continue;
        }
        let merged = info.panorama == Some(true);
        let file_profile = info.embedded_lens.is_some_and(|lens| lens.source == LensSource::File);
        let incomplete = item.complete_only
            && !merged
            && !info.embedded_lens.as_ref().is_some_and(|l| l.source == LensSource::Database && l.warp.is_some() && l.vignette.is_some());
        let family = std::iter::once(item.id).chain(copies.other_ids(root, path));
        let mut root_miss = None;
        let mut verify_root = false;
        let mut family_complete = true;
        for id in family {
            let Some(p) = s.catalog.photo(id) else { continue };
            if source_file(p) != path || (item.automatic && p.local) {
                continue;
            }
            // An ordinary sweep can update a same-file copy in Recently Deleted. Explicit reads, stamps and retries require eligibility.
            let in_scope = lookup_file(p, item.automatic) == path;
            if (item.replacement || item.verify_panorama || !item.automatic) && !in_scope {
                continue;
            }
            // A negative is evidence too, but never a reason to recompute an
            // ordinary working profile. Don't certify changed files or previews.
            // Any other read takes the ordinary path, which records no merge flag for them.
            // A database replacement does even for a merged file, or it would stay queued.
            let checks_panorama = item.verify_panorama || (merged && !item.replacement);
            if checks_panorama && !certifies(p, &info, fresh) {
                family_complete &= !in_scope;
                // A replaced file still counts as read, or every open reads it again.
                if in_scope && fresh && !info.sparse_header && !same_file(p, &info) {
                    if !item.verify_panorama {
                        record_lookup(p, &item, true, fresh, false, &info, &mut ops);
                    } else if unchecked_dng(p) {
                        // A merge check looks up no profile: its miss and queued replacement stay.
                        ops.push(Op::SetLensChecked { id: p.id, checked: format!("{CHANGED}{}", p.lens_checked) });
                    }
                }
                continue;
            }
            if item.verify_panorama && info.panorama.is_none() {
                continue;
            }
            let from_database = database_profile(p);
            // A lookup by id keeps a database profile; the guard below leaves its check to a sweep.
            if checks_panorama && (item.automatic || !from_database) {
                if id == item.id {
                    verify_root = true;
                } else if in_scope {
                    match check_panorama(s, p, &info, &item, true, &mut ops) {
                        Some(true) => {
                            changed.push(id);
                            if file_profile {
                                found.push(id);
                            }
                        }
                        Some(false) => {}
                        None => family_complete = false,
                    }
                }
                continue;
            }
            if p.embedded_lens.is_some() && !(from_database && (item.complete_only || item.replacement)) {
                family_complete &= !(in_scope && from_database);
                if id == item.id && item.replacement {
                    root_miss = Some(info.embedded_lens.is_none());
                }
                continue;
            }
            let can_apply = !item.complete_only || (in_scope && can_complete(p, &info));
            if can_apply {
                let Some(lens_changed) = apply_photo_lookup(s, p, &info, item.automatic, incomplete, &mut ops) else {
                    family_complete &= !in_scope;
                    continue;
                };
                if lens_changed {
                    changed.push(id);
                    if info.embedded_lens.is_some() && (!merged || file_profile) {
                        found.push(id);
                    }
                }
            } else {
                family_complete &= !(in_scope && from_database);
                // A partial photo whose file changed on disk (another hash or size) can't take this read's data. Stamp it
                // like a full read that could not complete the profile, or every library open reads the raw again.
                if !partial(p) {
                    continue;
                }
            }
            let missed = !can_apply || incomplete || info.embedded_lens.is_none();
            if id == item.id {
                root_miss = Some(missed);
            } else if in_scope {
                record_lookup(p, &item, missed, fresh, can_apply, &info, &mut ops);
            }
        }
        // The root's pending replacement includes any database profiles the read left alone on same-file copies.
        if verify_root {
            if check_panorama(s, root, &info, &item, family_complete, &mut ops) == Some(true) {
                changed.push(item.id);
                if file_profile {
                    found.push(item.id);
                }
            }
        } else if let Some(missed) = root_miss {
            record_lookup(root, &item, missed, fresh, family_complete, &info, &mut ops);
        }
    }
    if !ops.is_empty() {
        s.apply_system(Op::Batch { ops })?;
    }
    for id in &changed {
        s.media.forget_pixels(*id);
    }
    Ok(found)
}

/// Only a whole read of the file the record describes says whether that record is merged.
fn certifies(p: &Photo, info: &ProbeInfo, fresh: bool) -> bool {
    fresh && !info.sparse_header && matches_probe(p, info)
}

fn matches_probe(p: &Photo, info: &ProbeInfo) -> bool {
    if super::missing::stored_hash(p).is_some() && info.content_hash.is_none() {
        return false;
    }
    same_file(p, info)
}

/// A verification sweep preserves pending work. A full explicit lookup
/// can also settle a replacement for the database it actually read.
fn check_panorama(s: &Session, p: &Photo, info: &ProbeInfo, item: &Missing, complete: bool, ops: &mut Vec<Op>) -> Option<bool> {
    let file_profile = info.embedded_lens.is_some_and(|lens| lens.source == LensSource::File);
    let changed = if info.panorama == Some(true) && (database_profile(p) || (p.embedded_lens.is_none() && file_profile)) {
        apply_photo_lookup(s, p, info, item.automatic, false, ops)?
    } else {
        false
    };
    let (old, stamps) = panorama_check(&p.lens_checked);
    let (pending, miss) = lens_checks(&p.lens_checked);
    if complete && !item.automatic && info.panorama == Some(true) && pending == Some(item.checked.as_str()) {
        let checked = import_check(info.panorama) + miss;
        ops.push(Op::SetLensChecked { id: p.id, checked });
    } else if old != info.panorama {
        let checked = import_check(info.panorama) + stamps;
        ops.push(Op::SetLensChecked { id: p.id, checked });
    }
    Some(changed)
}

/// Append lens and name changes. A deferred journal upgrade leaves the photo untouched.
fn apply_photo_lookup(s: &Session, p: &Photo, info: &ProbeInfo, automatic: bool, incomplete: bool, ops: &mut Vec<Op>) -> Option<bool> {
    let filtered;
    let info = if info.panorama == Some(true) && info.embedded_lens.is_some_and(|lens| lens.source == LensSource::Database) {
        filtered = ProbeInfo { embedded_lens: None, ..info.clone() };
        &filtered
    } else {
        info
    };
    let lens = if incomplete { Vec::new() } else { crate::cmd::convert::lens_ops(p.id, p, info) };
    if automatic && !lens.is_empty() && s.library.as_ref().is_some_and(|lib| lib.journal().needs_snapshot_for(&lens)) {
        return None;
    }
    let changed = !lens.is_empty();
    ops.extend(lens);
    let named = info.meta.lens.trim();
    if p.meta.lens.trim().is_empty() && !named.is_empty() {
        let mut meta = p.meta.clone();
        meta.lens = named.to_string();
        ops.push(Op::SetMeta { id: p.id, meta: Box::new(meta) });
    }
    Some(changed)
}

fn record_lookup(p: &Photo, item: &Missing, missed: bool, fresh: bool, replacement_complete: bool, info: &ProbeInfo, ops: &mut Vec<Op>) {
    let (mut pending, _) = lens_checks(&p.lens_checked);
    let matching = pending == Some(item.checked.as_str());
    let settled = fresh && replacement_complete && !(item.complete_only && missed);
    // A full replacement can supersede an older database's queue. Ordinary reads can only finish a matching one.
    if (pending.is_some() && !fresh) || (matching && !settled) {
        return;
    }
    if settled && (item.replacement || matching) {
        pending = None;
    }
    let miss = if fresh && missed { item.checked.as_str() } else { "" };
    let panorama = info.panorama.filter(|_| certifies(p, info, fresh));
    let replaced = fresh && !info.sparse_header && !same_file(p, info) && p.format.eq_ignore_ascii_case("dng");
    let mark = if panorama.is_some() {
        import_check(panorama)
    } else if replaced && file_mark(&p.lens_checked).is_empty() {
        CHANGED.to_string()
    } else {
        file_mark(&p.lens_checked).to_string()
    };
    let checked = mark + &lens_check_value(pending, miss);
    if p.lens_checked != checked {
        ops.push(Op::SetLensChecked { id: p.id, checked });
    }
}

fn can_complete(p: &Photo, info: &ProbeInfo) -> bool {
    partial(p) && same_file(p, info)
}

fn same_file(p: &Photo, info: &ProbeInfo) -> bool {
    match (super::missing::stored_hash(p), info.content_hash.as_deref()) {
        (Some(old), Some(new)) => old == new,
        _ => info.file_size == 0 || p.file_size == 0 || info.file_size == p.file_size,
    }
}

/// Why a photo has no lens profile ([`no_profile_reason`]). The Optics panel words each case (and translates it);
/// [`NoProfile::message`] is the English.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoProfile {
    /// A rendered image (a JPEG or HEIF the camera made, a PNG, a TIFF): it never takes one, whatever its lens. Any
    /// correction the camera applied is already in its pixels, so "no profile found" would send the reader looking
    /// for a profile that could not be used.
    RenderedImage,
    /// A raw shown from its embedded preview (a coding not decoded yet): there is no raw development to correct.
    PreviewOnly,
    /// A video.
    Video,
    /// The file says its source frames were already corrected before stitching.
    MergedPanorama,
    /// A raw whose file names no lens.
    NoLens,
    /// A raw whose lens the database has no profile for (the lens, trimmed).
    NotFound(String),
}

impl NoProfile {
    pub fn message(&self) -> String {
        match self {
            NoProfile::RenderedImage => "Lens profiles apply to raw files only. Any correction the camera made is already in this image.".into(),
            NoProfile::PreviewOnly => "Lens profiles apply to raws LightCraft develops. This one is shown from its embedded preview.".into(),
            NoProfile::Video => "Lens profiles apply to photos only.".into(),
            NoProfile::MergedPanorama => "Merged panorama. Skipping the lens profile to avoid correcting the frames twice.".into(),
            NoProfile::NoLens => "This file names no lens.".into(),
            NoProfile::NotFound(lens) => format!("No lens profile found for {lens}."),
        }
    }
}

/// The formats of rendered images, as the catalog names them (the file's extension, upper case). Decided by format,
/// not by [`Photo::kind`] alone: `kind` defaults to `Image`, so a raw whose kind was never probed (an offline SRW or
/// 3FR from a Lightroom catalog, which marks only a fixed list of raw formats) would otherwise be called rendered.
const RENDERED_FORMATS: &[&str] = &["JPG", "JPEG", "PNG", "TIF", "TIFF", "WEBP", "HEIC", "HEIF", "HIF", "AVIF", "JXL", "GIF", "BMP", "PSD", "PSB"];

/// Why a photo has no lens profile, for the Optics panel: `None` when it has one.
pub fn no_profile_reason(p: &Photo) -> Option<NoProfile> {
    use lightcraft_catalog::MediaKind;
    if p.embedded_lens.is_some() {
        return None;
    }
    if p.kind == MediaKind::Video {
        return Some(NoProfile::Video);
    }
    if p.kind == MediaKind::Raw && p.preview_only.is_some() {
        return Some(NoProfile::PreviewOnly);
    }
    if p.kind == MediaKind::Image && RENDERED_FORMATS.contains(&p.format.to_ascii_uppercase().as_str()) {
        return Some(NoProfile::RenderedImage);
    }
    if panorama_check(&p.lens_checked).0 == Some(true) {
        return Some(NoProfile::MergedPanorama);
    }
    let lens = p.meta.lens.trim();
    Some(if lens.is_empty() { NoProfile::NoLens } else { NoProfile::NotFound(lens.to_string()) })
}

fn refresh(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.refreshLensProfiles";
    let fp = super::recheck::file_probe(s).ok_or_else(|| bad(C, "this session has no file access"))?;
    let ids: Option<Vec<PhotoId>> = match p.get("ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(a.iter().map(|v| v.as_u64().map(PhotoId).ok_or_else(|| bad(C, "ids are photo ids"))).collect::<Result<_>>()?),
        Some(_) => return Err(bad(C, "ids is a list of photo ids")),
    };
    let again = match p.get("all") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad(C, "all is true or false")),
    };
    let Some(db) = crate::lens_profiles::database() else {
        return Ok(json!({"checked": 0, "found": [], "database": false}));
    };
    let listed = missing(&s.catalog, &db, ids.as_deref(), again);
    let n = listed.len();
    let found = apply(s, probe(&fp, listed))?;
    Ok(json!({"checked": n, "found": found.iter().map(|i| i.0).collect::<Vec<_>>(), "database": true}))
}

fn download(s: &mut Session, _: &Value) -> Result<Value> {
    const C: &str = "lens.downloadDatabase";
    let dir = crate::lensfun_download::default_dir().ok_or_else(|| bad(C, "this session has no data folder"))?;
    start_download(s, &dir, crate::lensfun_download::mirrors(), crate::lensfun_download::FILES).map_err(|e| bad(C, e))?;
    Ok(json!({"started": true, "dir": dir.to_string_lossy()}))
}

/// Fetch the database into `dir` and select it, so this session reads it once it is in place (a session that
/// selected no database, e.g. a bare headless one, would otherwise download it and go on without it; the user's
/// `LIGHTCRAFT_LENSFUN_DIR` still wins). Until the download is whole the folder has no marker and isn't read.
pub fn start_download(
    s: &mut Session,
    dir: &std::path::Path,
    mirrors: Vec<String>,
    files: &'static [crate::lensfun_download::Pin],
) -> std::result::Result<(), String> {
    let activity = s.activity.clone();
    s.lensfun.start(dir, mirrors, files, &activity)?;
    if crate::lens_profiles::host_dir().as_deref() != Some(dir) {
        crate::lens_profiles::use_dir(Some(dir.to_path_buf()));
    }
    Ok(())
}

fn status(s: &mut Session, _: &Value) -> Result<Value> {
    use crate::lensfun_download::State;
    let state = match s.lensfun.state() {
        State::Idle => json!({"state": "idle"}),
        State::Running { bytes, total } => json!({"state": "running", "bytes": bytes, "total": total}),
        State::Done { files } => json!({"state": "done", "files": files}),
        State::Failed(e) => json!({"state": "failed", "error": e}),
        State::Cancelled => json!({"state": "cancelled"}),
    };
    let dir = crate::lens_profiles::dir();
    let lenses = crate::lens_profiles::database().map_or(0, |db| db.lenses.len());
    Ok(json!({"download": state, "dir": dir.map(|d| d.to_string_lossy().to_string()), "lenses": lenses}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "library.refreshLensProfiles",
            "Look Up Lens Profiles Again",
            [],
            None,
            "{ids?: [photo ids], all?: bool} — Reads again the files of library raws that have no lens profile but whose lens the lens database knows. Explicit ids can also include raws browsed under Local. Each gets the profile its file gives; the correction is switched on where the photo's settings are still as imported. Without ids or all, photos whose file was already read against this database and gave no profile are skipped; each DNG with a database profile not yet checked for a panorama merge is read for that too, and a merged one loses the database profile. With all, also reads raws whose profile came from the database (it may give another, or none) and raws whose file named no lens at import. The app runs this by itself when the database arrives (with all when its files were replaced) and when Enable Lens Corrections is ticked. Not an undo step. → {checked, found: [ids], database: bool}",
            always,
            refresh
        ),
        cmd!(
            "lens.downloadDatabase",
            "Download the Lens Database",
            [],
            None,
            "{} — fetch lensfun's lens database (CC BY-SA 3.0, pinned to one commit, checked file by file) into the app's data folder in the background, with an activity row, and read lens profiles from it once it is in place (unless LIGHTCRAFT_LENSFUN_DIR names another folder); the desktop app offers it on its first launch and in Settings. LIGHTCRAFT_LENSFUN_URL lists other places to fetch the same files from → {started, dir}",
            always,
            download
        ),
        cmd!(
            "lens.databaseStatus",
            "Lens Database Status",
            [],
            None,
            "{} → {download: {state: idle|running|done|failed|cancelled, …}, dir, lenses (in the database in use)}",
            always,
            status
        ),
    ]
}
