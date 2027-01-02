//! The command registry.
//!
//! Command ids group by area: `library.*` (view/selection), `photo.*` (rating, flags, rotate,
//! delete), `album.*`, `develop.*` (settings), `crop.*`, `mask.*`, `preset.*`, `version.*`,
//! `edit.*` (undo/redo), and queries (`catalog.query`, `photo.inspect`, `develop.get`…).

mod activity;
mod aidefringe;
mod before;
pub(crate) mod browse;
mod color;
pub(crate) mod convert;
pub mod crop_aspects;
mod cull;
pub mod curves;
pub mod dcp_profiles;
pub(crate) mod denoise;
mod develop;
pub(crate) use develop::{paste_items, pasted, prepare_photo_for_wb_partial, preset_keeps_wb_numbers, wb_partial_names_one_field};
mod edit;
mod export;
pub(crate) mod face_detect;
mod face_models;
mod face_recognize;
pub mod film_defects;
pub mod filters;
mod focus;
pub mod folder_metadata;
pub mod geocode;
mod grading;
pub mod hide;
pub mod immich;
pub mod keywords;
pub(crate) mod lens_choice;
pub mod lens_refresh;
pub mod library;
pub mod lut_profiles;
pub mod manage;
pub mod map;
pub mod mask_effect_files;
pub mod mask_effects;
mod masks;
mod merge;
pub mod metadata;
pub mod missing;
pub mod negative;
pub(crate) use negative::{SCAN, choice_needs_measuring, converts_alike, measure_read, remeasure_for_choice};
mod organize;
mod prefs;
mod preset_files;
mod preset_groups;
pub mod previews;
mod print;
mod query;
pub use face_detect::set_gpu_rendering;
pub use query::gpu_status;
pub mod recheck;
pub mod reload;
pub mod similar;
mod slideshow;
pub mod sync;
mod trash;
pub mod xmp;

use serde::Serialize;
use serde_json::Value;

use crate::{EngineError, Result, Session};

pub type Run = fn(&mut Session, &Value) -> Result<Value>;
pub type Enabled = fn(&Session) -> std::result::Result<(), String>;

pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// Menu placement (`["Photo", "Rotate"]`); empty = not in menus.
    pub menu: &'static [&'static str],
    /// Default shortcut (`Cmd+Shift+C`), mapped per platform by the UI.
    pub shortcut: Option<&'static str>,
    /// Human/agent-readable parameter description.
    pub params: &'static str,
    pub enabled: Enabled,
    pub run: Run,
    /// Record in the journal (false for queries).
    pub journal: bool,
    /// `enabled` judges the selection (menus, shortcuts); a call that names its photos (`ids` or
    /// `id`, and `photos` for the negative commands, see [`names_photos`]) skips it, and the command validates those photos itself.
    /// Off unless a command opts in (`CommandSpec { explicit_targets: true, ..cmd!(…) }`).
    pub explicit_targets: bool,
    /// The command itself makes no edit to the catalog, settings, files, or clipboard and does not
    /// start or change a background task. Internal caches may refresh (the view cache, the device
    /// list). Calling it can still advance work already queued by the app, such as retrying an
    /// earlier save. Set by `cmd!(read …)`; `journal: false` alone does not imply it.
    pub read_only: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommandInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub menu: Vec<&'static str>,
    pub shortcut: Option<&'static str>,
    pub params: std::borrow::Cow<'static, str>,
    pub enabled: bool,
    /// See [`CommandSpec::read_only`].
    pub read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
}

impl CommandSpec {
    pub fn info(&self, s: &Session) -> CommandInfo {
        let e = (self.enabled)(s);
        // `Session::dispatch` checks an `interaction` serial on every command but the one that begins an interaction
        let params = if self.id == "develop.beginInteraction" || self.params.contains("interaction?") {
            std::borrow::Cow::Borrowed(self.params)
        } else {
            std::borrow::Cow::Owned(format!("{} (also `interaction?: number`, the serial develop.beginInteraction returned)", self.params))
        };
        CommandInfo {
            id: self.id,
            label: self.label,
            menu: self.menu.to_vec(),
            shortcut: self.shortcut,
            params,
            enabled: e.is_ok(),
            read_only: self.read_only,
            disabled_reason: e.err(),
        }
    }
}

