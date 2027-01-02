use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::selection::strs;
use super::{AlbumId, PhotoId, Result, Selection, Session, Value, bad, bool_or, json, str_param};
use crate::walk::Limits;

/// How the watched folder is listed (the file-system half of `library.autoImportScan`): taken from the session
/// ([`AutoImportWalk::of`]), then listed, in the app on a worker thread ([`AutoImportWalk::list`]).
#[derive(Clone, Debug, PartialEq)]
pub struct AutoImportWalk {
    pub folder: String,
    /// Also list the photos in subfolders. Hidden folders, links to folders and the library's own folders
    /// ([`crate::walk::keeps_out`]) are never entered.
    pub subfolders: bool,
    /// The open library's folder.
    pub library: Option<PathBuf>,
    /// How far a listing with subfolders goes.
    pub limits: Limits,
}

/// What [`AutoImportWalk::list`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutoImportListing {
    /// (path, size) of each file.
    pub files: Vec<(String, u64)>,
    pub warnings: Vec<AutoImportWarning>,
}

/// What a listing with subfolders left out. Its text is English; the app translates it.
#[derive(Clone, Debug, PartialEq)]
pub enum AutoImportWarning {
    /// This folder, or files in it, couldn't be read, and why.
    Unreadable { folder: String, error: String },
    /// Folders that couldn't be read, in all, when they are too many to name each.
    ManyUnreadable { count: usize },
    /// Entries whose kind couldn't be read.
    Unexamined { count: usize },
    /// Photos whose path isn't valid Unicode.
    NotUnicode { count: usize },
    /// The listing stopped at its limits.
    Stopped { levels: usize, entries: usize },
}

impl std::fmt::Display for AutoImportWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable { folder, error } => write!(f, "Auto Import can't read everything in {folder}: {error}"),
            Self::ManyUnreadable { count } => write!(f, "Auto Import can't read {count} folders"),
            Self::Unexamined { count } => write!(f, "Auto Import skipped {count} files or folders it couldn't examine"),
            Self::NotUnicode { count } => write!(f, "Auto Import skipped {count} photos whose names aren't valid Unicode"),
            Self::Stopped { levels, entries } => write!(
                f,
                "Auto Import didn't look through every subfolder: it goes {levels} levels deep and through {entries} files and folders at most"
            ),
        }
    }
}

impl AutoImportWalk {
    /// The session's auto-import listing, if a watched folder is set.
    pub fn of(s: &Session) -> Option<Self> {
        let library = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        Some(Self::new(s.import_defaults.auto_folder.as_deref()?, s.import_defaults.auto_subfolders, library))
    }

    /// A listing of `folder`, at most 16 levels and 200,000 entries: it runs every few seconds.
    pub fn new(folder: &str, subfolders: bool, library: Option<PathBuf>) -> Self {
        AutoImportWalk { folder: folder.to_string(), subfolders, library, limits: Limits { max_depth: 16, max_entries: 200_000 } }
    }

    /// List the watched folder. An error only when it can't be listed itself.
    pub fn list(&self) -> std::result::Result<AutoImportListing, String> {
        if !self.subfolders {
            return Ok(AutoImportListing { files: list_auto_import_folder(&self.folder)?, warnings: Vec::new() });
        }
        let folder = &self.folder;
        let root = Path::new(folder);
        std::fs::read_dir(root).map_err(|e| format!("{folder}: {e}"))?;
        let library = self.library.as_deref();
        // (the photos copied into the library are not arrivals)
        if library.is_some_and(|l| crate::walk::keeps_out(root, l)) {
            return Err(format!("{folder}: the library keeps its own files here"));
        }
        // a photo reached through a link to a folder would be added a second time under that name
        let is_link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
        let walked = crate::walk::files_in_entering(root, library, self.limits, crate::import::is_supported, |p| !is_link(p));
        let mut unreadable: BTreeMap<PathBuf, String> = walked.refused.into_iter().collect();
        let mut files = Vec::new();
        let mut not_unicode = 0_usize;
        for path in walked.files {
            let Some(name) = path.to_str() else {
                not_unicode = not_unicode.saturating_add(1);
                continue;
            };
            match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => files.push((name.to_string(), m.len())),
                Ok(_) => {}
                // moved or deleted since it was listed
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    unreadable.entry(path.parent().unwrap_or(root).to_path_buf()).or_insert_with(|| e.to_string());
                }
            }
        }
        let mut warnings = Vec::new();
        // (first, as it is the one that is said: the folders named can stay the same while more are refused)
        if walked.refused_unnamed > 0 {
            warnings.push(AutoImportWarning::ManyUnreadable { count: unreadable.len().saturating_add(walked.refused_unnamed) });
        }
        warnings.extend(
            unreadable.into_iter().map(|(folder, error)| AutoImportWarning::Unreadable { folder: folder.to_string_lossy().to_string(), error }),
        );
        if walked.unexamined > 0 {
            warnings.push(AutoImportWarning::Unexamined { count: walked.unexamined });
        }
        if not_unicode > 0 {
            warnings.push(AutoImportWarning::NotUnicode { count: not_unicode });
        }
        if walked.truncated {
            warnings.push(AutoImportWarning::Stopped { levels: self.limits.max_depth, entries: self.limits.max_entries });
        }
        Ok(AutoImportListing { files, warnings })
    }
}

