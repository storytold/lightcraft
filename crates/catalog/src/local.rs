//! Forgetting untouched Local browse records.
//!
//! Browsing a folder (Local) catalogues its photos as `local` records so they can be shown,
//! rated and edited in place. Most are only ever looked at, and on a large disk they can be most
//! of the catalog. A record is **forgotten** (removed from the catalog, never from the disk —
//! files and XMP sidecars are not touched) when all of these hold:
//!
//! - it is a Local record ([`Photo::local`]) of a file, not deleted, not a virtual copy;
//! - its folder was last browsed more than `days` ago ([`Catalog::last_browsed`]). A folder with
//!   no recorded time (a catalog from before this existed) counts as browsed *now*: it is stamped
//!   with the current time and nothing in it is forgotten this time;
//! - it is **untouched** ([`Photo::untouched_local`]): nothing about it changed since it was
//!   browsed — see below;
//! - nothing refers to it: no album holds it or shows it as cover, no stack holds it, no virtual
//!   copy was made of it; and the caller (the engine) says it isn't in use (visible, selected,
//!   in the undo history, has a smart preview…).
//!
//! **Untouched.** A record catalogued by a browse carries a fingerprint of its whole state at
//! that moment ([`Photo::local_baseline`]). It is untouched while its state still hashes to that
//! fingerprint, i.e. *any* change since — develop settings or history, versions, rating, flag,
//! label, any metadata (title, caption, keywords, location, copyright…), capture time, crop,
//! rename or relink, culling scores, file content — keeps it. A raw's as-shot white balance read
//! again from its file by a decode is the app's own bookkeeping: the baseline follows it (the op
//! says so, from format 34; an older build's write replays as that build applied it).
//! Records without a fingerprint
//! (browsed before fingerprints existed) are judged by their data alone and kept unless every
//! user-editable field is still empty / default: no rating, flag or label; develop settings equal
//! to the import defaults (Remove Hot Pixels on or off, #4255) with no history, versions or edit
//! time; no title, caption, alt text, description, keywords, creator, copyright, rights, location
//! or GPS; no culling scores; no lens profile chosen by hand. When in doubt a record is kept.
//!
//! Browsing the folder again catalogues its files afresh (new records, new fingerprints).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::Serialize;

use crate::{Catalog, Op, Photo, PhotoId, Source};

/// The Local records of some files ([`Catalog::local_records_of`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalRecords {
    /// Only a record of having looked: nothing was changed on them and nothing refers to them.
    pub untouched: Vec<PhotoId>,
    /// Holding something of the person's, with their files.
    pub kept: Vec<(PhotoId, String)>,
}

/// Default for how long a Local folder may go unbrowsed before its untouched records are
/// forgotten (days).
pub const DEFAULT_FORGET_DAYS: u32 = 30;

/// Records removed per logged batch (keeps log lines a reasonable size).
const BATCH: usize = 2000;

/// 64-bit FNV-1a over everything written to it (stable across builds and platforms, unlike
/// `std`'s hasher), so a photo is hashed as it serialises, without a buffer.
struct Fnv(u64);

impl std::io::Write for Fnv {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for b in buf {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The folder a file-backed photo is in (`None` for demo photos).
pub fn folder_of(p: &Photo) -> Option<String> {
    match &p.source {
        // `/` and `\` are both separators whatever the platform (a catalog can move between them)
        Source::File { path } => {
            let key = crate::query::folder_key(path);
            // a drive or share root keeps its trailing `/` in its key (`c:/`, `//srv/share/`)
            key.rsplit_once('/').map(|(dir, _)| if dir.is_empty() { "/".to_string() } else { crate::query::folder_key(&format!("{dir}/")) })
        }
        Source::Demo { .. } => None,
    }
}

impl Photo {
    /// A hash of everything about the photo except [`Photo::local_baseline`] itself and the lens lookup's
    /// bookkeeping ([`Photo::lens_checked`]: a lookup that found nothing changed nothing the user did).
    pub fn fingerprint(&self) -> u64 {
        let mut h = Fnv(0xcbf2_9ce4_8422_2325);
        let r = if self.local_baseline.is_some() || !self.lens_checked.is_empty() {
            let mut p = self.clone();
            p.local_baseline = None;
            p.lens_checked.clear();
            serde_json::to_writer(&mut h, &p)
        } else {
            serde_json::to_writer(&mut h, self)
        };
        // (serialising a photo can't fail; if it ever did, no baseline would match: kept)
        if r.is_err() { 0 } else { h.0 }
    }

