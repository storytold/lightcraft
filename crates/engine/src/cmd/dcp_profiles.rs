//! Imported camera profiles: the user's own DNG Camera Profiles (`.dcp`), chosen like any other
//! profile (`develop.profile {id: "dcp:…"}`). Unlike the built-in looks and LUT profiles, which
//! work on developed colour, a camera profile replaces the raw file's colour model when it is
//! decoded (its matrices and hue/saturation map; see [`lightcraft_raw::dcp`]), so the photo's
//! source is decoded again when it changes. Other photos (JPEG, TIFF…) ignore it.
//!
//! A library on disk keeps a copy of each file in its `Profiles/` folder; the list lives in the
//! library's prefs and the profiles are parsed again when the library opens.
//!
//! Profiles imported from a folder take the nearest non-generic folder name within the import. Generic names
//! include `Profiles`, `DCP`, `CameraProfiles` and `CameraRaw`. Single files start in [`DCP_GROUP`], which is also
//! the fallback for profiles with only generic folders. Folder imports skip the open library's managed data folders.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::media::LoadedCameraProfile;
use crate::{Result, Session};

/// Profile id prefix of imported camera profiles.
pub const DCP_PREFIX: &str = "dcp:";
/// Profile browser group of imported camera profiles that have no folder group of their own.
pub const DCP_GROUP: &str = "Camera Profiles";

/// One imported camera profile.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DcpEntry {
    /// `dcp:<slug>`.
    pub id: String,
    /// `ProfileName`, else the file name.
    pub name: String,
    /// The camera it was made for (`UniqueCameraModel`).
    #[serde(default)]
    pub camera_model: String,
    /// The `.dcp` file (the library's copy when there is a library on disk).
    pub file: String,
    /// The profile browser group: the name of the folder it was imported from (empty: [`DCP_GROUP`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
}

impl DcpEntry {
    /// The profile browser group it is listed in.
    pub fn group(&self) -> &str {
        if self.group.is_empty() { DCP_GROUP } else { &self.group }
    }
}

/// The group name from one folder in the import. Generic folders such as `Profiles`, `DCP`, `CameraProfiles`
/// and `CameraRaw` give an empty name so the search can continue up to the selected folder.
fn group_of_folder(dir: &Path) -> String {
    const PROFILE_WORDS: &[&str] = &["profile", "profiles", "dcp", "dcps", "camera", "imported", "cameraprofiles", "cameraraw"];
    // `file_name` is already one path component, including any literal backslashes on Unix.
    dir.file_name()
        .map(|n| n.to_string_lossy())
        .filter(|name| crate::preset_import::is_group_name(name, PROFILE_WORDS))
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default()
}

/// Is `id` an imported camera profile id?
pub fn is_dcp_id(id: &str) -> bool {
    id.starts_with(DCP_PREFIX)
}

fn profiles_dir(s: &Session) -> Option<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Profiles"))
}

/// Parse every imported camera profile again and hand them to the decoder (missing or damaged
/// files are skipped: photos using them develop with the file's own colour, and the profile is not offered or
/// accepted by `develop.profile` until its file is back; the entry is kept).
///
/// A library's own copies are found in `profiles`, the `Profiles/` folder of the library being opened (`None`: not on
/// disk), wherever the saved path points: a library moved or restored elsewhere keeps its profiles (the saved path is
/// updated).
pub fn register_all(s: &mut Session, profiles: Option<&Path>) {
    if let Some(dir) = profiles {
        for p in &mut s.dcp_profiles {
            if let Some(here) = library_copy(dir, &p.file) {
                p.file = here.to_string_lossy().to_string();
            }
        }
    }
    let loaded: Vec<(String, LoadedCameraProfile)> = s
        .dcp_profiles
        .iter()
        .filter_map(|p| {
            lightcraft_raw::dcp::read_dcp(Path::new(&p.file)).ok().and_then(|b| LoadedCameraProfile::parse(&b).ok()).map(|d| (p.id.clone(), d))
        })
        .collect();
    s.media.camera_profiles = loaded.into_iter().collect();
}

/// The copy of saved profile file `file` in the open library's profiles folder `dir`, when it is there under the
/// same name and `file` is not already it. The name is the part after the last `/` or `\`: a library made on Windows
/// keeps Windows paths, whose `\` isn't a separator to `Path` on macOS or Linux (the copies' own names hold neither).
pub(super) fn library_copy(dir: &Path, file: &str) -> Option<PathBuf> {
    let saved = Path::new(file);
    let here = dir.join(Path::new(file.rsplit(['/', '\\']).next()?).file_name()?);
    (here != saved && here.is_file()).then_some(here)
}

