//! Imported camera profiles: the user's own DNG Camera Profiles (`.dcp`), chosen like any other
//! profile (`develop.profile {id: "dcp:…"}`). Unlike the built-in looks and LUT profiles, which
//! work on developed colour, a camera profile replaces the raw file's colour model when it is
//! decoded (its matrices and hue/saturation map; see [`lightcraft_raw::dcp`]), so the photo's
//! source is decoded again when it changes. Other photos (JPEG, TIFF…) ignore it.
//!
//! A library on disk keeps a copy of each file in its `Profiles/` folder; the list lives in the
//! library's prefs and the profiles are parsed again when the library opens.
//!
//! Profiles imported from a folder are listed in a profile browser group named after the folder that holds them
//! (like LUT profiles); a single file, or a folder with a generic name (`Profiles`, `DCP`…), goes to
//! [`DCP_GROUP`].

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

/// The group of a profile found in folder `dir` while importing a folder: the folder's name, unless it says no more
/// than that it holds profiles (`Profiles`, `DCP`, `Camera Profiles`, `Lightroom`…) — then empty, for [`DCP_GROUP`].
fn group_of_folder(dir: &Path) -> String {
    const PROFILE_WORDS: &[&str] = &["profile", "profiles", "dcp", "dcps", "camera", "imported"];
    let generic = |g: &str| {
        let lower = g.to_ascii_lowercase();
        // each word either says "profiles" or is one `group_from_dir` passes over (an app, a format…)
        let filler = |w: &str| PROFILE_WORDS.contains(&w) || crate::preset_import::group_from_dir(w).is_none();
        lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).all(filler)
    };
    let name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    crate::preset_import::group_from_dir(&name).filter(|g| !generic(g)).unwrap_or_default()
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
/// same name and `file` is not already it.
fn library_copy(dir: &Path, file: &str) -> Option<PathBuf> {
    let saved = Path::new(file);
    let here = dir.join(saved.file_name()?);
    (here != saved && here.is_file()).then_some(here)
}

/// `.dcp` files under `paths` (folders searched), each with the group of the folder it was found in (`None`: a file
/// named on its own).
pub fn dcp_files(paths: &[String]) -> Vec<(PathBuf, Option<String>)> {
    let is_dcp = |f: &Path| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp"));
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            for f in crate::walk::files_in(path, None, crate::walk::Limits::default(), is_dcp).files {
                let group = f.parent().map(group_of_folder).unwrap_or_default();
                out.push((f, Some(group)));
            }
        } else if is_dcp(path) {
            out.push((path.to_path_buf(), None));
        }
    }
    out
}

/// Import the `.dcp` files under `paths` → (imported `[{id, name, cameraModel, group}]`, failed `[[file, error]]`).
/// A profile already imported (same name, camera and bytes) is not added twice; imported again from a folder, it
/// moves to that folder's group.
pub fn import_files(s: &mut Session, paths: &[String]) -> Result<(Vec<Value>, Vec<Value>)> {
    const C: &str = "profile.import";
    let dir = profiles_dir(s);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).map_err(|e| bad(C, format!("{}: {e}", d.display())))?;
    }
    let (mut imported, mut failed) = (Vec::new(), Vec::new());
    for (f, group) in dcp_files(paths) {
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
        // the same profile imported again: keep the one there is
        let same = s.dcp_profiles.iter_mut().find(|p| {
            p.name == name && p.camera_model == profile.camera_model && lightcraft_raw::dcp::read_dcp(Path::new(&p.file)).is_ok_and(|b| b == bytes)
        });
        if let Some(p) = same {
            if let Some(g) = group {
                p.group = g;
            }
            imported.push(json!({"id": p.id, "name": p.name, "cameraModel": p.camera_model, "group": p.group(), "existing": true}));
            continue;
        }
        let group = group.unwrap_or_default();
        // (the file name keeps profiles with the same ProfileName apart, e.g. per-body copies)
        let slug = crate::presets::slug(&format!("{}-{stem}", profile.camera_model));
        let mut id = format!("{DCP_PREFIX}{slug}");
        let mut n = 2;
        while s.dcp_profiles.iter().any(|x| x.id == id) {
            id = format!("{DCP_PREFIX}{slug}-{n}");
            n += 1;
        }
        let file = match &dir {
            Some(d) => {
                let to = d.join(format!("{}.dcp", id.trim_start_matches(DCP_PREFIX)));
                // a copy that fails (disk full, no access) fails this file only: the profiles
                // copied before it stay imported, and nothing half-written is left behind
                if let Err(e) = std::fs::write(&to, &bytes) {
                    if to.is_file() {
                        let _ = std::fs::remove_file(&to);
                    }
                    failed.push(json!([shown, format!("{}: {e}", to.display())]));
                    continue;
                }
                to.to_string_lossy().to_string()
            }
            // no library on disk: remember the original (the in-memory session ends with the app)
            None => f.to_string_lossy().to_string(),
        };
        s.media.camera_profiles.insert(id.clone(), loaded);
        let entry = DcpEntry { id: id.clone(), name: name.clone(), camera_model: profile.camera_model.clone(), file, group };
        imported.push(json!({"id": id, "name": name, "cameraModel": profile.camera_model, "group": entry.group()}));
        s.dcp_profiles.push(entry);
    }
    Ok((imported, failed))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "profile.deleteCamera";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing id"))?.to_string();
    let Some(i) = s.dcp_profiles.iter().position(|x| x.id == id) else {
        return Err(bad(C, format!("no imported camera profile `{id}`")));
    };
    // the library's copy goes first; a file outside the library is the user's and stays. A copy that can't be
    // removed (in use, no access) keeps the profile, so the library never holds a file it no longer lists. A path
    // with `..` in it is never the library's copy (it could lead out of the profiles folder).
    if let Some(d) = profiles_dir(s)
        && let Some(entry) = s.dcp_profiles.get(i)
        && Path::new(&entry.file).starts_with(&d)
        && !Path::new(&entry.file).components().any(|c| c == std::path::Component::ParentDir)
    {
        match std::fs::remove_file(&entry.file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(bad(C, format!("could not delete {}: {e}", entry.file))),
        }
    }
    s.dcp_profiles.remove(i);
    s.media.camera_profiles.remove(&id);
    s.profile_favorites.retain(|f| f != &id);
    s.profile_recent.retain(|f| f != &id);
    s.save_prefs()?;
    Ok(json!({"deleted": id}))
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
            "{id: dcp:…} — photos using it develop with their file's own colour again",
            always,
            delete
        ),
    ]
}
