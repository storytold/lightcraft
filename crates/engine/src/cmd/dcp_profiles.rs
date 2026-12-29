//! Imported camera profiles: the user's own DNG Camera Profiles (`.dcp`), chosen like any other
//! profile (`develop.profile {id: "dcp:…"}`). Unlike the built-in looks and LUT profiles, which
//! work on developed colour, a camera profile replaces the raw file's colour model when it is
//! decoded (its matrices and hue/saturation map; see [`lightcraft_raw::dcp`]), so the photo's
//! source is decoded again when it changes. Other photos (JPEG, TIFF…) ignore it.
//!
//! A library on disk keeps a copy of each file in its `Profiles/` folder; the list lives in the
//! library's prefs and the profiles are parsed again when the library opens.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::media::LoadedCameraProfile;
use crate::{Result, Session};

/// Profile id prefix of imported camera profiles.
pub const DCP_PREFIX: &str = "dcp:";
/// Profile browser group of imported camera profiles.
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
            read_allowed(s, profiles, Path::new(&p.file)).ok().and_then(|b| LoadedCameraProfile::parse(&b).ok()).map(|d| (p.id.clone(), d))
        })
        .collect();
    s.media.camera_profiles = loaded.into_iter().collect();
}

/// Shared folder-ownership check for `Profiles/` itself before creating or writing inside it.
pub(crate) fn library_folder_unchanged(s: &Session) -> bool {
    match &s.opening_folder {
        Some(f) => f.check().is_ok(),
        None => s.library.as_ref().is_none_or(crate::library::Library::folder_unchanged),
    }
}

/// Whether the library's `Profiles/` folder `dir` may be created before any write inside it.
pub(crate) fn profiles_dir_allowed(s: &Session, dir: &Path) -> std::result::Result<(), String> {
    let is_link = std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink());
    if !is_link && library_folder_unchanged(s) { Ok(()) } else { crate::file_access::check_write_container(dir) }
}

/// Whether `file` is the library's own copy: directly in its profiles folder `dir`, neither of them a link. The operator
/// chose the library, so it isn't confined, wherever the automation roots are; a link there is judged like any other path.
pub(crate) fn library_owned(s: &Session, dir: Option<&Path>, file: &Path) -> bool {
    let is_link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    // (and the library folder is still the one that was opened: swapped for a link out of the roots, nothing in it is the library's own)
    dir.is_some_and(|d| file.parent() == Some(d) && !is_link(d) && !is_link(file)) && library_folder_unchanged(s)
}

/// Whether the profile file `file` may be written or removed, with `dir` the library's profiles folder.
///
/// The library's own copy always may. Writing renames a new file over the name and removing drops
/// the name, so a second name of the file, which may lie outside the roots, keeps its bytes; only
/// reading a file with a second name is refused ([`read_allowed`]).
pub(super) fn write_allowed(s: &Session, dir: Option<&Path>, file: &Path) -> std::result::Result<(), String> {
    if library_owned(s, dir, file) { Ok(()) } else { crate::file_access::check_write(file) }
}

/// Write `bytes` as the profile file `file` in the library's profiles folder `dir`, if [`write_allowed`] says so.
///
/// The folder is recorded before the question is asked and the write goes through that record, which refuses once the
/// name `dir` leads somewhere else: what was judged is the folder written to, never a path looked up again.
pub(crate) fn write_profile(s: &Session, dir: &Path, file: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    use lightcraft_catalog::store::Store;
    let name = file.file_name().and_then(|n| n.to_str()).ok_or_else(|| "not a file name".to_string())?;
    // Check before `FsStore::open` so an unauthorized link is never passed to `create_dir_all`.
    profiles_dir_allowed(s, dir)?;
    write_allowed(s, Some(dir), file)?;
    let mut folder = lightcraft_catalog::store::FsStore::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    write_allowed(s, Some(dir), file)?;
    folder.write_atomic(name, bytes).map_err(|e| e.to_string())
}