/// The visible files at the top level of the auto-import folder, with their sizes.
pub fn list_auto_import_folder(folder: &str) -> std::result::Result<Vec<(String, u64)>, String> {
    let rd = std::fs::read_dir(folder).map_err(|e| format!("{folder}: {e}"))?;
    Ok(rd
        .flatten()
        // (a dot name is hidden without reading anything)
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| {
            let path = e.path();
            // through a link: its target's type and size
            let m = std::fs::metadata(&path).ok().filter(|m| m.is_file())?;
            // but a link's own hidden attribute, not its target's, as in a folder walk; any other
            // file's is in the metadata just read (an entry of unknown type may be a link)
            let hidden = if e.file_type().map_or(true, |t| t.is_symlink()) {
                crate::walk::is_hidden_entry(&e)
            } else {
                crate::walk::is_hidden_with(&path, &m)
            };
            (!hidden).then(|| (path.to_string_lossy().to_string(), m.len()))
        })
        .collect())
}

/// `library.import`'s params, checked.
pub struct ImportRequest {
    pub paths: Vec<String>,
    pub opts: crate::import::ImportOptions,
    pub album: Option<u64>,
    pub album_name: Option<String>,
}

/// Validate layouts before a manual transfer or a change to the watched folder's settings.
pub(super) fn organization(cmd: &str, p: &Value) -> Result<crate::import::Organize> {
    let Some(value) = p.get("organize").filter(|v| !v.is_null()) else { return Ok(Default::default()) };
    let organize = value
        .as_str()
        .and_then(crate::import::Organize::parse)
        .ok_or_else(|| bad(cmd, "organize must be date, month, yearMonth, flat or a folder template like {date:%Y}/{date:%Y%m%d}"))?;
    if let crate::import::Organize::Template(t) = &organize
        && let Some(e) = crate::rename::folder_template_error(t)
    {
        return Err(bad(cmd, e));
    }
    Ok(organize)
}

pub(super) fn missing_date(cmd: &str, p: &Value) -> Result<crate::import::MissingDate> {
    let Some(value) = p.get("missingDate").filter(|v| !v.is_null()) else { return Ok(Default::default()) };
    serde_json::from_value(value.clone()).map_err(|_| bad(cmd, "missingDate must be file, unknown or zero"))
}

