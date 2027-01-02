//! Local: browse a folder on disk without adding it to the library (Lightroom's Local tab).
//! The folder's photos are probed in place as `local` photos — only folder views list them —
//! and edits go to the files' XMP sidecars like any photo added in place. "Add to My Photos"
//! makes them ordinary library photos.
//!
//! Each browse records when the folders it listed were browsed. Untouched records of folders
//! not browsed for [`Session::forget_local_days`] are forgotten (when the library opens, or with
//! `library.forgetLocal`); see [`lightcraft_catalog::local`] for what "untouched" means. Files
//! and sidecars on disk are never touched, and browsing the folder again brings them back. A
//! complete browse also forgets at once the untouched records of the folder's files that are gone
//! from the disk (deleted or moved by another app), so the folder shows what is on disk.

use std::path::{Path, PathBuf};

use lightcraft_catalog::query::in_folder;
use lightcraft_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::import::{ImportMode, ImportOptions, import_with};
use crate::{Browse, LibrarySource, Result, Session};

fn browse(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.browse";
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let dir = std::path::absolute(Path::new(path)).map_err(|e| bad(C, e.to_string()))?;
    if !dir.is_dir() {
        return Err(bad(C, format!("{path}: not a folder")));
    }
    // the folder as the listing below names its files (`.` and `..` taken out as the disk resolves them)
    let dir = crate::import::browse_path(&dir).map_err(|e| bad(C, format!("{path}: {e}")))?;
    let dir_s = dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    let subfolders = bool_or(p, "subfolders", s.browse.as_ref().is_some_and(|b| b.subfolders));
    let (mut input, _) = crate::import::ScanInput::new(s, &[]);
    let listing = crate::import::browse_report(&input, &dir.to_string_lossy(), subfolders);
    s.import_probes = input.take_probes();
    let listing = listing.map_err(|e| bad(C, format!("{path}: {e}")))?;
    let mut deferred = Vec::new();
    if let Some(probe) = super::recheck::file_probe(s) {
        let stale = super::recheck::browsed_orfs(s, &listing.files);
        if !stale.is_empty() {
            let checked = super::recheck::probe_job(s, probe, stale)();
            super::recheck::apply(s, checked.results)?;
            deferred = checked.deferred;
        }
    }
    // looking at a folder never brings its deleted photos back (importing the files does)
    let opts = ImportOptions { mode: ImportMode::Add, local: true, on_deleted: crate::import::OnDeleted::Skip, ..Default::default() };
    let report = import_with(s, &listing.files, &opts)?;
    let forgotten =
        if listing.truncated || listing.unreadable > 0 || listing.inaccessible > 0 { 0 } else { forget_gone(s, &dir_s, subfolders, &listing.files) };
    stamp_browsed(s, &dir_s, &listing.files);
    s.browse = Some(Browse { path: dir_s.clone(), subfolders });
    s.source = LibrarySource::Folder;
    s.keep_active_in_view();
    let shown = s.visible().len();
    let mut result = json!({
        "path": dir_s,
        "subfolders": subfolders,
        "photos": shown,
        "new": report.imported.len(),
        "failed": report.failed.len(),
        "forgotten": forgotten,
        "scanLimited": listing.truncated,
        "skipped": {"unreadable": listing.unreadable, "inaccessible": listing.inaccessible},
    });
    if !deferred.is_empty() {
        result["deferred"] = json!(deferred);
    }
    Ok(result)
}

impl Session {
    /// Forget the untouched Local records of files gone from the folder `dir` (with its subfolders when
    /// `subfolders`) that a browse just listed as `files`: what `library.browse` does after reading a folder, for a
    /// UI that reads it on a worker thread instead. Returns how many went.
    pub fn forget_gone_from(&mut self, dir: &str, subfolders: bool, files: &[String]) -> usize {
        forget_gone(self, dir, subfolders, files)
    }
}

/// Local records in the browsed folder whose files are no longer on disk (deleted or moved by
/// another app) and that nothing was changed on are forgotten, as `library.forgetLocal` forgets
/// them: the folder shows what is on disk, not photos that fail to load (and log an error) on
/// every visit (issue #1392). Records the user changed stay, shown as missing, and so do those
/// the session holds (selected, edited, in the undo history) or with a smart preview. Returns how
/// many went.
fn forget_gone(s: &mut Session, dir: &str, subfolders: bool, files: &[String]) -> usize {
    let listed: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    let held = held(s);
    let smart = s.media.smart_dir.clone();
    let gone: Vec<PhotoId> = s
        .catalog
        .photos()
        .filter(|p| p.local && !p.deleted && !held.contains(&p.id))
        // a smart preview may be all that is left of the picture
        .filter(|p| !smart.as_ref().is_some_and(|d| crate::smart::file_path(d, p).exists()))
        .filter(|p| match &p.source {
            // Remove a record only when the file is confirmed missing on disk.
            Source::File { path } => {
                in_folder(path, dir, subfolders) && !listed.contains(path.as_str()) && matches!(Path::new(path).try_exists(), Ok(false))
            }
            Source::Demo { .. } => false,
        })
        .map(|p| p.id)
        .collect();
    if gone.is_empty() {
        return 0;
    }
    let mut forgotten = 0;
    for chunk in s.catalog.forgettable_local(&gone).chunks(2000) {
        let op = Op::Batch { ops: chunk.iter().map(|id| Op::RemovePhoto { id: *id }).collect() };
        match s.catalog.apply(op.clone()) {
            Ok(_) => {
                s.pending_log.push(op);
                forgotten += chunk.len();
            }
            Err(e) => log::warn!("forget Local records of files gone from {dir}: {e}"),
        }
    }
    if forgotten > 0 {
        log::info!("forgot {forgotten} untouched Local record(s) of files gone from {dir}");
    }
    forgotten
}

impl Session {
    /// Record that the folder `root` was browsed now, with the folders of `files` (the photos it showed): what
    /// `library.browse` does after reading a folder, for a UI that reads it on a worker thread instead. Untouched
    /// Local photos are forgotten only from folders not browsed for the set number of days, so a browse that
    /// isn't recorded lets a folder in daily use be forgotten.
    pub fn note_browsed(&mut self, root: &str, files: &[String]) {
        stamp_browsed(self, root, files);
    }
}

/// Folders whose browse time is refreshed at most this often (keeps repeated browsing from
/// growing the log; far finer than the days the eviction counts in).
const RESTAMP_SECS: i64 = 3600;

/// Record that `root` and the folders of `files` were browsed now (journaled, not an undo step).
fn stamp_browsed(s: &mut Session, root: &str, files: &[String]) {
    let now = (s.clock)();
    let now_s = lightcraft_catalog::stacks::iso_seconds(&now);
    let mut folders: std::collections::BTreeSet<String> =
        files.iter().filter_map(|f| Path::new(f).parent().map(|d| d.to_string_lossy().trim_end_matches(['/', '\\']).to_string())).collect();
    folders.insert(root.to_string());
    let ops: Vec<Op> = folders
        .into_iter()
        .filter(|f| {
            let at = s.catalog.last_browsed(f).and_then(lightcraft_catalog::stacks::iso_seconds);
            match (at, now_s) {
                (Some(at), Some(n)) => n - at >= RESTAMP_SECS || n < at,
                _ => true,
            }
        })
        .map(|folder| Op::SetBrowsed { folder, at: Some(now.clone()) })
        .collect();
    if !ops.is_empty() {
        let op = Op::Batch { ops };
        if s.catalog.apply(op.clone()).is_ok() {
            s.pending_log.push(op);
        }
    }
}

/// Photos the session still needs, whatever their state: shown, selected, being edited, or
/// referred to by an undo / redo step.
fn in_use(s: &mut Session) -> std::collections::HashSet<PhotoId> {
    let mut keep = held(s);
    // Missing Photos lists library photos only, never Local records, so it keeps nothing here; and
    // working it out checks every original (minutes on a sleeping NAS when the library opens on it)
    if s.source != crate::LibrarySource::Missing {
        keep.extend(s.visible().iter().copied());
    }
    keep
}