    /// Record the current state as the browse baseline (done when a browse catalogues it).
    pub fn set_local_baseline(&mut self) {
        self.local_baseline = None;
        self.local_baseline = Some(self.fingerprint());
    }

    /// Change a fact of the photo's file the app reads itself (its as-shot white balance, read again by a decode or
    /// a reload) with `change`: when `file_fact`, a record still at its browse baseline stays there, the baseline
    /// following the fact, so it stays untouched; one the person changed stays changed. The op says so itself
    /// ([`crate::Op::SetAsShotWb`]'s `file_fact`), so a journal replays to the same baseline, and an op an older build
    /// wrote, without it, replays as that build applied it, as a snapshot it wrote holds it.
    pub(crate) fn following_baseline<T>(&mut self, file_fact: bool, change: impl FnOnce(&mut Photo) -> T) -> T {
        let at_baseline = file_fact && self.local_baseline.is_some_and(|b| b == self.fingerprint());
        let old = change(self);
        if at_baseline {
            self.set_local_baseline();
        }
        old
    }

    /// A Local record nothing was changed on since it was browsed (see the module docs). Says
    /// nothing about albums, stacks or virtual copies referring to it.
    pub fn untouched_local(&self) -> bool {
        if !self.local || self.deleted || self.copy_of.is_some() || self.copy_name.is_some() || folder_of(self).is_none() {
            return false;
        }
        match self.local_baseline {
            Some(b) => self.fingerprint() == b,
            None => self.looks_unedited(),
        }
    }

    /// Every user-editable field is still empty / default (records without a baseline). Remove Hot
    /// Pixels doesn't count: raws catalogued since the box exists start with it on, older ones with it
    /// off (#4255).
    fn looks_unedited(&self) -> bool {
        let m = &self.meta;
        // (built only once the cheaper checks pass: the defaults look the camera up by name)
        let develop_as_imported = || {
            let mut defaults = self.import_defaults();
            defaults.detail.nr_outliers = self.develop.detail.nr_outliers;
            *self.develop == defaults
        };
        self.rating == 0
            && self.flag == crate::Flag::None
            && self.label.is_none()
            && self.edited.is_none()
            && self.history.is_empty()
            && self.versions.is_empty()
            && develop_as_imported()
            && self.analysis.is_none()
            && self.embedded_lens.as_ref().is_none_or(|l| l.source != lightcraft_develop::LensSource::Chosen)
            && m.title.is_empty()
            && m.caption.is_empty()
            && m.alt_text.is_empty()
            && m.extended_description.is_empty()
            && m.keywords.is_empty()
            && m.creator.is_empty()
            && m.film_stock.is_empty()
            && m.film_camera.is_empty()
            && m.film_lens.is_empty()
            && m.copyright.is_empty()
            && m.copyright_status.is_unknown()
            && m.usage_terms.is_empty()
            && m.copyright_url.is_empty()
            && m.location.is_empty()
            && m.city.is_empty()
            && m.state.is_empty()
            && m.country.is_empty()
            && m.country_code.is_empty()
            && m.gps.is_none()
    }
}

/// What forgetting Local records would do / did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgetPlan {
    /// Local records looked at.
    pub local: usize,
    /// Records to forget.
    pub evict: Vec<PhotoId>,
    /// Kept: their folder was browsed within the period (or has no time yet).
    pub kept_recent: usize,
    /// Kept: changed by the user since they were browsed.
    pub kept_touched: usize,
    /// Kept: in an album, a stack, the source of a virtual copy, or in use.
    pub kept_in_use: usize,
    /// Folders with Local records but no last-browsed time: stamped now.
    pub stamp: Vec<String>,
    /// Folders whose last Local record goes: their time is dropped.
    pub unstamp: Vec<String>,
    /// The time stamps are given.
    #[serde(skip)]
    pub now: String,
}

impl ForgetPlan {
    /// The ops that carry the plan out (empty when there is nothing to do).
    pub fn ops(&self) -> Vec<Op> {
        let mut ops: Vec<Op> = self.stamp.iter().map(|f| Op::SetBrowsed { folder: f.clone(), at: Some(self.now.clone()) }).collect();
        ops.extend(self.evict.chunks(BATCH).map(|c| Op::Batch { ops: c.iter().map(|id| Op::RemovePhoto { id: *id }).collect() }));
        ops.extend(self.unstamp.iter().map(|f| Op::SetBrowsed { folder: f.clone(), at: None }));
        ops
    }
}

impl Catalog {
    /// When `folder` was last browsed (ISO 8601), if known.
    pub fn last_browsed(&self, folder: &str) -> Option<&str> {
        self.browsed.get(&crate::query::folder_key(folder)).map(String::as_str)
    }