/// `.dcp` files under `paths` (folders searched), each once, as first given, with the nearest non-generic folder name
/// within the import (`Some("")` for only generic folders, `None` for a file named on its own). For grouping, a
/// selected `.` or `..` uses the name of the folder it resolves to.
pub fn dcp_files(paths: &[String]) -> Vec<(PathBuf, Option<String>)> {
    dcp_files_excluding(paths, None)
}

/// Like [`dcp_files`], skipping the managed data folders of the open on-disk `library` so importing a folder that
/// contains the library never reads back its own `Profiles/` copies.
fn dcp_files_excluding(paths: &[String], library: Option<&Path>) -> Vec<(PathBuf, Option<String>)> {
    let is_dcp = |f: &Path| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp"));
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            // resolve `.` / `..` at the end of the selected folder so its real name is used while preserving aliases
            let resolved_root = matches!(path.components().next_back(), Some(std::path::Component::CurDir | std::path::Component::ParentDir))
                .then(|| crate::import::browse_path(path).ok())
                .flatten();
            for f in crate::walk::files_in(path, library, crate::walk::Limits::default(), is_dcp).files {
                let group = f
                    .ancestors()
                    .skip(1)
                    .take_while(|d| d.starts_with(path))
                    .map(|d| if d == path { resolved_root.as_deref().unwrap_or(d) } else { d })
                    .map(group_of_folder)
                    .find(|g| !g.is_empty())
                    .unwrap_or_default();
                out.push((f, Some(group)));
            }
        } else if is_dcp(path) {
            out.push((path.to_path_buf(), None));
        }
    }
    // a folder and a file in it, overlapping folders or two spellings of one file: list it once, keeping its first
    // place and taking the first folder group given for it when the first entry had none
    let mut listed: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    let mut unique: Vec<(PathBuf, Option<String>)> = Vec::new();
    for (f, group) in out {
        let key = std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone());
        match listed.get(&key) {
            Some(&i) => {
                if unique[i].1.is_none() {
                    unique[i].1 = group;
                }
            }
            None => {
                listed.insert(key, unique.len());
                unique.push((f, group));
            }
        }
    }
    unique
}

/// Import the `.dcp` files under `paths` → (imported `[{id, name, cameraModel, group}]`, failed `[[file, error]]`).
/// Folder scans skip the open library's managed data folders. A profile already imported (same camera and bytes,
/// whatever it is named now) keeps its ID and takes the source folder's group when found by a folder scan.
/// The result has one row per profile ID with its final group. `existing: true` means the profile was present
/// before the batch started.
pub fn import_files(s: &mut Session, paths: &[String]) -> Result<(Vec<Value>, Vec<Value>)> {
    let dir = profiles_dir(s);
    // (a folder that can't be made fails each file's copy, reported with them, as for `.cube` and XMP profiles)
    let dir_error = super::lut_profiles::ready_profiles_dir(dir.as_deref());
    let (mut imported, mut failed): (Vec<Value>, Vec<Value>) = (Vec::new(), Vec::new());
    let mut by_id: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut taken: std::collections::HashSet<String> = s.dcp_profiles.iter().map(|x| x.id.clone()).collect();
    let mut next = std::collections::HashMap::new();
    let library = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
    for (f, group) in dcp_files_excluding(paths, library.as_deref()) {
        let shown = f.display().to_string();
        let bytes = match lightcraft_raw::dcp::read_dcp(&f) {
            Ok(b) => b,
            Err(e) => {
                failed.push(json!([shown, e.to_string()]));
                continue;
            }
        };
        let loaded = match LoadedCameraProfile::parse(&bytes) {
            Ok(p) => p,
            Err(e) => {
                failed.push(json!([shown, e.to_string()]));
                continue;
            }
        };
        let profile = loaded.profile.clone();
        let stem = f.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Camera Profile".into());
        let name = if profile.name.trim().is_empty() { stem.clone() } else { profile.name.trim().to_string() };
        // the same profile imported again: keep the one there is, also when it was renamed since (the camera and
        // the file's bytes tell, not the name the user can change; each copy of the camera's that is as long is read,
        // as what was loaded from it may be stale: its file missing when the library opened and restored since, or
        // changed. With no library on disk there is no copy, the file is the user's own and may hold another profile
        // by now: what was loaded from it tells, and the file only when nothing was)
        let same_bytes = |file: &str| {
            std::fs::metadata(file).is_ok_and(|m| m.len() == bytes.len() as u64)
                && lightcraft_raw::dcp::read_dcp(Path::new(file)).is_ok_and(|b| b == bytes)
        };
        let same = s.dcp_profiles.iter_mut().find(|p| {
            p.camera_model == profile.camera_model
                && match s.media.camera_profiles.get(&p.id) {
                    Some(there) if dir.is_none() => there.fingerprint == loaded.fingerprint,
                    _ => same_bytes(&p.file),
                }
        });
        if let Some(p) = same {
            if let Some(g) = group {
                p.group = g;
            }
            if let Some(&i) = by_id.get(&p.id) {
                imported[i]["group"] = json!(p.group());
            } else {
                by_id.insert(p.id.clone(), imported.len());
                imported.push(json!({"id": p.id, "name": p.name, "cameraModel": p.camera_model, "group": p.group(), "existing": true}));
            }
            // what its copy holds now is what renders from now on (one not loaded, or loaded from other bytes)
            s.media.camera_profiles.insert(p.id.clone(), loaded);
            continue;
        }
        let group = group.unwrap_or_default();
        // (the file name keeps profiles with the same ProfileName apart, e.g. per-body copies)
        let minted = super::lut_profiles::mint_id(DCP_PREFIX, &format!("{}-{stem}", profile.camera_model), &mut taken, &mut next);
        let Some((id, copy)) = minted.and_then(|id| super::lut_profiles::copy_stem(&id, DCP_PREFIX).map(|c| (id, c))) else {
            failed.push(json!([shown, "no free profile id is left for it"]));
            continue;
        };
        let file = match &dir {
            Some(d) => {
                let to = d.join(format!("{copy}.dcp"));
                // a copy that fails (disk full, no access, no folder) fails this file only: the profiles
                // copied before it stay imported, and nothing half-written is left behind
                if let Err(e) = super::lut_profiles::write_profile_copy(&to, &bytes, dir_error.as_deref()) {
                    taken.remove(&id);
                    failed.push(json!([shown, e]));
                    continue;
                }
                to.to_string_lossy().to_string()
            }
            // no library on disk: remember the original (the in-memory session ends with the app)
            None => f.to_string_lossy().to_string(),
        };
        s.media.camera_profiles.insert(id.clone(), loaded);
        let entry = DcpEntry { id: id.clone(), name: name.clone(), camera_model: profile.camera_model.clone(), file, group };
        by_id.insert(id.clone(), imported.len());
        imported.push(json!({"id": id, "name": name, "cameraModel": profile.camera_model, "group": entry.group()}));
        s.dcp_profiles.push(entry);
    }
    Ok((imported, failed))
}