/// Photos the session holds whatever is shown: selected, being edited, or referred to by an undo
/// / redo step.
fn held(s: &Session) -> std::collections::HashSet<PhotoId> {
    let mut keep: std::collections::HashSet<PhotoId> = std::collections::HashSet::new();
    keep.extend(s.selection.ids.iter().copied());
    keep.extend(s.selection.active);
    keep.extend(s.previous_active);
    keep.extend(s.interaction.as_ref().map(|i| i.photo));
    keep.extend(s.before.keys().copied());
    for e in s.undo.iter().chain(s.redo.iter()) {
        e.op.photo_ids(&mut |id| {
            keep.insert(id);
        });
    }
    keep
}

impl Session {
    /// Forget untouched Local records whose folder wasn't browsed for `days` (default
    /// [`Session::forget_local_days`]; 0 = never). With `dry_run`, only report what would go.
    /// Journaled (durable, replayed after a crash) but not an undo step; nothing on disk changes.
    pub fn forget_local(&mut self, dry_run: bool, days: Option<u32>) -> lightcraft_catalog::ForgetPlan {
        let days = days.unwrap_or(self.forget_local_days);
        let now = (self.clock)();
        let keep = in_use(self);
        let smart = self.media.smart_dir.clone();
        let plan = self
            .catalog
            .forget_local_plan(&now, days, &|p| keep.contains(&p.id) || smart.as_ref().is_some_and(|d| crate::smart::file_path(d, p).exists()));
        if dry_run {
            return plan;
        }
        for op in plan.ops() {
            match self.catalog.apply(op.clone()) {
                Ok(_) => self.pending_log.push(op),
                Err(e) => log::warn!("forget Local records: {e}"),
            }
        }
        if !plan.evict.is_empty() {
            log::info!("forgot {} untouched Local record(s) of folders not browsed for {days} days", plan.evict.len());
        }
        plan
    }
}

fn forget_local(s: &mut Session, p: &Value) -> Result<Value> {
    let dry_run = bool_or(p, "dryRun", false);
    let days = match p.get("days") {
        None | Some(Value::Null) => None,
        Some(v) => {
            Some(v.as_u64().ok_or_else(|| bad("library.forgetLocal", "days must be a whole number (0 = never)"))?.min(u64::from(u32::MAX)) as u32)
        }
    };
    let used = days.unwrap_or(s.forget_local_days);
    let plan = s.forget_local(dry_run, days);
    if !dry_run && !plan.evict.is_empty() {
        s.compact_soon();
    }
    Ok(json!({
        "dryRun": dry_run,
        "days": used,
        "local": plan.local,
        "forgotten": plan.evict.len(),
        "keptRecent": plan.kept_recent,
        "keptTouched": plan.kept_touched,
        "keptInUse": plan.kept_in_use,
        "foldersStamped": plan.stamp.len(),
    }))
}

/// The browsed photos among `ids` (default: the selection) become library photos.
fn add_to_library(s: &mut Session, p: &Value) -> Result<Value> {
    let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| s.catalog.photo(*id).is_some_and(|ph| ph.local)).collect();
    if ids.is_empty() {
        return Ok(json!({"added": 0}));
    }
    // joining the library where it is, is adding in place
    let staged = |id: &PhotoId| matches!(s.catalog.photo(*id).map(|p| &p.source), Some(Source::File { path }) if crate::camera_import::holds_staged(Path::new(path)));
    if ids.iter().any(staged) {
        return Err(bad("photo.addToLibrary", crate::camera_import::ADD_REFUSED));
    }
    let n = ids.len();
    let ops = ids.into_iter().map(|id| Op::SetLocal { id, local: false }).collect();
    s.commit("Add to My Photos", Op::Batch { ops })?;
    Ok(json!({"added": n}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "folder.rename",
            "Rename Folder",
            [],
            None,
            "{path, name} — rename a folder on disk (its files and sidecars go along) and relink the photos in it; one undo step (undo renames it back, refused if the old name is taken); refused for the home folder and its Pictures, Desktop and Downloads → {path, relinked (every catalog photo with a file in the folder), inLibrary (of those, the library's photos: not Local-only, not in Recently Deleted, a virtual copy on its original's file not counted again)}",
            always,
            |s, p| {
                s.refuse_while_trashing("folder.rename")?;
                let from = str_param(p, "path").ok_or_else(|| bad("folder.rename", "missing path"))?.trim_end_matches(['/', '\\']).to_string();
                refuse_protected_place("folder.rename", &from)?;
                let from = rewrite_case_only_library_path(s, &from);
                let name = str_param(p, "name")
                    .map(str::trim)
                    .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..")
                    .ok_or_else(|| bad("folder.rename", "give a folder name (no slashes)"))?;
                let to = Path::new(&from).with_file_name(name).to_string_lossy().to_string();
                let n = move_folder(s, &from, &to).map_err(|e| bad("folder.rename", e))?;
                Ok(n.answer())
            }
        ),
        cmd!(
            "folder.move",
            "Move Folder",
            [],
            None,
            "{path, into: destination folder} — move a folder on disk into another and relink the photos in it; to another drive it is copied, checked file by file and only then removed (a link inside it refuses the move); one undo step (undo moves it back, refused if the old place is taken); refused for the home folder and its Pictures, Desktop and Downloads → {path, relinked (every catalog photo with a file in the folder), inLibrary (of those, the library's photos: not Local-only, not in Recently Deleted, a virtual copy on its original's file not counted again), originalKept? (why some of the original folder is still there after a move to another drive)}",
            always,
            |s, p| {
                s.refuse_while_trashing("folder.move")?;
                let (from, to) = move_ends(s, p)?;
                let n = move_folder(s, &from, &to).map_err(|e| bad(MOVE, e))?;
                Ok(n.answer())
            }
        ),
        cmd!(
            "folder.create",
            "New Folder on Disk",
            [],
            None,
            "{parent, name} — create a folder on disk inside `parent` (refused if the name is taken); it has a row in library.folders at once, with count 0, and keeps it as photos come and go; one undo step (undo removes the folder and its row again while it is empty) → {path}",
            always,
            create_folder
        ),
        cmd!(
            "photo.moveToFolder",
            "Move to Folder",
            [],
            None,
            "{folder, ids?} — move the photos' files (default: the selection) with their XMP sidecars into `folder` on disk and relink them; virtual copies follow their master; across volumes the file is copied, verified and only then removed; never overwrites (a name taken in `folder` refuses the whole move); missing/offline and Local photos are refused; one undo step (undo moves them back) → {moved, folder}",
            always,
            move_to_folder
        ),
        cmd!(
            "library.browse",
            "Browse Folder",
            [],
            None,
            "{path, subfolders?: bool} — show a folder's photos without adding them to the library (they're read in place; edits go to XMP sidecars). Incomplete listings keep existing Local records → {path, subfolders, photos, new, failed, forgotten, deferred?: [[id, reason]], scanLimited, skipped: {unreadable (folders), inaccessible (links whose targets could not be read, excluding missing targets)}}",
            always,
            browse
        ),
        cmd!(
            "library.forgetLocal",
            "Forget Unchanged Local Photos",
            [],
            None,
            "{dryRun?: bool, days?: n (default: the library preference, 0 = never)} — remove Local (browsed, not added) photos nobody changed, of folders not browsed for `days`, from the catalog; files and sidecars stay, browsing the folder again brings them back; not an undo step → {local, forgotten, keptRecent, keptTouched, keptInUse, foldersStamped, days, dryRun}",
            always,
            forget_local
        ),
        cmd!("photo.addToLibrary", "Add to My Photos", ["Photo"], None, "{ids?} — browsed (Local) photos join the library", always, add_to_library),
    ]
}

/// Rename `from` to `to` on disk (a folder; everything in it goes along). Never overwrites:
/// refused when `to` exists (a case-only rename on a case-insensitive file system goes through
/// a temporary name). Missing parents of `to` are created. On another volume the folder is
/// copied and checked ([`crate::rename::move_folder_across_volumes`]), and its originals stay
/// until [`FolderChange::finish`]: the change says what to remove once the photos follow it, and where
/// the folder is now, as its drive spells it. `expected`: see [`crate::rename::CopyWatch::expected`].
pub(crate) fn rename_folder_on_disk(from: &str, to: &str, expected: &[String]) -> std::result::Result<FolderChange, String> {
    if rename_folder(from, to)? {
        return Ok(FolderChange { from: from.to_string(), to: to.to_string(), copied: None, cleaned: false });
    }
    let never = std::sync::atomic::AtomicBool::new(false);
    copy_folder(from, to, &crate::rename::CopyWatch { expected, cancel: &never, progress: &|_, _, _| {} })
}

