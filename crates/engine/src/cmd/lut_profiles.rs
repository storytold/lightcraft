//! Imported profiles: `.cube` 3D LUTs used as creative profiles (Amount 0–200 % like the
//! built-in ones). A library on disk keeps a copy of each file in its `Profiles/` folder; the
//! list lives in the library's prefs and the LUTs are registered with the pipeline when the
//! library opens.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// One imported LUT profile.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LutProfile {
    /// `lut:<slug>`.
    pub id: String,
    pub name: String,
    pub group: String,
    /// The library's copy of the `.cube` file (empty without a library on disk).
    pub file: String,
}

fn profiles_dir(s: &Session) -> Option<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Profiles"))
}

/// Register `lut` under `id` for session `s`: its renders find it, and another session's that did not register one do not.
fn publish(s: &Session, id: &str, lut: lightcraft_pipeline::lut::Lut3d) {
    lightcraft_pipeline::lut::register_for(s.session_id, id, lut);
}

/// Take session `s`'s claim on `id` out of the process-wide registry: another session's own registration of the id is
/// left to it, and `s` itself no longer finds it.
fn withdraw(s: &Session, id: &str) {
    lightcraft_pipeline::lut::unregister_for(s.session_id, id);
}

/// Register every imported profile's LUT with the pipeline (missing files are skipped).
///
/// `profiles` is the `Profiles/` folder of the library being opened; another file outside the automation roots counts as
/// missing.
pub fn register_all(s: &Session, profiles: Option<&Path>) {
    for p in &s.lut_profiles {
        let file = Path::new(&p.file);
        let allowed = if super::dcp_profiles::library_owned(s, profiles, file) {
            crate::file_access::reject_other_names(file).is_ok()
        } else {
            // (the library may be opening unconfined: a file elsewhere is still judged by the process's roots)
            crate::file_access::check_read_process(file).is_ok()
        };
        let lut = allowed.then(|| std::fs::read_to_string(&p.file).ok().and_then(|t| lightcraft_pipeline::lut::Lut3d::parse_cube(&t).ok())).flatten();
        match lut {
            Some(l) => publish(s, &p.id, l),
            // The registry is the whole process's: take out only what this session put there (or nobody did), so
            // one session's refusal cannot unregister a LUT another session registered under the same id.
            None => withdraw(s, &p.id),
        }
    }
}