/// The library's copy of `entry`'s file: the saved path inside the library's `Profiles/` folder. A path with `..` in
/// it is never the library's copy (it could lead out of the folder), and neither is a file outside it (the user's own).
pub(super) fn library_file(s: &Session, entry: &DcpEntry) -> Option<PathBuf> {
    let dir = profiles_dir(s)?;
    let file = Path::new(&entry.file);
    (file != dir && file.starts_with(&dir) && !file.components().any(|c| c == std::path::Component::ParentDir)).then(|| file.to_path_buf())
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "profile.deleteCamera";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing id"))?.to_string();
    let Some(i) = s.dcp_profiles.iter().position(|x| x.id == id) else {
        return Err(bad(C, format!("no imported camera profile `{id}`")));
    };
    // Forget the profile and save the prefs before touching its library copy, so a failed save leaves the profile
    // and its file intact. A file outside the library is the user's and stays; a copy that can't be removed
    // afterwards (in use, no access) stays behind and is returned in `failed` as `[file, reason]`, matching
    // `profile.deleteImported` for LUT profiles.
    let file = library_file(s, &s.dcp_profiles[i]);
    let before = s.dcp_profiles.clone();
    let (favorites, recent) = (s.profile_favorites.clone(), s.profile_recent.clone());
    s.dcp_profiles.remove(i);
    s.profile_favorites.retain(|f| f != &id);
    s.profile_recent.retain(|f| f != &id);
    s.save_prefs_or_undo(|s| {
        s.dcp_profiles = before;
        (s.profile_favorites, s.profile_recent) = (favorites, recent);
    })?;
    s.media.camera_profiles.remove(&id);
    let mut stayed = Vec::new();
    if let Some(f) = file
        && !s.dcp_profiles.iter().any(|x| Path::new(&x.file) == f.as_path())
        && !s.lut_profiles.iter().any(|x| Path::new(&x.file) == f.as_path())
    {
        match std::fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => stayed.push(json!([f.display().to_string(), e.to_string()])),
        }
    }
    Ok(json!({"deleted": id, "failed": stayed}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "profiles.camera",
            "Imported Camera Profiles",
            [],
            None,
            "{} → {profiles: [{id, name, cameraModel, file, group?}]}: the imported .dcp camera profiles (use with develop.profile)",
            always,
            |s, _| Ok(json!({"profiles": s.dcp_profiles}))
        ),
        cmd!(
            "profile.deleteCamera",
            "Delete Imported Camera Profile",
            [],
            None,
            "{id: dcp:…} — photos using it develop with their file's own colour again → {deleted, failed: [[file, reason]]} (failed: a copy that could not be removed)",
            always,
            delete
        ),
    ]
}