/// What a folder's move needs of its two ends, whichever way it goes.
fn check_ends(from: &str, to: &str) -> std::result::Result<(), String> {
    let (src, dst) = (Path::new(from), Path::new(to));
    if !src.is_dir() {
        return Err(format!("{from} is not a folder (moved or deleted?)"));
    }
    let case_only = from != to && from.to_lowercase() == to.to_lowercase();
    if dst.exists() && !case_only {
        return Err(format!("{to} already exists"));
    }
    if dst.starts_with(src) {
        return Err("a folder can't move into itself".into());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    Ok(())
}

/// The part of [`rename_folder_on_disk`] on one drive; `false`: `to` is on another one and nothing was done.
fn rename_folder(from: &str, to: &str) -> std::result::Result<bool, String> {
    check_ends(from, to)?;
    let (src, dst) = (Path::new(from), Path::new(to));
    let case_only = from != to && from.to_lowercase() == to.to_lowercase();
    if case_only {
        let tmp = src.with_file_name(format!(".lc-rename-{}", std::process::id()));
        if tmp.exists() {
            return Err(format!("{} already exists", tmp.display()));
        }
        std::fs::rename(src, &tmp).map_err(|e| format!("{from} → {to}: {e}"))?;
        return std::fs::rename(&tmp, dst).map(|()| true).map_err(|e| {
            if let Err(undo) = std::fs::rename(&tmp, src) {
                log::warn!("could not move {} back to {}: {undo}", tmp.display(), src.display());
                return format!("{from} → {to}: {e} (the folder is left at {}: {undo})", tmp.display());
            }
            format!("{from} → {to}: {e}")
        });
    }
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => Ok(false),
        Err(e) => Err(format!("{from} → {to}: {e}")),
    }
}

/// Another drive (a NAS, a card) can't take a rename: the folder is copied and checked, and the originals stay until
/// the change is final.
fn copy_folder(from: &str, to: &str, watch: &crate::rename::CopyWatch<'_>) -> std::result::Result<FolderChange, String> {
    check_ends(from, to)?;
    let src = Path::new(from);
    // the link moves, not the folder it points at: copying through it would remove the target's files
    if is_link(src) {
        return Err(format!("{from} is a link, which can't be moved to another drive: move or remove it first"));
    }
    let copied = crate::rename::move_folder_across_volumes(src, Path::new(to), watch).map_err(|e| {
        // (stopped, but with something left behind, it says where)
        if watch.cancel.load(std::sync::atomic::Ordering::Relaxed) && e.to_string() == crate::rename::COPY_STOPPED {
            crate::rename::COPY_STOPPED.to_string()
        } else {
            format!("{from} → {to}: {e}")
        }
    })?;
    let to = copied.place().map_or_else(|| to.to_string(), |p| p.to_string_lossy().to_string());
    Ok(FolderChange { from: from.to_string(), to, copied: Some(copied), cleaned: false })
}

/// `folder.move` to another drive in steps, for an app that copies off its UI thread: [`Self::plan`], [`Self::run`] on
/// a worker, [`CopiedFolder::apply`] in the session, then [`Originals::remove`] on a worker again. The command itself
/// does the same in place.
pub struct FolderCopy {
    from: String,
    to: String,
    library: u64,
}

impl FolderCopy {
    /// The copy `folder.move` with `p` needs, or `None` when the folder stays on its drive (or that can't be told): the
    /// command then does it at once.
    pub fn plan(s: &mut Session, p: &Value) -> Result<Option<FolderCopy>> {
        let (from, to) = move_ends(s, p)?;
        if !on_other_drive(Path::new(&from), Path::new(&to)) {
            return Ok(None);
        }
        let (from, to) = check_folder_move(s, &from, &to).map_err(|e| bad(MOVE, e))?;
        Ok(Some(FolderCopy { from, to, library: s.library_generation() }))
    }

    /// Copy and check every file, and check at the end that the folder is still the one that was copied (an edit saved to
    /// a sidecar meanwhile refuses the move). `progress` gets the bytes done, the bytes in all and the file's name.
    /// Stopped through `cancel` it fails with `"cancelled"`. Failed, it leaves nothing behind, or says what it could not
    /// remove.
    pub fn run(mut self, cancel: &std::sync::atomic::AtomicBool, progress: &dyn Fn(u64, u64, &str)) -> std::result::Result<CopiedFolder, String> {
        let change = copy_folder(&self.from, &self.to, &crate::rename::CopyWatch { expected: &[], cancel, progress })?;
        self.to.clone_from(&change.to);
        Ok(CopiedFolder { plan: self, change: Some(change) })
    }
}

/// A folder copied to another drive, with nothing pointing at the copy yet: dropped, it removes the copy again.
pub struct CopiedFolder {
    plan: FolderCopy,
    change: Option<FolderChange>,
}

impl CopiedFolder {
    /// Point the photos at the copy, as one undo step → the command's answer, and the originals left to remove. Refused
    /// when another library is open or a file of the copy is gone. It only lists the copied folders: [`FolderCopy::run`]
    /// looked at every file, off the UI thread, and [`Originals::remove`] keeps an original that changed since or whose copy
    /// did.
    pub fn apply(&mut self, s: &mut Session) -> Result<(Value, Originals)> {
        s.refuse_while_trashing(MOVE)?;
        if s.library_generation() != self.plan.library {
            return Err(bad(MOVE, "another library was opened while the folder was being copied"));
        }
        let (from, to) = check_folder_move(s, &self.plan.from, &self.plan.to).map_err(|e| bad(MOVE, e))?;
        if !Path::new(&to).is_dir() {
            return Err(bad(MOVE, format!("{to} is gone: nothing was moved")));
        }
        if let Some(Err(e)) = self.change.as_ref().and_then(|c| c.copied.as_ref()).map(crate::rename::Copied::all_there) {
            return Err(bad(MOVE, format!("{e}: nothing was moved")));
        }
        let change = self.change.take().ok_or_else(|| bad(MOVE, "the folder was moved already"))?;
        let (moved, change) = commit_folder_move(s, &from, &to, change).map_err(|e| bad(MOVE, e))?;
        Ok((moved.answer(), Originals(change)))
    }
}

impl Drop for CopiedFolder {
    fn drop(&mut self) {
        if let Some(Err(e)) = self.change.take().map(FolderChange::revert) {
            log::warn!("some of a folder's copy on another drive was kept: {e}");
        }
    }
}

/// The originals of a folder now on another drive.
pub struct Originals(FolderChange);

impl Originals {
    /// Remove them, once the library that points at the copy is on disk ([`Session::flush_log_later`]; else
    /// [`Self::keep`] them); what had to be kept, if anything, and why: then [`Self::keep`] lets Undo bring the others
    /// back.
    pub fn remove(&mut self) -> Option<String> {
        self.0.finish()
    }

    /// Keep them beside the copy: the move was applied but the library could not be saved, so on disk it still names
    /// them, or some of them could not be removed. Undo then brings back the removed ones, points the photos back at them and removes the copy, rather than moving the folder onto them.
    pub fn keep(self, s: &mut Session) {
        let is_this_move = |e: &&mut crate::UndoEntry| e.folder.as_ref().is_some_and(|f| f.from == self.0.to && f.to == self.0.from);
        // (not always the last step: the library can turn out unsaved after the next edit)
        if let Some(e) = s.undo.iter_mut().rev().find(is_this_move) {
            e.copies = self.0.into_copies();
        }
    }
}

/// Whether `to` (not there yet) would be on another drive than `from`.
fn on_other_drive(from: &Path, to: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let drive = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
        matches!((drive(from), to.parent().and_then(drive)), (Some(a), Some(b)) if a != b)
    }
    #[cfg(not(unix))]
    {
        let drive = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_lowercase());
        drive(from) != drive(to)
    }
}

/// A folder change done on disk ([`folder_on_disk`]) whose step isn't settled yet. A move to
/// another drive has left the originals in place beside the checked copy: [`Self::finish`] removes
/// them once the photos point at the copy, [`Self::revert`] takes the copy back instead. Dropped
/// unsettled (the catalog took only part of the step), both stay, so every photo's file exists.
#[must_use]
pub(crate) struct FolderChange {
    from: String,
    to: String,
    copied: Option<crate::rename::Copied>,
    /// [`Self::finish`] removed some of the originals and had to keep others.
    cleaned: bool,
}