// ---------- enablement predicates

pub fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}
pub fn has_active(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no photo selected".into())
}
/// A selection of photos that are there: one whose photos an undo took away (they stay selected
/// for the redo) is none, as [`Session::targets`] would be empty. What counts is what a command acts on
/// ([`Session::selected`]): the active photo only stands in when nothing else is selected.
pub fn has_selection(s: &Session) -> std::result::Result<(), String> {
    // (the rule of `Session::selected`, without making its list: this is asked for every command, every frame)
    let there = |id: &lightcraft_catalog::PhotoId| s.catalog.photo(*id).is_some();
    let any = if s.selection.ids.is_empty() { s.selection.active.iter().any(there) } else { s.selection.ids.iter().any(there) };
    if any { Ok(()) } else { Err("no photos selected".into()) }
}
/// Albums hold library photos: a selection of only browsed (Local) photos has nothing an album
/// can take (issue #684; Add to My Photos first). A collapsed stack counts with all its photos, as
/// the commands add it.
pub fn has_library_selection(s: &Session) -> std::result::Result<(), String> {
    has_selection(s)?;
    if s.selected_with_stacks().iter().any(|id| s.catalog.photo(*id).is_none_or(|p| !p.local)) { Ok(()) } else { Err(LOCAL_ONLY.into()) }
}
/// Why an album command refused a Local-only selection.
pub const LOCAL_ONLY: &str = "only Local photos: albums hold library photos (Add to My Photos first)";
pub fn can_undo(s: &Session) -> std::result::Result<(), String> {
    if s.undo.is_empty() { Err("nothing to undo".into()) } else { Ok(()) }
}
pub fn can_redo(s: &Session) -> std::result::Result<(), String> {
    if s.redo.is_empty() { Err("nothing to redo".into()) } else { Ok(()) }
}
pub fn has_clipboard(s: &Session) -> std::result::Result<(), String> {
    has_selection(s)?;
    if s.clipboard.is_none() { Err("no settings copied".into()) } else { Ok(()) }
}

macro_rules! cmd {
    ($id:literal, $label:literal, [$($m:literal),*], $sc:expr, $params:literal, $en:expr, $run:expr) => {
        $crate::cmd::CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: $sc, params: $params, enabled: $en, run: $run, journal: true, explicit_targets: false, read_only: false }
    };
    (query $id:literal, $label:literal, [$($m:literal),*], $sc:expr, $params:literal, $en:expr, $run:expr) => {
        $crate::cmd::CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: $sc, params: $params, enabled: $en, run: $run, journal: false, explicit_targets: false, read_only: false }
    };
    (read $id:literal, $label:literal, [$($m:literal),*], $sc:expr, $params:literal, $en:expr, $run:expr) => {
        $crate::cmd::CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: $sc, params: $params, enabled: $en, run: $run, journal: false, explicit_targets: false, read_only: true }
    };
}
pub(crate) use cmd;

pub fn command_specs() -> &'static [CommandSpec] {
    static SPECS: std::sync::OnceLock<Vec<CommandSpec>> = std::sync::OnceLock::new();
    SPECS.get_or_init(|| {
        let mut v = Vec::new();
        v.extend(edit::specs());
        v.extend(library::specs());
        v.extend(develop::specs());
        v.extend(negative::specs());
        v.extend(color::specs());
        v.extend(curves::specs());
        v.extend(grading::specs());
        v.extend(crop_aspects::specs());
        v.extend(masks::specs());
        v.extend(film_defects::specs());
        v.extend(organize::specs());
        v.extend(keywords::specs());
        v.extend(manage::specs());
        v.extend(previews::specs());
        v.extend(lut_profiles::specs());
        v.extend(dcp_profiles::specs());
        v.extend(mask_effects::specs());
        v.extend(cull::specs());
        v.extend(convert::specs());
        v.extend(convert::edit_specs());
        v.extend(merge::specs());
        v.extend(query::specs());
        v.extend(xmp::specs());
        v.extend(preset_files::specs());
        v.extend(preset_groups::specs());
        v.extend(prefs::specs());
        v.extend(slideshow::specs());
        v.extend(export::specs());
        v.extend(print::specs());
        v.extend(before::specs());
        v.extend(browse::specs());
        v.extend(missing::specs());
        v.extend(recheck::specs());
        v.extend(lens_refresh::specs());
        v.extend(lens_choice::specs());
        v.extend(sync::specs());
        v.extend(map::specs());
        v.extend(trash::specs());
        v.extend(metadata::specs());
        v.extend(geocode::specs());
        v.extend(filters::specs());
        v.extend(hide::specs());
        v.extend(denoise::specs());
        v.extend(aidefringe::specs());
        v.extend(face_models::specs());
        v.extend(face_detect::specs());
        v.extend(face_recognize::specs());
        v.extend(focus::specs());
        v.extend(folder_metadata::specs());
        v.extend(activity::specs());
        v.extend(immich::specs());
        v
    })
}

