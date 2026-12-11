//! Local: browse a folder on disk without adding it to the library (Lightroom's Local tab).
//! The folder's photos are probed in place as `local` photos — only folder views list them —
//! and edits go to the files' XMP sidecars like any photo added in place. "Add to My Photos"
//! makes them ordinary library photos.
//!
//! Each browse records when the folders it listed were browsed. Untouched records of folders
//! not browsed for [`Session::forget_local_days`] are forgotten (when the library opens, or with
//! `library.forgetLocal`); see [`lightcraft_catalog::local`] for what "untouched" means. Files
//! and sidecars on disk are never touched, and browsing the folder again brings them back. A
//! browse also forgets at once the untouched records of the folder's files that are gone from
//! the disk (deleted or moved by another app), so the folder shows what is on disk.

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
    let files = crate::import::browse_files(&input, &dir.to_string_lossy(), subfolders);
    s.import_probes = input.take_probes();
    let files = files.map_err(|e| bad(C, format!("{path}: {e}")))?;
    // looking at a folder never brings its deleted photos back (importing the files does)
    let opts = ImportOptions { mode: ImportMode::Add, local: true, on_deleted: crate::import::OnDeleted::Skip, ..Default::default() };
    let report = import_with(s, &files, &opts)?;
    let forgotten = forget_gone(s, &dir_s, subfolders, &files);
    stamp_browsed(s, &dir_s, &files);
    s.browse = Some(Browse { path: dir_s.clone(), subfolders });
    s.source = LibrarySource::Folder;
    s.keep_active_in_view();
    let shown = s.visible().len();
    Ok(json!({
        "path": dir_s,
        "subfolders": subfolders,
        "photos": shown,
        "new": report.imported.len(),
        "failed": report.failed.len(),
        "forgotten": forgotten,
    }))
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
            // a file left out of the listing is checked on disk: another spelling of its path, or
            // a listing that missed it, keeps it
            Source::File { path } => in_folder(path, dir, subfolders) && !listed.contains(path.as_str()) && !Path::new(path).exists(),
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
            "{path, name} — rename a folder on disk (its files and sidecars go along) and relink the photos in it; one undo step (undo renames it back, refused if the old name is taken); refused for the home folder and its Pictures, Desktop and Downloads; refused in plain words, with nothing changed, when the folder isn't there or its disk isn't connected, or the disk says no → {path, relinked}",
            always,
            |s, p| {
                let from = str_param(p, "path").ok_or_else(|| bad("folder.rename", "missing path"))?.trim_end_matches(['/', '\\']).to_string();
                refuse_protected_place("folder.rename", &from)?;
                let from = rewrite_case_only_library_path(s, &from);
                let name = str_param(p, "name")
                    .map(str::trim)
                    .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..")
                    .ok_or_else(|| bad("folder.rename", "give a folder name (no slashes)"))?;
                let to = Path::new(&from).with_file_name(name).to_string_lossy().to_string();
                let n = move_folder(s, &from, &to).map_err(crate::EngineError::Other)?;
                Ok(json!({"path": to, "relinked": n}))
            }
        ),
        cmd!(
            "folder.move",
            "Move Folder",
            [],
            None,
            "{path, into: destination folder} — move a folder on disk into another and relink the photos in it; one undo step (undo moves it back, refused if the old place is taken); refused for the home folder and its Pictures, Desktop and Downloads; the destination folder must exist (it is never created) and be on the same disk (never copied and deleted); every other refusal (a missing folder, a disk that isn't connected, no permission, another disk) is a plain sentence naming the folder, with nothing changed → {path, relinked}",
            always,
            |s, p| {
                let from = str_param(p, "path").ok_or_else(|| bad("folder.move", "missing path"))?.trim_end_matches(['/', '\\']).to_string();
                refuse_protected_place("folder.move", &from)?;
                let from = rewrite_case_only_library_path(s, &from);
                let into = str_param(p, "into").ok_or_else(|| bad("folder.move", "missing into"))?;
                let into = spelling_in_open_library(s, into, false).map_err(|e| bad("folder.move", e))?;
                let name = Path::new(&from).file_name().ok_or_else(|| bad("folder.move", "bad path"))?;
                let to = Path::new(&into).join(name).to_string_lossy().to_string();
                let n = move_folder(s, &from, &to).map_err(crate::EngineError::Other)?;
                Ok(json!({"path": to, "relinked": n}))
            }
        ),
        cmd!(
            "folder.create",
            "New Folder on Disk",
            [],
            None,
            "{parent, name} — create a folder on disk inside `parent` (refused if the name is taken); one undo step (undo removes it again while it is empty) → {path}",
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
            "{path, subfolders?: bool} — show a folder's photos without adding them to the library (they're read in place; edits go to XMP sidecars) → {path, photos, new}",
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

/// A folder's own name in curly quotes, for a sentence (the whole path when it has none).
fn quoted(path: &str) -> String {
    format!("“{}”", Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().to_string()))
}