impl FolderChange {
    /// The change is final: a move to another drive removes the originals it copied (one changed
    /// since the copy, or added to the folder after it, stays where it is). Returns what was kept: the step back then
    /// needs [`Self::into_copies`].
    pub(crate) fn finish(&mut self) -> Option<String> {
        let e = self.copied.as_ref()?.remove_originals().err()?;
        self.cleaned = true;
        log::warn!("moved {} to {}, but some of the original was kept: {e}", self.from, self.to);
        Some(e.to_string())
    }

    /// How the names of a folder copied to another drive are spelled there.
    pub(crate) fn spelling(&self) -> crate::rename::Spelling {
        self.copied.as_ref().map(crate::rename::Copied::spelling).unwrap_or_default()
    }

    /// A copy to another drive, whose originals are all still in place.
    pub(crate) fn is_copy(&self) -> bool {
        self.copied.is_some()
    }

    /// The change stays unsettled, with the originals and the copies both on disk: what was copied, for the step
    /// that settles it later (`None` for a change that copied nothing).
    pub(crate) fn into_copies(self) -> Option<crate::rename::KeptCopies> {
        self.copied.map(if self.cleaned { crate::rename::KeptCopies::after_cleanup } else { crate::rename::KeptCopies::new })
    }

    /// [`crate::rename::Copied::original_names`], for the step back.
    pub(crate) fn left_names(&self) -> Vec<String> {
        self.copied.as_ref().map(crate::rename::Copied::original_names).unwrap_or_default()
    }

    /// Undo the change on disk: a renamed folder gets its old name back, a copy to another drive
    /// is removed (its originals are all still there).
    pub(crate) fn revert(self) -> std::result::Result<(), String> {
        match &self.copied {
            None => folder_on_disk(&self.to, &self.from, &[]).map(drop),
            Some(c) => c.remove_copies().map_err(|e| format!("{}: {e}", self.to)),
        }
    }
}

/// Do an undo step's folder change on disk: rename `from` → `to`; with `to` empty, remove the
/// empty folder `from`; with `from` empty, create the folder `to`. Never overwrites. `expected`: see
/// [`crate::rename::CopyWatch::expected`].
pub(crate) fn folder_on_disk(from: &str, to: &str, expected: &[String]) -> std::result::Result<FolderChange, String> {
    let done = FolderChange { from: from.to_string(), to: to.to_string(), copied: None, cleaned: false };
    match (from.is_empty(), to.is_empty()) {
        (false, false) => rename_folder_on_disk(from, to, expected),
        (false, true) => remove_empty_folder(from).map(|()| done),
        (true, false) => {
            if Path::new(to).exists() {
                return Err(format!("{to} already exists"));
            }
            std::fs::create_dir(to).map(|()| done).map_err(|e| format!("{to}: {e}"))
        }
        (true, true) => Ok(done),
    }
}

/// Remove an empty folder; one with anything in it (hidden files too) is refused.
fn remove_empty_folder(path: &str) -> std::result::Result<(), String> {
    let p = Path::new(path);
    if !p.is_dir() {
        return Err(format!("{path} is not a folder"));
    }
    let mut entries = std::fs::read_dir(p).map_err(|e| format!("{path}: {e}"))?;
    if entries.next().is_some() {
        return Err(format!("{path} is not empty"));
    }
    std::fs::remove_dir(p).map_err(|e| format!("{path}: {e}"))
}

/// A folder path parameter without trailing separators (`None` when missing or blank).
fn folder_param<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    str_param(p, key).map(|x| x.trim_end_matches(['/', '\\'])).filter(|x| !x.is_empty())
}

/// `folder.create`: a new folder on disk inside `parent`, listed in the library's folders at once
/// (empty, see [`lightcraft_catalog::FolderRecord::made`]); undo removes it while it is empty.
fn create_folder(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "folder.create";
    let parent = folder_param(p, "parent").ok_or_else(|| bad(C, "missing parent"))?;
    let name = str_param(p, "name")
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..")
        .ok_or_else(|| bad(C, "give a folder name (no slashes)"))?;
    if !Path::new(parent).is_dir() {
        return Err(bad(C, format!("{parent} is not a folder (offline, moved or deleted?)")));
    }
    // (the library keeps absolute paths only: a relative `parent` is taken from the working folder, and
    // `..` is read as the system reads it, so what is recorded is the folder that is made)
    let parent = crate::import::browse_path(Path::new(parent)).map_err(|e| bad(C, format!("{parent}: {e}")))?;
    // inside the open library, the library's own spelling, as a rename or move looks the folder up
    let parent = rewrite_case_only_library_path(s, &parent.to_string_lossy());
    let path = Path::new(&parent).join(name).to_string_lossy().to_string();
    if Path::new(&path).exists() {
        return Err(bad(C, format!("{path} already exists: choose another name")));
    }
    drop(folder_on_disk("", &path, &[]).map_err(|e| bad(C, e))?);
    let undo = crate::FolderMove { from: path.clone(), to: String::new(), on_disk: true, spelled: Vec::new() };
    let record = s.catalog.folder_made_op(&path);
    if let Err(e) = s.commit_with_folder(&format!("Create Folder “{name}”"), record, undo) {
        if let Err(cleanup) = remove_empty_folder(&path) {
            log::warn!("could not remove the new folder {path}: {cleanup}");
        }
        return Err(e);
    }
    // the folder is on disk already: its record is written before this reports success, so a stop
    // right after leaves neither a folder without its row nor a row without its folder. A failure
    // is reported as not saved; the change stays applied and queued, as for any command.
    s.persist_and_flush()?;
    Ok(json!({"path": path}))
}

/// File names that stop a move, each once (case aside, as file systems compare them), for its
/// message: a library-wide move can clash on thousands, and the message names the first few of
/// them, whichever way they clash.
#[derive(Default)]
struct Clashes {
    /// Each name as first seen, and whether `folder` already has it (else two or more of the
    /// photos would take it there).
    names: Vec<(String, bool)>,
    index: std::collections::HashMap<String, usize>,
    /// How many photos were refused, counting a shared name once per photo that can't take it.
    photos: usize,
}

impl Clashes {
    /// How many names the whole message lists before it counts the rest.
    const LISTED: usize = 5;

    fn add(&mut self, name: &str, in_folder: bool) {
        self.photos += 1;
        match self.index.get(&name.to_lowercase()) {
            // Already in the folder wins: that's the name to rename, whatever else shares it.
            Some(&i) => self.names[i].1 |= in_folder,
            None => {
                self.index.insert(name.to_lowercase(), self.names.len());
                self.names.push((name.to_string(), in_folder));
            }
        }
    }

    fn len(&self) -> usize {
        self.names.len()
    }

    /// Why the move was refused: the names already in `folder`, then those the photos share,
    /// [`Self::LISTED`] names in all, then how many more there are.
    fn reason(&self, folder: &str) -> String {
        let mut room = Self::LISTED;
        let mut first = |in_folder: bool| {
            let names: Vec<&str> = self.names.iter().filter(|n| n.1 == in_folder).map(|n| n.0.as_str()).take(room).collect();
            room -= names.len();
            names
        };
        let (taken, shared) = (first(true), first(false));
        let mut why = Vec::new();
        if !taken.is_empty() {
            why.push(format!("{} already in {folder}", taken.join(", ")));
        }
        if !shared.is_empty() {
            why.push(format!("{} would be moved there by more than one photo", shared.join(", ")));
        }
        match self.len() - taken.len() - shared.len() {
            0 => {}
            1 => why.push("1 more name clashes".into()),
            more => why.push(format!("{more} more names clash")),
        }
        why.join("; ")
    }
}

