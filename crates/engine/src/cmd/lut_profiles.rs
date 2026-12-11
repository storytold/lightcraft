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

/// Register every imported profile's LUT with the pipeline (missing or damaged files are skipped: the profile is not
/// accepted by `develop.profile` until its file is back; the entry is kept).
///
/// A library's own copies are found in `profiles`, the `Profiles/` folder of the library being opened (`None`: not on
/// disk), wherever the saved path points: a library moved or restored elsewhere keeps its LUTs (the saved path is
/// updated), as camera profiles do.
pub fn register_all(s: &mut Session, profiles: Option<&Path>) {
    if let Some(dir) = profiles {
        for p in &mut s.lut_profiles {
            if let Some(here) = super::dcp_profiles::library_copy(dir, &p.file) {
                p.file = here.to_string_lossy().to_string();
            }
        }
    }
    register_profiles(&s.lut_profiles, MAX_REGISTERED_LUT_BYTES);
}

/// Most bytes of table data held for one library's profiles (about ten 256-point tables).
const MAX_REGISTERED_LUT_BYTES: usize = 2 << 30;

/// Largest profile file read: a 256-point table (the most `parse_cube` accepts) at 64 bytes a line,
/// so a file changed after import cannot be read whole and parsed before the budget refuses it.
const MAX_CUBE_FILE_BYTES: u64 = 256 * 256 * 256 * 64;

/// Register `profiles`: profiles naming one file share one parsed table, and tables are registered
/// while their distinct data fits `budget` bytes (a profile past it is skipped and logged).
fn register_profiles(profiles: &[LutProfile], budget: usize) {
    use std::collections::HashMap;
    let mut by_file: HashMap<&str, Option<std::sync::Arc<lightcraft_pipeline::lut::Lut3d>>> = HashMap::new();
    let mut held = 0usize;
    for p in profiles {
        // an entry without a file (imported with no library on disk) has only its registration
        if p.file.is_empty() {
            continue;
        }
        let lut = by_file.entry(p.file.as_str()).or_insert_with(|| {
            if std::fs::metadata(&p.file).ok()?.len() > MAX_CUBE_FILE_BYTES {
                log::warn!("LUT profile {}: its file is larger than any 256-point table; it is not loaded", p.id);
                return None;
            }
            let l = std::fs::read_to_string(&p.file).ok().and_then(|t| lightcraft_pipeline::lut::Lut3d::parse_cube(&t).ok())?;
            let bytes = l.data.len().saturating_mul(12);
            if held.saturating_add(bytes) > budget {
                log::warn!("LUT profile {}: the profiles' tables together pass {} MiB; this one is not loaded", p.id, budget >> 20);
                return None;
            }
            held += bytes;
            Some(std::sync::Arc::new(l))
        });
        if let Some(l) = lut {
            lightcraft_pipeline::lut::register_shared(&p.id, l.clone());
        } else {
            // the registry outlives a library: don't keep serving a table an earlier open registered under this id
            lightcraft_pipeline::lut::unregister(&p.id);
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
        if path.is_dir() {
            let cube = |f: &Path| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("cube"));
            for ep in crate::walk::files_in(path, None, crate::walk::Limits::default(), cube).files {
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
    let mut imported: Vec<Value> = Vec::new();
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
        // the same LUT imported again (name, group and table): keep the one there is. The name already
        // stands for the title, so a file without a TITLE line, named like it, is the same LUT. With a
        // library on disk the copy in Profiles/ counts (a deleted one is imported again), else the registry
        let same_table = |l: &lightcraft_pipeline::lut::Lut3d| {
            l.size == lut.size && l.data == lut.data && l.domain_min == lut.domain_min && l.domain_max == lut.domain_max
        };
        let same_copy = |p: &LutProfile| {
            if dir.is_some() {
                std::fs::read_to_string(&p.file)
                    .ok()
                    .and_then(|t| lightcraft_pipeline::lut::Lut3d::parse_cube(&t).ok())
                    .is_some_and(|l| same_table(&l))
            } else {
                lightcraft_pipeline::lut::get(&p.id).is_some_and(|l| same_table(&l))
            }
        };
        let same = s.lut_profiles.iter().find(|p| p.name == display && p.group == group && same_copy(p));
        if let Some(p) = same {
            // twice in one batch (a folder and its zip): one entry
            if !imported.iter().any(|i| i["id"] == p.id.as_str()) {
                imported.push(json!({"id": p.id, "name": p.name, "group": p.group, "existing": true}));
            }
            continue;
        }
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
                lightcraft_catalog::safe_file::write_atomic(&f, text.as_bytes()).map_err(|e| bad(C, format!("{}: {e}", f.display())))?;
                f.to_string_lossy().to_string()
            }
            // no library on disk: the registered LUT is all this session needs (a copy would only
            // be read back when a library opens, and that takes its own list from its prefs)
            None => String::new(),
        };
        lightcraft_pipeline::lut::register(&id, lut);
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

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "profile.import",
            "Import Profiles",
            [],
            None,
            "{paths: [.cube / .dcp file, folder or .zip]} — 3D LUTs become creative profiles (Amount 0–200 %; rendered on the CPU) in the profile browser's groups (folder / zip name, else Imported); DNG camera profiles (.dcp, the user's own) become camera profiles (dcp: ids, group Camera Profiles) that replace a raw file's colour model when it is decoded → {imported: [{id, name, group | cameraModel, existing?}], failed} (existing: true when that profile was already imported and nothing was added)",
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
            let gone = s.lut_profiles.remove(i);
            if profiles_dir(s).is_some_and(|d| Path::new(&gone.file).starts_with(d)) {
                let _ = std::fs::remove_file(&gone.file);
            }
            lightcraft_pipeline::lut::unregister(&id);
            s.save_prefs()?;
            crate::profile_refs::refresh(s);
            Ok(json!({"deleted": id}))
        }),
    ]
}