/// Whether a mount point exists: `Some(false)` only when the file system says it is not there
/// (a stale or unreadable mount answers with an error, `None`).
pub(crate) type Probe<'a> = &'a dyn Fn(&str) -> Option<bool>;

fn real_probe(path: &str) -> Option<bool> {
    Path::new(path).try_exists().ok()
}

/// The name of the disk or share `path` is on when that disk isn't there. The rule, from the
/// path alone: a path that lies on a mounted disk or share (`/Volumes/<name>`, `/mnt/<name>`,
/// `/media/<user>/<name>`, a drive letter, `\\server\share`…) is offline when the file system
/// says its mount point does not exist. A mount point that is left behind empty (some Linux
/// setups) or answers with an error (a stale share) isn't told from a deleted folder: those
/// read "isn't there (moved or deleted, or is its disk connected?)".
fn offline_disk(path: &str, probe: Probe) -> Option<String> {
    let (mount, name) = lightcraft_catalog::folders::disk_of(path)?;
    // a bare drive letter (`D:`) means the current folder on that drive, so ask for its root
    let at = if mount.ends_with(':') { format!("{mount}/") } else { mount };
    (probe(&at) == Some(false)).then_some(name)
}

/// "`folder` is on “disk”, which isn't connected", when it is.
fn offline_refusal(folder: &str, probe: Probe) -> Option<String> {
    let disk = offline_disk(folder, probe)?;
    // the disk's own root (`/Volumes/nas`) isn't "on" itself
    let subject = if lightcraft_catalog::folders::is_disk_root(folder) {
        format!("“{disk}” isn't connected")
    } else {
        format!("{} is on “{disk}”, which isn't connected", quoted(folder))
    };
    Some(format!("{subject}. Nothing was moved. To go on: connect it and try again."))
}

/// An OS error without its number or final full stop, starting in lower case, for the middle of
/// a sentence: "permission denied", "input/output error".
fn plain_reason(e: &std::io::Error) -> String {
    let text = e.to_string();
    let reason = text.split(" (os error").next().unwrap_or(&text).trim_end_matches('.');
    let mut chars = reason.chars();
    chars.next().map(|c| c.to_lowercase().chain(chars).collect::<String>()).unwrap_or_default()
}

/// What it means that looking at `folder` failed with `e`, when that isn't "isn't there": no
/// permission to look, or the disk answers with an error (a stale or broken share). `None` for
/// a folder that is simply not there.
pub(crate) fn look_refusal(folder: &str, e: &std::io::Error) -> Option<String> {
    match e.kind() {
        // a path that runs through a file (`notes.txt/sub`) is as missing as one that isn't there
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => None,
        std::io::ErrorKind::PermissionDenied => Some(format!(
            "LightCraft isn't allowed to open {}. Nothing was moved. To go on: change the permissions of the folders that hold it, or do it with your file manager.",
            quoted(folder)
        )),
        _ => Some(format!(
            "{} can't be reached right now: {}. Nothing was moved. To go on: check that its disk is connected, then try again.",
            quoted(folder),
            plain_reason(e)
        )),
    }
}

/// Why the folder to move can't be: its disk is offline, it isn't there, it is a file or it
/// can't be looked at. `probe` answers whether a mount point exists (tests give their own).
pub(crate) fn source_refusal(from: &str, probe: Probe) -> String {
    if let Some(text) = offline_refusal(from, probe) {
        return text;
    }
    match std::fs::metadata(from) {
        Ok(_) => return format!("{} is not a folder. Nothing was moved.", quoted(from)),
        Err(e) => {
            if let Some(text) = look_refusal(from, &e) {
                return text;
            }
        }
    }
    // on a disk or share the folder may be gone, or the disk is only not answering
    // (a drive letter is not told from the system disk, so a local folder keeps the short wording)
    let on_disk = lightcraft_catalog::folders::disk_of(from).is_some_and(|(mount, _)| !mount.ends_with(':'));
    let why = if on_disk { "moved or deleted, or is its disk connected?" } else { "moved or deleted?" };
    format!("{} isn't there ({why}). Nothing was moved.", quoted(from))
}