/// `photo.moveToFolder`: move the photos' files (with their sidecars) into `folder` and relink
/// them, as one undo step. Virtual copies follow their master's file. Never overwrites: a name
/// already taken in `folder` refuses the whole move.
fn move_to_folder(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.moveToFolder";
    s.refuse_while_trashing(C)?;
    let folder = folder_param(p, "folder").ok_or_else(|| bad(C, "missing folder"))?;
    let dir = Path::new(folder);
    if !dir.is_dir() {
        return Err(bad(C, format!("{folder} is not a folder (create it first with folder.create)")));
    }
    let ids = s.targets(p)?;
    if ids.is_empty() {
        return Err(bad(C, "no photos to move: select some or give ids"));
    }
    let mut plans: Vec<crate::rename::RenamePlan> = Vec::new();
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut moving: std::collections::HashSet<&str> = std::collections::HashSet::new();
    // Names already in `folder`, and names two or more of the photos would take there, each once.
    let mut clashes = Clashes::default();
    for id in ids {
        let ph = s.catalog.photo(id).ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
        if ph.local {
            return Err(bad(C, format!("{} is not in the library (Local): add it first", ph.file_name)));
        }
        let lightcraft_catalog::Source::File { path } = &ph.source else {
            return Err(bad(C, format!("{} has no file on disk", ph.file_name)));
        };
        if !moving.insert(path.as_str()) {
            continue; // a virtual copy of a photo already moving
        }
        let src = Path::new(path);
        if !src.is_file() {
            return Err(bad(C, format!("{path} is missing or offline: find it first (Find Missing Photos)")));
        }
        let Some(file) = src.file_name() else { return Err(bad(C, format!("{path}: no file name"))) };
        if src.parent() == Some(dir) {
            continue; // already there
        }
        let to = dir.join(file);
        let to_s = to.to_string_lossy().to_string();
        let file = file.to_string_lossy();
        if to.exists() {
            clashes.add(&file, true);
            continue;
        }
        if !taken.insert(to_s.to_lowercase()) {
            clashes.add(&file, false);
            continue;
        }
        let name = ph.file_name.clone();
        plans.push(crate::rename::RenamePlan { id: id.0, from: name.clone(), to: name, from_path: Some(path.clone()), to_path: Some(to_s) });
    }
    if clashes.len() > 0 {
        let s_ = if clashes.photos == 1 { "" } else { "s" };
        return Err(bad(C, format!("{}: nothing was moved. Rename the photo{s_} first or choose another folder", clashes.reason(folder))));
    }
    let n = plans.len();
    if n == 0 {
        return Ok(json!({"moved": 0, "folder": folder}));
    }
    let plural = |k: usize| if k == 1 { "" } else { "s" };
    let _task = s.activity.start("move", &format!("Moving {n} photo{}", plural(n)), crate::activity::Cancel::No);
    let name = dir.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| folder.to_string());
    s.apply_file_plans(&crate::rename::RealFs, &plans, &|k| format!("Move {k} Photo{} to “{name}”", plural(k)))?;
    Ok(json!({"moved": n, "folder": folder}))
}

/// Names below `from` in `path`. Letter case is ignored only when `fold_case` is set (a folder inside the open
/// library, whose prefix may be stored with a different spelling). Other folders keep an exact match, so
/// `/work/trip` is not `/work/Trip` on a case-sensitive volume.
fn rest_under(path: &Path, from: &Path, fold_case: bool) -> Option<PathBuf> {
    path.strip_prefix(from).ok().map(|rel| rel.to_path_buf()).or_else(|| fold_case.then(|| strip_prefix_ignore_case(path, from)).flatten())
}

/// After a folder moved from `from` to `to`: a browsed folder at or below it follows. An empty
/// `to` is a folder removed (its creation undone): what showed it is forgotten. An empty `from` is
/// one made again (redo): nothing was showing it.
pub(crate) fn follow_folder(s: &mut Session, from: &str, to: &str) {
    if from.is_empty() {
        return;
    }
    // a library folder chosen at or below it follows too, as a source or as a filter
    // letter case in a library prefix may differ; a folder outside the library is matched as written
    let fold_case = s.library.as_ref().is_some_and(|l| Path::new(from).starts_with(&l.dir));
    follow_library_folder(&mut s.library_folder, from, to, fold_case);
    follow_library_folder(&mut s.filter.library_folder, from, to, fold_case);
    follow_library_folder(&mut s.filter.folder, from, to, fold_case);
    if let Some(f) = s.shelved_filter.as_mut() {
        follow_library_folder(&mut f.library_folder, from, to, fold_case);
        follow_library_folder(&mut f.folder, from, to, fold_case);
    }
    // a filter put aside that only chose the removed folder has nothing left to bring back
    if to.is_empty() && s.shelved_filter.as_ref() == Some(&lightcraft_catalog::Filter::default()) {
        s.shelved_filter = None;
    }
    if let Some(b) = &mut s.browse
        && let Some(rel) = rest_under(Path::new(&b.path), Path::new(from), fold_case)
    {
        if to.is_empty() {
            s.browse = None;
            if s.source == LibrarySource::Folder {
                s.source = LibrarySource::All;
            }
            return;
        }
        b.path = if rel.as_os_str().is_empty() { to.to_string() } else { Path::new(to).join(rel).to_string_lossy().to_string() };
        // with filters off the filter stays empty: Cmd+L brings back the one put aside
        if s.shelved_filter.is_none() {
            let f = b.path.clone();
            s.filter.folder = Some(f);
        }
    }
}

/// What [`follow_folder`] pointed into a folder on another drive, as that drive spells it.
pub(crate) fn follow_spelling(s: &mut Session, spelling: &crate::rename::Spelling) {
    let shelved = s.shelved_filter.as_mut().map(|f| [&mut f.library_folder, &mut f.folder]);
    let chosen = [&mut s.library_folder, &mut s.filter.library_folder, &mut s.filter.folder];
    let folders = chosen.into_iter().chain(shelved.into_iter().flatten()).flatten();
    for folder in folders.chain(s.browse.as_mut().map(|b| &mut b.path)) {
        *folder = spelling.of(Path::new(folder.as_str())).to_string_lossy().to_string();
    }
}

/// A chosen library folder at or below `from` becomes the same place below `to`, or no choice
/// when `to` is empty (the folder was removed, not moved). Compared the way the filter does, by
/// folder identity, so a differently spelled choice is not widened to the folder itself.
fn follow_library_folder(chosen: &mut Option<String>, from: &str, to: &str, fold_case: bool) {
    let Some(c) = chosen.as_deref() else { return };
    let rest = lightcraft_catalog::query::folder_rest(c, from).or_else(|| {
        fold_case
            .then(|| rest_under(Path::new(c), Path::new(from), true).map(|rel| rel.iter().map(|n| n.to_string_lossy().into_owned()).collect()))
            .flatten()
    });
    if let Some(rest) = rest {
        // joined by the platform, so the result is spelled like `to` and like a path read from disk
        *chosen = (!to.is_empty()).then(|| rest.iter().fold(PathBuf::from(to), |p, name| p.join(name)).to_string_lossy().to_string());
    }
}

/// What [`move_folder`] moved.
pub(crate) struct Moved {
    /// Where the folder is now, as its drive spells it.
    path: String,
    /// Every catalog photo whose file was in the folder, relinked (Local-only, deleted and virtual copies too).
    pub relinked: usize,
    /// Of those, the library's photos: not Local-only, not in Recently Deleted, a virtual copy not counted again when it shares its original's file.
    pub in_library: usize,
    /// Why some of the original folder stayed after a move to another drive.
    pub(crate) kept: Option<String>,
}

impl Moved {
    fn answer(&self) -> Value {
        let mut answer = json!({"path": self.path, "relinked": self.relinked, "inLibrary": self.in_library});
        if let Some(kept) = &self.kept {
            answer["originalKept"] = json!(kept);
        }
        answer
    }
}

/// The library's own spelling of `path` when it differs only in letter case. A path that only reaches the library
/// through a link is left as given, so the caller can refuse the library's own folders first and then the link.
fn rewrite_case_only_library_path(s: &Session, path: &str) -> String {
    match spelling_in_open_library(s, path, true) {
        Ok(spelled) => spelled,
        Err(_) => path.to_string(),
    }
}

