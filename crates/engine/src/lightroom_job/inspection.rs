//! Read-only Lightroom migration inspection.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::{LightroomImport, LightroomJob, LightroomProgress, MAX_INDEX_BYTES, is_master};
use crate::lightroom_catalog::{self, CatalogImport, ImportIndex, key};

const COMMAND: &str = "library.inspectLightroom";

/// A cancellable inspection. A migration preview runs the same import mapping against
/// a detached, in-memory session and reads the destination's index without writing it.
pub struct LightroomInspection {
    path: PathBuf,
    types_only: bool,
    temp_root: Option<PathBuf>,
    migration: Option<MigrationCheck>,
    progress: LightroomProgress,
}

enum MigrationDestination {
    Open(Option<PathBuf>),
    New(PathBuf),
}

struct MigrationCheck {
    destination: MigrationDestination,
    file_types: Option<lightroom_catalog::FileTypes>,
    update_existing: bool,
    catalog: lightcraft_catalog::Catalog,
    xmp: crate::sidecar::XmpPrefs,
    import_defaults: crate::import::ImportDefaults,
    presets: crate::presets::PresetList,
    metadata_presets: Vec<crate::cmd::metadata::MetadataPreset>,
    lut_profiles: Vec<crate::cmd::lut_profiles::LutProfile>,
    probe: Option<crate::media::FileProbe>,
    header_probe: Option<crate::media::FileProbe>,
    now: String,
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct MigrationPreview {
    additions: usize,
    existing: usize,
    warnings: Vec<String>,
    blocking_errors: Vec<String>,
}

fn inspect_error(message: impl Into<String>) -> crate::EngineError {
    crate::EngineError::BadParams { cmd: COMMAND.into(), msg: message.into() }
}

impl LightroomInspection {
    pub(crate) fn is_migration_preview(id: &str, params: &Value) -> bool {
        id == COMMAND && params.get("migrationPreview").and_then(Value::as_bool) == Some(true)
    }

    /// Capture the request and only the destination state needed for an import.
    pub fn new(s: &crate::Session, path: PathBuf, params: &Value) -> crate::Result<Self> {
        let types_only = lightroom_catalog::types_only(params).map_err(inspect_error)?;
        let migration = match params.get("migrationPreview") {
            None | Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => Some(MigrationCheck::new(s, params)?),
            Some(_) => return Err(inspect_error("migrationPreview must be true or false")),
        };
        // Unpack backups for a preview in system temporary storage. Even a temporary
        // directory in Interop would change the library the preview is checking.
        let temp_root = migration.is_none().then(|| lightroom_catalog::backup_temp_root(s)).flatten();
        Ok(Self { path, types_only, temp_root, migration, progress: LightroomProgress::default() })
    }

    pub fn progress(&self) -> LightroomProgress {
        self.progress.clone()
    }

    pub fn run(self, cancel: &AtomicBool) -> crate::Result<Value> {
        let Self { path, types_only, temp_root, migration, progress } = self;
        let active = || {
            if cancel.load(Ordering::Relaxed) { Err(crate::EngineError::Cancelled("Lightroom catalog inspection cancelled".into())) } else { Ok(()) }
        };
        active()?;
        let data = lightroom_catalog::read_source(&path, temp_root.as_deref(), cancel, &progress.catalog_total, &progress.catalog_done);
        active()?;
        let Some(migration) = migration else {
            let result = data.map_err(inspect_error)?.inspection(types_only);
            active()?;
            return Ok(result);
        };
        let mut preview = MigrationPreview::default();
        let mut result = match data {
            Ok(data) => {
                let mut result = data.inspection(true);
                preview.warnings.clone_from(&data.warnings);
                preview.warnings.extend(data.skipped.iter().map(lightroom_catalog::SkippedImage::migration_warning));
                data.migration_collection_warnings(&mut preview.warnings);
                match migration.check(&path, data, progress, cancel, &mut preview) {
                    Ok(report) if !types_only => result["missing"] = report["missing"].clone(),
                    Ok(_) => {}
                    Err(crate::EngineError::BadParams { msg, .. }) => preview.blocking_errors.push(format!("{}: {msg}", path.display())),
                    Err(e) => preview.blocking_errors.push(format!("{}: {e}", path.display())),
                }
                result
            }
            Err(e) => {
                preview.blocking_errors.push(format!("{}: {e}", path.display()));
                json!({})
            }
        };
        active()?;
        result["migrationPreview"] = json!(preview);
        Ok(result)
    }
}

impl MigrationCheck {
    fn new(s: &crate::Session, params: &Value) -> crate::Result<Self> {
        let destination = match params.get("into") {
            None | Some(Value::Null) => MigrationDestination::Open(lightroom_catalog::backup_temp_root(s)),
            Some(Value::String(into)) if into == "open" => MigrationDestination::Open(lightroom_catalog::backup_temp_root(s)),
            Some(Value::String(into)) if into == "new" => {
                let dir = params.get("destination").and_then(Value::as_str).map(PathBuf::from).filter(|p| p.is_absolute());
                MigrationDestination::New(dir.ok_or_else(|| inspect_error("destination must be the new library's absolute folder path"))?)
            }
            Some(_) => return Err(inspect_error("into must be \"open\" or \"new\"")),
        };
        let open = matches!(destination, MigrationDestination::Open(_));
        Ok(Self {
            destination,
            file_types: lightroom_catalog::parse_file_types(params).map_err(inspect_error)?,
            update_existing: params.get("updateExisting").and_then(Value::as_bool).unwrap_or(false),
            catalog: if open { s.catalog.clone() } else { lightcraft_catalog::Catalog::new() },
            xmp: if open { s.xmp } else { Default::default() },
            import_defaults: if open { s.import_defaults.clone() } else { Default::default() },
            presets: s.presets.clone(),
            metadata_presets: if open { s.metadata_presets.clone() } else { Vec::new() },
            lut_profiles: if open { s.lut_profiles.clone() } else { Vec::new() },
            probe: s.media.file_probe.clone(),
            header_probe: s.media.header_probe.clone(),
            now: (s.clock)(),
        })
    }