    /// Folders with a last-browsed time.
    pub fn browsed_folders(&self) -> &BTreeMap<String, String> {
        &self.browsed
    }

    /// The Local records of `files` (paths as stored), for library photos about to point at
    /// those files (a folder located where it was browsed, `folder.updateLocation`): a file has one
    /// record, so the Local one gives way. Told apart: those that are only a record of having
    /// looked (untouched, see the module docs, and nothing refers to them), which can go, and
    /// those that hold something of the person's (a rating, an edit, a place in an album), with
    /// their files. Records in Recently Deleted are not Local records to this.
    pub fn local_records_of(&self, files: &HashSet<String>) -> LocalRecords {
        let mut out = LocalRecords::default();
        if files.is_empty() {
            return out;
        }
        let referenced = self.referenced();
        for p in self.photos.values().filter(|p| p.local && !p.deleted) {
            let Source::File { path } = &p.source else { continue };
            if !files.contains(path) {
                continue;
            }
            if p.untouched_local() && !referenced.contains(&p.id) {
                out.untouched.push(p.id);
            } else {
                out.kept.push((p.id, path.clone()));
            }
        }
        out.untouched.sort_unstable();
        out.kept.sort_unstable();
        out
    }

    /// Plan forgetting untouched Local records whose folder wasn't browsed for `days` days (as of
    /// `now`, ISO 8601). `in_use` keeps records the caller still needs. `days == 0` (never) or an
    /// unreadable `now` forgets nothing. See the module docs.
    pub fn forget_local_plan(&self, now: &str, days: u32, in_use: &dyn Fn(&Photo) -> bool) -> ForgetPlan {
        let mut plan = ForgetPlan { now: now.to_string(), ..Default::default() };
        let now_s = crate::stacks::iso_seconds(now);
        let max_age = i64::from(days) * 86_400;
        let referenced = self.referenced();
        // the fingerprints are the costly part: work them out for the candidates in parallel
        let candidates: Vec<&Photo> = self
            .photos
            .values()
            .filter(|p| p.local && !referenced.contains(&p.id))
            .filter(|p| folder_of(p).and_then(|f| self.browsed.get(&f)).is_some_and(|at| is_old(at, now_s, days, max_age)))
            .map(|p| &**p)
            .collect();
        let untouched: HashSet<PhotoId> = untouched_of(&candidates);
        let mut stamp = BTreeSet::new();
        let mut remaining: BTreeSet<String> = BTreeSet::new();
        for p in self.photos.values().filter(|p| p.local) {
            plan.local += 1;
            let Some(folder) = folder_of(p) else {
                plan.kept_in_use += 1;
                continue;
            };
            let recent = match (self.browsed.get(&folder), now_s) {
                (None, _) => {
                    stamp.insert(folder.clone());
                    true
                }
                (Some(at), _) => !is_old(at, now_s, days, max_age),
            };
            let keep = if recent {
                plan.kept_recent += 1;
                true
            } else if referenced.contains(&p.id) || in_use(p) {
                plan.kept_in_use += 1;
                true
            } else if !untouched.contains(&p.id) {
                plan.kept_touched += 1;
                true
            } else {
                plan.evict.push(p.id);
                false
            };
            if keep {
                remaining.insert(folder);
            }
        }
        plan.stamp = stamp.into_iter().collect();
        plan.unstamp = self.browsed.keys().filter(|f| !remaining.contains(*f)).cloned().collect();
        plan
    }

    /// Of `ids`, the untouched Local records nothing refers to (no album, stack or virtual copy):
    /// the ones [`Catalog::forget_local_plan`] could forget, whatever their folder's time.
    pub fn forgettable_local(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        let referenced = self.referenced();
        let candidates: Vec<&Photo> =
            ids.iter().filter(|id| !referenced.contains(id)).filter_map(|id| self.photos.get(id)).filter(|p| p.local).map(|p| &**p).collect();
        let untouched = untouched_of(&candidates);
        ids.iter().copied().filter(|id| untouched.contains(id)).collect()
    }