/// If `path` is a folder inside the open library, the same folder spelled the way the library stores it. Letter
/// case in the library prefix is ignored (`LIB/Originals/day` is `lib/Originals/day`). When `refuse_link` is set
/// (the path being renamed or moved), a path that only reaches the library through a link or a junction is
/// refused; a destination that may not exist yet is only rewritten when it is the library's path with letter
/// case changed.
fn spelling_in_open_library(s: &Session, path: &str, refuse_link: bool) -> std::result::Result<String, String> {
    let Some(lib) = s.library.as_ref().map(|l| l.dir.clone()) else {
        return Ok(path.to_string());
    };
    let src = Path::new(path);
    let (lib_on_disk, chosen) = (lib.canonicalize().unwrap_or_else(|_| lib.clone()), src.canonicalize().unwrap_or_else(|_| src.to_path_buf()));
    let inside_on_disk = chosen.starts_with(&lib_on_disk);
    let as_library = library_spelling(src, &lib);
    let refused = || format!("{path}: give the folder's path inside the library as {}", lib.display());
    if inside_on_disk {
        if src.starts_with(&lib) {
            return Ok(path.to_string());
        }
        if let Some(spelled) = as_library {
            if refuse_link && foreign_link_in_library_prefix(src, &lib) {
                return Err(refused());
            }
            return Ok(spelled.to_string_lossy().into_owned());
        }
        if refuse_link {
            return Err(refused());
        }
        return Ok(path.to_string());
    }
    // a destination that may not exist yet: rewrite only when its library-length prefix is the open library on disk
    // (on a case-sensitive volume, `LIB` can be a different folder and must be left alone)
    Ok(match as_library {
        Some(spelled) if !refuse_link && prefix_is_the_open_library(src, &lib) => spelled.to_string_lossy().into_owned(),
        _ => path.to_string(),
    })
}

/// `path` as `root` plus the names below it, when they share a prefix if letter case is ignored.
fn library_spelling(path: &Path, root: &Path) -> Option<PathBuf> {
    if !path_starts_with_ignore_case(path, root) {
        return None;
    }
    Some(path.components().skip(root.components().count()).fold(root.to_path_buf(), |p, c| p.join(c)))
}

/// Whether `path` lies at or under `root` when each component is compared in Unicode lowercase.
fn path_starts_with_ignore_case(path: &Path, root: &Path) -> bool {
    let fold = |c: std::path::Component<'_>| c.as_os_str().to_string_lossy().to_lowercase();
    let root: Vec<_> = root.components().map(fold).collect();
    let path: Vec<_> = path.components().map(fold).collect();
    path.starts_with(&root)
}

/// The names below `prefix` in `path`, when they share a prefix if letter case is ignored.
fn strip_prefix_ignore_case(path: &Path, prefix: &Path) -> Option<PathBuf> {
    path.strip_prefix(prefix)
        .ok()
        .map(|rel| rel.to_path_buf())
        .or_else(|| path_starts_with_ignore_case(path, prefix).then(|| path.components().skip(prefix.components().count()).collect()))
}

/// Whether the library-length prefix of `path` is, on disk, the open library (following links). A missing prefix is
/// not the library; a different directory whose name only differs in letter case is not either.
fn prefix_is_the_open_library(path: &Path, lib: &Path) -> bool {
    if !path_starts_with_ignore_case(path, lib) {
        return false;
    }
    let prefix: PathBuf = path.components().take(lib.components().count()).collect();
    matches!((prefix.canonicalize(), lib.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink() || is_reparse_point(&meta))
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

fn same_dir_entry(a: &Path, b: &Path) -> bool {
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(am), Ok(bm)) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                am.dev() == bm.dev() && am.ino() == bm.ino()
            }
            #[cfg(windows)]
            {
                // std's volume serial / file index on Metadata needs nightly `windows_by_handle` (see opened_folder.rs)
                let _ = (am, bm);
                let a = std::path::absolute(a).unwrap_or_else(|_| a.to_path_buf());
                let b = std::path::absolute(b).unwrap_or_else(|_| b.to_path_buf());
                path_starts_with_ignore_case(&a, &b) && path_starts_with_ignore_case(&b, &a)
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = (am, bm);
                a == b
            }
        }
        _ => a == b,
    }
}

/// Whether `src` walks through a link that is not the library's own path. The check covers every
/// component, including those below the library root, so a distinct `LIB` folder whose `Originals`
/// is a link into the library is refused. A differently-cased spelling of the same folder is not a
/// different path.
fn foreign_link_in_library_prefix(src: &Path, lib: &Path) -> bool {
    let lib_comps: Vec<_> = lib.components().collect();
    let src_comps: Vec<_> = src.components().collect();
    if src_comps.len() < lib_comps.len() {
        return false;
    }
    let mut src_p = PathBuf::new();
    let mut lib_p = PathBuf::new();
    for (i, s) in src_comps.iter().enumerate() {
        src_p.push(*s);
        if i < lib_comps.len() {
            lib_p.push(lib_comps[i]);
        } else {
            lib_p.push(*s);
        }
        if is_link(&src_p) && !same_dir_entry(&src_p, &lib_p) {
            return true;
        }
    }
    false
}

/// Rename or move a folder on disk (everything in it goes along, sidecars included) and relink
/// the photos inside, as one undo step: undo renames the folder back and restores the photos'
/// paths, redo repeats the move — each refused (and reported) when the destination is taken.
pub(crate) fn move_folder(s: &mut Session, from: &str, to: &str) -> std::result::Result<Moved, String> {
    let (from, to) = check_folder_move(s, from, to)?;
    let change = rename_folder_on_disk(&from, &to, &[])?;
    let to = change.to.clone();
    let (moved, mut change) = commit_folder_move(s, &from, &to, change)?;
    // the originals go only once the library on disk names the copy (a save that fails is the command's error, unless
    // the next try succeeds)
    if change.is_copy()
        && let Err(e) = s.persist_and_flush()
    {
        keep_both(s, change);
        return Ok(Moved { kept: Some(e.to_string()), ..moved });
    }
    let kept = change.finish();
    if kept.is_some() {
        keep_both(s, change);
    }
    Ok(Moved { kept, ..moved })
}

const MOVE: &str = "folder.move";

/// The folder `folder.move` with `p` moves, and the path it gets.
fn move_ends(s: &Session, p: &Value) -> Result<(String, String)> {
    let from = str_param(p, "path").ok_or_else(|| bad(MOVE, "missing path"))?.trim_end_matches(['/', '\\']).to_string();
    refuse_protected_place(MOVE, &from)?;
    let from = rewrite_case_only_library_path(s, &from);
    let into = str_param(p, "into").ok_or_else(|| bad(MOVE, "missing into"))?;
    let into = spelling_in_open_library(s, into, false).map_err(|e| bad(MOVE, e))?;
    let name = Path::new(&from).file_name().ok_or_else(|| bad(MOVE, "bad path"))?;
    let to = Path::new(&into).join(name).to_string_lossy().to_string();
    Ok((from, to))
}

/// Refuses a move the library can't follow, and settles the sidecars that wait for their old paths → both paths as the
/// catalog spells them.
fn check_folder_move(s: &mut Session, from: &str, to: &str) -> std::result::Result<(String, String), String> {
    let src = Path::new(from);
    if !src.is_dir() {
        return Err(format!("{from} is not a folder"));
    }
    // `a/../b` names a folder without spelling it, which the checks below and the relink can't see
    if src.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!("{from}: give the folder's path without '..'"));
    }
    // the library folder itself (and its parents), and its own top-level folders (`Originals`, `thumbs`), stay
    // where the library expects them; folders below those (an import's date folders) can be renamed. Compared as
    // the folders are on disk (a differently spelled or linked path to the library names the same folder), with
    // the spelling as a fallback where that can't be told
    let same_folder = |l: &Path| {
        let (lib, chosen) = (l.canonicalize().unwrap_or_else(|_| l.to_path_buf()), src.canonicalize().unwrap_or_else(|_| src.to_path_buf()));
        lib.starts_with(&chosen) || chosen.parent() == Some(lib.as_path()) || l.starts_with(src) || src.parent() == Some(l)
    };
    if s.library.as_ref().is_some_and(|l| same_folder(&l.dir)) {
        return Err("the library's own folders can't be moved here".into());
    }
    // a folder inside the library reached through a link would move on disk, but its photos are stored under the
    // library's own spelling, so the relink below couldn't find them. A path that differs only in letter case is
    // the library's own folder: rewrite it so relink matches, and do the same for the destination.
    let from = spelling_in_open_library(s, from, true)?;
    let to = spelling_in_open_library(s, to, false)?;
    // Repairs retain their exact old paths, including those on surviving history entries.
    // Complete them before the directory moves; an unavailable repair leaves it in place.
    s.repair_sidecars_with(&crate::rename::RealFs).map_err(|e| e.to_string())?;
    Ok((from, to))
}