pub fn find_command(id: &str) -> Option<&'static CommandSpec> {
    command_specs().iter().find(|c| c.id == id)
}

// ---------- param helpers

/// The call of command `id` names its target photos (`ids` or `id`, not null; for the two negative commands, which read
/// `photos`, that too) instead of using the selection.
pub(crate) fn names_photos(id: &str, p: &Value) -> bool {
    let keys: &[&str] = if matches!(id, "develop.negative" | "develop.negativeRoll") { &["ids", "id", "photos"] } else { &["ids", "id"] };
    keys.iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()))
}

/// The call names its target photos in `ids`, whatever else it carries in `id` (`album.addPhotos`'s `id` is the album).
pub(crate) fn names_photo_ids(p: &Value) -> bool {
    p.get("ids").is_some_and(|v| !v.is_null())
}

/// For a command that opts into `explicit_targets` but whose `id` isn't a photo: [`Session::execute`] skipped the
/// selection check because the call carries an `id`, so the command makes it itself unless `ids` names the photos.
pub(crate) fn enabled_unless_ids(s: &Session, p: &Value, id: &str, enabled: Enabled) -> Result<()> {
    if names_photo_ids(p) {
        return Ok(());
    }
    enabled(s).map_err(|why| EngineError::Disabled(id.to_string(), why))
}

/// The photos `ids` names: `None` when it is missing or null (the command then falls back to the
/// selection, or its own default), else every entry as a photo id. An `ids` that isn't a list of
/// whole numbers is an error, never `None`: falling back would act on the selection instead of
/// the photos the call meant (`{"ids": 3}`, `{"ids": ["3"]}`).
pub(crate) fn photo_ids(p: &Value, cmd: &str) -> Result<Option<Vec<lightcraft_catalog::PhotoId>>> {
    match p.get("ids") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_u64().map(lightcraft_catalog::PhotoId).ok_or_else(|| bad(cmd, "`ids` must be photo ids (whole numbers)")))
            .collect::<Result<Vec<_>>>()
            .map(Some),
        Some(_) => Err(bad(cmd, "`ids` must be a list of photo ids")),
    }
}

/// The photo `id` names: `None` when it is missing or null (the command then uses the active
/// photo), else that id. An `id` that isn't a whole number is an error, never `None`: falling back
/// would act on the active photo instead of the one the call meant (`{"id": "5"}`).
pub(crate) fn photo_id(p: &Value, cmd: &str) -> Result<Option<lightcraft_catalog::PhotoId>> {
    match p.get("id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(|n| Some(lightcraft_catalog::PhotoId(n))).ok_or_else(|| bad(cmd, "`id` must be a photo id (a whole number)")),
    }
}

pub(crate) fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}
/// Prefix of the sibling folder where a model waits while it is removed (starts with `.`, so no valid model id).
const MODEL_REMOVAL_PREFIX: &str = ".removing-";
/// Marker file placed inside a staged `.removing-<id>` folder to record LightCraft ownership.
const MODEL_REMOVAL_MARKER: &str = ".lightcraft-removing-model";
const MODEL_REMOVAL_MAGIC: &str = "lightcraft-removing-model";

fn removal_marker_bytes(id: &str) -> Vec<u8> {
    format!("{MODEL_REMOVAL_MAGIC}\n{id}\n").into_bytes()
}