    fn check(
        self,
        path: &Path,
        mut data: CatalogImport,
        progress: LightroomProgress,
        cancel: &AtomicBool,
        preview: &mut MigrationPreview,
    ) -> crate::Result<Value> {
        lightroom_catalog::validate_for_job(&data).map_err(inspect_error)?;
        let selected = self.file_types.as_ref().map(|types| data.selected_masters(types)).transpose().map_err(inspect_error)?;
        let index = self.destination.index().map_err(inspect_error)?;
        let excluded = selected.map_or(0, |ids| data.keep_masters(ids));
        let mut scratch = crate::Session::new();
        scratch.catalog = self.catalog.clone();
        scratch.xmp = crate::sidecar::XmpPrefs { auto_write: false, ..self.xmp };
        scratch.import_defaults = self.import_defaults;
        scratch.presets = self.presets;
        scratch.metadata_presets = self.metadata_presets;
        scratch.lut_profiles = self.lut_profiles;
        scratch.media.file_probe = self.probe;
        scratch.media.header_probe = self.header_probe;
        let now = self.now;
        scratch.clock = Box::new(move || now.clone());
        // The scratch session has no library or stores. Add mode cannot place or remove
        // originals, and using ready directly bypasses archive creation and its write probe.
        let mut job = LightroomJob::new_with_progress(&mut scratch, path.to_path_buf(), self.update_existing, progress)?;
        let source_warnings = data.warnings.len();
        let start = job.ready(data, index, None, excluded, cancel)?;
        let mut import = LightroomImport::begin(&scratch, start)?;
        while let Some(batch) = job.next_batch(cancel) {
            let batch = batch?;
            for photo in &batch.photos {
                let src = &photo.src;
                if matches!(src.original, lightroom_catalog::Original::Refused(_)) {
                    continue; // The catalog reader already reported the refused path or its root.
                }
                if is_master(src) {
                    let path = key(&src.path);
                    if batch.missing_sources.contains(&path) {
                        preview.warnings.push(format!("image {}: original is missing or unavailable ({})", src.source_id, src.path));
                    } else if batch.cloud_sources.contains(&path) {
                        preview.warnings.push(format!("image {}: original is online-only ({})", src.source_id, src.path));
                    }
                }
            }
            import.commit(&mut scratch, batch)?;
            // No caller can undo or persist the scratch import.
            scratch.undo.clear();
            scratch.pending_log.clear();
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::EngineError::Cancelled("Lightroom catalog inspection cancelled".into()));
        }
        let retained_profiles = import.apply.photos_keeping_own_profile().collect();
        let (completion, index_bytes) = import.finish_measured(&mut scratch, true, self.destination.writes_index())?;
        let report = completion.report;
        // The scratch session has no library, so nothing above serialized the index the import would save.
        if let (Some(bytes), Some(path)) = (index_bytes, self.destination.index_path())
            && bytes > MAX_INDEX_BYTES
        {
            preview.blocking_errors.push(format!("{}: the Lightroom import index would exceed 16 MiB", path.display()));
        }
        preview.additions = report["imported"].as_u64().unwrap_or_default() as usize;
        preview.note_mapped_photos(&report["mapping"], &scratch.catalog, &self.catalog, self.update_existing, retained_profiles);
        // The import's warnings include the source warnings copied above. Keep those
        // once and append the warnings from mapping and staging the collections.
        if let Some(warnings) = report["warnings"].as_array() {
            preview.warnings.extend(warnings.iter().skip(source_warnings).filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(failed) = report["failed"].as_array() {
            preview.warnings.extend(failed.iter().filter_map(|entry| Some(format!("{}: {}", entry[0].as_str()?, entry[1].as_str()?))));
        }
        if let Some(unmapped) = report["unmapped"].as_object() {
            for (image, notes) in unmapped {
                for note in notes.as_array().into_iter().flatten().filter_map(Value::as_str) {
                    preview.warnings.push(format!("image {image}: unsupported develop setting {note}"));
                }
            }
        }
        Ok(report)
    }
}

impl MigrationPreview {
    fn note_mapped_photos(
        &mut self,
        mapping: &Value,
        scratch: &lightcraft_catalog::Catalog,
        destination: &lightcraft_catalog::Catalog,
        update_existing: bool,
        mut retained_profiles: HashSet<lightcraft_catalog::PhotoId>,
    ) {
        let mut existing = HashSet::new();
        for (image, id) in mapping.as_object().into_iter().flatten() {
            let Some(id) = id.as_u64().map(lightcraft_catalog::PhotoId) else { continue };
            // Several source rows can resolve to one destination photo. Report its final decision once.
            if retained_profiles.remove(&id)
                && let Some(photo) = scratch.photo(id)
            {
                self.warnings.push(format!(
                    "image {image}: {} keeps its own profile because the requested profile is incompatible with this photo",
                    photo.file_name
                ));
            }
            if let Some(photo) = destination.photo(id) {
                if !photo.local {
                    existing.insert(id);
                }
                if photo.deleted {
                    self.warnings.push(format!("image {image}: {} stays in Recently Deleted", photo.file_name));
                }
                if !update_existing && photo.edited.is_some() {
                    self.warnings.push(format!("image {image}: keeping the library's develop edits for {}", photo.file_name));
                }
            }
        }
        self.existing = existing.len();
    }
}

impl MigrationDestination {
    /// The index file the import saves, for a destination on disk.
    fn index_path(&self) -> Option<PathBuf> {
        match self {
            Self::Open(dir) => dir.as_ref().map(|dir| dir.join("lightroom-index.json")),
            Self::New(dir) => Some(dir.join("Interop").join("lightroom-index.json")),
        }
    }