/// Why the folder `to` goes into can't hold it: its disk is offline, it isn't there or can't
/// be looked at. Nothing is created: a move never makes the destination's folders itself.
/// With `going_back` (undo and redo putting a folder back where a step had it), a folder that
/// isn't there is one that was removed since: the person is told to create it again.
fn parent_refusal(parent: &Path, going_back: bool) -> String {
    let parent_text = parent.to_string_lossy();
    if let Some(text) = offline_refusal(&parent_text, &real_probe) {
        return text;
    }
    match std::fs::metadata(parent) {
        Ok(_) => return format!("{} is not a folder. Nothing was moved.", quoted(&parent_text)),
        Err(e) => {
            if let Some(text) = look_refusal(&parent_text, &e) {
                return text;
            }
        }
    }
    if going_back {
        let within =
            parent.parent().filter(|g| !g.as_os_str().is_empty()).map(|g| format!(" in {}", quoted(&g.to_string_lossy()))).unwrap_or_default();
        return format!(
            "{} isn't there any more (moved or deleted, or is its disk connected?). Nothing was moved. To go on: create a folder named {}{within} again, or connect its disk, then try again.",
            quoted(&parent_text),
            quoted(&parent_text)
        );
    }
    format!(
        "{} isn't there (is its disk connected?). Nothing was moved. To go on: connect its disk or create the folder first, then try again.",
        quoted(&parent_text)
    )
}

/// The rename or move that failed, in plain words: what the person asked for, why it didn't
/// happen and what to do, with no OS error number. Moving to another disk is refused (the
/// folder would have to be copied and the original deleted, which a rename never does).
fn move_error(from: &str, to: &str, e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let (src, dst) = (Path::new(from), Path::new(to));
    let parent = dst.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let what = if src.parent() == dst.parent() {
        format!("rename {} to {}", quoted(from), quoted(to))
    } else {
        format!("move {} into {}", quoted(from), quoted(&parent))
    };
    match e.kind() {
        ErrorKind::PermissionDenied => {
            format!(
                "LightCraft isn't allowed to {what}. Nothing was moved. To go on: change the folders' permissions, or do it with your file manager."
            )
        }
        ErrorKind::CrossesDevices => format!(
            "{} is on a different disk than {}, and LightCraft doesn't copy whole folders between disks. Nothing was moved. To go on: move it with Finder or your file manager, or copy it there yourself and remove the original.",
            quoted(from),
            quoted(&parent)
        ),
        _ => format!("LightCraft couldn't {what}: {}. Nothing was moved.", plain_reason(e)),
    }
}

/// Rename `from` to `to` on disk (a folder; everything in it goes along). Never overwrites:
/// refused when `to` exists (a case-only rename on a case-insensitive file system goes through
/// a temporary name). Never creates the folder `to` goes into: it must be there already.
pub(crate) fn rename_folder_on_disk(from: &str, to: &str) -> std::result::Result<(), String> {
    rename_folder_with(from, to, &|a, b| std::fs::rename(a, b))
}

/// The refusals that need only a look at the disk, before anything is changed: the folder isn't
/// there (or its disk is offline), it would go into itself, or the folder it goes into isn't there.
fn check_places(from: &str, to: &str) -> std::result::Result<(), String> {
    let (src, dst) = (Path::new(from), Path::new(to));
    if !src.is_dir() {
        return Err(source_refusal(from, &real_probe));
    }
    // as written, and as the disk has it: a link in the destination's path can lead back into the folder
    let (real_src, real_dst) = (resolved(src), resolved(dst));
    if (dst != src && dst.starts_with(src)) || (real_dst != real_src && real_dst.starts_with(&real_src)) {
        return Err(format!("{} can't be moved into itself. Nothing was moved.", quoted(from)));
    }
    match dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) if !parent.is_dir() => Err(parent_refusal(parent, false)),
        _ => Ok(()),
    }
}

/// The destination is taken: refused unless it only differs from `from` by letter case.
fn check_free(from: &str, to: &str) -> std::result::Result<(), String> {
    let case_only = from != to && from.to_lowercase() == to.to_lowercase();
    if Path::new(to).exists() && !case_only {
        return Err(format!("{to} already exists"));
    }
    Ok(())
}