/// Point the photos in `from` at `to`, where `change` put the folder, as one undo step. Returns the change, still to be
/// finished; when the catalog refuses, it is taken back.
fn commit_folder_move(s: &mut Session, from: &str, to: &str, change: FolderChange) -> std::result::Result<(Moved, FolderChange), String> {
    let (src, dst) = (Path::new(from), Path::new(to));
    let fold_case = s.library.as_ref().is_some_and(|l| src.starts_with(&l.dir));
    // `in_library` counts the files of the library's photos that went along, out of the same ones the relink walks:
    // not browsed-only ones in Local, not the ones in Recently Deleted. A virtual copy that shares its original's
    // file is not another photo, so files are counted, not photos; a copy whose original is not a library photo, or
    // that was relinked to a file of its own, still counts
    let mut library_files = std::collections::HashSet::new();
    let spelling = change.spelling();
    let mut ops: Vec<Op> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => rest_under(Path::new(path), src, fold_case).map(|rel| {
                if p.in_library() {
                    library_files.insert(path.as_str());
                }
                let (new, place) = (dst.join(rel), Path::new(path));
                let spelled = spelling.of(&new);
                // (a name the drive spells its own way is the photo's name from now on)
                let name = spelled.file_name().filter(|n| *n != new.file_name().unwrap_or_default());
                let name = name.filter(|_| place.file_name().is_some_and(|n| n == p.file_name.as_str()));
                (p.id, name.map_or_else(|| p.file_name.clone(), |n| n.to_string_lossy().to_string()), spelled)
            }),
            _ => None,
        })
        .map(|(id, file_name, np)| Op::Relink {
            id,
            file_name,
            source: lightcraft_catalog::Source::File { path: np.to_string_lossy().to_string() },
            format: None,
            kind: None,
        })
        .collect();
    let n = ops.len();
    let in_library = library_files.len();
    // what the library knows about the folder (and those inside it) goes along, in the same step
    ops.extend(s.catalog.folder_records_follow(from, to).into_iter().map(|op| match op {
        Op::SetFolderRecord { folder, record: Some(mut record) } => {
            let spelled = |p: &str| spelling.of(Path::new(p)).to_string_lossy().to_string();
            record.made = record.made.as_deref().map(spelled);
            Op::SetFolderRecord { folder: spelled(&folder), record: Some(record) }
        }
        op => op,
    }));
    let name = dst.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let renamed = src.parent() == dst.parent();
    let label = if renamed { format!("Rename Folder to “{name}”") } else { format!("Move Folder “{name}”") };
    let folder = crate::FolderMove { from: to.to_string(), to: from.to_string(), on_disk: true, spelled: change.left_names() };
    if let Err(e) = s.commit_with_folder(&label, Op::Batch { ops }, folder) {
        if matches!(e, crate::EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. })) {
            // part of it stays, and the undo step that takes it back renames the folder: it stays where it is
            keep_both(s, change);
            return Err(e.to_string());
        }
        // the catalog didn't take it: put the folder back where the photos still point
        let back = change.revert().err().map(|b| format!("; moving it back failed too: {b}")).unwrap_or_default();
        return Err(format!("{e}{back}"));
    }
    follow_folder(s, from, to);
    follow_spelling(s, &spelling);
    Ok((Moved { path: to.to_string(), relinked: n, in_library, kept: None }, change))
}

/// A folder change whose step the catalog took only in part or could not save, or whose cleanup had to keep some of the
/// originals. A rename stays, for the step's undo to
/// rename it back. A copy to another drive keeps its originals too, where photos not relinked (or the library on disk)
/// still point: the undo step can't move the folder back onto them, so it only takes the catalog back and then removes
/// the checked copies.
pub(crate) fn keep_both(s: &mut Session, change: FolderChange) {
    if let Some(copies) = change.into_copies()
        && let Some(e) = s.undo.last_mut()
    {
        e.copies = Some(copies);
    }
}

/// Whether `path` is the user's home folder or one of its standard places (Pictures, Desktop,
/// Downloads): the computer's own folders, which renaming or moving would break for every other
/// program. `home` is passed in so the check can be tested; the commands read the real one.
pub(crate) fn is_protected_place(path: &Path, home: &Path) -> bool {
    use lightcraft_catalog::query::folder_key;
    let home = home.to_string_lossy();
    if home.is_empty() {
        return false;
    }
    // compared without case where the usual volumes ignore it (macOS, Windows): there `pictures` is `Pictures`
    let fold = cfg!(any(target_os = "macos", windows));
    let key = |p: &str| if fold { folder_key(p).to_lowercase() } else { folder_key(p) };
    let path = key(&path.to_string_lossy());
    std::iter::once(home.to_string())
        .chain(["Pictures", "Desktop", "Downloads"].map(|sub| Path::new(&*home).join(sub).to_string_lossy().to_string()))
        .any(|p| key(&p) == path)
}

/// Refuses `from` when renaming or moving it would take the home folder or a standard place of it.
fn refuse_protected_place(command: &str, from: &str) -> Result<()> {
    refuse_protected_place_in(command, from, crate::library::home_folder().as_deref())
}

/// What `from` names once the file system has read it: made absolute against the working folder
/// (the commands act on it that way) and with its parent's links followed, so a spelling through a
/// linked folder is the same place. The last name stays as written (a link that merely points at
/// Pictures is its own folder: renaming it renames the link), except that a name which is not a
/// link is also read in full, which turns a Windows short name (`DOWNLO~1`) into the long one.
fn named_places(from: &str) -> Vec<std::path::PathBuf> {
    let spelled = std::path::absolute(from).unwrap_or_else(|_| from.into());
    let followed = spelled.parent().and_then(|p| p.canonicalize().ok()).zip(spelled.file_name()).map(|(p, name)| p.join(name));
    let is_link = std::fs::symlink_metadata(&spelled).is_ok_and(|m| m.file_type().is_symlink());
    let read = if is_link { None } else { spelled.canonicalize().ok() };
    std::iter::once(spelled).chain(followed).chain(read).collect()
}

/// The home folder and its standard places.
fn standard_places(home: &Path) -> Vec<std::path::PathBuf> {
    std::iter::once(home.to_path_buf()).chain(["Pictures", "Desktop", "Downloads"].map(|sub| home.join(sub))).collect()
}

/// Whether `from` is, on disk, one of `places`, however it is spelled (a firmlink or bind mount
/// reaches the same folder under another path). A link to a place is not the place, but a place
/// that is itself a link stands for the folder it points to (the places are read through their
/// links), since renaming that folder would break the place.
#[cfg(unix)]
fn is_one_of(from: &str, places: &[std::path::PathBuf]) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(mine) = std::fs::symlink_metadata(std::path::absolute(from).unwrap_or_else(|_| from.into())) else { return false };
    mine.is_dir() && places.iter().filter_map(|p| std::fs::metadata(p).ok()).any(|m| (m.dev(), m.ino()) == (mine.dev(), mine.ino()))
}

#[cfg(not(unix))]
fn is_one_of(_from: &str, _places: &[std::path::PathBuf]) -> bool {
    false
}