    /// Photos an album (as a member or its cover), a stack or a virtual copy refers to.
    fn referenced(&self) -> HashSet<PhotoId> {
        let mut referenced: HashSet<PhotoId> = HashSet::new();
        for a in self.albums.values() {
            referenced.extend(a.photos.iter().copied());
            referenced.extend(a.cover);
        }
        for s in self.stacks.values() {
            referenced.extend(s.photos.iter().copied());
        }
        referenced.extend(self.photos.values().filter_map(|p| p.copy_of));
        referenced
    }
}

/// A folder browsed at `at` is past the period (never when `days` is 0 or a time is unreadable).
fn is_old(at: &str, now_s: Option<i64>, days: u32, max_age: i64) -> bool {
    days > 0 && matches!((now_s, crate::stacks::iso_seconds(at)), (Some(n), Some(a)) if n - a >= max_age)
}

/// The untouched ones among `photos` ([`Photo::untouched_local`]), checked on several threads
/// where there are many.
fn untouched_of(photos: &[&Photo]) -> HashSet<PhotoId> {
    let check = |chunk: &[&Photo]| chunk.iter().filter(|p| p.untouched_local()).map(|p| p.id).collect::<Vec<_>>();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        if threads > 1 && photos.len() >= 256 {
            let size = photos.len().div_ceil(threads);
            return std::thread::scope(|sc| {
                let jobs: Vec<_> = photos.chunks(size).map(|c| sc.spawn(move || check(c))).collect();
                // a job that panicked (it can't) leaves its photos out: they are kept
                jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
            });
        }
    }
    check(photos).into_iter().collect()
}

impl Op {
    /// The op that gives `photo` the metadata `meta`: [`Op::SetCountryCode`] when nothing but the code would change.
    pub fn set_meta(photo: &crate::Photo, meta: crate::Meta) -> Self {
        let mut coded = photo.meta.clone();
        coded.country_code.clone_from(&meta.country_code);
        if coded == meta { Op::SetCountryCode { id: photo.id, code: meta.country_code } } else { Op::SetMeta { id: photo.id, meta: Box::new(meta) } }
    }

    /// Every photo the op refers to.
    pub fn photo_ids(&self, out: &mut impl FnMut(PhotoId)) {
        match self {
            Op::AddPhoto { photo } => out(photo.id),
            Op::RemovePhoto { id }
            | Op::SetRating { id, .. }
            | Op::SetFlag { id, .. }
            | Op::SetLabel { id, .. }
            | Op::SetDevelop { id, .. }
            | Op::SetMeta { id, .. }
            | Op::SetCountryCode { id, .. }
            | Op::SetDeleted { id, .. }
            | Op::SetLocal { id, .. }
            | Op::SetVersions { id, .. }
            | Op::SetHistory { id, .. }
            | Op::PushHistory { id, .. }
            | Op::SetHistoryCursor { id, .. }
            | Op::SetCaptured { id, .. }
            | Op::SetAnalysis { id, .. }
            | Op::SetFile { id, .. }
            | Op::Relink { id, .. }
            | Op::SetContent { id, .. }
            | Op::SetEmbeddedLens { id, .. }
            | Op::SetDngOrigin { id, .. }
            | Op::SetLensChecked { id, .. }
            | Op::SetSidecarReadProfile { id, .. }
            | Op::SetAsShotWb { id, .. }
            | Op::SetSourceWb { id, .. } => out(*id),
            Op::AddAlbum { album } => {
                album.photos.iter().for_each(|p| out(*p));
                album.cover.into_iter().for_each(&mut *out);
            }
            Op::SetAlbumPhotos { photos, .. } | Op::SetAlbumPhotoOrder { order: photos, .. } | Op::SetStack { photos, .. } => {
                photos.iter().for_each(|p| out(*p))
            }
            Op::SetAlbumCover { cover, .. } => cover.iter().for_each(|p| out(*p)),
            Op::AddStack { stack } => stack.photos.iter().for_each(|p| out(*p)),
            Op::Batch { ops } => ops.iter().for_each(|o| o.photo_ids(out)),
            Op::RemoveAlbum { .. }
            | Op::RenameAlbum { .. }
            | Op::MoveAlbum { .. }
            | Op::SetAlbumOrder { .. }
            | Op::SetAlbumRules { .. }
            | Op::RemoveStack { .. }
            | Op::SetLabelName { .. }
            | Op::SetKeyword { .. }
            | Op::SetBrowsed { .. }
            | Op::SetFolderRecord { .. } => {}
        }
    }
}
