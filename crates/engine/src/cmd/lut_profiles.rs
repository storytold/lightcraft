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

/// Most bytes of one `.cube` file. The parser accepts `LUT_3D_SIZE` up to 256 (16.8M entries,
/// about 450 MB at 6-decimal lines), so the cap must stay above that or large profiles imported
/// earlier would stop registering.
const MAX_CUBE_BYTES: u64 = 1 << 30;

/// A `.cube` file's text; the opened file must be a regular file within [`MAX_CUBE_BYTES`].
fn read_cube(path: &Path) -> std::io::Result<String> {
    let b = lightcraft_catalog::safe_file::read_regular(path, MAX_CUBE_BYTES)?;
    String::from_utf8(b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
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
    for p in &s.lut_profiles {
        // an entry without a file (imported with no library on disk) has only its registration
        if p.file.is_empty() {
            continue;
        }
        // the registry outlives a library: a LUT loaded under this id before (this library opened earlier in the
        // session, or another one) goes first, so a file that can't be read leaves the profile unloaded
        lightcraft_pipeline::lut::unregister(&p.id);
        if let Some(l) = read_cube(Path::new(&p.file)).ok().and_then(|t| lightcraft_pipeline::lut::Lut3d::parse_cube(&t).ok()) {
            lightcraft_pipeline::lut::register(&p.id, l);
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
                match read_cube(&ep) {
                    Ok(t) => {
                        let group = ep.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string());
                        out.push((stem(&ep), t, group));
                    }
                    Err(e) => failed.push(json!([stem(&ep), e.to_string()])),
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            let b = match lightcraft_catalog::safe_file::read_regular(path, crate::preset_import::MAX_ZIP_TOTAL as u64) {
                Ok(b) => b,
                Err(e) => {
                    failed.push(json!([stem(path), e.to_string()]));
                    continue;
                }
            };
            // an entry that can't be unpacked fails the zip: reported, never passed over as empty
            let entries = match crate::preset_import::read_zip(&b) {
                Ok(e) => e,
                Err(e) => {
                    failed.push(json!([stem(path), e]));
                    continue;
                }
            };
            for (inner, data) in entries {
                if inner.to_ascii_lowercase().ends_with(".dcp") {
                    // camera profiles are read from files and folders only (`dcp_profiles::dcp_files`)
                    failed
                        .push(json!([stem(Path::new(&inner)), ".dcp camera profiles inside a zip are not imported; unzip it and import the files"]));
                } else if inner.to_ascii_lowercase().ends_with(".cube") {
                    let ip = Path::new(&inner);
                    if data.len() as u64 > MAX_CUBE_BYTES {
                        failed.push(json!([stem(ip), "file too large for one .cube file"]));
                        continue;
                    }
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
            match read_cube(path) {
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

/// A required text parameter: trimmed and not empty.
fn text_param(p: &Value, key: &str, c: &str) -> Result<String> {
    str_param(p, key).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).ok_or_else(|| bad(c, format!("missing {key}")))
}

/// The name of an existing group from `p[key]`, exactly as it is stored (a folder's name may have spaces at its
/// edges): only not empty.
fn existing_group_param(p: &Value, key: &str, c: &str) -> Result<String> {
    str_param(p, key).filter(|n| !n.trim().is_empty()).map(str::to_string).ok_or_else(|| bad(c, format!("missing {key}")))
}

/// A group name from `p[key]`: also not the camera profiles' group (that one is not a folder of LUTs).
fn group_param(p: &Value, key: &str, c: &str) -> Result<String> {
    let name = text_param(p, key, c)?;
    if name.eq_ignore_ascii_case(super::dcp_profiles::DCP_GROUP) {
        return Err(bad(c, format!("`{name}` is the camera profiles' group")));
    }
    Ok(name)
}

/// The group a profile moves to: `p[key]` as an existing group is stored (spaces at the edges and all), else the name
/// trimmed (see `group_param`) and spelled like a group that differs only in case.
/// Profiles for which `ignore` is true don't count for the case match, so a group can still change its own capitalisation.
fn destination_group(s: &Session, p: &Value, key: &str, c: &str, ignore: impl Fn(&LutProfile) -> bool) -> Result<String> {
    let stored = str_param(p, key)
        .filter(|raw| !raw.trim().eq_ignore_ascii_case(super::dcp_profiles::DCP_GROUP) && s.lut_profiles.iter().any(|x| x.group == *raw));
    if let Some(raw) = stored {
        return Ok(raw.to_string());
    }
    Ok(canonical_group(s, group_param(p, key, c)?, ignore))
}

/// The name of a profile already in `target` that one of the `moving` profiles (id, name) would share a name with there:
/// presets name profiles by name, so they could not tell the two apart.
fn name_clash(s: &Session, moving: &[(String, String)], target: &str) -> Option<String> {
    use crate::profile_refs::norm;
    let moving_ids: std::collections::HashSet<&str> = moving.iter().map(|(id, _)| id.as_str()).collect();
    let there: std::collections::HashMap<String, &str> = s
        .lut_profiles
        .iter()
        .filter(|y| y.group == target && !moving_ids.contains(y.id.as_str()))
        .map(|y| (norm(&y.name), y.name.as_str()))
        .collect();
    moving.iter().find_map(|(_, name)| there.get(&norm(name)).map(|n| (*n).to_string()))
}

/// Profile id prefix of imported LUT profiles.
pub const LUT_PREFIX: &str = "lut:";

/// Is `id` an imported LUT profile id?
pub fn is_lut_id(id: &str) -> bool {
    id.starts_with(LUT_PREFIX)
}

/// The spelling of an existing group that `name` matches ignoring case (as the effect presets' groups do), else `name`.
/// Profiles for which `ignore` is true don't count, so a group can still change its own capitalisation.
fn canonical_group(s: &Session, name: String, ignore: impl Fn(&LutProfile) -> bool) -> String {
    s.lut_profiles.iter().filter(|x| !ignore(x)).find(|x| x.group.eq_ignore_ascii_case(&name)).map_or(name, |x| x.group.clone())
}

/// The profile lists a change to them is taken back to when the prefs can't be saved.
type Lists = (Vec<LutProfile>, Vec<super::dcp_profiles::DcpEntry>);

fn lists(s: &Session) -> Lists {
    (s.lut_profiles.clone(), s.dcp_profiles.clone())
}

/// Save the prefs after a change to the profile lists. When that fails the lists go back to `before` and the presets
/// resolve against them again, so an error means nothing changed (and a retry does the same thing).
fn save_lists_or_undo(s: &mut Session, before: Lists) -> Result<()> {
    s.save_prefs_or_undo(|s| {
        (s.lut_profiles, s.dcp_profiles) = before;
        crate::profile_refs::refresh(s);
    })
}

/// The library's copy of `p`'s file: the saved path inside the library's `Profiles/` folder. A path with `..` in it is
/// never the library's copy (it could lead out of the folder), and neither is a file outside it (the user's own).
fn library_file(s: &Session, p: &LutProfile) -> Option<PathBuf> {
    let dir = profiles_dir(s)?;
    let file = Path::new(&p.file);
    (file.starts_with(dir) && !file.components().any(|c| c == std::path::Component::ParentDir)).then(|| file.to_path_buf())
}

/// Forget the imported LUT profiles `ids` (and their place in the favourites and the recent list), then delete the
/// library's copies of their files (never a file outside the library). The profiles go first and the prefs are saved
/// before any file is touched, so a failed save changes nothing; a copy that can't be removed stays behind and is
/// returned as `[file, reason]`. The caller refreshes the presets.
fn remove_luts(s: &mut Session, ids: &[String]) -> Result<Vec<Value>> {
    let before = lists(s);
    let (favorites, recent) = (s.profile_favorites.clone(), s.profile_recent.clone());
    let files: Vec<PathBuf> = s.lut_profiles.iter().filter(|x| ids.contains(&x.id)).filter_map(|x| library_file(s, x)).collect();
    s.lut_profiles.retain(|x| !ids.contains(&x.id));
    s.profile_favorites.retain(|f| !ids.contains(f));
    s.profile_recent.retain(|f| !ids.contains(f));
    s.save_prefs_or_undo(|s| {
        (s.lut_profiles, s.dcp_profiles) = before;
        (s.profile_favorites, s.profile_recent) = (favorites, recent);
    })?;
    for id in ids {
        lightcraft_pipeline::lut::unregister(id);
    }
    let mut stayed = Vec::new();
    for f in files {
        match std::fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => stayed.push(json!([f.display().to_string(), e.to_string()])),
        }
    }
    Ok(stayed)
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
        cmd!(
            "profile.renameImported",
            "Rename Imported Profile",
            [],
            None,
            "{id: lut:… | dcp:…, name} — the id stays, so photos keep their profile",
            always,
            |s, p| {
                const C: &str = "profile.renameImported";
                let id = text_param(p, "id", C)?;
                let name = text_param(p, "name", C)?;
                // a name another imported profile of the same group has would make presets resolve to either of them
                // (as the presets' resolver tells names apart: not by case or the spaces between words)
                let key = crate::profile_refs::norm(&name);
                let taken = |same: bool, other: &str| same && crate::profile_refs::norm(other) == key;
                let before = lists(s);
                if let Some(group) = s.lut_profiles.iter().find(|x| x.id == id).map(|x| x.group.clone()) {
                    if s.lut_profiles.iter().any(|x| x.id != id && taken(x.group == group, &x.name)) {
                        return Err(bad(C, format!("the group `{group}` already has a profile named `{name}`")));
                    }
                    if let Some(x) = s.lut_profiles.iter_mut().find(|x| x.id == id) {
                        x.name = name;
                    }
                } else if s.dcp_profiles.iter().any(|x| x.id == id) {
                    if s.dcp_profiles.iter().any(|x| x.id != id && taken(true, &x.name)) {
                        return Err(bad(C, format!("there is already a camera profile named `{name}`")));
                    }
                    if let Some(x) = s.dcp_profiles.iter_mut().find(|x| x.id == id) {
                        x.name = name;
                    }
                } else {
                    return Err(bad(C, format!("no imported profile `{id}`")));
                }
                // presets name profiles by name: they resolve against the new one (before saving, so a failed save
                // cannot leave them behind the profiles in memory)
                crate::profile_refs::refresh(s);
                save_lists_or_undo(s, before)?;
                Ok(json!({"renamed": id}))
            }
        ),
        cmd!(
            "profile.deleteImported",
            "Delete Imported Profile",
            [],
            None,
            "{id: lut:… | dcp:…} → {deleted, failed: [[file, reason]]} (failed: a copy that could not be removed)",
            always,
            |s, p| {
                let id = str_param(p, "id").ok_or_else(|| bad("profile.deleteImported", "missing id"))?.to_string();
                if super::dcp_profiles::is_dcp_id(&id) {
                    return s.execute("profile.deleteCamera", p);
                }
                if !s.lut_profiles.iter().any(|x| x.id == id) {
                    return Err(bad("profile.deleteImported", format!("no imported profile `{id}`")));
                }
                let stayed = remove_luts(s, std::slice::from_ref(&id))?;
                crate::profile_refs::refresh(s);
                Ok(json!({"deleted": id, "failed": stayed}))
            }
        ),
        cmd!(
            "profile.moveImported",
            "Move Imported Profile to Group",
            [],
            None,
            "{id: lut:…, group} — a new group name makes the group; camera and built-in profiles stay where they are",
            always,
            |s, p| {
                const C: &str = "profile.moveImported";
                let id = text_param(p, "id", C)?;
                let group = destination_group(s, p, "group", C, |x| x.id == id)?;
                let Some(moving) = s.lut_profiles.iter().find(|x| x.id == id).map(|x| (x.id.clone(), x.name.clone())) else {
                    return Err(bad(C, format!("`{id}` is not an imported LUT profile; only those can change group")));
                };
                if let Some(other) = name_clash(s, &[moving], &group) {
                    return Err(bad(C, format!("the group `{group}` already has a profile named `{other}`")));
                }
                let before = lists(s);
                if let Some(x) = s.lut_profiles.iter_mut().find(|x| x.id == id) {
                    x.group = group;
                }
                // presets prefer the profile of their own group
                crate::profile_refs::refresh(s);
                save_lists_or_undo(s, before)?;
                Ok(json!({"moved": id}))
            }
        ),
        cmd!(
            "profile.renameGroup",
            "Rename Imported Profile Group",
            [],
            None,
            "{group, name} — the imported LUT profiles in `group` go to `name` (joining a group of that name, ignoring case)",
            always,
            |s, p| {
                const C: &str = "profile.renameGroup";
                let group = existing_group_param(p, "group", C)?;
                let name = destination_group(s, p, "name", C, |x| x.group == group)?;
                let moving: Vec<(String, String)> =
                    s.lut_profiles.iter().filter(|x| x.group == group).map(|x| (x.id.clone(), x.name.clone())).collect();
                if let Some(other) = name_clash(s, &moving, &name) {
                    return Err(bad(C, format!("the group `{name}` already has a profile named `{other}`")));
                }
                let before = lists(s);
                let renamed = s.lut_profiles.iter_mut().filter(|x| x.group == group).map(|x| x.group = name.clone()).count();
                if renamed == 0 {
                    return Err(bad(C, format!("no imported profile group `{group}`")));
                }
                crate::profile_refs::refresh(s);
                save_lists_or_undo(s, before)?;
                Ok(json!({"renamed": renamed, "group": name}))
            }
        ),
        cmd!(
            "profile.deleteGroup",
            "Delete Imported Profile Group",
            [],
            None,
            "{group} — deletes every imported LUT profile in `group` (the library's copies; the original files stay) → {deleted: [id], failed: [[file, reason]]} (failed: copies that could not be removed)",
            always,
            |s, p| {
                const C: &str = "profile.deleteGroup";
                let group = existing_group_param(p, "group", C)?;
                let ids: Vec<String> = s.lut_profiles.iter().filter(|x| x.group == group).map(|x| x.id.clone()).collect();
                if ids.is_empty() {
                    return Err(bad(C, format!("no imported profile group `{group}`")));
                }
                let stayed = remove_luts(s, &ids)?;
                crate::profile_refs::refresh(s);
                Ok(json!({"deleted": ids, "failed": stayed}))
            }
        ),
    ]
}