/// Every refusal a rename of `from` to `to` would make that can be known before it is tried: the places, a taken
/// destination and, where the system says which disk a folder is on, a move to another disk. A move that goes on
/// to change anything first (finishing sidecar repairs) calls this before it does.
fn check_before_moving(from: &str, to: &str) -> std::result::Result<(), String> {
    check_places(from, to)?;
    check_free(from, to)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let parent = Path::new(to).parent().filter(|p| !p.as_os_str().is_empty());
        if let (Ok(src), Some(Ok(dst))) = (std::fs::symlink_metadata(from), parent.map(std::fs::metadata))
            && src.dev() != dst.dev()
        {
            return Err(move_error(from, to, &std::io::ErrorKind::CrossesDevices.into()));
        }
    }
    Ok(())
}

/// [`rename_folder_on_disk`] with the file-system rename given, so a test can make it fail the
/// way a disk does (another device, no permission).
pub(crate) fn rename_folder_with(from: &str, to: &str, rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>) -> std::result::Result<(), String> {
    let (src, dst) = (Path::new(from), Path::new(to));
    check_places(from, to)?;
    check_free(from, to)?;
    let case_only = from != to && from.to_lowercase() == to.to_lowercase();
    if case_only {
        let tmp = src.with_file_name(format!(".lc-rename-{}", std::process::id()));
        if tmp.exists() {
            return Err(format!("{} already exists", tmp.display()));
        }
        rename(src, &tmp).map_err(|e| move_error(from, to, &e))?;
        return rename(&tmp, dst).map_err(|e| match rename(&tmp, src) {
            Ok(()) => move_error(from, to, &e),
            // the folder is left under the temporary name: say where, never "nothing was moved"
            Err(back) => format!(
                "LightCraft couldn't rename {} to {}: {}, and couldn't put it back under its old name either: {}. The folder is now at {} (its name starts with a dot). To go on: rename it by hand to {} or back to {}.",
                quoted(from),
                quoted(to),
                plain_reason(&e),
                plain_reason(&back),
                tmp.display(),
                quoted(to),
                quoted(from)
            ),
        });
    }
    rename(src, dst).map_err(|e| move_error(from, to, &e))
}