/// Remove the profile file `file` of the library's profiles folder `dir`, if [`write_allowed`] says so: `Err` is a refusal,
/// the inner result is the removal itself (a file that is already gone counts as removed).
///
/// The folder is recorded before the question is asked and checked again right before the file goes, so a folder swapped
/// for a link in between is refused rather than followed.
pub(super) fn remove_profile(s: &Session, dir: &Path, file: &Path) -> std::result::Result<std::io::Result<()>, String> {
    let folder = match lightcraft_catalog::OpenedFolder::at(dir) {
        Ok(folder) => folder,
        // no folder, no file: the entry that names it is stale and goes
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Ok(())),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    write_allowed(s, Some(dir), file)?;
    folder.check().map_err(|e| e.to_string())?;
    Ok(match std::fs::remove_file(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    })
}

/// The bytes of the profile file `file`, with `dir` the library's profiles folder; outside the automation roots a file
/// that isn't the library's own counts as missing.
fn read_allowed(s: &Session, dir: Option<&Path>, file: &Path) -> std::io::Result<Vec<u8>> {
    if library_owned(s, dir, file) {
        crate::file_access::reject_other_names(file).map_err(std::io::Error::other)?;
    } else {
        // (the library may be opening unconfined: a file elsewhere is still judged by the process's roots)
        crate::file_access::check_read_process(file).map_err(std::io::Error::other)?;
    }
    lightcraft_raw::dcp::read_dcp(file)
}

/// The copy of saved profile file `file` in the open library's profiles folder `dir`, when it is there under the
/// same name and `file` is not already it. The name is the part after the last `/` or `\`: a library made on Windows
/// keeps Windows paths, whose `\` isn't a separator to `Path` on macOS or Linux (the copies' own names hold neither).
pub(super) fn library_copy(dir: &Path, file: &str) -> Option<PathBuf> {
    let saved = Path::new(file);
    let here = dir.join(Path::new(file.rsplit(['/', '\\']).next()?).file_name()?);
    (here != saved && here.is_file()).then_some(here)
}

/// `.dcp` files under `paths` (folders searched), each once, as first given.
pub fn dcp_files(paths: &[String]) -> Vec<PathBuf> {
    let is_dcp = |f: &Path| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp"));
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            out.extend(crate::walk::files_in(path, None, crate::walk::Limits::default(), is_dcp).files);
        } else if is_dcp(path) {
            out.push(path.to_path_buf());
        }
    }
    // a folder and a file in it, overlapping folders or two spellings of one file: list it once
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| seen.insert(std::fs::canonicalize(f).unwrap_or_else(|_| f.clone())));
    out
}