/// Parse and check `library.import`'s params (the app's import task runs the import itself, on a
/// worker thread, with the same options). No file-system calls, except for a path that names a
/// camera's staging folder.
pub fn import_params(s: &Session, p: &Value) -> Result<ImportRequest> {
    let paths = strs(p, "paths");
    let mode = match str_param(p, "mode").unwrap_or("add") {
        "add" => crate::import::ImportMode::Add,
        "copy" => crate::import::ImportMode::Copy,
        "move" => crate::import::ImportMode::Move,
        other => return Err(bad("library.import", format!("unknown mode `{other}` (add|copy|move)"))),
    };
    let preset = match str_param(p, "preset").filter(|x| !x.is_empty()) {
        Some(id) => Some(s.presets.iter().find(|x| x.id == id).cloned().ok_or_else(|| bad("library.import", format!("unknown preset `{id}`")))?),
        None => None,
    };
    let album = p.get("album").and_then(Value::as_u64);
    if let Some(a) = album
        && s.catalog.album(AlbumId(a)).is_none_or(|al| al.folder || al.is_smart())
    {
        return Err(bad("library.import", "album must be a regular album"));
    }
    let organize = organization("library.import", p)?;
    let rename = str_param(p, "rename");
    let event = str_param(p, "event").unwrap_or_default().trim();
    if mode.for_library(s) != crate::import::ImportMode::Add
        && event.is_empty()
        && (matches!(&organize, crate::import::Organize::Template(t) if crate::import::folder_substitutes_event(t, ""))
            || rename.is_some_and(crate::import::uses_event))
    {
        return Err(bad("library.import", "the {event} tag needs an event name for this import"));
    }
    let metadata_preset = str_param(p, "metadataPreset").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    if let Some(n) = &metadata_preset
        && !s.metadata_presets.iter().any(|m| m.name.eq_ignore_ascii_case(n))
    {
        return Err(bad("library.import", format!("unknown metadata preset `{n}`")));
    }
    // the chosen preset and the import defaults' preset (presets saved earlier are kept in prefs)
    for n in metadata_preset.iter().chain(s.import_defaults.metadata_preset.iter()) {
        if let Some(mp) = s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n)) {
            crate::cmd::metadata::check_keywords(s, &mp.fields, "library.import")?;
        }
    }
    let on_deleted = match str_param(p, "onDeleted") {
        Some(v) => {
            crate::import::OnDeleted::parse(v).ok_or_else(|| bad("library.import", format!("unknown onDeleted `{v}` (restore|skip|fresh)")))?
        }
        None => Default::default(),
    };
    let rename_start = match p.get("renameStart").and_then(Value::as_u64) {
        Some(n) => usize::try_from(n).map_err(|_| bad("library.import", "renameStart is too large for this platform"))?,
        None => 1,
    };
    let backup = str_param(p, "backup").map(str::trim).filter(|b| !b.is_empty()).map(str::to_string);
    if backup.is_some() && mode == crate::import::ImportMode::Add {
        return Err(bad("library.import", "backup needs mode copy or move: adding in place copies nothing to back up"));
    }
    let local = bool_or(p, "local", false);
    if mode == crate::import::ImportMode::Add
        && !local
        && let Some(path) = paths.iter().find(|x| crate::camera_import::holds_staged(std::path::Path::new(x)))
    {
        return Err(bad("library.import", format!("{path}: {}", crate::camera_import::ADD_REFUSED)));
    }
    let keywords = strs(p, "keywords");
    for k in &keywords {
        s.catalog.check_keyword_name(k).map_err(|e| bad("library.import", e.to_string()))?;
    }
    let watch = match p.get("watchBatch") {
        None => None,
        Some(token) => Some(
            token
                .as_u64()
                .filter(|_| mode == crate::import::ImportMode::Copy && on_deleted == crate::import::OnDeleted::Skip)
                .and_then(|id| s.watched_copies.batch(id, &paths))
                .ok_or_else(|| bad("library.import", "this Auto Import batch is no longer available"))?,
        ),
    };
    let opts = crate::import::ImportOptions {
        watch,
        on_deleted,
        mode,
        temporary_sources: false,
        preset,
        keywords,
        destination: str_param(p, "destination").map(str::to_string),
        organize,
        missing_date: missing_date("library.import", p)?,
        event: event.to_string(),
        rename: rename.map(str::to_string),
        rename_start,
        metadata_preset,
        convert_dng: bool_or(p, "dng", false),
        backup,
        local,
        headers_only: false,
        // (only the Lightroom import makes records of duplicates)
        read_duplicates: false,
        recipe: crate::cmd::recipe_param(p, "library.import")?,
    };
    // (here, not only when the import starts: the dialog stays open when this check refuses it)
    if let Some(e) = crate::import::backup_refusal(s, &opts) {
        return Err(bad("library.import", e));
    }
    let album_name = str_param(p, "albumName").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    Ok(ImportRequest { paths, opts, album, album_name })
}

/// After a batch of an import was committed: the album (a new one named `album_name` when there
/// is no `album` and something was imported) gets the photos. Returns the report as JSON (with
/// `album`).
pub fn import_batch_done(s: &mut Session, report: crate::import::ImportReport, mut album: Option<u64>, album_name: Option<&str>) -> Result<Value> {
    let mut report = serde_json::to_value(report).unwrap_or_default();
    // photos an import restored from Recently Deleted take part like new ones (album, selection)
    let imported: Vec<u64> =
        ["imported", "restored"].iter().flat_map(|k| report[*k].as_array().into_iter().flatten().filter_map(Value::as_u64)).collect();
    if album.is_none()
        && let Some(name) = album_name
        && !imported.is_empty()
    {
        let r = s.execute("album.create", &json!({"name": name}))?;
        album = r["id"].as_u64();
    }
    if let Some(a) = album
        && !imported.is_empty()
    {
        // (album.addPhotos wants a selection: the new photos are about to be it)
        s.selection = Selection::single(PhotoId(imported[0]));
        s.execute("album.addPhotos", &json!({"id": a, "ids": imported}))?;
        report["album"] = json!(a);
    }
    Ok(report)
}

/// What every finished `library.import` does: the whole import is one undo step ("Add N Photos"),
/// and the first photo it brought in becomes the selection. The app's import task and the
/// background Immich import commit their batches through this too.
pub fn import_finished(s: &mut Session, commit0: u64, report: Value) -> Result<Value> {
    // one undo step for the whole import. The undo list is capped, so its length can't show how
    // many steps the import just made; the session's monotonic commit counter can.
    let ids_of = |k: &str| -> Vec<u64> { report[k].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default() };
    let (imported, restored) = (ids_of("imported"), ids_of("restored"));
    let n = usize::try_from(s.commits().wrapping_sub(commit0)).unwrap_or(usize::MAX);
    let (verb, count) = if imported.is_empty() && !restored.is_empty() { ("Restore", restored.len()) } else { ("Add", imported.len()) };
    s.merge_undo(n, &format!("{verb} {count} Photo{}", if count == 1 { "" } else { "s" }));
    let imported = if imported.is_empty() { restored } else { imported };
    if let Some(f) = imported.first() {
        s.selection = Selection::single(PhotoId(*f));
    }
    Ok(report)
}