/// Where the folder of the model at `home` waits while it is removed: beside it, under a name that is no model's id.
fn leaving_model_folder(home: &std::path::Path) -> std::path::PathBuf {
    home.with_file_name(format!("{MODEL_REMOVAL_PREFIX}{}", home.file_name().unwrap_or_default().to_string_lossy()))
}

enum LeavingFolder {
    Missing,
    Owned,
    Unrecognized,
}

fn inspect_leaving_folder(leaving: &std::path::Path, id: &str) -> std::io::Result<LeavingFolder> {
    use std::io::Read;
    let meta = match std::fs::symlink_metadata(leaving) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LeavingFolder::Missing),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(LeavingFolder::Unrecognized);
    }
    let marker = leaving.join(MODEL_REMOVAL_MARKER);
    let marker_meta = match std::fs::symlink_metadata(&marker) {
        Ok(m) => m,
        // (an empty folder is what a removal leaves that stopped between deleting the marker and the folder)
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let empty = std::fs::read_dir(leaving)?.next().is_none();
            return Ok(if empty { LeavingFolder::Owned } else { LeavingFolder::Unrecognized });
        }
        Err(e) => return Err(e),
    };
    if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
        return Ok(LeavingFolder::Unrecognized);
    }
    let expected = removal_marker_bytes(id);
    if marker_meta.len() != expected.len() as u64 {
        return Ok(LeavingFolder::Unrecognized);
    }
    let mut bytes = Vec::with_capacity(expected.len());
    std::fs::File::open(&marker)?.take(expected.len() as u64 + 1).read_to_end(&mut bytes)?;
    if bytes == expected { Ok(LeavingFolder::Owned) } else { Ok(LeavingFolder::Unrecognized) }
}

fn write_removal_marker(dir: &std::path::Path, id: &str) -> std::io::Result<()> {
    let marker = dir.join(MODEL_REMOVAL_MARKER);
    if let Ok(meta) = std::fs::symlink_metadata(&marker)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("refusing to overwrite non-regular removal marker at {}", marker.display()),
        ));
    }
    std::fs::write(&marker, removal_marker_bytes(id))
}

fn ignore_not_found(r: std::io::Result<()>) -> std::io::Result<()> {
    r.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

#[cfg(windows)]
fn remove_symlink(path: &std::path::Path, meta: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_DIRECTORY (0x10) is set on directory symlinks and junctions on Windows.
    if meta.file_attributes() & 0x10 != 0 { ignore_not_found(std::fs::remove_dir(path)) } else { ignore_not_found(std::fs::remove_file(path)) }
}

#[cfg(not(windows))]
fn remove_symlink(path: &std::path::Path, _: &std::fs::Metadata) -> std::io::Result<()> {
    ignore_not_found(std::fs::remove_file(path))
}

/// Remove every entry inside a LightCraft-owned `.removing-<id>` folder except its ownership marker first,
/// then remove the marker and the folder itself so an interrupted cleanup stays recognized for retry.
fn remove_owned_leaving_folder(leaving: &std::path::Path, id: &str) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(leaving) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut dirs = Vec::new();
    let mut others = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_name() == MODEL_REMOVAL_MARKER {
            continue;
        }
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let ft = meta.file_type();
        if !ft.is_symlink() && ft.is_dir() {
            dirs.push(path);
        } else {
            others.push((path, meta));
        }
    }
    for dir in dirs {
        ignore_not_found(std::fs::remove_dir_all(&dir))?;
    }
    for (path, meta) in others {
        if meta.file_type().is_symlink() {
            remove_symlink(&path, &meta)?;
        } else {
            ignore_not_found(std::fs::remove_file(&path))?;
        }
    }
    ignore_not_found(std::fs::remove_file(leaving.join(MODEL_REMOVAL_MARKER)))?;
    if let Err(e) = ignore_not_found(std::fs::remove_dir(leaving)) {
        // Restore the marker on a best-effort basis if removing the empty folder itself failed.
        let _ = write_removal_marker(leaving, id);
        return Err(e);
    }
    Ok(())
}