/// Import the `.dcp` files under `paths` → (imported `[{id, name, cameraModel}]`, failed `[[file, error]]`).
/// A profile already imported (same camera and bytes, whatever it is named now) is not added twice.
pub fn import_files(s: &mut Session, paths: &[String]) -> Result<(Vec<Value>, Vec<Value>)> {
    let dir = profiles_dir(s);
    // (a folder that can't be made fails each file's copy, reported with them, as for `.cube` and XMP profiles)
    let dir_error = super::lut_profiles::ready_profiles_dir(s, dir.as_deref());
    let (mut imported, mut failed) = (Vec::new(), Vec::new());
    let mut taken: std::collections::HashSet<String> = s.dcp_profiles.iter().map(|x| x.id.clone()).collect();
    let mut next = std::collections::HashMap::new();
    for f in dcp_files(paths) {
        let shown = f.display().to_string();
        let bytes = match read_allowed(s, dir.as_deref(), &f) {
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
        let same_bytes = |file: &str| read_allowed(s, dir.as_deref(), Path::new(file)).is_ok_and(|b| b == bytes);
        let same = s.dcp_profiles.iter().find(|p| {
            p.camera_model == profile.camera_model
                && match s.media.camera_profiles.get(&p.id) {
                    Some(there) if dir.is_none() => there.fingerprint == loaded.fingerprint,
                    _ => same_bytes(&p.file),
                }
        });
        if let Some(p) = same {
            imported.push(json!({"id": p.id, "name": p.name, "cameraModel": p.camera_model, "existing": true}));
            // what its copy holds now is what renders from now on (one not loaded, or loaded from other bytes)
            s.media.camera_profiles.insert(p.id.clone(), loaded);
            continue;
        }
        // (the file name keeps profiles with the same ProfileName apart, e.g. per-body copies)
        let minted = super::lut_profiles::mint_id(DCP_PREFIX, &format!("{}-{stem}", profile.camera_model), &mut taken, &mut next);
        let Some((id, copy)) = minted.and_then(|id| super::lut_profiles::copy_stem(&id, DCP_PREFIX).map(|c| (id, c))) else {
            failed.push(json!([shown, "no free profile id is left for it"]));
            continue;
        };
        let file = match &dir {
            Some(d) => {
                let to = d.join(format!("{copy}.dcp"));
                // a copy that fails (disk full, no access, no folder, refused) fails this file only: the profiles
                // copied before it stay imported, and nothing half-written is left behind
                if let Some(e) = dir_error.as_deref() {
                    taken.remove(&id);
                    failed.push(json!([shown, e]));
                    continue;
                }
                if let Err(e) = write_profile(s, d, &to, &bytes) {
                    taken.remove(&id);
                    failed.push(json!([shown, format!("{}: {e}", to.display())]));
                    continue;
                }
                to.to_string_lossy().to_string()
            }
            // no library on disk: remember the original (the in-memory session ends with the app)
            None => f.to_string_lossy().to_string(),
        };
        s.media.camera_profiles.insert(id.clone(), loaded);
        s.dcp_profiles.push(DcpEntry { id: id.clone(), name: name.clone(), camera_model: profile.camera_model.clone(), file });
        imported.push(json!({"id": id, "name": name, "cameraModel": profile.camera_model}));
    }
    Ok((imported, failed))
}

/// The library's copy of `entry`'s file: the saved path inside the library's `Profiles/` folder. A path with `..` in
/// it is never the library's copy (it could lead out of the folder), and neither is a file outside it (the user's own).
fn library_file(s: &Session, entry: &DcpEntry) -> Option<PathBuf> {
    let dir = profiles_dir(s)?;
    let file = Path::new(&entry.file);
    (file != dir && file.starts_with(&dir) && !file.components().any(|c| c == std::path::Component::ParentDir)).then(|| file.to_path_buf())
}

/// Delete one imported camera profile from the library, removing its library copy only after prefs save.
fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "profile.deleteCamera";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing id"))?.to_string();
    let Some(i) = s.dcp_profiles.iter().position(|x| x.id == id) else {
        return Err(bad(C, format!("no imported camera profile `{id}`")));
    };
    // Forget the profile and save the prefs before touching its library copy, so a failed save leaves the profile
    // and its file intact. A file outside the library is the user's and stays; a copy that can't be removed
    // afterwards (in use, no access, or confined outside the roots) stays behind and is returned in `failed` as
    // `[file, reason]`, matching `profile.deleteImported` for LUT profiles.
    let dir = profiles_dir(s);
    let file = library_file(s, &s.dcp_profiles[i]);
    let will_remove = file.as_ref().is_some_and(|f| {
        !s.dcp_profiles.iter().enumerate().any(|(idx, x)| idx != i && Path::new(&x.file) == f.as_path())
            && !s.lut_profiles.iter().any(|x| Path::new(&x.file) == f.as_path())
    });
    // Refuse a symlinked `Profiles` folder or outside-root copy before forgetting the profile.
    if will_remove
        && let Some(d) = &dir
        && let Some(f) = &file
    {
        write_allowed(s, Some(d), f).map_err(|e| bad(C, format!("{}: {e}", f.display())))?;
    }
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
    if will_remove
        && let Some(d) = dir
        && let Some(f) = file
    {
        match remove_profile(s, &d, &f) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => stayed.push(json!([f.display().to_string(), e.to_string()])),
            Err(e) => stayed.push(json!([f.display().to_string(), e])),
        }
    }
    Ok(json!({"deleted": id, "failed": stayed}))
}

/// The camera-profile commands.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "profiles.camera",
            "Imported Camera Profiles",
            [],
            None,
            "{} → {profiles: [{id, name, cameraModel, file}]}: the imported .dcp camera profiles (use with develop.profile)",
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