/// `.cube` files in `paths` (folders searched, zip bundles opened), and the files that couldn't
/// be read with the reason (`[name, reason]`).
fn cube_files(paths: &[String]) -> (Vec<(String, String, Option<String>)>, Vec<Value>) {
    // (name, text, group)
    let mut out = Vec::new();
    let mut failed = Vec::new();
    let stem = |f: &Path| f.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for p in paths {
        let path = Path::new(p);
        // (a camera profile is asked about, and reported, by its own import)
        let camera_profile = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp"));
        // (a folder so named is searched like any other; it is looked at only where the roots allow)
        if camera_profile && !(crate::file_access::check_read(p).is_ok() && path.is_dir()) {
            continue;
        }
        if let Err(e) = crate::file_access::check_read(p) {
            failed.push(json!([stem(Path::new(p)), e]));
            continue;
        }
        if path.is_dir() {
            let cube = |f: &Path| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("cube"));
            for ep in crate::walk::files_in(path, None, crate::walk::Limits::default(), cube).files {
                if let Err(e) = crate::file_access::check_read(&ep) {
                    failed.push(json!([stem(&ep), e]));
                    continue;
                }
                match std::fs::read_to_string(&ep) {
                    Ok(t) => {
                        let group = ep.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string());
                        out.push((stem(&ep), t, group));
                    }
                    Err(e) => failed.push(json!([stem(&ep), e.to_string()])),
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            let b = match std::fs::read(path) {
                Ok(b) => b,
                Err(e) => {
                    failed.push(json!([stem(path), e.to_string()]));
                    continue;
                }
            };
            for (inner, data) in crate::preset_import::read_zip(&b).unwrap_or_default() {
                if inner.to_ascii_lowercase().ends_with(".cube") {
                    let ip = Path::new(&inner);
                    let group = ip
                        .parent()
                        .and_then(|d| d.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .or_else(|| path.file_stem().map(|n| n.to_string_lossy().to_string()));
                    out.push((
                        ip.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                        String::from_utf8_lossy(&data).to_string(),
                        group,
                    ));
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("cube")) {
            match std::fs::read_to_string(path) {
                Ok(t) => out.push((stem(path), t, None)),
                Err(e) => failed.push(json!([stem(path), e.to_string()])),
            }
        } else if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp")) {
            // (a .dcp is a camera profile: `dcp_profiles::import_files` takes it)
            failed.push(json!([stem(path), "not a .cube, .dcp or .zip file"]));
        }
    }
    (out, failed)
}

/// Import LUT profiles from the supplied files into the library.
fn import(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "profile.import";
    let paths: Vec<String> =
        p.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    if paths.is_empty() {
        return Err(bad(C, "no paths"));
    }
    let dir = profiles_dir(s);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).map_err(|e| bad(C, format!("{}: {e}", d.display())))?;
    }
    let (files, mut failed) = cube_files(&paths);
    let mut imported = Vec::new();
    // the ids taken and the next suffix per slug: a bundle of same-titled LUTs doesn't probe the
    // whole list from 2 for each one
    let mut taken: std::collections::HashSet<String> = s.lut_profiles.iter().map(|x| x.id.clone()).collect();
    let mut next_suffix: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for (name, text, group) in files {
        let lut = match lightcraft_pipeline::lut::Lut3d::parse_cube(&text) {
            Ok(l) => l,
            Err(e) => {
                failed.push(json!([name, e]));
                continue;
            }
        };
        let display = lut.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| name.clone());
        let group = super::super::preset_import::group_from_dir(&group.unwrap_or_default()).unwrap_or_else(|| "Imported".into());
        let slug = crate::presets::slug(&format!("{group}-{display}"));
        let mut id = format!("lut:{slug}");
        let n = next_suffix.entry(slug.clone()).or_insert(2);
        while taken.contains(&id) {
            id = format!("lut:{slug}-{n}");
            *n += 1;
        }
        taken.insert(id.clone());
        let file = match &dir {
            Some(d) => {
                let f = d.join(format!("{}.cube", id.trim_start_matches("lut:")));
                // a new file renamed into place: an entry already under the name (a link planted
                // in the Profiles folder) is replaced, never written through
                if let Err(e) = super::dcp_profiles::write_profile(s, d, &f, text.as_bytes()) {
                    failed.push(json!([name, format!("{}: {e}", f.display())]));
                    continue;
                }
                f.to_string_lossy().to_string()
            }
            // no library on disk: the registered LUT is all this session needs (a copy would only
            // be read back when a library opens, and that takes its own list from its prefs)
            None => String::new(),
        };
        publish(s, &id, lut);
        s.lut_profiles.push(LutProfile { id: id.clone(), name: display.clone(), group: group.clone(), file });
        imported.push(json!({"id": id, "name": display, "group": group}));
    }
    // camera profiles (.dcp) among them
    let (cameras, camera_failed) = super::dcp_profiles::import_files(s, &paths)?;
    imported.extend(cameras);
    failed.extend(camera_failed);
    s.save_prefs()?;
    // presets that name these profiles use them now
    crate::profile_refs::refresh(s);
    Ok(json!({"imported": imported, "failed": failed}))
}

/// The LUT profile commands and their parameter schemas.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "profile.import",
            "Import Profiles",
            [],
            None,
            "{paths: [.cube / .dcp file, folder or .zip]} — 3D LUTs become creative profiles (Amount 0–200 %; rendered on the CPU) in the profile browser's groups (folder / zip name, else Imported); DNG camera profiles (.dcp, the user's own) become camera profiles (dcp: ids, group Camera Profiles) that replace a raw file's colour model when it is decoded → {imported: [{id, name, group | cameraModel}], failed}",
            always,
            import
        ),
        cmd!("profile.deleteImported", "Delete Imported Profile", [], None, "{id: lut:… | dcp:…}", always, |s, p| {
            let id = str_param(p, "id").ok_or_else(|| bad("profile.deleteImported", "missing id"))?.to_string();
            if super::dcp_profiles::is_dcp_id(&id) {
                return s.execute("profile.deleteCamera", p);
            }
            let Some(i) = s.lut_profiles.iter().position(|x| x.id == id) else {
                return Err(bad("profile.deleteImported", format!("no imported profile `{id}`")));
            };
            let dir = profiles_dir(s).filter(|d| Path::new(&s.lut_profiles[i].file).starts_with(d));
            if let Some(d) = &dir {
                let file = &s.lut_profiles[i].file;
                // (a refusal keeps the profile; a file that can't be removed does not)
                let _ =
                    super::dcp_profiles::remove_profile(s, d, Path::new(file)).map_err(|e| bad("profile.deleteImported", format!("{file}: {e}")))?;
            }
            s.lut_profiles.remove(i);
            withdraw(s, &id);
            s.save_prefs()?;
            crate::profile_refs::refresh(s);
            Ok(json!({"deleted": id}))
        }),
    ]
}