fn refuse_protected_place_in(command: &str, from: &str, home: Option<&Path>) -> Result<()> {
    let Some(home) = home.filter(|h| !h.as_os_str().is_empty()) else { return Ok(()) };
    let homes: Vec<std::path::PathBuf> = std::iter::once(home.to_path_buf()).chain(home.canonicalize().ok()).collect();
    let spelled = named_places(from).iter().any(|place| homes.iter().any(|h| is_protected_place(place, h)));
    if spelled || is_one_of(from, &homes.iter().flat_map(|h| standard_places(h)).collect::<Vec<_>>()) {
        return Err(bad(
            command,
            format!(
                "{from} is the home folder or one of its standard places (Pictures, Desktop, Downloads); rename or move it in the system's file manager instead"
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_protected_place, library_spelling, path_starts_with_ignore_case, refuse_protected_place_in, strip_prefix_ignore_case};
    use std::path::{Path, PathBuf};

    /// A stopped copy that can't be removed, here because the folder it is in takes no changes, says where it is.
    #[cfg(unix)]
    #[test]
    fn a_stopped_copy_says_what_it_left() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = std::env::temp_dir().join(format!("lc-stopped-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (trip, share) = (dir.join("trip"), dir.join("share"));
        std::fs::create_dir_all(&trip).unwrap();
        std::fs::create_dir_all(&share).unwrap();
        std::fs::write(trip.join("a.jpg"), b"A").unwrap();
        let mode = |m| std::fs::set_permissions(&share, std::fs::Permissions::from_mode(m)).unwrap();
        let cancel = AtomicBool::new(false);
        let stop = |_, _, _: &str| {
            cancel.store(true, Ordering::Relaxed);
            mode(0o500);
        };
        let watch = crate::rename::CopyWatch { expected: &[], cancel: &cancel, progress: &stop };
        let said = super::copy_folder(&trip.to_string_lossy(), &share.join("trip").to_string_lossy(), &watch).map(|_| ()).unwrap_err();
        mode(0o700);
        let left = std::fs::read_dir(&share).unwrap().next().map(|e| e.unwrap().path().to_string_lossy().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
        // (root removes it all the same)
        match left {
            Some(left) => assert!(said.contains(&left), "{said}"),
            None => assert_eq!(said, crate::rename::COPY_STOPPED),
        }
    }

    #[test]
    fn a_path_that_differs_only_in_letter_case_is_the_librarys_spelling() {
        let lib = Path::new("/Users/Foo/Pictures/Lib");
        let src = Path::new("/users/foo/pictures/lib/Originals/2026-10-16");
        assert!(path_starts_with_ignore_case(src, lib), "case-folded components match");
        assert!(!src.starts_with(lib), "Path::starts_with is case-sensitive: this is the refusal #3016 got wrong");
        let spelled = library_spelling(src, lib).expect("rewritten under the library's own path");
        assert_eq!(spelled, Path::new("/Users/Foo/Pictures/Lib/Originals/2026-10-16"));
        // Unicode case folding (É / é), so a typographic capital is not a different folder
        let cafe = Path::new("/data/Café/Originals/day");
        assert!(path_starts_with_ignore_case(cafe, Path::new("/data/CAFÉ")));
        assert_eq!(library_spelling(cafe, Path::new("/data/CAFÉ")).unwrap(), Path::new("/data/CAFÉ/Originals/day"));
    }

    #[test]
    fn strip_prefix_ignore_case_keeps_the_names_below_a_flipped_prefix() {
        let rel = strip_prefix_ignore_case(
            Path::new("/users/foo/pictures/lib/Originals/2026-10-16/a.jpg"),
            Path::new("/Users/Foo/Pictures/Lib/Originals/2026-10-16"),
        )
        .expect("case-folded prefix matches");
        assert_eq!(rel, PathBuf::from("a.jpg"));
        assert!(strip_prefix_ignore_case(Path::new("/Users/Foo/Pictures/lib-link/day"), Path::new("/Users/Foo/Pictures/Lib")).is_none());
    }

    #[test]
    fn a_linked_spelling_is_not_the_librarys_own_path() {
        let lib = Path::new("/Users/Foo/Pictures/Lib");
        let linked = Path::new("/Users/Foo/Pictures/lib-link/Originals/2026-10-16");
        assert!(!path_starts_with_ignore_case(linked, lib));
        assert!(library_spelling(linked, lib).is_none());
        // a different prefix must not match as a string prefix of a component
        assert!(!path_starts_with_ignore_case(Path::new("/Users/Foo/Pictures/Library/day"), lib));
    }

    #[test]
    fn the_home_folder_and_its_standard_places_are_protected() {
        let home = Path::new("/home/example");
        for path in [
            "/home/example",
            "/home/example/",
            "/home/example/Pictures",
            "/home/example/Pictures/",
            "/home/example/Desktop",
            "/home/example/Downloads",
        ] {
            assert!(is_protected_place(Path::new(path), home), "{path}");
        }
        for path in ["/home/example/Pictures/Trip", "/home/example/Documents", "/home/other", "/home", "/home/example2", "Pictures", ""] {
            assert!(!is_protected_place(Path::new(path), home), "{path}");
        }
        // no home known: nothing is protected, and no relative path is mistaken for a place
        assert!(!is_protected_place(Path::new("Pictures"), Path::new("")));
        assert!(!is_protected_place(Path::new(""), Path::new("")));
        // case counts only where the volume ignores it
        assert_eq!(is_protected_place(Path::new("/home/example/pictures"), home), cfg!(any(target_os = "macos", windows)));
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lightcraft-protected-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home/Pictures")).expect("scratch home");
        dir
    }

    #[test]
    fn a_protected_place_is_refused_by_name_with_the_reason() {
        let dir = scratch("named");
        let home = dir.join("home");
        for from in [home.clone(), home.join("Pictures"), home.join("Pictures").join(".")] {
            let e = refuse_protected_place_in("folder.rename", &from.to_string_lossy(), Some(&home)).expect_err("refused").to_string();
            assert!(e.contains("home folder") && e.contains("file manager"), "{e}");
        }
        assert!(refuse_protected_place_in("folder.move", &home.join("Pictures").join("Trip").to_string_lossy(), Some(&home)).is_ok());
        assert!(refuse_protected_place_in("folder.rename", &home.to_string_lossy(), None).is_ok(), "no home known");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_relative_path_to_a_protected_place_is_refused() {
        let dir = scratch("relative");
        // the home folder is spelled through a link, so only the spelling as given can match it
        #[cfg(unix)]
        let home = {
            std::os::unix::fs::symlink(dir.join("home"), dir.join("alias")).expect("link");
            dir.join("alias")
        };
        #[cfg(not(unix))]
        let home = dir.join("home");
        // the commands act on the process's working folder, so a relative path names the real place
        let cwd = std::env::current_dir().expect("working folder");
        let relative = pathdiff(&home.join("Pictures"), &cwd);
        if !Path::new(&relative).is_absolute() {
            // what the commands will see: the working folder's spelling of the same place
            assert!(super::named_places(&relative).iter().any(|p| is_protected_place(p, &home)), "{relative}");
            assert!(refuse_protected_place_in("folder.rename", &relative, Some(&home)).is_err(), "{relative}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `target` as a path relative to `from` (both absolute), with `..` steps.
    fn pathdiff(target: &Path, from: &Path) -> String {
        let (t, f): (Vec<_>, Vec<_>) = (target.components().collect(), from.components().collect());
        let common = t.iter().zip(&f).take_while(|(a, b)| a == b).count();
        let mut out = std::path::PathBuf::new();
        f[common..].iter().for_each(|_| out.push(".."));
        t[common..].iter().for_each(|c| out.push(c));
        out.to_string_lossy().to_string()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_protected_place_spelled_through_a_firmlink_is_refused() {
        let dir = scratch("firmlink");
        let home = dir.join("home");
        // the data volume is also reachable under /System/Volumes/Data: the same folders, spelled otherwise
        let real = home.canonicalize().expect("home");
        let spelled = Path::new("/System/Volumes/Data").join(real.strip_prefix("/").expect("absolute"));
        if spelled.is_dir() {
            for from in [spelled.clone(), spelled.join("Pictures")] {
                assert!(refuse_protected_place_in("folder.rename", &from.to_string_lossy(), Some(&home)).is_err(), "{}", from.display());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_protected_place_reached_through_a_linked_parent_is_refused() {
        let dir = scratch("linked");
        let home = dir.join("home");
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(&home, &alias).expect("link");
        // the home folder is spelled one way, the path another, both naming the same folder
        let through_the_link = alias.join("Pictures");
        assert!(refuse_protected_place_in("folder.rename", &through_the_link.to_string_lossy(), Some(&home)).is_err());
        assert!(
            refuse_protected_place_in("folder.rename", &alias.join("Pictures").to_string_lossy(), Some(&alias)).is_err(),
            "home spelled through the link"
        );
        // a link that merely points at Pictures is its own folder: renaming it renames the link
        let shortcut = dir.join("shortcut");
        std::os::unix::fs::symlink(home.join("Pictures"), &shortcut).expect("link");
        assert!(refuse_protected_place_in("folder.rename", &shortcut.to_string_lossy(), Some(&home)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A name the folder has, and the same name in another case that two photos share (as a
    /// case-sensitive file system sees them): one name, listed once, as already in the folder.
    #[test]
    fn a_name_in_two_cases_is_one_clash() {
        let mut c = super::Clashes::default();
        c.add("A.jpg", true);
        c.add("a.jpg", false);
        c.add("a.jpg", false);
        c.add("b.jpg", false);
        c.add("B.JPG", true);
        assert_eq!(c.len(), 2);
        assert_eq!(c.reason("out"), "A.jpg, b.jpg already in out");
    }
}
