//! Imported camera profiles: the user's own DNG Camera Profiles (`.dcp`) and camera ICC profiles (`.icc` / `.icm`,
//! device class input), chosen like any other profile (`develop.profile {id: "dcp:…" | "icc:…"}`). Unlike the
//! built-in looks and LUT profiles, which work on developed colour, a camera profile replaces the raw file's colour
//! model when it is decoded (its matrices and hue/saturation map; see [`lightcraft_raw::dcp`]), so the photo's
//! source is decoded again when it changes. Other photos (JPEG, TIFF…) ignore it.
//!
//! A camera ICC profile is a matrix for white-balanced linear camera RGB ([`lightcraft_codecs::icc::camera_input`]):
//! it becomes the forward matrix of the photo's colour model, and white balance stays the file's. Display and
//! colour-space profiles (sRGB, Adobe RGB…) describe encoded images, not a sensor, and are refused with the reason;
//! they belong in export and display settings.
//!
//! A library on disk keeps a copy of each file in its `Profiles/` folder; the list lives in the
//! library's prefs and the profiles are parsed again when the library opens.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::media::LoadedCameraProfile;
use crate::{Result, Session};

/// Profile id prefix of imported DNG camera profiles.
pub const DCP_PREFIX: &str = "dcp:";
/// Profile id prefix of imported camera ICC profiles.
pub const ICC_PREFIX: &str = "icc:";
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

/// Is `id` an imported camera profile id (`.dcp` or camera ICC)?
pub fn is_camera_profile_id(id: &str) -> bool {
    id.starts_with(DCP_PREFIX) || id.starts_with(ICC_PREFIX)
}

/// Is `path` an ICC profile by its extension (`.icc`, `.icm`)?
pub fn is_icc_file(path: &Path) -> bool {
    path.extension().is_some_and(|x| x.eq_ignore_ascii_case("icc") || x.eq_ignore_ascii_case("icm"))
}

/// Is `path` a camera profile file by its extension (`.dcp`, `.icc`, `.icm`)?
pub fn is_camera_profile_file(path: &Path) -> bool {
    path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp")) || is_icc_file(path)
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
    let loaded: Vec<(String, LoadedCameraProfile)> =
        s.dcp_profiles.iter().filter_map(|p| LoadedCameraProfile::read(Path::new(&p.file)).ok().map(|d| (p.id.clone(), d))).collect();
    s.media.camera_profiles = loaded.into_iter().collect();
}

/// The copy of saved profile file `file` in the open library's profiles folder `dir`, when it is there under the
/// same name and `file` is not already it.
fn library_copy(dir: &Path, file: &str) -> Option<PathBuf> {
    let saved = Path::new(file);
    let here = dir.join(saved.file_name()?);
    (here != saved && here.is_file()).then_some(here)
}

/// Camera profile files (`.dcp`, `.icc`, `.icm`) under `paths` (folders searched), each with whether it was named
/// itself rather than found in a folder.
pub fn camera_profile_files(paths: &[String]) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            let found = crate::walk::files_in(path, None, crate::walk::Limits::default(), is_camera_profile_file).files;
            out.extend(found.into_iter().map(|f| (f, false)));
        } else if is_camera_profile_file(path) {
            out.push((path.to_path_buf(), true));
        }
    }
    out
}

/// Import the camera profiles (`.dcp`, camera `.icc` / `.icm`) under `paths` → (imported `[{id, name, cameraModel}]`,
/// failed `[[file, error]]`). A profile already imported (same name, camera and bytes) is not added twice. An ICC
/// profile found in a folder that is not a camera profile (a display or colour-space profile) is passed over
/// silently; one named itself is reported with the reason.
pub fn import_files(s: &mut Session, paths: &[String]) -> Result<(Vec<Value>, Vec<Value>)> {
    const C: &str = "profile.import";
    let dir = profiles_dir(s);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).map_err(|e| bad(C, format!("{}: {e}", d.display())))?;
    }
    let (mut imported, mut failed) = (Vec::new(), Vec::new());
    for (f, named) in camera_profile_files(paths) {
        let shown = f.display().to_string();
        let icc = is_icc_file(&f);
        let stem = f.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Camera Profile".into());
        // (a bounded read of either kind of file, 64 MiB at most)
        let bytes = match lightcraft_raw::dcp::read_dcp(&f) {
            Ok(b) => b,
            Err(e) => {
                failed.push(json!([shown, e.to_string()]));
                continue;
            }
        };
        let parsed = if icc {
            LoadedCameraProfile::parse_icc(&bytes, &stem).map_err(|e| (e == lightcraft_codecs::icc::CameraIccError::NotInput, e.to_string()))
        } else {
            LoadedCameraProfile::parse(&bytes).map_err(|e| (false, e.to_string()))
        };
        let loaded = match parsed {
            Ok(p) => p,
            // (a folder of colour profiles: only the camera profiles in it are meant)
            Err((true, _)) if !named => continue,
            Err((_, e)) => {
                failed.push(json!([shown, e]));
                continue;
            }
        };
        let profile = loaded.profile.clone();
        let name = if profile.name.trim().is_empty() { stem.clone() } else { profile.name.trim().to_string() };
        // the same profile imported again: keep the one there is
        let same = s.dcp_profiles.iter().find(|p| {
            p.name == name
                && p.camera_model == profile.camera_model
                && is_icc_file(Path::new(&p.file)) == icc
                && lightcraft_raw::dcp::read_dcp(Path::new(&p.file)).is_ok_and(|b| b == bytes)
        });
        if let Some(p) = same {
            imported.push(json!({"id": p.id, "name": p.name, "cameraModel": p.camera_model, "existing": true}));
            continue;
        }
        // (the file name keeps profiles with the same ProfileName apart, e.g. per-body copies)
        let slug = crate::presets::slug(&format!("{}-{stem}", profile.camera_model));
        let (prefix, ext) = if icc { (ICC_PREFIX, "icc") } else { (DCP_PREFIX, "dcp") };
        let mut id = format!("{prefix}{slug}");
        let mut n = 2;
        while s.dcp_profiles.iter().any(|x| x.id == id) {
            id = format!("{prefix}{slug}-{n}");
            n += 1;
        }
        let file = match &dir {
            Some(d) => {
                let to = d.join(format!("{}.{ext}", id.trim_start_matches(prefix)));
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
        s.dcp_profiles.push(DcpEntry { id: id.clone(), name: name.clone(), camera_model: profile.camera_model.clone(), file });
        imported.push(json!({"id": id, "name": name, "cameraModel": profile.camera_model}));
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
            "{} → {profiles: [{id, name, cameraModel, file}]}: the imported camera profiles, .dcp (dcp: ids) and camera ICC (icc: ids), for develop.profile",
            always,
            |s, _| Ok(json!({"profiles": s.dcp_profiles}))
        ),
        cmd!(
            "profile.deleteCamera",
            "Delete Imported Camera Profile",
            [],
            None,
            "{id: dcp:… | icc:…} — photos using it develop with their file's own colour again",
            always,
            delete
        ),
    ]
}