    fn writes_index(&self) -> bool {
        self.index_path().is_some()
    }

    fn index(&self) -> Result<ImportIndex, String> {
        use std::fs;
        use std::io::ErrorKind::NotFound;
        let index = match self {
            Self::Open(Some(dir)) => match fs::symlink_metadata(dir) {
                Ok(_) => {
                    crate::lightroom_archive::require_real_directory(dir)?;
                    Some(dir.join("lightroom-index.json"))
                }
                Err(e) if e.kind() == NotFound && dir.parent().is_some_and(Path::is_dir) => None,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            },
            Self::Open(None) => None,
            Self::New(dir) => {
                // Creating the library refuses a Lightroom catalog's own folders, whether or not they exist yet.
                if crate::lightroom_folder::lightroom_catalog_at(dir).is_some() {
                    return Err(format!("{}: this is part of a Lightroom catalog, so it cannot be a new library", dir.display()));
                }
                for ancestor in dir.ancestors() {
                    match fs::read_dir(ancestor) {
                        Ok(mut contents) => {
                            if ancestor == dir && contents.next().transpose().map_err(|e| format!("{}: {e}", dir.display()))?.is_some() {
                                return Err(format!("{}: the new library needs an empty folder", dir.display()));
                            }
                            break;
                        }
                        Err(e) if e.kind() == NotFound && fs::symlink_metadata(ancestor).is_err() => {}
                        // Creating the folder needs to search and write in the folder above it, not to list it.
                        Err(_) if ancestor != dir.as_path() && fs::metadata(ancestor).is_ok_and(|meta| meta.is_dir()) => break,
                        Err(e) => return Err(format!("{}: {e}", ancestor.display())),
                    }
                }
                None
            }
        };
        if let Some(path) = &index {
            match fs::metadata(path) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => return Err(format!("{}: the Lightroom import index must be a file", path.display())),
                Err(e) if e.kind() == NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        lightroom_catalog::load_index(index.as_deref()).map_err(|e| {
            let reason = match e {
                crate::EngineError::BadParams { msg, .. } => msg,
                e => e.to_string(),
            };
            match &index {
                Some(path) => format!("{}: {reason}", path.display()),
                None => reason,
            }
        })
    }
}