/// Do an undo step's folder change on disk: rename `from` → `to`; with `to` empty, remove the
/// empty folder `from`; with `from` empty, create the folder `to`. Never overwrites.
pub(crate) fn folder_on_disk(from: &str, to: &str) -> std::result::Result<(), String> {
    match (from.is_empty(), to.is_empty()) {
        (false, false) => {
            // undo and redo never make the folder a step's folder goes back into: when it was removed since, say to
            // create it again (a missing folder to move keeps its own refusal, from the rename)
            if let Some(parent) = Path::new(to).parent().filter(|p| !p.as_os_str().is_empty())
                && !parent.is_dir()
                && Path::new(from).is_dir()
            {
                return Err(parent_refusal(parent, true));
            }
            rename_folder_on_disk(from, to)
        }
        (false, true) => remove_empty_folder(from),
        (true, false) => {
            if Path::new(to).exists() {
                return Err(format!("{to} already exists"));
            }
            std::fs::create_dir(to).map_err(|e| format!("{to}: {e}"))
        }
        (true, true) => Ok(()),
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

/// `folder.create`: a new folder on disk inside `parent`; undo removes it while it is empty.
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
    let path = Path::new(parent).join(name).to_string_lossy().to_string();
    if Path::new(&path).exists() {
        return Err(bad(C, format!("{path} already exists: choose another name")));
    }
    folder_on_disk("", &path).map_err(|e| bad(C, e))?;
    let undo = crate::FolderMove { from: path.clone(), to: String::new(), on_disk: true };
    if let Err(e) = s.commit_with_folder(&format!("Create Folder “{name}”"), Op::Batch { ops: vec![] }, undo) {
        let _ = remove_empty_folder(&path);
        return Err(e);
    }
    Ok(json!({"path": path}))
}

/// `photo.moveToFolder`: move the photos' files (with their sidecars) into `folder` and relink
/// them, as one undo step. Virtual copies follow their master's file. Never overwrites: a name
/// already taken in `folder` refuses the whole move.
fn move_to_folder(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.moveToFolder";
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
    let mut clashes: Vec<String> = Vec::new();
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
        if to.exists() || !taken.insert(to_s.to_lowercase()) {
            clashes.push(file.to_string_lossy().to_string());
            continue;
        }
        let name = ph.file_name.clone();
        plans.push(crate::rename::RenamePlan { id: id.0, from: name.clone(), to: name, from_path: Some(path.clone()), to_path: Some(to_s) });
    }
    if !clashes.is_empty() {
        let s_ = if clashes.len() == 1 { "" } else { "s" };
        return Err(bad(
            C,
            format!("{} already in {folder}: nothing was moved. Rename the photo{s_} first or choose another folder", clashes.join(", ")),
        ));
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

/// After a folder moved from `from` to `to`: a browsed folder at or below it follows.
pub(crate) fn follow_folder(s: &mut Session, from: &str, to: &str) {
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
    if let Some(b) = &mut s.browse
        && let Some(rel) = rest_under(Path::new(&b.path), Path::new(from), fold_case)
    {
        b.path = if rel.as_os_str().is_empty() { to.to_string() } else { Path::new(to).join(rel).to_string_lossy().to_string() };
        // with filters off the filter stays empty: Cmd+L brings back the one put aside
        if s.shelved_filter.is_none() {
            let f = b.path.clone();
            s.filter.folder = Some(f);
        }
    }
}

/// A chosen library folder at or below `from` becomes the same place below `to`. Compared the
/// way the filter does, by folder identity, so a differently spelled choice is not widened to
/// the folder itself.
fn follow_library_folder(chosen: &mut Option<String>, from: &str, to: &str, fold_case: bool) {
    let Some(c) = chosen.as_deref() else { return };
    let rest = lightcraft_catalog::query::folder_rest(c, from).or_else(|| {
        fold_case
            .then(|| rest_under(Path::new(c), Path::new(from), true).map(|rel| rel.iter().map(|n| n.to_string_lossy().into_owned()).collect()))
            .flatten()
    });
    if let Some(rest) = rest {
        // joined by the platform, so the result is spelled like `to` and like a path read from disk
        *chosen = Some(rest.iter().fold(PathBuf::from(to), |p, name| p.join(name)).to_string_lossy().to_string());
    }
}

/// `path` with links in the folders above it resolved, so `/alias/Lib` and `/real/Lib` compare
/// as the one folder they are. The last name stays as written, so a link that is itself moved
/// still differs from what it points to. A path that can't be resolved (it isn't there) is
/// taken as written.
fn resolved(path: &Path) -> std::path::PathBuf {
    match (path.parent().filter(|p| !p.as_os_str().is_empty()).and_then(|p| p.canonicalize().ok()), path.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// Why a folder can't move while the library at `library` is open: it is the library's own
/// folder or one of the folders right inside it (`Originals`, `thumbs`), or it holds the library,
/// and moving it would take the library along. `src` and `library` are spelled alike (both as
/// written, or both as the disk has them).
fn library_refusal(from: &str, src: &Path, library: &Path) -> String {
    let (folder, lib) = (quoted(from), quoted(&library.to_string_lossy()));
    if src == library {
        format!(
            "{folder} is the open library's own folder, so it can't be moved or renamed while that library is open. Nothing was moved. To go on: open another library first."
        )
    } else if src.starts_with(library) {
        format!(
            "{folder} is part of the open library {lib}, which keeps the folders right inside it where they are, so it can't be moved or renamed. Nothing was moved. To go on: move or rename a folder inside it instead."
        )
    } else {
        format!(
            "{folder} holds the open library {lib}, so it can't be moved or renamed while that library is open. Nothing was moved. To go on: open another library first, or move a folder that doesn't hold it."
        )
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
pub(crate) fn move_folder(s: &mut Session, from: &str, to: &str) -> std::result::Result<usize, String> {
    let src = Path::new(from);
    check_places(from, to)?;
    // `a/../b` names a folder without spelling it, which the checks below and the relink can't see
    if src.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!("{from}: give the folder's path without '..'"));
    }
    // the library folder itself (and its parents), and its own top-level folders (`Originals`, `thumbs`), stay
    // where the library expects them; folders below those (an import's date folders) can be renamed. Compared as
    // the folders are on disk (a differently spelled or linked path to the library names the same folder), with
    // the spelling as a fallback where that can't be told
    if let Some(l) = s.library.as_ref() {
        let (lib, chosen) = (l.dir.canonicalize().unwrap_or_else(|_| l.dir.clone()), src.canonicalize().unwrap_or_else(|_| src.to_path_buf()));
        if lib.starts_with(&chosen) || chosen.parent() == Some(lib.as_path()) {
            return Err(library_refusal(from, &chosen, &lib));
        }
        if l.dir.starts_with(src) || src.parent() == Some(l.dir.as_path()) {
            return Err(library_refusal(from, src, &l.dir));
        }
    }
    // a folder inside the library reached through a link would move on disk, but its photos are stored under the
    // library's own spelling, so the relink below couldn't find them. A path that differs only in letter case is
    // the library's own folder: rewrite it so relink matches, and do the same for the destination.
    let from = spelling_in_open_library(s, from, true)?;
    let to = spelling_in_open_library(s, to, false)?;
    let (src, dst) = (Path::new(&from), Path::new(&to));
    // A refusal that is already known changes nothing, the repairs included.
    check_before_moving(&from, &to)?;
    // Repairs retain their exact old paths, including those on surviving history entries.
    // Complete them before the directory moves; an unavailable repair leaves it in place.
    s.repair_sidecars_with(&crate::rename::RealFs).map_err(|e| e.to_string())?;
    rename_folder_on_disk(&from, &to)?;
    // photos are stored under the spelling they were added with: the folder as written, or as the disk has it
    // (a link in the path to the folder, or to its parent, resolved); each keeps the spelling it has. Letter case
    // in a library prefix may differ either way; a folder outside the library is matched as written
    let (real_src, real_dst) = (resolved(src), resolved(dst));
    let fold_case = s.library.as_ref().is_some_and(|l| src.starts_with(&l.dir));
    // the resolved spelling is compared with the library's folder as the disk has it too
    let fold_real = s.library.as_ref().is_some_and(|l| real_src.starts_with(&l.dir) || l.dir.canonicalize().is_ok_and(|d| real_src.starts_with(d)));
    let mut ops: Vec<Op> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => {
                let path = Path::new(path);
                match rest_under(path, src, fold_case) {
                    Some(rel) => Some((p.id, p.file_name.clone(), dst.join(rel))),
                    None => rest_under(path, &real_src, fold_real).map(|rel| (p.id, p.file_name.clone(), real_dst.join(rel))),
                }
            }
            _ => None,
        })
        .map(|(id, file_name, np)| Op::Relink {
            id,
            file_name,
            source: lightcraft_catalog::Source::File { path: np.to_string_lossy().to_string() },
            format: None,
        })
        .collect();
    let n = ops.len();
    // what the library knows about the folder (and those inside it) goes along, in the same step
    let records = s.catalog.folder_records_follow(&from, &to);
    // (the second pass may clear what the first already cleared at the destination, after the first carried
    // something there: a clear of a key the first pass cleared is left out)
    let cleared: std::collections::HashSet<String> = records
        .iter()
        .filter_map(|o| match o {
            Op::SetFolderRecord { folder, record: None } => Some(folder.clone()),
            _ => None,
        })
        .collect();
    ops.extend(records);
    // a second pass when either end was reached through a link: the records under the real paths follow too
    if real_src != src || real_dst != dst {
        ops.extend(
            s.catalog
                .folder_records_follow(&real_src.to_string_lossy(), &real_dst.to_string_lossy())
                .into_iter()
                .filter(|o| !matches!(o, Op::SetFolderRecord { folder, record: None } if cleared.contains(folder))),
        );
    }
    let name = Path::new(&to).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let renamed = src.parent() == dst.parent();
    let label = if renamed { format!("Rename Folder to “{name}”") } else { format!("Move Folder “{name}”") };
    let folder = crate::FolderMove { from: to.to_string(), to: from.to_string(), on_disk: true };
    if let Err(e) = s.commit_with_folder(&label, Op::Batch { ops }, folder) {
        if matches!(e, crate::EngineError::Catalog(lightcraft_catalog::CatalogError::PartlyApplied { .. })) {
            // part of it stays, and the undo step that takes it back renames the folder: it stays where it is
            return Err(e.to_string());
        }
        // the catalog didn't take it: put the folder back where the photos still point
        let back = rename_folder_on_disk(&to, &from).err().map(|b| format!("; moving it back failed too: {b}")).unwrap_or_default();
        return Err(format!("{e}{back}"));
    }
    follow_folder(s, &from, &to);
    Ok(n)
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
}
