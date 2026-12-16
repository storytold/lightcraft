//! Filter the catalog's own rows before looking up any original on disk.
use super::{CatalogImport, CatalogPhoto, number};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// File extensions selected for this import. Omission imports all supported files.
pub type FileTypes = BTreeSet<String>;

/// Refuse a malformed request before falling back to probing the originals.
pub fn types_only(params: &Value) -> Result<bool, String> {
    match params.get("typesOnly") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err("typesOnly must be true or false".into()),
    }
}

/// Parse the same option in the engine, background job and destination dialog.
pub fn parse_file_types(params: &Value) -> Result<Option<FileTypes>, String> {
    let Some(value) = params.get("fileTypes").filter(|v| !v.is_null()) else { return Ok(None) };
    let list = value.as_array().ok_or("fileTypes must be a list of extensions")?;
    let mut types = FileTypes::new();
    for item in list {
        let value = item.as_str().ok_or("fileTypes must contain strings")?.trim();
        let ext = value.strip_prefix('.').unwrap_or(value);
        if ext.is_empty() || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("fileTypes must contain extensions such as cr2, jpg or mov".into());
        }
        types.insert(ext.to_ascii_lowercase());
    }
    if types.is_empty() {
        return Err("select at least one file type".into());
    }
    Ok(Some(types))
}

/// Read the catalog and refuse a filter that no original matches, so a caller can say so before it
/// creates anything for the import. Only the catalog's own rows are read, never the originals.
pub fn ensure_types_match(path: &Path, temp_root: Option<&Path>, types: &FileTypes) -> Result<(), String> {
    let (cancel, total, done) = (AtomicBool::new(false), AtomicUsize::new(0), AtomicUsize::new(0));
    let data = super::read_source(path, temp_root, &cancel, &total, &done)?;
    data.selected_masters(types).map(|_| ())
}

fn extension(photo: &CatalogPhoto) -> String {
    Path::new(&photo.path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase()
}

impl CatalogImport {
    /// Count originals, including videos and offline files, once each. The type
    /// picker does not need the missing-file check that would stat every path.
    pub fn inspection(&self, types_only: bool) -> Value {
        let mut counts = BTreeMap::<String, usize>::new();
        let mut seen = HashSet::new();
        for photo in &self.photos {
            if number(&photo.image, "masterImage") == 0 && seen.insert(crate::lightroom_job::normalize(&photo.path)) {
                *counts.entry(extension(photo)).or_default() += 1;
            }
        }
        let mut result = json!({
            "photos": self.photos.len(),
            "collections": self.collections.iter().filter(|r| r.get("systemOnly").and_then(Value::as_f64).unwrap_or(0.0) == 0.0).count(),
            "fileTypes": counts,
            "warnings": self.warnings,
            "skipped": self.skipped,
        });
        if !types_only {
            result["missing"] = json!(self.photos.iter().filter(|p| !p.original_is_file()).map(|p| &p.path).collect::<Vec<_>>());
        }
        result
    }

    /// Decide which files may be probed without discarding any recovery data.
    pub(crate) fn selected_masters(&self, types: &FileTypes) -> Result<HashSet<i64>, String> {
        let keep: HashSet<_> =
            self.photos.iter().filter(|p| number(&p.image, "masterImage") == 0 && types.contains(&extension(p))).map(|p| p.source_id).collect();
        if keep.is_empty() {
            return Err("no originals in the catalog match the selected file types".into());
        }
        Ok(keep)
    }

    /// A virtual copy belongs to its master, even when it comes first in the catalog.
    pub(crate) fn keep_masters(&mut self, mut keep: HashSet<i64>) -> usize {
        let before = self.photos.len();
        self.photos.retain(|p| {
            let master = number(&p.image, "masterImage");
            if master != 0 && keep.contains(&master) {
                keep.insert(p.source_id);
            }
            keep.contains(&p.source_id)
        });
        self.members.retain(|m| keep.contains(&number(m, "image")));
        before - self.photos.len()
    }
}