#[cfg(test)]
mod register_tests {
    use super::*;

    fn profile(id: &str, file: &Path) -> LutProfile {
        LutProfile { id: id.into(), name: id.into(), group: String::new(), file: file.to_string_lossy().into_owned() }
    }

    /// A new owner-only folder, removed on drop; creating it fails rather than reuse one that exists.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!("lc-lut-{tag}-{}-{stamp}", std::process::id()));
            #[cfg(unix)]
            let builder = {
                let mut builder = std::fs::DirBuilder::new();
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder
            };
            #[cfg(not(unix))]
            let builder = std::fs::DirBuilder::new();
            builder.create(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn profiles_naming_one_file_share_a_table_and_the_total_is_bounded() {
        let scratch = Scratch::new("share");
        let dir = &scratch.0;
        let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let (a, b) = (dir.join("a.cube"), dir.join("b.cube"));
        std::fs::write(&a, cube).unwrap();
        std::fs::write(&b, cube).unwrap();
        let ps = [profile("lut:share-1", &a), profile("lut:share-2", &a), profile("lut:share-3", &b)];
        // room for one 2x2x2 table (96 bytes): the alias of `a` shares it, the second file does not fit
        register_profiles(&ps, 100);
        let (one, two) = (lightcraft_pipeline::lut::get("lut:share-1").unwrap(), lightcraft_pipeline::lut::get("lut:share-2").unwrap());
        assert!(std::sync::Arc::ptr_eq(&one, &two));
        assert!(lightcraft_pipeline::lut::get("lut:share-3").is_none());
        for p in &ps {
            lightcraft_pipeline::lut::unregister(&p.id);
        }
    }

    #[test]
    fn an_oversized_file_is_skipped_and_a_skipped_profile_drops_its_old_table() {
        let scratch = Scratch::new("skip");
        let dir = &scratch.0;
        let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let (ok, big) = (dir.join("ok.cube"), dir.join("big.cube"));
        std::fs::write(&ok, cube).unwrap();
        // A valid table that a trailing comment pads (sparsely) past the cap: it would parse if read.
        std::fs::write(&big, format!("{cube}#")).unwrap();
        std::fs::OpenOptions::new().write(true).open(&big).unwrap().set_len(MAX_CUBE_FILE_BYTES + 1).unwrap();
        // An earlier open registered tables under the ids that are now skipped.
        let stale = || lightcraft_pipeline::lut::Lut3d::parse_cube(cube).unwrap();
        lightcraft_pipeline::lut::register("lut:skip-big", stale());
        lightcraft_pipeline::lut::register("lut:skip-gone", stale());
        let ps = [profile("lut:skip-ok", &ok), profile("lut:skip-big", &big), profile("lut:skip-gone", &dir.join("gone.cube"))];
        register_profiles(&ps, usize::MAX);
        assert!(lightcraft_pipeline::lut::get("lut:skip-ok").is_some());
        assert!(lightcraft_pipeline::lut::get("lut:skip-big").is_none());
        assert!(lightcraft_pipeline::lut::get("lut:skip-gone").is_none());
        for p in &ps {
            lightcraft_pipeline::lut::unregister(&p.id);
        }
    }
}