fn unrecognized_leaving_error(leaving: &std::path::Path) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("refusing to remove {}: it was not created by LightCraft", leaving.display()))
}

/// Verify that `.removing-<id>` beside `home` is either absent or owned by LightCraft.
/// Called before touching settings so an unrecognized collision leaves the installed model untouched.
pub(crate) fn ensure_model_removal_slot(home: &std::path::Path) -> std::io::Result<()> {
    let id = home.file_name().and_then(|n| n.to_str()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid model path"))?;
    let leaving = leaving_model_folder(home);
    match inspect_leaving_folder(&leaving, id)? {
        LeavingFolder::Missing | LeavingFolder::Owned => Ok(()),
        LeavingFolder::Unrecognized => Err(unrecognized_leaving_error(&leaving)),
    }
}

/// A removal of the model at `home` began and could not finish ([`remove_model_folder`] finishes it).
pub(crate) fn model_removal_pending(home: &std::path::Path) -> bool {
    let Some(id) = home.file_name().and_then(|n| n.to_str()) else { return false };
    matches!(inspect_leaving_folder(&leaving_model_folder(home), id), Ok(LeavingFolder::Owned))
}

/// Recognized LightCraft-owned `.removing-<id>` folders inside `dir` whose removal did not finish.
pub(crate) fn pending_model_removals(dir: &std::path::Path, valid_id: impl Fn(&str) -> bool) -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(id) = name.strip_prefix(MODEL_REMOVAL_PREFIX) else { continue };
        if !valid_id(id) {
            continue;
        }
        if matches!(inspect_leaving_folder(&path, id), Ok(LeavingFolder::Owned)) {
            out.push((id.to_string(), path));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Remove only a recognized LightCraft-owned `.removing-<id>` folder beside `home`, never touching `home` itself.
/// Returns `NotFound` when no staged folder exists and `AlreadyExists` when an unrecognized entry occupies the slot.
pub(crate) fn remove_pending_model_folder(home: &std::path::Path) -> std::io::Result<()> {
    let id = home.file_name().and_then(|n| n.to_str()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid model path"))?;
    let leaving = leaving_model_folder(home);
    match inspect_leaving_folder(&leaving, id)? {
        LeavingFolder::Missing => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no incomplete removal for that model")),
        LeavingFolder::Owned => remove_owned_leaving_folder(&leaving, id),
        LeavingFolder::Unrecognized => Err(unrecognized_leaving_error(&leaving)),
    }
}

/// Remove the folder of an installed model, and what an earlier try left of it. An ownership marker is recorded inside
/// the folder before it is set aside under `.removing-<id>`, and an unrecognized existing `.removing-<id>` is refused
/// untouched. Windows refuses the rename while a program has any of its files open, and the folder comes back when its
/// weights can't go: the model then stays installed and removing it can be tried again. Of a folder that is a link only
/// the link goes: what it points to can be used elsewhere. A folder at `home` without the model's `manifest` is not a
/// model, and stays.
pub(crate) fn remove_model_folder(home: &std::path::Path, manifest: &str) -> std::io::Result<()> {
    let id = home.file_name().and_then(|n| n.to_str()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid model path"))?;
    let leaving = leaving_model_folder(home);
    match inspect_leaving_folder(&leaving, id)? {
        LeavingFolder::Missing => {}
        LeavingFolder::Owned => remove_owned_leaving_folder(&leaving, id)?,
        LeavingFolder::Unrecognized => return Err(unrecognized_leaving_error(&leaving)),
    }
    if !home.join(manifest).is_file() {
        return Ok(());
    }
    let home_meta = match std::fs::symlink_metadata(home) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if home_meta.file_type().is_symlink() {
        return remove_symlink(home, &home_meta);
    }
    write_removal_marker(home, id)?;
    if let Err(e) = std::fs::rename(home, &leaving) {
        let _ = std::fs::remove_file(home.join(MODEL_REMOVAL_MARKER));
        return Err(e);
    }
    if let Err(e) = ignore_not_found(std::fs::remove_file(leaving.join("model.onnx"))) {
        if std::fs::rename(&leaving, home).is_ok() {
            let _ = std::fs::remove_file(home.join(MODEL_REMOVAL_MARKER));
        }
        return Err(e);
    }
    remove_owned_leaving_folder(&leaving, id)
}
pub(crate) fn f64_req(p: &Value, key: &str, cmd: &str) -> Result<f64> {
    p.get(key).and_then(Value::as_f64).ok_or_else(|| bad(cmd, format!("missing number `{key}`")))
}
/// A non-negative whole number that fits `usize`. Keep integer JSON exact; accept integral
/// floating-point values for compatibility, without truncating or saturating their conversion.
pub(crate) fn index_req(p: &Value, key: &str, cmd: &str) -> Result<usize> {
    let invalid = || bad(cmd, format!("`{key}` must be a non-negative integer"));
    if let Some(i) = p.get(key).and_then(Value::as_u64) {
        return usize::try_from(i).map_err(|_| invalid());
    }
    let i = f64_req(p, key, cmd)?;
    // The exclusive bound is exactly representable, unlike usize::MAX on 64-bit targets.
    let upper_bound = 2.0_f64.powi(usize::BITS as i32);
    if !(i.is_finite() && i >= 0.0 && i.fract() == 0.0 && i < upper_bound) {
        return Err(invalid());
    }
    Ok(i as usize)
}
pub(crate) fn f64_or(p: &Value, key: &str, d: f64) -> f64 {
    p.get(key).and_then(Value::as_f64).unwrap_or(d)
}
pub(crate) fn str_param<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str)
}
pub(crate) fn bool_or(p: &Value, key: &str, d: bool) -> bool {
    p.get(key).and_then(Value::as_bool).unwrap_or(d)
}
pub(crate) fn ok() -> Result<Value> {
    Ok(Value::Null)
}

/// A batch-edit recipe from a command's params: `[{id, value}, …]`, each `id` a develop control a
/// recipe may name ([`check_recipe`]). Empty when absent or null. A malformed item, a control a
/// recipe may not name, or more entries than there are controls is an error, so a typo is refused
/// rather than silently ignored. An id named twice counts once, the last value winning; the list
/// comes back in id order.
pub(crate) fn recipe_param(p: &Value, cmd: &str) -> Result<Vec<(String, f64)>> {
    let Some(v) = p.get("recipe").filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let Some(items) = v.as_array() else {
        return Err(bad(cmd, "`recipe` must be a list of {id, value}"));
    };
    let most = lightcraft_develop::controls::CONTROLS.len();
    if items.len() > most {
        return Err(bad(cmd, format!("a recipe has one entry per control, at most {most} (it has {})", items.len())));
    }
    let mut by_id = std::collections::BTreeMap::new();
    for it in items {
        let id = it.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| bad(cmd, "each recipe item needs an `id`"))?;
        let value = it.get("value").and_then(Value::as_f64).ok_or_else(|| bad(cmd, format!("recipe `{id}` needs a numeric `value`")))?;
        by_id.insert(id.to_string(), value);
    }
    let recipe: Vec<(String, f64)> = by_id.into_iter().collect();
    check_recipe(&recipe).map_err(|e| bad(cmd, e))?;
    Ok(recipe)
}

/// Whether every control of `recipe` is one a batch-edit recipe may name, else why not. The rule is
/// on the control's spec: a plain control of the shared list, writable on any photo's settings
/// (`set` takes it), outside the Geometry section and not white balance.
///
/// - Per-photo instances (`pointColor.0.hueShift`, `redEye.0.pupilSize`) are not in the list; on a
///   photo without that instance a write is dropped.
/// - Geometry controls (`crop.angle`, `geometry.*`) need the photo's own size: the slider refits the
///   crop around a new angle, which a batch write cannot do.
/// - White balance means something else on each kind of file (Kelvin on a raw with matrices,
///   relative to the as-shot white on a rendered photo or a raw without them), so one temperature
///   cannot name the same look for every photo of a batch.
pub(crate) fn check_recipe(recipe: &[(String, f64)]) -> std::result::Result<(), String> {
    use lightcraft_develop::{Section, controls};
    let mut scratch = lightcraft_develop::DevelopSettings::default();
    for (id, value) in recipe {
        let Some(spec) = controls::CONTROLS.iter().find(|c| c.id == id.as_str()) else {
            return Err(format!(
                "unknown recipe control `{id}` (see develop.controls; a control that belongs to one photo, such as pointColor.0.hueShift, is not one)"
            ));
        };
        if spec.section == Section::Geometry {
            return Err(format!("`{id}` is a geometry control: a recipe does not crop, straighten or transform photos"));
        }
        if id.starts_with("wb.") {
            return Err(format!(
                "`{id}` is white balance: a recipe does not set it, because a temperature means something else on a raw than on a rendered photo"
            ));
        }
        if !controls::set(&mut scratch, id, *value) {
            return Err(format!("recipe control `{id}` cannot be set"));
        }
    }
    Ok(())
}
pub(crate) fn point(p: &Value, key: &str) -> Option<lightcraft_geom::Point> {
    let a = p.get(key)?.as_array()?;
    Some(lightcraft_geom::Point::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

/// An optional `[x0, y0, x1, y1]` rectangle. Absent is `Ok(None)`; anything that is not four finite
/// numbers with `x1 > x0` and `y1 > y0` is an error, so a caller is told its rectangle was not used.
fn opt_rect(p: &Value, key: &str) -> std::result::Result<Option<lightcraft_geom::Rect>, String> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let bad = || format!("{key} must be [x0, y0, x1, y1]: four finite numbers with x1 > x0 and y1 > y0");
    let a = v.as_array().filter(|a| a.len() == 4).ok_or_else(bad)?;
    let n: Vec<f64> = a.iter().filter_map(Value::as_f64).filter(|n| n.is_finite()).collect();
    let [x0, y0, x1, y1] = n[..] else { return Err(bad()) };
    if x1 > x0 && y1 > y0 { Ok(Some(lightcraft_geom::Rect::new(x0, y0, x1, y1))) } else { Err(bad()) }
}

/// An optional crop the caller sends as `{rect: [x0, y0, x1, y1], angle: degrees}`: the crop a
/// straighten drag started from, where it was when the drag began. Absent is `Ok(None)`; anything
/// else that is not that, a rect without its angle included, is an error. The angle is required
/// with the rect because nothing downstream can tell whether a drawn crop was the largest of its
/// aspect without the angle it was drawn at.
pub(crate) fn opt_crop(p: &Value, key: &str) -> std::result::Result<Option<lightcraft_geom::CropGeometry>, String> {
    let Some(o) = p.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let bad = || format!("{key} must be {{rect: [x0, y0, x1, y1], angle: degrees}}");
    let angle = o.get("angle").and_then(Value::as_f64).filter(|a| a.is_finite()).ok_or_else(bad)?;
    let rect = opt_rect(o, "rect").map_err(|e| format!("{key}.{e}"))?.ok_or_else(bad)?;
    Ok(Some(lightcraft_geom::CropGeometry { rect, angle }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::index_req;

    #[test]
    fn command_indices_preserve_integer_precision_and_check_usize_bounds() {
        for i in [0, 1, usize::MAX] {
            assert_eq!(index_req(&json!({"index": i}), "index", "test").unwrap(), i);
        }
        #[cfg(target_pointer_width = "64")]
        {
            let i = 9_007_199_254_740_993usize;
            assert_eq!(index_req(&json!({"index": i}), "index", "test").unwrap(), i, "integer JSON must not round through f64");
        }
        let upper_bound = 2.0_f64.powi(usize::BITS as i32);
        assert!(index_req(&json!({"index": upper_bound}), "index", "test").is_err(), "2^usize::BITS must not saturate");
        #[cfg(target_pointer_width = "32")]
        {
            assert!(index_req(&json!({"index": u64::from(u32::MAX) + 1}), "index", "test").is_err());
            assert_eq!(index_req(&json!({"index": f64::from(u32::MAX)}), "index", "test").unwrap(), usize::MAX);
        }
    }
}

#[cfg(test)]
mod feature_name_tests {
    #[test]
    fn perspective_labels_keep_existing_command_ids() {
        for (id, label) in [("geometry.upright", "Perspective Correction"), ("geometry.guides", "Perspective Guides")] {
            assert_eq!(super::find_command(id).expect("existing command").label, label);
        }
    }
}
