//! A persistent library: a directory holding the catalog (op log + snapshot), user presets, the
//! last view state and the preview cache.
//!
//! ```text
//! LightCraft Library/
//!   catalog.snap   catalog.log      (lightcraft-catalog journal)
//!   presets.json   view.json        (user presets + favourites, made and starred preset groups;
//!                                    last source/sort/selection)
//!   prefs.json     (library preferences: XMP sidecars, import defaults, cache size, last export)
//!   thumbs/        (rendered thumbnail cache, safe to delete)
//!   Originals/     (photos imported with "copy into library")
//!   Smart Previews/  Profiles/  Interop/  denoise/   (see [`DATA_FOLDERS`])
//! ```
//!
//! People may keep their own photo folders in the library's folder too (a library made inside a
//! folder of photos): imports, Synchronize Folder and Local walk those like any other folder, and
//! stay out of the library's own [`DATA_FOLDERS`] ([`crate::walk::files_in`]).
//!
//! The files live in [`Store`]s: a directory ([`FsStore`]) natively, or any other implementation
//! via [`Session::open_library_in`] (the browser build keeps them in OPFS or IndexedDB).
//!
//! Every top-level [`Session::execute`] persists the ops it produced before returning: fsynced
//! there, or natively handed to the catalog log's own thread, which writes and syncs them right
//! after (the UI thread never waits for the drive), so a crash or power cut loses at most the
//! batch in flight (what arrived during one sync). A write that thread
//! can't make is held and retried, counts as unsaved ([`Session::unsaved`]) and makes a snapshot
//! due. When that write fails the command returns
//! [`EngineError::NotSaved`] (`photo.editExternal`, whose copies the caller must learn of, answers with
//! them and the error as `notSaved` instead, as does a Trash command reporting erased or lost files): its
//! change stays applied in memory and queued, and every later save
//! retries the queue ([`Session::unsaved`] reports it meanwhile), so nothing is lost once the
//! disk is writable again. The log is compacted into a snapshot when it
//! grows (see [`lightcraft_catalog::SnapshotPolicy`]; written by a worker thread on native, see
//! [`lightcraft_catalog::journal`]) and on [`Session::close_library`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{Catalog, FsStore, Journal, LibraryLock, LoadReport, Op, OpenedFolder, PhotoId, Store};
use lightcraft_develop::Preset;
use serde::{Deserialize, Serialize};

use crate::{EngineError, Interaction, LibrarySource, Result, Selection, Session, UndoEntry};

/// Library directory name inside the user's Pictures folder.
pub const DEFAULT_NAME: &str = "LightCraft Library";

/// Whether `name` is one of a library folder's own files (`catalog.snap`, `catalog.log`, `catalog.lock`,
/// `presets.json`, `view.json`, `prefs.json`), in any letter case.
pub fn is_own_file(name: &str) -> bool {
    [
        lightcraft_catalog::journal::SNAPSHOT,
        lightcraft_catalog::journal::LOG,
        lightcraft_catalog::lock::LOCK,
        "presets.json",
        "view.json",
        "prefs.json",
    ]
    .iter()
    .any(|own| name.eq_ignore_ascii_case(own))
}

/// The folders LightCraft keeps its own files in, directly inside a library's folder: the
/// thumbnail cache, photos copied into the library, smart previews, camera and LUT profiles,
/// Lightroom catalog archives and denoised results. A folder walk (import, Synchronize Folder,
/// Local) never enters them; the rest of the library's folder is walked like any other.
pub const DATA_FOLDERS: &[&str] = &["thumbs", "Originals", "Smart Previews", "Profiles", "Interop", crate::denoise::DIR];

/// The library folder `path` names. A library is a folder; naming one of its own files
/// ([`is_own_file`]) means the folder that holds it. Any other
/// existing file is an error that says so, instead of the OS's "File exists" from creating the
/// folder.
pub fn resolve_dir(path: &Path) -> Result<PathBuf> {
    if !path.is_file() {
        return Ok(path.to_path_buf());
    }
    let own = path.file_name().and_then(|n| n.to_str()).is_some_and(is_own_file);
    if !own {
        return Err(EngineError::Other(format!("{} is a file; a library is a folder", path.display())));
    }
    Ok(match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.to_path_buf(),
        None => PathBuf::from("."),
    })
}

/// Whether `path` names one of a library's settings files (`presets.json`, `view.json`,
/// `prefs.json`), in any letter case. Such a path only names a library when the folder that
/// holds it already is one.
fn is_settings_file(path: &Path) -> bool {
    path.is_file()
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name == "presets.json" || name == "view.json" || name == "prefs.json"
        })
}

/// Whether `dir` already holds a library (its catalog files).
pub fn is_library(dir: &Path) -> bool {
    dir.join(lightcraft_catalog::journal::SNAPSHOT).is_file() || dir.join(lightcraft_catalog::journal::LOG).is_file()
}

/// Whether `path` names one of a library's catalog files (`catalog.snap`, `catalog.log`, `catalog.lock`),
/// in any letter case. Such a path only names a library when the folder that holds it already is one.
fn is_catalog_file(path: &Path) -> bool {
    path.is_file()
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name == lightcraft_catalog::journal::SNAPSHOT || name == lightcraft_catalog::journal::LOG || name == lightcraft_catalog::lock::LOCK
        })
}

/// [`is_library`] that tells "no library there" from "can't tell": `Ok(false)` only when the
/// folder or its catalog files are definitely missing; a lookup that fails otherwise (a folder it
/// may not read, a share that timed out) is the error, so a library that is there but can't be
/// read isn't reported as gone (issue #3239).
pub fn library_state(dir: &Path) -> std::io::Result<bool> {
    for name in [lightcraft_catalog::journal::SNAPSHOT, lightcraft_catalog::journal::LOG] {
        match std::fs::metadata(dir.join(name)) {
            Ok(m) if m.is_file() => return Ok(true),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// The default library location: `$LIGHTCRAFT_LIBRARY` if set, else `LightCraft Library` in the
/// user's Pictures folder ([`pictures_folder`]). A library already in `~/Pictures/LightCraft Library`
/// stays the default, so one made before LightCraft followed a renamed or translated Pictures folder
/// keeps opening (issue #6044). That is checked on disk: a launch asks for it only when nothing
/// else names the library.
pub fn default_dir() -> Option<PathBuf> {
    // A Nightly profile opens its own library: an inherited LIGHTCRAFT_LIBRARY could otherwise point
    // Nightly's catalog at Stable's library (the launch-profile validator refuses that variable too).
    if let Some(root) = crate::config::profile_root() {
        return Some(root.join("Library"));
    }
    if let Some(p) = std::env::var_os("LIGHTCRAFT_LIBRARY").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let home = pictures_home();
    let pictures = pictures_folder_in(home.as_deref(), desktop_pictures())?;
    Some(default_dir_in(home.as_deref(), &pictures))
}

/// The user's Pictures folder: the one the desktop names (`XDG_PICTURES_DIR` in `user-dirs.dirs`
/// on Linux and the BSDs, which a desktop in another language sets to its own name, such as
/// `~/Afbeeldingen`; the Pictures known folder on Windows, which can be moved), else `Pictures` in
/// the home folder (always on macOS, where the Finder only translates the name it shows). `None`
/// only when there is neither.
pub fn pictures_folder() -> Option<PathBuf> {
    pictures_folder_in(pictures_home().as_deref(), desktop_pictures())
}

/// The Pictures folder the desktop names, if it names one.
fn desktop_pictures() -> Option<PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    let named = dirs::picture_dir();
    #[cfg(target_arch = "wasm32")]
    let named = None;
    named
}

/// The home folder the Pictures folder is found in: [`home_folder`], and on Windows `HOME` when
/// `USERPROFILE` isn't set (as the default export folder always allowed). Only an absolute one: a
/// relative one would be taken against the working folder.
fn pictures_home() -> Option<PathBuf> {
    pictures_home_from(cfg!(windows), |name| std::env::var_os(name))
}

fn pictures_home_from(windows: bool, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let fallback = || windows.then(|| var("HOME")).flatten().filter(|h| !h.is_empty()).map(PathBuf::from);
    home_folder_from(windows, &var).or_else(fallback).filter(|h| h.is_absolute())
}

/// [`pictures_folder`] for `home` and the folder the desktop named (`desktop`).
fn pictures_folder_in(home: Option<&Path>, desktop: Option<PathBuf>) -> Option<PathBuf> {
    // a relative answer would be taken against the working folder: `~/Pictures` instead
    desktop.filter(|p| p.is_absolute()).or_else(|| home.map(|h| h.join("Pictures")))
}

/// Where the default library was made before it followed the desktop's Pictures folder.
fn legacy_default_dir(home: &Path) -> PathBuf {
    home.join("Pictures").join(DEFAULT_NAME)
}

/// [`default_dir`] for `home` and its Pictures folder: the library in `~/Pictures` while there is
/// one (or it can't be told whether there is: the old default is kept rather than a new, empty
/// library made beside it), else the one in `pictures`.
fn default_dir_in(home: Option<&Path>, pictures: &Path) -> PathBuf {
    if let Some(legacy) = home.map(legacy_default_dir)
        && library_state(&legacy).unwrap_or(true)
    {
        return legacy;
    }
    pictures.join(DEFAULT_NAME)
}

#[cfg(test)]
mod default_dir_tests {
    use super::{DEFAULT_NAME, default_dir_in, pictures_folder_in, pictures_home_from};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    fn temp_home(label: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("lightcraft-default-dir-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn a_translated_pictures_folder_gets_the_new_library() {
        let home = temp_home("translated");
        let pictures = pictures_folder_in(Some(&home), Some(home.join("Afbeeldingen"))).unwrap();
        assert_eq!(pictures, home.join("Afbeeldingen"));
        let dir = default_dir_in(Some(&home), &pictures);
        assert!(dir.starts_with(home.join("Afbeeldingen")), "{}", dir.display());
        assert!(!dir.starts_with(home.join("Pictures")), "{}", dir.display());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_library_already_in_home_pictures_keeps_opening() {
        let home = temp_home("legacy");
        let legacy = home.join("Pictures").join(DEFAULT_NAME);
        std::fs::create_dir_all(&legacy).unwrap();
        // an empty folder there is not a library: the desktop's Pictures folder gets it
        assert!(default_dir_in(Some(&home), &home.join("Afbeeldingen")).starts_with(home.join("Afbeeldingen")));
        std::fs::write(legacy.join(lightcraft_catalog::journal::SNAPSHOT), b"").unwrap();
        assert_eq!(default_dir_in(Some(&home), &home.join("Afbeeldingen")), legacy);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Windows without `USERPROFILE` still finds a Pictures folder (the default export folder
    /// read `HOME` there before #6044), and the desktop's own folder needs no home at all.
    #[test]
    fn the_pictures_folder_is_found_without_userprofile() {
        let home = if cfg!(windows) { "C:\\Users\\example" } else { "/home/example" };
        let only_home = |name: &str| (name == "HOME").then(|| OsString::from(home));
        let found = pictures_home_from(true, only_home);
        assert_eq!(found.as_deref(), Some(Path::new(home)));
        assert!(pictures_folder_in(found.as_deref(), None).is_some_and(|p| p.starts_with(home)));
        // the other platforms read HOME already; an empty or relative one is no home
        assert_eq!(pictures_home_from(true, |_| Some(OsString::new())), None);
        assert_eq!(pictures_home_from(false, |_| Some(OsString::from("relative"))), None);
        // the desktop's absolute folder is used with no home
        let desktop = Path::new(home).join("Afbeeldingen");
        assert_eq!(pictures_folder_in(None, Some(desktop.clone())), Some(desktop));
        assert_eq!(pictures_folder_in(None, None), None);
    }
}

/// The user's home folder (`%USERPROFILE%` on Windows, `$HOME` elsewhere); `None` when the host has
/// none or it is empty. The one place the home path is read for Local's built-in places, in the
/// engine's rename/move guard and in the sidebar.
pub fn home_folder() -> Option<PathBuf> {
    home_folder_from(cfg!(windows), |name| std::env::var_os(name))
}

fn home_folder_from(windows: bool, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    var(if windows { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod home_tests {
    use super::home_folder_from;
    use std::ffi::OsString;

    #[test]
    fn windows_reads_userprofile_and_the_rest_read_home() {
        let env = |name: &str| match name {
            "HOME" => Some(OsString::from("/home/example")),
            "USERPROFILE" => Some(OsString::from("C:\\Users\\example")),
            _ => None,
        };
        assert_eq!(home_folder_from(true, env).as_deref(), Some(std::path::Path::new("C:\\Users\\example")));
        assert_eq!(home_folder_from(false, env).as_deref(), Some(std::path::Path::new("/home/example")));
        // only the other platform's variable is set: no home, never a guess from it
        assert_eq!(home_folder_from(true, |n| (n == "HOME").then(|| OsString::from("/home/example"))), None);
        assert_eq!(home_folder_from(false, |_| Some(OsString::new())), None);
    }
}

pub struct Library {
    /// The library directory, or a descriptive pseudo-path when the library isn't on disk.
    pub dir: PathBuf,
    /// The library is a real directory: photos can be copied into `Originals/` and thumbnails are
    /// cached in `thumbs/`.
    pub on_disk: bool,
    journal: Journal,
    /// An import in the window waits for the background upgrade ([`Session::upgrade_for_import`]): while one is under way,
    /// no command may wait for it too, or the window would.
    upgrade_polled: bool,
    /// presets.json, view.json, prefs.json.
    files: Box<dyn Store>,
    /// What happened when the catalog was loaded.
    pub report: LoadReport,
    /// Last persistence error (shown by the UI; ops stay pending and are retried).
    pub last_error: Option<String>,
    /// Why the last append of queued ops failed; `None` once a save succeeds. While set, changes
    /// exist only in memory ([`Session::unsaved`]).
    pub unsaved_error: Option<String>,
    /// Why the last write of presets.json failed; `None` once it is written. While set, the preset
    /// changes exist only in memory and count as unsaved ([`Session::unsaved`], issue #2266).
    presets_error: Option<String>,
    /// Why the last write of prefs.json failed; `None` once one lands. While set, what it holds
    /// (such as which photos' GPS is LightCraft's) exists only in memory: retried by
    /// [`Session::persist`], and counted as unsaved ([`Session::unsaved`]).
    pub(crate) prefs_error: Option<String>,
    /// A `locations.json` write that failed: retried like `prefs_error`, reported by
    /// [`Session::unsaved`], and closing the library refuses while it stands.
    locations_error: Option<String>,
    /// Records the catalog log's own thread holds because writing them failed (it retries them),
    /// and why; refreshed by every persist and every frame ([`Session::persist_if_dirty`]). While
    /// set they count as unsaved ([`Session::unsaved`]), so quitting asks first.
    log_held: Option<(usize, String)>,
    /// When the frame loop may retry a failed append ([`Session::persist_if_dirty`] backs off).
    retry_at: Option<web_time::Instant>,
    /// When a failed format-upgrade snapshot may be tried again: until then [`Session::persist`] keeps the ops
    /// queued instead of cloning and writing the whole catalog on every command.
    pub(crate) snapshot_retry_at: Option<web_time::Instant>,
    /// What forgetting untouched Local records did when the library opened.
    pub forgot_local: Option<lightcraft_catalog::ForgetPlan>,
    /// What presets.json holds (see [`PresetsSaved`]).
    presets_saved: PresetsSaved,
    /// The preset list's generation and the imported profiles once the library was open. While both are still that, a
    /// list not saved yet holds only what opening resolved ([`crate::profile_refs::refresh`]), and the next open resolves
    /// it again (with other profiles it may resolve otherwise).
    presets_opened: (u64, Vec<crate::cmd::lut_profiles::LutProfile>),
    /// Writing what only opening resolved failed: not tried again until the presets change, as each try serializes the
    /// whole list (a library on a read-only drive would do that at every command).
    presets_opened_unwritable: bool,
    /// The profiles an import gave another file, and maybe another name, as they were saved before. prefs.json keeps that
    /// name and digest until the presets that followed them are saved: with the new ones there, the presets still on disk
    /// could find their profile by neither.
    profiles_followed: Vec<crate::cmd::lut_profiles::LutProfile>,
    /// Whether prefs.json still has to get what it kept back for [`Self::profiles_followed`].
    profiles_due: bool,
    view_written: Vec<u8>,
    /// Settings files that were unreadable or damaged when the library opened (`library.info` →
    /// `settingsWarnings`), what opening or a snapshot upgraded, a lock that couldn't be taken, and
    /// a saved map source that can't be used; shown by the UI once, see
    /// [`Session::take_library_notices`].
    pub settings_warnings: Vec<LibraryWarning>,
    warnings_reported: usize,
    /// A failed stop in a previous library whose warning has yet to be reported.
    carried_prep_stop_warning: Option<LibraryWarning>,
    /// Settings files that couldn't be read or set aside: never overwritten this session.
    blocked: Vec<&'static str>,
    /// The folder the library was opened from (`None`: its stores were given, not opened here). The
    /// stores hold their own copy; this one is for what is not a store, so far the thumbnail cache
    /// (issue #3240) and the record of exports.
    pub(crate) folder: Option<OpenedFolder>,
    /// Keeps other openers out while the library is open or Trash work still holds a copy.
    /// The library drops its own copy after the journal's background snapshot has landed.
    pub(crate) lock: Option<Arc<LibraryLock>>,
}

/// Where a library's files live (see [`Session::open_library_in`]).
pub struct LibraryStores {
    /// Shown as the library's location (`library.info`).
    pub dir: PathBuf,
    /// The catalog journal (`catalog.snap`, `catalog.log`).
    pub catalog: Box<dyn Store>,
    /// presets.json, view.json, prefs.json.
    pub files: Box<dyn Store>,
    /// `dir` is a real directory (enables `Originals/` copies and the `thumbs/` disk cache). The cache
    /// is bound to the folder `dir` named when the library opened, which only [`Session::open_library`]
    /// records: the stores of [`Session::open_library_in`] (browser storage, memory) have no folder.
    pub on_disk: bool,
}

/// What the thumbnail cache asks before it changes its folder: `false` while the library's path leads
/// to another folder than the one it was opened from (issue #3240). `None`: there is no folder to ask.
fn disk_gate(folder: Option<&OpenedFolder>) -> Option<lightcraft_preview::WriteGate> {
    let folder = folder?.clone();
    Some(std::sync::Arc::new(move || folder.check().is_ok()))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PresetsFile {
    user: Vec<Preset>,
    favorites: Vec<String>,
    /// Groups the user made by name, which stay while empty. Left out when there are none, so a
    /// library that uses none keeps the file it had.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
    /// Groups starred by name, listed first. Left out when there are none, as `groups` is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    favorite_groups: Vec<String>,
    /// Favourite profiles, and the recently applied ones (newest first).
    profile_favorites: Vec<String>,
    profile_recent: Vec<String>,
}

/// The state presets.json was last written (or read) from. Saving checks the preset list's
/// generation and the small profile lists before serializing anything: with a 10 000-preset
/// collection presets.json is ~40 MB, and serializing it after every command made each slider
/// tick take seconds.
#[derive(Default)]
struct PresetsSaved {
    generation: u64,
    profile_favorites: Vec<String>,
    profile_recent: Vec<String>,
    /// Hash of the bytes written: a list borrowed mutably but left as it was isn't rewritten.
    hash: u64,
}

impl PresetsSaved {
    fn state_of(s: &Session) -> PresetsSaved {
        PresetsSaved {
            generation: s.presets.generation(),
            profile_favorites: s.profile_favorites.clone(),
            profile_recent: s.profile_recent.clone(),
            hash: 0,
        }
    }

    /// `s` changed its presets or profile lists since this state.
    fn differs(&self, s: &Session) -> bool {
        self.generation != s.presets.generation() || self.profile_lists_differ(s)
    }

    /// `s` changed its favorite or recent profiles since this state.
    fn profile_lists_differ(&self, s: &Session) -> bool {
        self.profile_favorites != s.profile_favorites || self.profile_recent != s.profile_recent
    }
}

fn bytes_hash(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

#[cfg(test)]
thread_local! {
    static PRESETS_SERIALIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread serialized the preset list (tests).
#[cfg(test)]
pub(crate) fn presets_serialized() -> usize {
    PRESETS_SERIALIZED.with(|c| c.get())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ViewFile {
    source: LibrarySource,
    browse: Option<crate::Browse>,
    /// The folder a `libraryFolder` source shows.
    library_folder: Option<String>,
    // No filter: a library opens unfiltered. A date, keyword or person left over from the last session
    // would silently hide photos, with only a small badge to say so.
    sort: lightcraft_catalog::Sort,
    /// `None` in a view saved before Recently Deleted had its own.
    deleted_sort: Option<lightcraft_catalog::Sort>,
    selection: Selection,
}

impl Library {
    /// presets.json holds the presets as they are, also those that followed a profile: its new name and digest are due in
    /// prefs.json.
    fn presets_on_disk(&mut self) {
        self.profiles_due |= !self.profiles_followed.is_empty();
        self.profiles_followed.clear();
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }
    #[cfg(test)]
    pub(crate) fn journal_mut(&mut self) -> &mut Journal {
        &mut self.journal
    }
    pub fn thumbs_dir(&self) -> PathBuf {
        self.dir.join("thumbs")
    }
    pub fn originals_dir(&self) -> PathBuf {
        self.dir.join("Originals")
    }
}

/// Optional preparation settings, read leniently (see [`PrefsFile`]).
fn lenient_prep<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> std::result::Result<Option<T>, D::Error> {
    use serde::Deserialize;
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// [`PrefsFile`]'s `preparedPreviews`, read leniently: a value that isn't a list of markers (one a
/// different build wrote, a hand edit) is an empty list, and the rest of the file is kept.
fn lenient_prepared<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<crate::prep::Prepared>, D::Error> {
    use serde::Deserialize;
    let value = serde_json::Value::deserialize(d)?;
    let mut list: Vec<crate::prep::Prepared> = serde_json::from_value(value).unwrap_or_default();
    list.truncate(crate::prep::MAX_PREPARED);
    Ok(list)
}

/// [`PrefsFile`]'s `mapSource`, or `None` (OpenStreetMap) when it isn't a tile source, with a log line.
fn lenient_tile_source<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<crate::map::TileSource>, D::Error> {
    use serde::Deserialize;
    let value = Option::<serde_json::Value>::deserialize(d)?;
    Ok(value.and_then(|value| match serde_json::from_value::<crate::map::TileSource>(value) {
        Ok(source) => Some(source),
        Err(e) => {
            log::warn!("prefs.json mapSource: {e}; using OpenStreetMap");
            None
        }
    }))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PrefsFile {
    xmp: crate::sidecar::XmpPrefs,
    /// Parameters of the last export (for Export with Previous).
    #[serde(alias = "last_export")]
    last_export: Option<serde_json::Value>,
    /// Options of the last Photo Merge, per command.
    last_merge: std::collections::BTreeMap<String, serde_json::Value>,
    /// The user's export presets.
    export_presets: Vec<crate::export::ExportPreset>,
    /// Print templates.
    print_templates: Vec<crate::print::template::PrintTemplate>,
    /// Print Template Browser folders, empty ones included.
    print_template_folders: Vec<String>,
    /// Metadata presets.
    metadata_presets: Vec<crate::cmd::metadata::MetadataPreset>,
    /// Filter presets.
    filter_presets: Vec<crate::cmd::filters::FilterPreset>,
    /// Point-curve presets.
    curve_presets: Vec<crate::cmd::curves::CurvePreset>,
    /// Mask effect presets.
    mask_effects: Vec<crate::cmd::mask_effects::MaskEffect>,
    /// The effect new masks of each kind start with.
    mask_tool_effects: std::collections::BTreeMap<String, String>,
    /// Colour-label name sets.
    label_sets: Vec<crate::cmd::manage::LabelSet>,
    /// Imported LUT profiles.
    lut_profiles: Vec<crate::cmd::lut_profiles::LutProfile>,
    /// Imported camera profiles (`.dcp`).
    dcp_profiles: Vec<crate::cmd::dcp_profiles::DcpEntry>,
    /// Keyword sets, the one in use, recent keywords.
    keyword_sets: Vec<crate::cmd::keywords::KeywordSet>,
    keyword_set: Option<String>,
    recent_keywords: Vec<String>,
    /// Develop defaults for imported photos.
    import: crate::import::ImportDefaults,
    /// Thumbnail disk cache budget (MB, 0 = default).
    cache_mb: u32,
    /// This library's own background preparation settings (`None`: the app-wide ones). Read
    /// leniently: a value a newer build wrote that this one doesn't know is `None`, and the rest of
    /// the file is kept.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient_prep")]
    prep: Option<crate::prep::PrepSettings>,
    /// Whether automatic preview work should resume, including after reopening this library.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    prep_unfinished: bool,
    /// The views the background preparation finished on, and the size of their previews (see
    /// `PrepState::prepared`). Read leniently, like `prep`.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "lenient_prepared")]
    prepared_previews: Vec<crate::prep::Prepared>,
    /// Runs of photo ids whose cached views need more than the standard allowance.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient_prep")]
    retained_preview_edges: Option<crate::prep::ViewEdges>,
    /// Automatic was selected while an older build could still write the retained views.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient_prep")]
    verify_preview_edges: Option<bool>,
    /// Folder for smart previews (default: `Smart Previews` in the library).
    smart_previews_dir: Option<String>,
    /// Days after which untouched Local records of unbrowsed folders are forgotten (missing =
    /// the default, 0 = never).
    forget_local_days: Option<u32>,
    /// Slideshow playback settings.
    slideshow: crate::slideshow::PlaybackSettings,
    /// Slideshow slide layout (margins, options, backdrop).
    slide_layout: crate::slide::SlideSettings,
    /// Slideshow overlays.
    slide_overlays: crate::slide_overlay::OverlaySettings,
    /// Slideshow intro and ending screens.
    slide_titles: crate::slide_title::TitleSettings,
    /// A view holds the photos it shows until it is refreshed (`library.holdView`).
    hold_view: bool,
    /// Saved map locations of older builds (`{id, name, lat, lon, radius, isPrivate}`): read once
    /// into `locations.json`, and written back here only until that file is confirmed. Read
    /// leniently (one bad entry costs only itself).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    saved_locations: Vec<serde_json::Value>,
    /// The map's tile source (missing = OpenStreetMap; re-checked when read). A damaged one is
    /// dropped on its own, never taking the other preferences with it.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient_tile_source")]
    map_source: Option<crate::map::TileSource>,
    /// Photos whose position was set or cleared in LightCraft ([`Session::gps_edited`]), so a
    /// position cleared before the library closed still leaves the sidecar when it is written after
    /// a reopen (with automatic XMP writing off, that can be much later). Read leniently: an entry
    /// that isn't a photo id is skipped, never taking the other preferences with it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gps_owned: Vec<serde_json::Value>,
    /// Photos whose capture time was edited in LightCraft ([`Session::captured_edited`]), as
    /// `gps_owned` is for the position. Read leniently, too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    captured_owned: Vec<serde_json::Value>,
}

/// The groups `presets.json` names: those the user made, which stay while empty, and the starred
/// ones. A function of its own to keep `open_stores` within the complexity limit.
fn restore_preset_groups(presets: &mut crate::presets::PresetList, groups: Vec<String>, favorite_groups: Vec<String>) {
    // the file may have been edited by hand: the same limits as `preset.createGroup`
    for g in groups {
        let g = g.trim();
        if !g.is_empty() && g.chars().count() <= crate::presets::MAX_GROUP_NAME {
            presets.add_created_group(g.to_string());
        }
    }
    // as stored: the star of a group with spaces around its name stays on it
    for g in favorite_groups {
        presets.set_favorite_group(&g, true);
    }
    presets.prune_favorite_groups();
}

fn presets_json(s: &Session) -> String {
    #[cfg(test)]
    PRESETS_SERIALIZED.with(|c| c.set(c.get() + 1));
    let presets = &s.presets;
    let f = PresetsFile {
        user: presets.iter().filter(|p| !p.builtin).cloned().collect(),
        favorites: presets.iter().filter(|p| p.builtin && p.favorite).map(|p| p.id.clone()).collect(),
        groups: presets.created_groups().iter().cloned().collect(),
        favorite_groups: presets.favorite_groups().iter().cloned().collect(),
        profile_favorites: s.profile_favorites.clone(),
        profile_recent: s.profile_recent.clone(),
    };
    serde_json::to_string_pretty(&f).unwrap_or_default()
}

/// Write a format upgrade with the changes that cannot be appended to the old journal.
fn snapshot_for_upgrade(
    journal: &mut Journal,
    catalog: &mut Catalog,
    unlogged: u64,
    interaction: Option<&Interaction>,
) -> lightcraft_catalog::Result<()> {
    let Some(interaction) = interaction.filter(|i| catalog.photo(i.photo).is_some()) else {
        return journal.snapshot_with_unlogged_mut(catalog, unlogged);
    };
    // The upgrade must save queued changes even during a drag. Use the committed settings
    // on disk and keep the live catalog's preview in memory.
    let (settings, edited) =
        interaction.superseded.as_ref().map_or((&interaction.original, &interaction.original_edited), |(settings, edited)| (settings, edited));
    journal.snapshot_with_unlogged_adjusted(catalog, unlogged, |committed| {
        committed.apply(Op::SetDevelop {
            id: interaction.photo,
            settings: settings.clone(),
            label: interaction.label.clone(),
            edited: edited.clone(),
        })?;
        Ok(())
    })
}

/// Update a historical copy relationship while keeping its name, unless it was the promoted copy.
fn repoint_copy_history(op: &mut Op, promoted_owner: &impl Fn(PhotoId) -> Option<PhotoId>) {
    let (id, copy_of, copy_name) = match op {
        Op::Batch { ops } => {
            for op in ops {
                repoint_copy_history(op, promoted_owner);
            }
            return;
        }
        Op::AddPhoto { photo } => (photo.id, &mut photo.copy_of, &mut photo.copy_name),
        Op::SetCopy { id, copy_of, copy_name } => (*id, copy_of, copy_name),
        _ => return,
    };
    if let Some(owner) = copy_of.and_then(promoted_owner) {
        *copy_of = (id != owner).then_some(owner);
        if copy_of.is_none() {
            *copy_name = None;
        }
    }
}

/// Why a change waits, or a command is refused, during an upgrade an import in the window waits for.
const UPGRADING: &str = "the library is being updated to the current format";

/// Whether an upgrade that an import in the window waits for is still under way (one that is done is finished here). Never
/// waits. Always `false` without a window: a command waits for the upgrade there.
fn polled_upgrade_under_way(lib: &mut Library) -> bool {
    if !lib.upgrade_polled {
        return false;
    }
    poll_compaction(lib);
    lib.journal.upgrade_running()
}

/// A command that would wait for that upgrade is refused.
fn refused_while_upgrading() -> EngineError {
    EngineError::Other(format!("{UPGRADING}; try again in a moment"))
}

/// Finish a background compaction that is done (cheap otherwise). A failed one lost nothing (the
/// log is kept whole) and is retried later; it is reported like other persistence errors.
fn poll_compaction(lib: &mut Library) {
    let polled = lib.journal.poll();
    note_upgrade_kept(lib);
    if let Err(e) = polled {
        log::error!("library: compaction: {e}");
        lib.last_error = Some(format!("compaction: {e}"));
    }
    // (never waits: the log's thread publishes what it holds)
    lib.log_held = lib.journal.unwritten();
}

/// A snapshot that upgraded a library left in an older format at open kept the files it was:
/// tell so once, like the open does ([`kept_note`]). Cheap when nothing was kept.
fn note_upgrade_kept(lib: &mut Library) {
    let kept = lib.journal.take_kept();
    if let Some(note) = kept_note(&kept, None) {
        lib.settings_warnings.push(LibraryWarning { kind: LibraryWarningKind::Upgraded, text: note });
        lib.report.kept.extend(kept);
    }
}

/// Backoff for failed library writes retried by the frame loop.
pub(crate) const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);

/// `a` and `b` name the same directory.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The lock for the library at `dir`. One taken in another folder than `folder` (the stores' record,
/// which holds no note yet, so only the numbers are compared) means the path changed since the
/// stores recorded it, and nothing of this open is consistent: refused.
pub(crate) fn lock_in(dir: &Path, folder: &OpenedFolder) -> Result<LibraryLock> {
    let lock = LibraryLock::acquire(dir, &program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?;
    if lock.folder().is_some_and(|f| !folder.same_folder(f)) {
        return Err(EngineError::Other(format!("{} changed while the library was being opened; open it again", dir.display())));
    }
    Ok(lock)
}

/// This program, for the lock owner note ("LightCraft", "lightcraft-cli").
fn program_name() -> String {
    let exe = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()));
    match exe.as_deref() {
        Some("lightcraft") | None => "LightCraft".into(),
        Some(other) => other.to_string(),
    }
}

/// Problems reading the settings files (`presets.json`, `prefs.json`, `view.json`) when the library
/// opened (issue #103). A missing file is not a problem (defaults). A file that doesn't parse is
/// kept as `<name>.corrupt-<unix time>` before the defaults are used (so the next save can't
/// lose it); a file that can't be read at all (locked by another program, I/O error) is never
/// written this session, so its content survives until the library is opened again.
#[derive(Default)]
struct SettingsLoad {
    warnings: Vec<String>,
    /// Files not to overwrite this session.
    blocked: Vec<&'static str>,
}

/// What a library warning is about, so a front end can head it (issue #5658).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryWarningKind {
    /// Opening (or a later snapshot) upgraded the library; the files it was are kept.
    Upgraded,
    /// The `catalog.lock` couldn't be taken.
    Unlocked,
    /// A settings file was damaged, unreadable, or partly unusable.
    Settings,
    /// The saved map source can't be used (an Esri layer without an ArcGIS key): the map shows OpenStreetMap.
    MapSource,
    /// XMP writes in the library being left could not finish.
    Sidecars,
    /// A preferences write failed for a change that still took effect in this session.
    SettingsNotSaved,
}

/// A warning about the open library: what it is about, and the text to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryWarning {
    pub kind: LibraryWarningKind,
    pub text: String,
}

/// What to tell the person when opening the library upgraded it: the files it was are kept
/// beside it (as large as it was), and are theirs to delete.
fn kept_note(kept: &[String], damaged: Option<&String>) -> Option<String> {
    if kept.is_empty() && damaged.is_none() {
        return None;
    }
    // (a library whose log was damaged: that log is the other half of what it was)
    let kept: Vec<&str> = kept.iter().chain(damaged).map(String::as_str).collect();
    Some(format!(
        "Earlier versions of LightCraft cannot open this upgraded library. The previous catalog is kept as {}. You can delete these copies when you no longer need the older version. Before going back, set aside prefs.json with the newer catalog to protect saved filters. See docs/catalog-persistence.md, \"Going back to an older version\".",
        kept.join(" and ")
    ))
}

impl SettingsLoad {
    /// Keep a copy of `name` as `<name>.corrupt-<unix time>` before it is written again without
    /// some of its content (`why`), with a warning; when the copy can't be made the file isn't
    /// overwritten this session. (From PR #906.)
    fn set_aside(&mut self, store: &mut dyn Store, name: &'static str, why: &str) {
        let bytes = match store.read(name) {
            Ok(Some(b)) => b,
            // gone since it was read: nothing left to lose
            Ok(None) => return,
            // no copy can be made, so the file must not be written with less in it
            Err(e) => {
                log::error!("library: {name}: {why}, and it couldn't be read again: {e}");
                self.blocked.push(name);
                self.warnings.push(format!("{name}: {why}, and it couldn't be set aside ({e}). LightCraft won't overwrite the file."));
                return;
            }
        };
        let secs = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let keep = format!("{name}.corrupt-{secs}");
        log::error!("library: {name}: {why}");
        match store.write_atomic(&keep, &bytes) {
            Ok(()) => self.warnings.push(format!("{name}: {why}. The file was kept as {keep}.")),
            Err(w) => {
                self.blocked.push(name);
                self.warnings.push(format!("{name}: {why}, and it couldn't be set aside ({w}). LightCraft won't overwrite the file."));
            }
        }
    }

    fn read<T: serde::de::DeserializeOwned>(&mut self, store: &mut dyn Store, name: &'static str) -> Option<T> {
        let bytes = match store.read(name) {
            Ok(b) => b?,
            Err(e) => {
                log::error!("library: {name}: {e}");
                self.blocked.push(name);
                self.warnings.push(format!(
                    "{name} couldn't be read ({e}). LightCraft uses the defaults for now and won't overwrite the file; reopen the library to try again."
                ));
                return None;
            }
        };
        let err = match serde_json::from_slice(&bytes) {
            Ok(v) => return Some(v),
            Err(e) => e,
        };
        let secs = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let keep = format!("{name}.corrupt-{secs}");
        log::error!("library: {name} is damaged: {err}");
        match store.write_atomic(&keep, &bytes) {
            Ok(()) => self.warnings.push(format!("{name} is damaged ({err}). It was kept as {keep}, and the defaults are used.")),
            Err(w) => {
                self.blocked.push(name);
                self.warnings.push(format!(
                    "{name} is damaged ({err}) and couldn't be set aside ({w}). LightCraft uses the defaults and won't overwrite the file."
                ));
            }
        }
        None
    }
}

impl Session {
    /// The library's saved locations: `locations.json` (hostile input, checked entry by entry; a
    /// damaged file or bad entries are set aside as `locations.json.corrupt-<time>` with a warning).
    /// A library of an older build keeps them in `prefs.json` (`legacy`): when `locations.json`
    /// doesn't exist they are written there first, read back to confirm, and only then left out of
    /// `prefs.json` (by its next save). Until confirmed they stay in `prefs.json`.
    fn load_locations(&mut self, files: &mut dyn Store, settings: &mut SettingsLoad, legacy: Vec<serde_json::Value>) {
        self.read_locations(files, settings, legacy);
        // said on every open: the mark stays until the person keeps the list (not for a file that
        // couldn't be read: its read error says so, and Keep This List can't save until it is read)
        if self.map.locations.is_incomplete() && !settings.blocked.contains(&crate::locations::FILE) {
            settings.warnings.push(format!(
                "some saved locations couldn't be read from {} earlier, so exports leave out the location of every photo that has one; check the saved locations on the Map view, then choose Keep This List there",
                crate::locations::FILE
            ));
        }
    }

    fn read_locations(&mut self, files: &mut dyn Store, settings: &mut SettingsLoad, legacy: Vec<serde_json::Value>) {
        use crate::locations::{FILE, LocationsFile, SavedLocations};
        let revision = self.map.locations.revision();
        let exists = matches!(files.read(FILE), Ok(Some(_)) | Err(_));
        self.legacy_locations = Vec::new();
        self.legacy_in_locations = false;
        // (the list loaded keeps it: SavedLocations::is_incomplete)
        let mut damaged = false;
        if exists {
            let read = settings.read::<LocationsFile>(files, FILE);
            damaged = read.is_none();
            // damaged (it was set aside, so not blocked) while prefs.json still holds an older copy:
            // that copy is all there is, taken over below as when there is no file. A file written
            // later with only new locations must not be taken for one that holds them.
            let damaged_with_legacy = read.is_none() && !legacy.is_empty() && !settings.blocked.contains(&FILE);
            if !damaged_with_legacy {
                self.load_locations_file(files, settings, read, legacy, revision);
                return;
            }
        }
        if legacy.is_empty() {
            self.map.locations.replace(SavedLocations::default());
            return;
        }
        // an older build's: take them over (`isPrivate` → `private`, new numeric ids)
        let entries: Vec<serde_json::Value> = legacy
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut e = v.clone();
                if let Some(o) = e.as_object_mut() {
                    o.insert("id".into(), serde_json::json!(i as u64 + 1));
                    if let Some(p) = o.remove("isPrivate") {
                        o.insert("private".into(), p);
                    }
                }
                e
            })
            .collect();
        // a damaged locations.json (kept as a copy) may have held what these are missing
        let file = LocationsFile { version: 1, locations: entries, incomplete: damaged, ..LocationsFile::default() };
        let (locations, dropped) = SavedLocations::load(file, revision);
        if dropped > 0 {
            settings.warnings.push(format!("{dropped} saved location(s) in prefs.json aren't valid and were left out of {FILE}"));
        }
        let bytes = locations.to_file();
        let confirmed = files.write_atomic(FILE, &bytes).is_ok()
            && matches!(files.read(FILE), Ok(Some(back)) if serde_json::from_slice::<LocationsFile>(&back).is_ok_and(|f| f.locations.len() == locations.len()));
        if !confirmed {
            log::error!("library: the saved locations couldn't be moved to {FILE}; they stay in prefs.json");
            self.legacy_locations = legacy;
            // they are in the active list: its next write confirms them
            self.legacy_in_locations = true;
        }
        self.map.locations.replace(locations);
    }

    /// Whether the saved locations can be saved: not when `locations.json` couldn't be read at open
    /// (it is never overwritten then). Location commands check it before changing anything, so no
    /// edit lives only in memory.
    pub fn locations_writable(&self) -> Result<()> {
        if self.library.as_ref().is_some_and(|l| l.blocked.contains(&crate::locations::FILE)) {
            return Err(EngineError::Other(format!(
                "{0} couldn't be read when the library opened, so it isn't overwritten; reopen the library to change saved locations",
                crate::locations::FILE
            )));
        }
        Ok(())
    }

    /// `locations.json` as read (`None`: damaged or unreadable, so the older `prefs.json` copy stays).
    fn load_locations_file(
        &mut self,
        files: &mut dyn Store,
        settings: &mut SettingsLoad,
        read: Option<crate::locations::LocationsFile>,
        legacy: Vec<serde_json::Value>,
        revision: u64,
    ) {
        use crate::locations::{FILE, SavedLocations};
        // a damaged (or unreadable) locations.json confirms nothing: an older prefs.json copy stays
        if read.is_none() {
            self.legacy_locations = legacy;
        }
        // a damaged file was kept as a copy: what it held may have been private locations, so the
        // file written in its place is marked incomplete
        let damaged = read.is_none();
        let mut file = read.unwrap_or_default();
        file.incomplete |= damaged;
        let (locations, dropped) = SavedLocations::load(file, revision);
        if dropped > 0 {
            settings.set_aside(
                files,
                FILE,
                &format!("{dropped} saved location(s) or folder(s) in it aren't valid and were left out or moved to the top level"),
            );
        }
        // the copy is safe: write the good ones back (marked incomplete when location records were
        // lost or the file was damaged, so exports stay protected after the next open, which no
        // longer sees the dropped entries; a folder left out or moved doesn't mark it)
        if (dropped > 0 || damaged)
            && !settings.blocked.contains(&FILE)
            && let Err(e) = files.write_atomic(FILE, &locations.to_file())
        {
            log::error!("library: {FILE}: {e}");
        }
        self.map.locations.replace(locations);
    }

    /// Save the saved locations (`locations.json`, atomically; no-op for in-memory sessions).
    /// Once it is written with the older `prefs.json` copy's entries in it, that copy is no longer
    /// kept; when they aren't in it (`locations.json` was damaged), the copy stays.
    pub fn save_locations(&mut self) -> Result<()> {
        let v = self.map.locations.to_file();
        self.locations_writable()?;
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        // a failed write stays pending (retried by persist, counted as unsaved) until one lands
        let written = lib.files.write_atomic(crate::locations::FILE, &v).map_err(|e| format!("saved locations: {e}"));
        lib.locations_error = written.as_ref().err().cloned();
        written.map_err(EngineError::Other)?;
        if self.legacy_in_locations && !self.legacy_locations.is_empty() {
            self.legacy_locations.clear();
            self.legacy_in_locations = false;
            if let Err(e) = self.save_prefs() {
                log::warn!("prefs.json: {e}");
            }
        }
        Ok(())
    }

    /// Take over what the thumbnail cache wrote under its name of before (`.jpg` files, which
    /// photo galleries took for the person's photos: issues #610, #1066), once for a cache
    /// folder that was not made or tidied by this build yet. On a thread of its own, with a row
    /// in the activity stack that can stop it: a large cache is some 100 000 files to rename.
    fn tidy_thumbnail_cache(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::{AtomicBool, Ordering};
            let cache = self.media.rendered.clone();
            if !cache.disk().is_some_and(|d| d.needs_tidying()) {
                return;
            }
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let task = self.activity.start("cache", "Tidying the thumbnail cache", crate::activity::Cancel::Flag(stop.clone()));
            let spawned = std::thread::Builder::new().name("lc-thumbs-tidy".into()).spawn(move || {
                // the row stays while this runs (it is dropped with the closure, however that ends)
                let _row = task;
                if let Some(disk) = cache.disk() {
                    // (also given up when the library is closed or another is opened: the cache
                    // is retired then, and it is gone on with when this library opens again)
                    let stopped = || stop.load(Ordering::Relaxed) || cache.generation() == u64::MAX;
                    let taken = disk.take_over_old(&stopped, &|done, of| _row.progress(done as u64, of as u64));
                    log::info!("thumbnail cache: {taken} thumbnails taken over under their new name in {}", disk.dir().display());
                }
            });
            // (not started: the thumbnails are still found one by one, and it is tried at the next open)
            if let Err(e) = spawned {
                log::warn!("thumbnail cache: could not be tidied: {e}");
            }
        }
    }

    /// Check, without closing the library open now, that [`Session::open_library`] can be expected
    /// to open `dir`: not a Lightroom catalog, not some other file, a readable folder (or one not
    /// made yet), not locked by another program. Returns the library folder ([`resolve_dir`]).
    /// Nothing is created; a library folder that exists gets its lock taken and released again.
    /// Opening can still fail afterwards (a damaged catalog, a disk going away).
    pub fn check_library(&self, dir: impl AsRef<Path>) -> Result<PathBuf> {
        let input = dir.as_ref().to_path_buf();
        if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(&input) {
            return Err(EngineError::LightroomCatalog { path: input.clone(), catalog: place.catalog });
        }
        let dir = resolve_dir(&input)?;
        if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(&dir) {
            return Err(EngineError::LightroomCatalog { path: dir.clone(), catalog: place.catalog });
        }
        if is_settings_file(&input) && !is_library(&dir) {
            return Err(EngineError::Other(format!("{} is not a LightCraft library", dir.display())));
        }
        if is_catalog_file(&input) && !is_library(&dir) {
            return Err(EngineError::Other(format!("{} is not a LightCraft library", dir.display())));
        }
        if !dir.exists() {
            return Ok(dir);
        }
        if !dir.is_dir() {
            return Err(EngineError::Other(format!("{} is not a folder", dir.display())));
        }
        std::fs::read_dir(&dir).map_err(|e| EngineError::Other(format!("can't open library {}: {e}", dir.display())))?;
        // the library open in this session keeps its lock when reopened, if it was taken in the folder
        // at the path now (as in `open_library`); any other must be free
        let here = OpenedFolder::at(&dir).ok();
        let current = self.library.as_ref().is_some_and(|l| {
            l.on_disk
                && same_dir(&l.dir, &dir)
                && l.lock.as_ref().is_some_and(|k| k.folder().is_none_or(|f| here.as_ref().is_none_or(|h| f.same_folder(h))))
        });
        if !current && is_library(&dir) {
            drop(LibraryLock::acquire(&dir, &program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?);
        }
        Ok(dir)
    }

    /// Open (or create) the library at `dir` into this session, replacing its catalog. With
    /// `seed_demo`, a newly created library starts with the procedural demo photos.
    ///
    /// The library is locked for this session ([`lightcraft_catalog::lock`]): if another process
    /// has it open, this fails with [`EngineError::LibraryInUse`] and nothing is read or changed.
    /// Reopening the library this session already has open keeps its lock.
    ///
    /// A Lightroom Classic catalog folder, one of its `.lrdata` / `.lrcat-data` folders or an
    /// `.lrcat` file is refused with [`EngineError::LightroomCatalog`] before anything is
    /// created ([`crate::lightroom_folder`]); a LightCraft library always opens, whatever else
    /// its folder holds.
    pub fn open_library(&mut self, dir: impl AsRef<Path>, seed_demo: bool) -> Result<&LoadReport> {
        self.open_library_at(dir.as_ref(), seed_demo, false)
    }

    fn open_library_at(&mut self, dir: &Path, seed_demo: bool, save_view: bool) -> Result<&LoadReport> {
        #[cfg(not(target_arch = "wasm32"))]
        let whites = self.smart_whites.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let gate = whites.try_publication()?;
        if save_view {
            self.closing_snapshot()?;
        }
        let input = dir.to_path_buf();
        if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(&input) {
            return Err(EngineError::LightroomCatalog { path: input.clone(), catalog: place.catalog });
        }
        let dir = resolve_dir(&input)?;
        if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(&dir) {
            return Err(EngineError::LightroomCatalog { path: dir.clone(), catalog: place.catalog });
        }
        if is_settings_file(&input) && !is_library(&dir) {
            return Err(EngineError::Other(format!("{} is not a LightCraft library", dir.display())));
        }
        if is_catalog_file(&input) && !is_library(&dir) {
            return Err(EngineError::Other(format!("{} is not a LightCraft library", dir.display())));
        }
        let dir = resolve_dir(&dir)?;
        let catalog = FsStore::open(&dir).map_err(|e| EngineError::Other(format!("can't open library {}: {e}", dir.display())))?;
        // the folder `dir` names now: both stores write only while it still does (issue #3240)
        let folder = catalog.folder().clone();
        let stores =
            LibraryStores { catalog: Box::new(catalog), files: Box::new(FsStore::in_folder(folder.clone())), on_disk: true, dir: dir.clone() };
        // the library open in this session (same directory, same folder): hand its lock over. A lock
        // on another folder than the path leads to now protects nothing here: take this one's own.
        // (A lock that couldn't look at its folder is handed over as before.)
        let reused = self
            .library
            .as_mut()
            .filter(|l| same_dir(&l.dir, &dir))
            .and_then(|l| l.lock.take_if(|k| k.folder().is_none_or(|f| f.same_folder(&folder))));
        let reusing = reused.is_some();
        let mut lock = match reused {
            Some(l) => Some(l),
            None => Some(Arc::new(lock_in(&dir, &folder)?)),
        };
        // what tells the folder when its numbers can't (a drive that numbers its folders anew each
        // time it is mounted): the note this session's lock wrote into it
        if let Some(note) = lock.as_deref().and_then(LibraryLock::note) {
            folder.vouch(note);
        }
        if let Err(e) = self.open_stores(
            stores,
            seed_demo,
            &mut lock,
            Some(folder),
            #[cfg(not(target_arch = "wasm32"))]
            gate,
        ) {
            if reusing && let Some(lib) = self.library.as_mut() {
                lib.lock = lock.take();
            }
            return Err(e);
        }
        self.loaded_report()
    }

    /// Open (or create) a library whose files live in `stores` (e.g. browser storage), replacing
    /// this session's catalog. Not locked: the host guards against a second opener (see
    /// [`Session::open_library`] for directories).
    pub fn open_library_in(&mut self, stores: LibraryStores, seed_demo: bool) -> Result<&LoadReport> {
        #[cfg(not(target_arch = "wasm32"))]
        let whites = self.smart_whites.clone();
        self.open_stores(
            stores,
            seed_demo,
            &mut None,
            None,
            #[cfg(not(target_arch = "wasm32"))]
            whites.try_publication()?,
        )?;
        self.loaded_report()
    }

    fn loaded_report(&self) -> Result<&LoadReport> {
        match &self.library {
            Some(lib) => Ok(&lib.report),
            None => Err(EngineError::Other("library closed while opening".into())),
        }
    }

    fn save_before_switch(&mut self) -> Result<()> {
        self.finish_preview_budget();
        let _ = self.record_prep_cancellation();
        // Changes the log couldn't take yet are cleared with the library: save first or keep it open.
        if !self.pending_log.is_empty()
            && let Err(e) = self.persist_changes()
        {
            return Err(EngineError::NotSaved(format!("the open library's changes aren't on disk yet, so it stays open: {e}")));
        }
        // Let the current library's pending writes finish before opening what could be the same files.
        if let Some(old) = self.library.as_mut() {
            if let Err(e) = old.journal.wait() {
                log::error!("library: {e}");
            }
            if let Err(e) = old.journal.flush() {
                old.log_held = old.journal.unwritten();
                // a snapshot that holds every op leaves nothing for the files to miss
                if old.journal.snapshot_seq() < old.journal.seq() {
                    return Err(EngineError::NotSaved(format!("the open library's changes aren't on disk yet, so it stays open: {e}")));
                }
                log::error!("library: {e} (every change is in its snapshot)");
            }
        }
        self.save_settings_before_switch()
    }

    /// A retry uses a library-local photo ID. Give the old library a last
    /// chance to write it before the same number can name a different photo.
    fn finish_sidecar_retries(&mut self) -> Result<Option<LibraryWarning>> {
        if self.interaction.as_ref().is_some_and(|drag| drag.deferred_sidecar) {
            // Opening directly, without close_library, discards the preview.
            self.cancel_interaction()?;
        }
        if self.unsaved_sidecars() == 0 {
            return Ok(None);
        }
        self.retry_unsaved_sidecars();
        if self.unsaved_sidecars() == 0 {
            return Ok(None);
        }
        self.unsaved_sidecars.clear();
        Ok(Some(LibraryWarning {
            kind: LibraryWarningKind::Sidecars,
            text: "Some XMP sidecars in the previous library could not be written. Reopen that library and use Save Metadata to File when the folder is writable.".into(),
        }))
    }

    /// Bring the presets' profile references up to date with the imported profiles just loaded. `saved` holds the digests
    /// they were saved with, in the order of `lut_profiles` (`None`: their list couldn't be read, so nothing can be
    /// resolved).
    fn refresh_profile_refs(&mut self, saved: Option<&[Option<u128>]>) {
        let Some(saved) = saved else { return };
        // a library copy changed outside LightCraft is a new version of its profile: presets follow it. (Each one followed
        // looks through all presets, so only those of which a preset knows another file)
        let digests: std::collections::HashMap<&str, (Option<u128>, u128)> =
            self.lut_profiles.iter().zip(saved).filter_map(|(p, old)| Some((p.id.as_str(), (*old, p.digest?)))).collect();
        let changed: std::collections::BTreeMap<String, Option<u128>> = self
            .presets
            .iter()
            .filter_map(|p| crate::profile_refs::applied_file(&p.settings))
            .filter_map(|(id, had)| digests.get(id).filter(|(_, now)| had != Some(*now)).map(|(old, _)| (id.to_owned(), *old)))
            .collect();
        for (id, old) in &changed {
            crate::profile_refs::follow_new_version(self, id, *old);
        }
        // presets resolved before references kept their profile's fingerprint get it now, while the names they keep
        // still find the profile
        crate::profile_refs::refresh(self);
    }

    /// Open `stores`; the new library takes `lock` once nothing can fail any more. `folder` is the
    /// folder they write to, when they write to one: the thumbnail cache asks it too.
    fn open_stores(
        &mut self,
        stores: LibraryStores,
        seed_demo: bool,
        lock: &mut Option<Arc<LibraryLock>>,
        folder: Option<OpenedFolder>,
        #[cfg(not(target_arch = "wasm32"))] gate: std::sync::MutexGuard<'_, ()>,
    ) -> Result<()> {
        let LibraryStores { dir, catalog, mut files, on_disk } = stores;
        #[cfg(not(target_arch = "wasm32"))]
        self.apply_smart_whites();
        self.save_before_switch()?;
        let (mut journal, mut catalog, report) = Journal::open_with_legacy_denoise(catalog, || {
            crate::denoise::capture_legacy_pin(self.denoise.models_dir.as_deref()).map_err(lightcraft_catalog::CatalogError::Io)
        })?;
        // Cancel before changing any session state. If an unlink is already
        // in progress, leave the current library intact and allow a retry.
        // The cancel flag is stored only once no later step can refuse the switch, with the
        // guard still held.
        #[cfg(not(target_arch = "wasm32"))]
        let discard = self.preview_build.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let discard_guard = match discard.as_deref().and_then(|build| build.discard_retention.as_deref()) {
            Some(retention) => Some(crate::cmd::previews::DiscardRetention::for_edit(retention)?),
            None => None,
        };
        let sidecar_notice = self.finish_sidecar_retries()?;
        // Only now is the switch certain. Stop old view writes before saving
        // the size hint, while it still belongs to the old library.
        self.trash_library = Arc::default();
        self.release_preview_budget(true);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(discard) = &discard
            && discard_guard.is_some()
        {
            discard.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        drop(discard_guard);
        self.finish_prep_handoff();
        let carried_prep_stop_warning = self.library.as_ref().and_then(|old| {
            old.carried_prep_stop_warning
                .as_ref()
                .or_else(|| old.settings_warnings[old.warnings_reported..].iter().find(|w| w.kind == LibraryWarningKind::SettingsNotSaved))
                .cloned()
        });
        // A finishing Smart Preview worker still holds the previous library's folder and queue.
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::cmd::previews::retire_smart_folder(self, &gate);
            drop(gate);
            self.smart_whites = crate::cmd::previews::SmartWhites::for_library(folder.clone());
        }
        self.media.smart_dir = on_disk.then(|| crate::smart::dir(&dir));
        // Photo ids belong to one library; denoise work must not carry into the next.
        self.denoise.library_changed();
        self.media.denoise.clear();
        // what was learned about the old library's faces is saved, and none of it carries over (photo ids are per library)
        #[cfg(not(target_arch = "wasm32"))]
        self.faces.library_changed();
        // A loaded catalog counts revisions from 0, like every other one. Caches (sidebar counts,
        // keyword tree, the grid's list…) are keyed on the revision, so give each library loaded
        // in this process its own range: otherwise an empty library opened after one that was
        // never edited this session would look unchanged and show the old library's numbers.
        static LOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        catalog.revision = LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1) << 32;
        self.catalog = catalog;
        self.copy_sidecars = Default::default();
        // nor does a folder's metadata job (dropped here, after the steps that can fail: a library that stays open keeps its job)
        self.folder_metadata = None;
        // nor do tasks waiting in line carry over: they name the old library's photos and folders
        #[cfg(not(target_arch = "wasm32"))]
        self.drop_follow_ups();
        let dropped = self.activity.library_changed();
        if dropped > 0 {
            log::info!("library: {dropped} task(s) waiting in line were dropped with the old library");
        }
        // (nothing of the list the last library showed is this one's)
        self.refresh_view();
        self.library_generation = crate::LIBRARY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.follow_library();
        self.auto_import_seen.clear();
        self.watched_copies.change_library();
        self.reload_tickets = Default::default();
        for entry in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            self.pending_sidecar_repairs.append(&mut entry.retry_sidecars);
        }
        self.undo.clear();
        self.redo.clear();
        // photo ids are per library: positions set in the last one say nothing about this one's
        self.gps_edited.clear();
        self.found_sidecars.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        self.gps_unconfirmed.clear();
        self.captured_edited.clear();
        self.captured_unconfirmed.clear();
        // nor do counts of edits to the last one's detector-made regions
        self.detector_region_edits.clear();
        // a saved scan recorded its counts against those edits (and names the last library's
        // photos), so it can't be reused
        self.folder_changes = None;
        self.interaction = None;
        self.pending_log.clear();
        self.boundary_unsaved = false;
        self.place_names.fill_job = None;
        self.selection = Selection::default();
        self.source = LibrarySource::All;
        self.library_folder = None;
        // what names albums and photos by number means others in another library: no filter
        // (as after a restart; the view file keeps none), no target album, no photo come from
        self.filter = Default::default();
        self.shelved_filter = None;
        self.hidden.clear();
        self.hidden_here.clear();
        self.visible_key = None;
        self.target_album = None;
        self.previous_active = None;
        self.active_mask = None;
        self.active_spot = None;
        self.before.clear();
        if report.created && seed_demo {
            crate::demo::load(self);
            journal.snapshot(&self.catalog)?;
        }
        let mut settings = SettingsLoad::default();
        // preferences
        let prefs = settings.read::<PrefsFile>(files.as_mut(), "prefs.json");
        // (without the profile list it holds, presets' references can't be resolved now)
        let profiles_known = prefs.is_some();
        let prefs = prefs.unwrap_or_default();
        self.xmp = prefs.xmp;
        self.last_export = prefs.last_export;
        self.last_merge = prefs.last_merge;
        self.export_presets = prefs.export_presets;
        // a user preset whose name shadows a built-in one could never be selected or exported
        // (the built-ins are looked up first); it gets a name of its own instead
        self.rename_shadowing_export_presets();
        self.print_templates = prefs.print_templates;
        self.print_template_folders = prefs.print_template_folders;
        crate::print::template::tidy_folders(&mut self.print_template_folders, &mut self.print_templates);
        self.metadata_presets = prefs.metadata_presets;
        self.filter_presets = prefs.filter_presets;
        self.curve_presets = prefs.curve_presets;
        self.mask_effects = prefs.mask_effects.into_iter().map(crate::cmd::mask_effects::MaskEffect::normalized).collect();
        self.mask_tool_effects = prefs.mask_tool_effects;
        self.label_sets = prefs.label_sets;
        let profiles = on_disk.then(|| dir.join("Profiles"));
        // (an id is trusted from here on: one that can't name its copy in Profiles/ is refused, not kept to be written through)
        let (luts, refused) = crate::cmd::lut_profiles::trusted(prefs.lut_profiles);
        self.lut_profiles = luts;
        settings.warnings.extend(refused);
        let saved_digests: Vec<Option<u128>> = self.lut_profiles.iter().map(|p| p.digest).collect();
        settings.warnings.extend(crate::cmd::lut_profiles::register_all(self, profiles.as_deref()));
        // (one without a saved digest too: until the digest of its copy is saved, a later change of the copy goes unnoticed)
        let digests_changed = self.lut_profiles.iter().zip(&saved_digests).any(|(p, old)| p.digest.is_some() && p.digest != *old);
        self.dcp_profiles = prefs.dcp_profiles;
        crate::cmd::dcp_profiles::register_all(self, profiles.as_deref());
        self.keyword_sets = prefs.keyword_sets;
        self.keyword_set = prefs.keyword_set;
        self.recent_keywords = prefs.recent_keywords;
        self.import_defaults = prefs.import;
        self.cache_mb = prefs.cache_mb;
        // the Immich servers (with their API keys) are per-user settings, not library preferences
        self.load_immich();
        self.prep.library = prefs.prep.map(crate::prep::PrepSettings::sanitized);
        self.prep.unfinished = prefs.prep_unfinished;
        self.prep.prepared = prefs.prepared_previews;
        let views = prefs.retained_preview_edges.unwrap_or_default();
        self.prep.retained_extra = views.extra();
        self.prep.verify_on_automatic = self.prep.retained_extra != 0 && (self.cache_mb != 0 || prefs.verify_preview_edges == Some(true));
        self.prep.view_edges = std::sync::Arc::new(std::sync::Mutex::new(views));
        self.prep.largest_loupe = 0;
        self.slideshow = prefs.slideshow.sanitized();
        self.slide_layout = prefs.slide_layout.sanitized();
        self.slide_overlays = prefs.slide_overlays.sanitized();
        self.slide_titles = prefs.slide_titles.sanitized();
        self.forget_local_days = prefs.forget_local_days.unwrap_or(lightcraft_catalog::DEFAULT_FORGET_DAYS);
        self.hold_view = prefs.hold_view;
        self.load_locations(files.as_mut(), &mut settings, prefs.saved_locations);
        // (only ids of this library's photos: the file may be older than the catalog)
        let owned = |ids: &[serde_json::Value]| {
            ids.iter().filter_map(serde_json::Value::as_u64).map(lightcraft_catalog::PhotoId).filter(|id| self.catalog.photo(*id).is_some()).collect()
        };
        self.gps_edited = owned(&prefs.gps_owned);
        self.captured_edited = owned(&prefs.captured_owned);
        let map_notice = self.map.load_source(prefs.map_source);
        self.refresh_view();
        self.smart_previews_dir = prefs.smart_previews_dir.filter(|_| on_disk).map(PathBuf::from);
        if let Some(d) = &self.smart_previews_dir {
            self.media.smart_dir = Some(d.clone());
        }
        // presets: those of the library being left stay with it
        self.presets.retain(|p| p.builtin);
        self.presets.clear_group_names();
        // (without a file, empty lists, not the stars and recent profiles of the library being left)
        let f = settings.read::<PresetsFile>(files.as_mut(), "presets.json").unwrap_or_default();
        for p in &mut self.presets {
            p.favorite = f.favorites.contains(&p.id);
        }
        let listed: std::collections::HashSet<String> = self.presets.iter().map(|p| p.id.clone()).collect();
        // every id in the file is reserved, so a replacement never takes the id of a later preset
        let mut taken: std::collections::HashSet<String> = listed.iter().cloned().chain(f.user.iter().map(|u| u.id.clone())).collect();
        let mut seen = std::collections::HashSet::new();
        for mut u in f.user {
            // a user preset that shares its id with an earlier one in the file (Create Preset could give a new
            // preset a used id, #4903) gets a free id, so it is kept; one with the id of a built-in is skipped
            if listed.contains(&u.id) {
                continue;
            }
            if !seen.insert(u.id.clone()) {
                u.id = crate::presets::free_id(&u.id, |id| taken.contains(id));
                taken.insert(u.id.clone());
            }
            self.presets.push(u);
        }
        restore_preset_groups(&mut self.presets, f.groups, f.favorite_groups);
        let known = |id: &String| {
            crate::presets::profile(id).is_some()
                || crate::camera_looks::find(id).is_some()
                || self.lut_profiles.iter().any(|p| &p.id == id)
                || self.dcp_profiles.iter().any(|p| &p.id == id)
        };
        self.profile_favorites = f.profile_favorites.into_iter().filter(known).collect();
        self.profile_recent = f.profile_recent.into_iter().filter(known).take(crate::presets::RECENT_PROFILES).collect();
        // view state
        // (a library with no saved view must not take over the last one's order here)
        self.deleted_sort = crate::view::recently_deleted_sort();
        if let Some(v) = settings.read::<ViewFile>(files.as_mut(), "view.json") {
            self.source = v.source;
            self.browse = v.browse;
            self.library_folder = v.library_folder.filter(|f| !f.trim().is_empty());
            if self.source == LibrarySource::LibraryFolder {
                // a folder that is no longer listed (or none): everything, not an empty grid
                if !self.folder_is_listed() {
                    self.source = LibrarySource::All;
                    self.library_folder = None;
                }
            }
            self.sort = v.sort;
            self.deleted_sort = v.deleted_sort.unwrap_or(self.deleted_sort);
            self.selection = v.selection;
            // each photo once: the file is plain JSON, and a selection never repeats one
            let mut seen = std::collections::HashSet::new();
            self.selection.ids.retain(|id| self.catalog.photo(*id).is_some() && seen.insert(*id));
            self.selection.active = self.selection.active.filter(|id| self.catalog.photo(*id).is_some());
        }
        // the saved view may name an album the library no longer has
        self.reconcile_view();
        // not on Missing Photos: working that view out checks every original (minutes on a
        // sleeping NAS), and the app checks them in the background once it runs
        if self.selection.active.is_none()
            && self.source != LibrarySource::Missing
            && let Some(first) = self.visible_cloned().first()
        {
            self.selection = Selection::single(*first);
        }
        // presets.json is as read: saved again only after the list changes (hash 0 = unknown bytes)
        let presets_saved = PresetsSaved::state_of(self);
        // (after `presets_saved`, so presets changed here count as unsaved)
        self.refresh_profile_refs(profiles_known.then_some(&saved_digests));
        let presets_opened = (self.presets.generation(), self.lut_profiles.clone());
        // photo ids are per library: drop decoded sources of the previous one
        self.media.clear_sources();
        if on_disk {
            self.media.attach_disk_cache(&dir.join("thumbs"), self.cache_bytes(), disk_gate(folder.as_ref()));
            self.tidy_thumbnail_cache();
        }
        let view_written = self.view_json();
        // (a damaged log is only part of "what the library was" when opening upgraded it, and the store keeps what an upgrade replaces: a library in this format that lost its log's tail was not upgraded, and the browser's store keeps no snapshot for the log to go with)
        let kept = kept_note(&report.kept, report.damaged.as_ref().filter(|_| report.upgraded_from.is_some() && report.kept_files));
        self.library = Some(Library {
            dir,
            on_disk,
            journal,
            upgrade_polled: false,
            files,
            report,
            last_error: None,
            unsaved_error: None,
            presets_error: None,
            prefs_error: None,
            locations_error: None,
            log_held: None,
            retry_at: None,
            snapshot_retry_at: None,
            forgot_local: None,
            presets_saved,
            presets_opened,
            presets_opened_unwritable: false,
            profiles_followed: Vec::new(),
            profiles_due: false,
            view_written,
            settings_warnings: unlocked_warning(lock.as_deref())
                .into_iter()
                .map(|text| LibraryWarning { kind: LibraryWarningKind::Unlocked, text })
                .chain(kept.map(|text| LibraryWarning { kind: LibraryWarningKind::Upgraded, text }))
                .chain(settings.warnings.into_iter().map(|text| LibraryWarning { kind: LibraryWarningKind::Settings, text }))
                .chain(map_notice.map(|text| LibraryWarning { kind: LibraryWarningKind::MapSource, text }))
                .chain(sidecar_notice)
                .collect(),
            warnings_reported: 0,
            carried_prep_stop_warning,
            blocked: settings.blocked,
            folder,
            lock: lock.take(),
        });
        // a digest read for the first time, and what a copy changed outside LightCraft gave its profile, for when the copy is
        // damaged or missing (a library that can't be written is no reason for a warning: the next open reads the copy again)
        if digests_changed && let Err(e) = self.save_prefs_or_undo(|_| ()) {
            log::warn!("library: the changed profiles: {e}");
        }
        self.read_export_record_id();
        // forget untouched Local records of folders not browsed for a while (journaled at once)
        if self.forget_local_days > 0 {
            let plan = self.forget_local(false, None);
            if !plan.evict.is_empty() {
                self.compact_soon();
            } else if let Err(e) = self.persist() {
                log::error!("library: {e}");
            }
            if let Some(lib) = self.library.as_mut() {
                lib.forgot_local = Some(plan);
            }
        }
        // keywords read whole from a list a line long (before they were split) become one each
        let journaled = self.pending_log.len();
        if (self.split_multiline_keywords() > 0 || self.pending_log.len() > journaled)
            && let Err(e) = self.persist()
        {
            log::error!("library: {e}");
        }
        // smart previews written by an older camera-look fit are brought up to date in the background
        #[cfg(not(target_arch = "wasm32"))]
        if on_disk {
            if let Err(e) = self.recover_smart_whites() {
                log::warn!("library: could not recover Smart Preview white balance: {e}");
            }
            crate::cmd::previews::refresh_stale_smart_previews(self);
        }
        self.library_identity = std::sync::Arc::new(());
        self.sync_frames = Default::default();
        self.trash_retry_survey = None;
        self.last_failed_trash_commit.clear();
        // a library open is a new session for the low-disk alert: look at the drive now
        self.disk_alert.reset();
        self.check_disk_space(true);
        // Only an interrupted switch to Automatic needs to check headers at open.
        if on_disk && self.cache_mb == 0 && self.prep.verify_on_automatic && self.refresh_preview_sizes() {
            self.fit_disk_cache();
            self.save_preview_sizes();
        }
        Ok(())
    }

    /// Photos whose keywords hold line breaks (a camera preset's whole keyword list read as one
    /// keyword by an earlier version) get one keyword a line, journaled, not an undo step. Returns
    /// how many photos changed. A listed keyword with line breaks hands its options to the names it
    /// splits into (a name listed already keeps its own, but is left out of export when either was),
    /// and with automatic XMP writing on, the repaired photos' sidecars are written as a command's are.
    pub fn split_multiline_keywords(&mut self) -> usize {
        let breaks = |k: &str| k.contains(['\r', '\n', '\u{2028}', '\u{2029}']);
        let log_start = self.pending_log.len();
        let listed: Vec<(String, lightcraft_catalog::keywords::KeywordInfo)> =
            self.catalog.listed_keywords().filter(|k| breaks(&k.path)).map(|k| (k.path.clone(), k.info.clone())).collect();
        for (path, info) in listed {
            let mut ops = Vec::new();
            for (i, name) in lightcraft_catalog::keywords::from_file(std::slice::from_ref(&path), &[]).into_iter().enumerate() {
                // where new keywords go stays one keyword: the first name it splits into, listed already or not
                let parent = info.new_keywords_inside && i == 0;
                let moved = match self.catalog.keyword_info(&name) {
                    Some(kept) => {
                        let mut kept = kept.clone();
                        kept.include_on_export &= info.include_on_export;
                        kept.new_keywords_inside |= parent;
                        kept
                    }
                    None => lightcraft_catalog::keywords::KeywordInfo { new_keywords_inside: parent, ..info.clone() },
                };
                ops.push(lightcraft_catalog::Op::SetKeyword { path: name, info: Some(moved) });
            }
            ops.push(lightcraft_catalog::Op::SetKeyword { path, info: None });
            for op in ops {
                match self.catalog.apply(op.clone()) {
                    Ok(_) => self.pending_log.push(op),
                    Err(e) => log::warn!("split keywords: {e}"),
                }
            }
        }
        let fix: Vec<(lightcraft_catalog::PhotoId, lightcraft_catalog::Meta)> = self
            .catalog
            .photos()
            .filter(|p| p.meta.keywords.iter().any(|k| breaks(k)))
            .map(|p| {
                let mut meta = p.meta.clone();
                meta.keywords = lightcraft_catalog::keywords::from_file(&meta.keywords, &[]);
                (p.id, meta)
            })
            .collect();
        let n = fix.len();
        for (id, meta) in fix {
            let op = lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) };
            match self.catalog.apply(op.clone()) {
                Ok(_) => self.pending_log.push(op),
                Err(e) => log::warn!("split keywords: {e}"),
            }
        }
        if n > 0 {
            log::info!("split the line-separated keywords of {n} photo(s) into one keyword a line");
        }
        // not run through a command, so the sidecars are written here, as after a command
        if self.xmp.auto_write && self.pending_log.len() > log_start {
            self.auto_write_sidecars_since(log_start);
        }
        n
    }

    /// Write pending ops to the log (fsynced, or handed to the log's own thread natively), compact when due, and save changed presets.
    /// Also retries the automatic preview resume flag. Called after every top-level command;
    /// cheap when nothing changed. Fails (with
    /// [`EngineError::NotSaved`]) only when the queued ops couldn't be written; they stay queued.
    pub fn persist(&mut self) -> Result<()> {
        self.finish_preview_budget();
        let result = self.persist_changes();
        self.retry_automatic_prep_save(false);
        result
    }

    /// The queued ops, to the log (or a snapshot, when they need a format upgrade).
    fn save_queued_ops(&mut self) -> Result<()> {
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        if !self.pending_log.is_empty() {
            if polled_upgrade_under_way(lib) && lib.journal.awaits_upgrade(&self.pending_log) {
                // the ops stay queued until it is done: the next frames try again
                lib.unsaved_error = Some(UPGRADING.into());
                return Err(EngineError::NotSaved(UPGRADING.into()));
            }
            lib.journal.omit_deferred_recipes(&mut self.pending_log);
            lib.journal.omit_deferred_history_provenance(&mut self.pending_log);
            let upgrade = lib.journal.needs_snapshot_for(&self.pending_log);
            if upgrade && lib.snapshot_retry_at.is_some_and(|t| web_time::Instant::now() < t) {
                // the last snapshot failed a moment ago: the ops stay queued, the retry waits
                return Err(EngineError::NotSaved(lib.unsaved_error.clone().unwrap_or_default()));
            }
            let saved = if upgrade {
                let unlogged = self.pending_log.len() as u64;
                let before = lib.journal.seq();
                let result = snapshot_for_upgrade(&mut lib.journal, &mut self.catalog, unlogged, self.interaction.as_ref());
                match result {
                    Err(e) if lib.journal.seq() > before => {
                        log::warn!("library: the format upgrade saved the changes, but could not reset the log: {e}");
                        Ok(())
                    }
                    result => result,
                }
            } else {
                lib.journal.append(&self.pending_log)
            };
            if let Err(e) = saved {
                // the ops stay queued (and applied in memory): the next persist retries them
                let reason = e.to_string();
                log::error!("library: {} change(s) not written to disk: {reason}", self.pending_log.len());
                lib.last_error = Some(reason.clone());
                lib.unsaved_error = Some(reason.clone());
                lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
                lib.snapshot_retry_at = upgrade.then(|| web_time::Instant::now() + RETRY_BACKOFF);
                return Err(EngineError::NotSaved(reason));
            }
            if lib.unsaved_error.take().is_some() {
                log::info!("library: queued changes written to disk");
            }
            lib.retry_at = None;
            lib.snapshot_retry_at = None;
            self.pending_log.clear();
            self.boundary_unsaved = false;
            lib.last_error = None;
        }
        Ok(())
    }

    fn persist_changes(&mut self) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        self.apply_smart_whites();
        self.save_queued_ops()?;
        let Some(lib) = self.library.as_mut() else {
            self.finish_copy_sidecars();
            return Ok(());
        };
        poll_compaction(lib);
        // Never snapshot mid-interaction: the catalog then holds an uncommitted preview value.
        // Ordinarily a worker writes the snapshot (natively) while appends continue. A deferred
        // copy repair publishes the saved relationships before this call returns.
        // A failed compaction loses nothing (the log is kept whole and compacted later): it is
        // reported (`library.info` → `lastError`), not returned.
        if lib.journal.wants_snapshot()
            && self.interaction.is_none()
            && let Err(e) = lib.journal.snapshot_in_background_mut(&mut self.catalog)
        {
            log::error!("library: compaction: {e}");
            lib.last_error = Some(format!("compaction: {e}"));
        }
        // a locations.json write that failed: retried until it lands
        if self.library.as_ref().is_some_and(|l| l.locations_error.is_some())
            && let Err(e) = self.save_locations()
        {
            log::error!("library: {e}");
            if let Some(lib) = self.library.as_mut() {
                lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
            }
        }
        // GPS ownership of changes now appended: confirmed once the log is on disk, then written
        let confirmed = self.confirm_gps_ownership();
        // a prefs.json write that failed (GPS ownership, a preference): retried until it lands
        if (confirmed || self.library.as_ref().is_some_and(|l| l.prefs_error.is_some()))
            && let Err(e) = self.save_prefs()
        {
            log::error!("library: {e}");
            if let Some(lib) = self.library.as_mut() {
                lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
            }
        }
        let _ = self.save_presets_if_due();
        self.finish_copy_sidecars();
        Ok(())
    }

    /// Whether what presets.json doesn't hold yet is only what opening the library resolved ([`Library::presets_opened`]),
    /// nothing the user changed. A library on a read-only drive could never save it.
    fn only_opening_changed_presets(&self) -> bool {
        self.library.as_ref().is_some_and(|l| {
            let (generation, profiles) = &l.presets_opened;
            *generation == self.presets.generation() && *profiles == self.lut_profiles && !l.presets_saved.profile_lists_differ(self)
        })
    }

    /// Save the presets before the imported profiles get other names: presets.json may not hold yet what opening resolved,
    /// and then only the old names find the profiles its presets apply. (Also when it couldn't be read: what its presets
    /// need isn't known.)
    pub(crate) fn save_presets_before_renaming(&mut self) -> std::result::Result<(), String> {
        self.presets_readable()?;
        if let Some(lib) = self.library.as_mut() {
            lib.presets_opened_unwritable = false;
        }
        self.write_presets_if_due()
    }

    /// An error when presets.json couldn't be read, so that it isn't written either: it isn't what this session has.
    pub(crate) fn presets_readable(&self) -> std::result::Result<(), String> {
        match &self.library {
            Some(l) if l.blocked.contains(&"presets.json") => {
                Err("presets.json couldn't be read when the library opened; open the library again to try again".into())
            }
            _ => Ok(()),
        }
    }

    /// Write presets.json if the preset list (presets, made groups, stars) changed since it was last
    /// written. A failed write stays due, retried by the next command and the frame loop.
    fn save_presets_if_due(&mut self) -> std::result::Result<(), String> {
        self.write_presets_if_due()?;
        // tried again by the next command
        if self.library.as_ref().is_some_and(|l| l.profiles_due)
            && let Err(e) = self.save_prefs()
        {
            log::warn!("library: the profiles presets followed: {e}");
        }
        Ok(())
    }

    /// [`Self::save_presets_if_due`] without prefs.json, which the caller writes next.
    fn write_presets_if_due(&mut self) -> std::result::Result<(), String> {
        // (not written, but not on disk either: prefs.json goes on keeping the names its presets may need)
        if self.presets_readable().is_err() {
            return Ok(());
        }
        let due = self.library.as_ref().is_some_and(|l| l.presets_saved.differs(self));
        if !due {
            if let Some(lib) = self.library.as_mut() {
                lib.presets_on_disk();
            }
            return Ok(());
        }
        let only_opening_changed = self.only_opening_changed_presets();
        if only_opening_changed && self.library.as_ref().is_some_and(|l| l.presets_opened_unwritable) {
            if let Some(lib) = self.library.as_mut() {
                lib.presets_error = None;
            }
            return Err("they couldn't be written before".into());
        }
        let presets = presets_json(self);
        let mut state = PresetsSaved::state_of(self);
        state.hash = bytes_hash(presets.as_bytes());
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        if state.hash == lib.presets_saved.hash {
            lib.presets_saved = state;
            lib.presets_error = None;
        } else if let Err(e) = lib.files.write_atomic("presets.json", presets.as_bytes()) {
            if only_opening_changed {
                // (nothing of the user's is unsaved: no warning, and nothing to ask about before quitting)
                log::warn!("library: presets: {e}");
                lib.presets_opened_unwritable = true;
                lib.presets_error = None;
                return Err(e.to_string());
            }
            // the state stays stale: retried by the next command and the frame loop (backing off);
            // meanwhile the presets count as unsaved, so the UI warns and a backup refuses
            log::error!("library: presets: {e}");
            lib.presets_error = Some(format!("presets: {e}"));
            lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
            return Err(e.to_string());
        } else {
            if lib.presets_error.take().is_some() {
                log::info!("library: presets written to disk");
            }
            lib.presets_saved = state;
        }
        lib.presets_on_disk();
        Ok(())
    }

    /// Persist if commands left ops pending (cheap; frontends call it once per frame for state
    /// changed outside [`Session::execute`]).
    pub fn persist_if_dirty(&mut self) {
        let backing_off = self.library.as_ref().and_then(|l| l.retry_at).is_some_and(|t| web_time::Instant::now() < t);
        let presets_unsaved =
            self.library.as_ref().is_some_and(|l| l.presets_error.is_some() || l.prefs_error.is_some() || l.locations_error.is_some())
                || !self.gps_unconfirmed.is_empty()
                || !self.captured_unconfirmed.is_empty();
        // records the log's thread can't write: a snapshot (a fresh file holding everything) is due
        let log_held = self.library.as_ref().is_some_and(|l| l.log_held.is_some());
        if self.library.is_some() && (!self.pending_log.is_empty() || presets_unsaved || log_held) && !backing_off {
            let _ = self.persist_changes();
        } else if let Some(lib) = self.library.as_mut() {
            poll_compaction(lib);
        }
        self.retry_automatic_prep_save(false);
    }

    /// Read again what the catalog log's own thread holds because writing it failed (never waits):
    /// before a check of [`Session::unsaved`] that must be current, such as the quit prompt's.
    pub fn refresh_unsaved(&mut self) {
        if let Some(lib) = self.library.as_mut() {
            lib.log_held = lib.journal.unwritten();
        }
    }

    /// Every change applied is in the library's last snapshot (a closing snapshot landed), whatever
    /// the catalog log's thread still holds or failed to reset. `false` without a library.
    pub fn snapshot_holds_everything(&self) -> bool {
        self.pending_log.is_empty() && self.library.as_ref().is_some_and(|l| l.journal.snapshot_seq() >= l.journal.seq())
    }

    /// Wait until what the catalog log's thread was handed is on disk, then read again what it
    /// holds ([`Session::refresh_unsaved`]). Before the quit check: a change the thread accepted
    /// but hasn't written yet is in no count of [`Session::unsaved`]. An error (a write failed, or
    /// the drive took over a minute) means some changes may not be on disk yet.
    pub fn flush_log(&mut self) -> Result<()> {
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        let flushed = lib.journal.flush();
        lib.log_held = lib.journal.unwritten();
        Ok(flushed?)
    }

    /// [`Session::persist`], then [`Session::flush_log`]: what the command has changed so far is on
    /// disk when this returns, not only handed to the catalog log's thread. For a command that has
    /// changed the disk too (a folder made) and whose library record must not be lost to a stop
    /// right after: the folder would be there without it, and making it again is refused.
    pub(crate) fn persist_and_flush(&mut self) -> Result<()> {
        self.persist()?;
        self.flush_log()
    }

    /// Ask whether the open library's catalog can be saved now, before work that would leave files behind if its photos
    /// then couldn't be. Catalog changes waiting to be saved are handed over first; where that is known to fail, or could
    /// itself wait for the drive (they need a format upgrade, or the log is still to be opened), that is the error, and
    /// [`Session::persist_if_dirty`] goes on trying. Otherwise the answer comes from the library's drive, in its own time
    /// (`None`: no library is open).
    /// Nothing else that is due is retried here (preferences, presets, whose GPS is LightCraft's): the caller's window
    /// would wait for each of them on a slow drive.
    pub fn check_catalog_saves(&mut self) -> Result<Option<lightcraft_catalog::WriteCheck>> {
        self.refresh_unsaved();
        if let Some(lib) = &self.library
            && !self.pending_log.is_empty()
            && lib.journal.save_waits(&self.pending_log)
        {
            let held = lib.log_held.as_ref().map(|(_, why)| why);
            let why = lib.unsaved_error.as_ref().or(held).cloned();
            return Err(EngineError::NotSaved(why.unwrap_or_else(|| "the library's last changes are still waiting to be saved".into())));
        }
        self.save_queued_ops()?;
        self.refresh_unsaved();
        let Some(lib) = self.library.as_mut() else { return Ok(None) };
        if let Some((_, why)) = &lib.log_held {
            return Err(EngineError::NotSaved(why.clone()));
        }
        Ok(Some(lib.journal.check_writes()))
    }

    /// Request a flush after persisting a command. A worker can wait before publishing files
    /// that depend on the catalog records the command saved.
    pub fn flush_log_later(&mut self) -> Result<lightcraft_catalog::store::FlushLog> {
        match self.library.as_mut() {
            Some(lib) => lib.journal.flush_later().map_err(Into::into),
            None => Ok(Box::new(|| Ok(()))),
        }
    }

    /// Of [`Self::unsaved`] only the catalog's part: the queued ops that couldn't be written and the records held by the
    /// log's own thread (`None` when the catalog is saved, whatever state presets.json, prefs.json and locations.json
    /// are in, or when no library is open).
    pub fn unsaved_catalog(&self) -> Option<(usize, &str)> {
        let lib = self.library.as_ref()?;
        let ops = lib.unsaved_error.as_deref().filter(|_| !self.pending_log.is_empty());
        let held = lib.log_held.as_ref().map(|(n, why)| (*n, why.as_str()));
        let n = ops.map_or(0, |_| self.pending_log.len()) + held.map_or(0, |(n, _)| n);
        ops.or(held.map(|(_, why)| why)).map(|why| (n, why))
    }

    /// Changes applied in memory but not yet written to disk because saving failed: the number of
    /// queued ops (plus one each for presets.json and prefs.json) and why (`None` when everything is saved, or no library
    /// is open). Retried by every command and by [`Session::persist_if_dirty`].
    pub fn unsaved(&self) -> Option<(usize, &str)> {
        let lib = self.library.as_ref()?;
        let ops = lib.unsaved_error.as_deref().filter(|_| !self.pending_log.is_empty());
        let presets = lib.presets_error.as_deref();
        let prefs = lib.prefs_error.as_deref();
        let locations = lib.locations_error.as_deref();
        let held = lib.log_held.as_ref().map(|(n, why)| (*n, why.as_str()));
        let n = ops.map_or(0, |_| self.pending_log.len())
            + held.map_or(0, |(n, _)| n)
            + usize::from(presets.is_some())
            + usize::from(prefs.is_some())
            + usize::from(locations.is_some());
        ops.or(held.map(|(_, why)| why)).or(presets).or(prefs).or(locations).map(|why| (n, why))
    }

    /// Save the current library and keep its work alive until the destination catalog has loaded.
    /// A failed open leaves the current library in use.
    pub fn switch_library(&mut self, dir: impl AsRef<Path>) -> Result<&LoadReport> {
        self.open_library_at(dir.as_ref(), false, true)
    }

    /// Finish a headless session without saving its view or changing desktop preferences.
    /// Only completed Smart Preview writes contribute readings to the final catalog log. Like
    /// [`Self::close_library`], it saves before it waits for a Smart Preview write that holds the folder.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_headless_previews(&mut self) -> Result<()> {
        let whites = self.smart_whites.clone();
        let gate = whites.try_publication();
        // Save first: a stalled Smart Preview write must not cost the final save. A reading from a write still in
        // flight is already in the recovery file and is applied at the next open.
        self.persist_changes()?;
        self.flush_log()?;
        crate::cmd::previews::retire_smart_folder(self, &gate?);
        Ok(())
    }

    /// Flush everything and compact the log into a snapshot (on quit). Ends an open interaction
    /// first. A large catalog with only a short log keeps the log instead (see
    /// [`Journal::wants_snapshot_on_close`]): everything is saved, and the next open replays it.
    ///
    /// The snapshot is always written when appending the queued ops fails: it is a fresh file
    /// holding everything in memory, so it saves those ops too (the log handle may be the only
    /// thing that's broken). A snapshot wanted only to restate the library's defaults, with everything
    /// already in the flushed log, may fail without failing the close. Fails if nothing could be saved (the ops then stay queued), or if
    /// prefs.json still can't be written. The save comes first: a Smart Preview write that holds the
    /// Smart Previews folder for more than a moment then fails the close only after everything is saved
    /// and the rest of the cleanup (background preparation, preview sizes) is done.
    pub fn close_library(&mut self) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        let whites = self.smart_whites.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let gate = whites.try_publication();
        // Save first: a Smart Preview write stalled on a slow drive must not cost the final save. A reading from a
        // write still in flight is already in the recovery file and is applied at the next open.
        self.closing_snapshot()?;
        if self.library.is_some() {
            self.trash_library = Arc::default();
            self.finish_prep_handoff();
            self.release_preview_budget(true);
            self.library_identity = std::sync::Arc::new(());
            self.sync_frames = Default::default();
            self.trash_retry_survey = None;
            self.last_failed_trash_commit.clear();
        }
        // Last: a busy Smart Previews folder returns its error only after the rest of the cleanup is done.
        #[cfg(not(target_arch = "wasm32"))]
        crate::cmd::previews::retire_smart_folder(self, &gate?);
        Ok(())
    }

    fn closing_snapshot(&mut self) -> Result<()> {
        if self.library.is_none() {
            return Ok(());
        }
        let _ = self.record_prep_cancellation();
        let _ = self.end_interaction();
        let persisted = self.persist_changes();
        self.save_view();
        let unlogged = if persisted.is_err() { self.pending_log.len() as u64 } else { 0 };
        // a prefs.json write still failing is tried once more (persist stops before it when the
        // log can't be appended)
        if self.library.as_ref().is_some_and(|l| l.prefs_error.is_some()) {
            let _ = self.save_prefs();
        }
        if self.library.as_ref().is_some_and(|l| l.locations_error.is_some()) {
            let _ = self.save_locations();
        }
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        let before = lib.journal.seq();
        let saved = unlogged == 0 && persisted.is_ok();
        let mut flushed = true;
        if saved {
            // a compaction that is under way (the save above may have started it) finishes first:
            // it empties the log, and the catalog isn't written a second time below
            if let Err(e) = lib.journal.wait() {
                log::error!("library: compaction: {e}");
            }
            // and what the log's thread was handed is written first: a write it can't make leaves
            // the records held, which only a snapshot saves (it decides below). A flush that fails
            // without naming a held record (it timed out, or the thread is gone) leaves the same
            // doubt: the snapshot is written then too.
            if let Err(e) = lib.journal.flush() {
                log::error!("library: the log's records aren't all written: {e}");
                flushed = false;
            }
        }
        let snapshot = if !saved || !flushed || lib.journal.wants_snapshot_on_close() {
            // a snapshot wanted only to restate the header's defaults saves nothing the log doesn't
            // hold (whole records, all flushed): its failure doesn't fail the close or a switch. Only
            // a failure to write the snapshot is let go: one that landed (the header is whole) and
            // then couldn't empty the log is still an error.
            let optional = saved && flushed && lib.journal.snapshot_on_close_only_restates_header();
            match lib.journal.snapshot_with_unlogged_mut(&mut self.catalog, unlogged) {
                Err(e) if optional && lib.journal.snapshot_on_close_only_restates_header() => {
                    log::warn!("library: the library's defaults weren't restated at close ({e}); everything is saved in the log");
                    Ok(())
                }
                other => other,
            }
        } else {
            // everything is in the log, which is short: the next open replays it
            Ok(())
        };
        // (a snapshot that landed holds what the log's thread held)
        lib.log_held = lib.journal.unwritten();
        if unlogged > 0 && lib.journal.seq() == before + unlogged {
            // the snapshot holds the queued ops: they are saved, never append them again
            log::info!("library: {unlogged} queued change(s) saved in the closing snapshot");
            self.pending_log.clear();
            self.boundary_unsaved = false;
            lib.unsaved_error = None;
            lib.retry_at = None;
            lib.snapshot_retry_at = None;
            lib.last_error = None;
        }
        let result = match (persisted, snapshot) {
            (_, Ok(())) => Ok(()),
            // neither the log nor the snapshot took the queued ops
            (Err(EngineError::NotSaved(e)), Err(s)) if lib.journal.seq() == before => Err(EngineError::NotSaved(format!("{e}; snapshot: {s}"))),
            (_, Err(s)) => Err(s.into()),
        };
        // ownership not confirmed yet: its changes are on disk now, in the flushed log or in the
        // closing snapshot (or the close fails below with what's left unsaved)
        if result.is_ok() && !(self.gps_unconfirmed.is_empty() && self.captured_unconfirmed.is_empty()) {
            self.gps_unconfirmed.clear();
            self.captured_unconfirmed.clear();
            if let Err(e) = self.save_prefs() {
                log::error!("library: {e}");
            }
        }
        let Some(lib) = self.library.as_mut() else { return result };
        // what prefs.json holds and couldn't write (such as which photos' GPS is LightCraft's) is
        // lost once another library opens: an error, so a switch keeps this library open and a
        // quit asks first
        // (a prefs.json that couldn't be read at open is never written: retrying can't help, so it
        // doesn't keep the library open; the quit check still reports it through `unsaved`)
        let prefs_pending = lib.prefs_error.clone().filter(|_| !lib.blocked.contains(&"prefs.json"));
        let result = result.and_then(|()| prefs_pending.or(lib.locations_error.clone()).map_or(Ok(()), |e| Err(EngineError::NotSaved(e))));
        if result.is_err() {
            self.retry_automatic_prep_save(true);
        }
        result
    }

    /// Drop this session's share of the open library's lock. Outstanding Trash work defers the
    /// unlock and removal of the owner note (`catalog.lock.owner`) until its lease is dropped.
    /// Hosts that use `std::process::exit` should let Trash work finish and call this after
    /// [`Session::close_library`] has saved, just before exiting. The OS frees the lock on exit.
    /// Removing the owner note requires the lock's destructor to run. A no-op without a library
    /// or a lock.
    pub fn release_library_lock(&mut self) {
        drop(self.library.as_mut().and_then(|l| l.lock.take()));
    }

    fn view_json(&self) -> Vec<u8> {
        let view = ViewFile {
            source: self.source,
            browse: self.browse.clone(),
            // only while it is shown: a leftover would be a stale choice nobody made
            library_folder: self.library_folder.clone().filter(|_| self.source == LibrarySource::LibraryFolder),
            sort: self.sort,
            deleted_sort: Some(self.deleted_sort),
            selection: self.selection.clone(),
        };
        serde_json::to_vec_pretty(&view).unwrap_or_default()
    }

    /// Save the view state (source, sort, selection) if it changed since it was last
    /// written. Native hosts get this from [`Session::close_library`]; the browser host calls it
    /// periodically, since a tab can be closed without notice.
    pub fn save_view(&mut self) {
        if self.library.is_none() {
            return;
        }
        let v = self.view_json();
        let Some(lib) = self.library.as_mut() else { return };
        if v != lib.view_written && !lib.blocked.contains(&"view.json") {
            match lib.files.write_atomic("view.json", &v) {
                Ok(()) => lib.view_written = v,
                Err(e) => log::error!("library: view: {e}"),
            }
        }
    }

    /// After a command set or cleared the position of `ids` (once its commit landed): they become
    /// LightCraft's for their sidecar GPS ([`Session::gps_edited`]). Saved with the preferences by
    /// [`Session::persist`] once the change is on disk.
    pub(crate) fn own_gps(&mut self, ids: impl IntoIterator<Item = lightcraft_catalog::PhotoId>) {
        let open = self.library.is_some();
        for id in ids {
            // unconfirmed until the change is on disk ([`Session::persist`], or the closing snapshot):
            // ownership saved for a change that was then lost (a crash between the two writes) would
            // let a later sidecar save remove another app's GPS, so prefs.json never holds it before
            if self.gps_edited.insert(id) && open {
                self.gps_unconfirmed.insert(id);
            }
        }
    }

    /// After Edit Capture Time changed the capture time of `ids` (once its commit landed): they
    /// become LightCraft's for their sidecar capture time ([`Session::captured_edited`]), confirmed
    /// as [`Session::own_gps`]'s are.
    pub(crate) fn own_captured(&mut self, ids: impl IntoIterator<Item = lightcraft_catalog::PhotoId>) {
        let open = self.library.is_some();
        for id in ids {
            if self.captured_edited.insert(id) && open {
                self.captured_unconfirmed.insert(id);
            }
        }
    }

    /// Ownership of GPS and capture-time changes now in the log: confirmed when nothing is queued
    /// and the log is on disk. Returns whether some was (prefs.json is due).
    fn confirm_gps_ownership(&mut self) -> bool {
        if (self.gps_unconfirmed.is_empty() && self.captured_unconfirmed.is_empty()) || !self.pending_log.is_empty() {
            return false;
        }
        if let Err(e) = self.flush_log() {
            log::error!("library: GPS ownership waits for the catalog log: {e}");
            if let Some(lib) = self.library.as_mut() {
                lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
            }
            return false;
        }
        self.gps_unconfirmed.clear();
        self.captured_unconfirmed.clear();
        true
    }

    /// Before another library replaces this one: its pending prefs.json / locations.json /
    /// presets.json writes (which photos' GPS is LightCraft's, a saved location, a preset or preset
    /// group) are lost once it is replaced, so they are tried once more and the open fails if one
    /// still can't be written. A prefs.json
    /// unreadable at open is never written: it doesn't hold the switch back.
    fn save_settings_before_switch(&mut self) -> Result<()> {
        // the presets first, as prefs.json may wait for them ([`Library::profiles_followed`])
        // (what only opening changed is no reason to stay: a library on a read-only drive could never be left)
        if let Err(e) = self.save_presets_if_due()
            && !self.only_opening_changed_presets()
        {
            return Err(EngineError::NotSaved(format!("the open library's presets aren't on disk yet, so it stays open: {e}")));
        }
        // (its log was flushed just before: ownership of what is in it is confirmed)
        let confirmed = self.confirm_gps_ownership();
        let writable = self.library.as_ref().is_some_and(|l| !l.blocked.contains(&"prefs.json"));
        let pending = self.library.as_ref().is_some_and(|l| l.prefs_error.is_some());
        if (confirmed || pending)
            && writable
            && let Err(e) = self.save_prefs()
        {
            return Err(EngineError::NotSaved(format!("the open library's preferences aren't on disk yet, so it stays open: {e}")));
        }
        if self.library.as_ref().is_some_and(|l| l.locations_error.is_some())
            && let Err(e) = self.save_locations()
        {
            return Err(EngineError::NotSaved(format!("the open library's saved locations aren't on disk yet, so it stays open: {e}")));
        }
        Ok(())
    }

    fn finish_prep_handoff(&mut self) {
        self.stop_prep_for_handoff();
        self.retry_automatic_prep_save(true);
        self.prep.unfinished_save_at = None;
    }

    /// A pending automatic write that can be retried separately from ordinary preferences.
    pub(crate) fn automatic_prep_save_at(&self) -> Option<web_time::Instant> {
        self.prep.unfinished_save_at.filter(|_| self.library.as_ref().is_some_and(|l| l.prefs_error.is_none() && !l.blocked.contains(&"prefs.json")))
    }

    fn retry_automatic_prep_save(&mut self, force: bool) {
        if self.automatic_prep_save_at().is_some_and(|at| force || web_time::Instant::now() >= at) {
            self.save_automatic_prep(None);
        }
    }

    /// Save the library preferences after a change that `undo` takes back if the write fails. The
    /// change then never happened, so the failed write isn't left pending as unsaved
    /// ([`Session::unsaved`]) unless an earlier one already was.
    pub(crate) fn save_prefs_or_undo(&mut self, undo: impl FnOnce(&mut Self)) -> Result<()> {
        let pending = self.library.as_ref().and_then(|l| l.prefs_error.clone());
        let saved = self.save_prefs();
        if saved.is_err() {
            undo(self);
            if let Some(lib) = self.library.as_mut() {
                lib.prefs_error = pending;
            }
        }
        saved
    }

    /// An import gave the profile `saved` another file: prefs.json keeps its name and digest until the presets that follow
    /// it are saved ([`Library::profiles_followed`]).
    pub(crate) fn profile_replaced(&mut self, saved: crate::cmd::lut_profiles::LutProfile) {
        let Some(lib) = self.library.as_mut() else { return };
        // (replaced before: what is saved is still the first)
        if !lib.profiles_followed.iter().any(|p| p.id == saved.id) {
            lib.profiles_followed.push(saved);
        }
    }

    /// The imported profiles as prefs.json keeps them ([`Library::profiles_followed`]).
    fn lut_profiles_to_save(&self) -> Vec<crate::cmd::lut_profiles::LutProfile> {
        let mut profiles = self.lut_profiles.clone();
        for saved in self.library.iter().flat_map(|l| &l.profiles_followed) {
            if let Some(p) = profiles.iter_mut().find(|p| p.id == saved.id) {
                (p.name, p.group, p.digest) = (saved.name.clone(), saved.group.clone(), saved.digest);
            }
        }
        profiles
    }

    /// Save the library preferences (no-op for in-memory sessions).
    pub fn save_prefs(&mut self) -> Result<()> {
        let v = serde_json::to_vec_pretty(&PrefsFile {
            xmp: self.xmp,
            last_export: self.last_export.clone(),
            last_merge: self.last_merge.clone(),
            export_presets: self.export_presets.clone(),
            print_templates: self.print_templates.clone(),
            print_template_folders: self.print_template_folders.clone(),
            metadata_presets: self.metadata_presets.clone(),
            filter_presets: self.filter_presets.clone(),
            curve_presets: self.curve_presets.clone(),
            mask_effects: self.mask_effects.clone(),
            mask_tool_effects: self.mask_tool_effects.clone(),
            label_sets: self.label_sets.clone(),
            lut_profiles: self.lut_profiles_to_save(),
            dcp_profiles: self.dcp_profiles.clone(),
            keyword_sets: self.keyword_sets.clone(),
            keyword_set: self.keyword_set.clone(),
            recent_keywords: self.recent_keywords.clone(),
            import: self.import_defaults.clone(),
            cache_mb: self.cache_mb,
            prep: self.prep.library,
            prep_unfinished: self.prep.unfinished,
            prepared_previews: self.prep.prepared.clone(),
            retained_preview_edges: (self.prep.retained_extra > 0)
                .then(|| self.prep.view_edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()),
            verify_preview_edges: (self.cache_mb == 0 && self.prep.verify_on_automatic).then_some(true),
            smart_previews_dir: self.smart_previews_dir.as_ref().map(|d| d.to_string_lossy().to_string()),
            forget_local_days: Some(self.forget_local_days),
            slideshow: self.slideshow.clone(),
            slide_layout: self.slide_layout.clone(),
            slide_overlays: self.slide_overlays.clone(),
            slide_titles: self.slide_titles.clone(),
            hold_view: self.hold_view,
            saved_locations: self.legacy_locations.clone(),
            map_source: Some(self.map.source().clone()),
            gps_owned: {
                // only confirmed ownership: never one whose change isn't on disk yet
                let mut ids: Vec<u64> = self
                    .gps_edited
                    .iter()
                    .filter(|id| self.catalog.photo(**id).is_some() && !self.gps_unconfirmed.contains(id))
                    .map(|id| id.0)
                    .collect();
                ids.sort_unstable();
                ids.into_iter().map(serde_json::Value::from).collect()
            },
            captured_owned: {
                // as gps_owned: only confirmed ownership
                let mut ids: Vec<u64> = self
                    .captured_edited
                    .iter()
                    .filter(|id| self.catalog.photo(**id).is_some() && !self.captured_unconfirmed.contains(id))
                    .map(|id| id.0)
                    .collect();
                ids.sort_unstable();
                ids.into_iter().map(serde_json::Value::from).collect()
            },
        })
        .unwrap_or_default();
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        if lib.blocked.contains(&"prefs.json") {
            // never overwritten, but recorded: what was changed is reported as unsaved rather than lost
            // silently (save_prefs_or_undo puts the earlier state back when it rolls a change back)
            let why = "prefs: prefs.json couldn't be read when the library opened, so it isn't overwritten; reopen the library to save preferences";
            lib.prefs_error = Some(why.into());
            return Err(EngineError::Other(why.into()));
        }
        // a failed write stays pending (retried by persist) until one lands
        let written = lib.files.write_atomic("prefs.json", &v).map_err(|e| format!("prefs: {e}"));
        lib.prefs_error = written.as_ref().err().cloned();
        if written.is_ok() {
            lib.profiles_due = false;
            self.prep.unfinished_save_at = None;
            lib.settings_warnings.extract_if(lib.warnings_reported.., |w| w.kind == LibraryWarningKind::SettingsNotSaved).for_each(drop);
        }
        written.map_err(EngineError::Other)
    }

    /// Load the Immich servers (with their API keys) from the per-user settings file. A session
    /// with no library (the desktop app's, the CLI and MCP) calls this at startup; opening a library loads them too.
    pub fn load_immich(&mut self) {
        self.immich_servers = crate::cmd::immich::load(self);
    }

    /// Save the Immich servers (with their API keys) to the per-user settings file. Unlike
    /// [`save_prefs`], this is not tied to a library — the settings are per user, and there is no
    /// library to save into.
    pub fn save_immich(&self) -> Result<()> {
        crate::cmd::immich::save(self)
    }

    /// Clean up batches from abandoned Immich imports once their commit workers answer: the copies nothing references,
    /// and then the downloads they were made from.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_retired_immich(&mut self) {
        for r in std::mem::take(&mut self.retired_immich) {
            match r.rx.try_recv() {
                // (the batch knows the library it was prepared in: after a switch its files wait for that one)
                Ok(crate::cmd::immich::CommitMsg::Prepared { batch, .. }) => batch.discard_uncommitted(self),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.retired_immich.push(r);
                    continue;
                }
                Ok(crate::cmd::immich::CommitMsg::Failed(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
            self.import_leftovers.remove_folder(r.staging);
        }
        self.poll_import_cleanup();
    }

    /// When [`Session::poll_immich_import`] should be called again to go on cleaning up after dropped imports. `None`:
    /// nothing is left to do for now.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn import_cleanup_due(&self) -> Option<std::time::Duration> {
        let working = !self.retired_immich.is_empty() || self.import_leftovers.busy();
        if working { Some(std::time::Duration::from_millis(80)) } else { self.import_leftovers.asks_again_in() }
    }

    /// Take in what the background Immich import's workers brought back: the engine's worker
    /// downloads, and — once the downloads are in — a second worker readies them (probing,
    /// hashing, copying), the same split the app's own importer uses, so no frame waits on a
    /// disk. When the batch comes back, this session joins it through the same `library.import`
    /// the synchronous path uses (one undo step) — into the library the run started in, never
    /// one opened after it. Cheap when nothing has moved; call it every frame while the dialog
    /// is open.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_immich_import(&mut self) {
        self.poll_retired_immich();
        let Some(mut job) = self.immich_import.take() else { return };
        if let Some(paths) = job.poll() {
            if job.library() != self.library_generation() {
                // photo ids belong to one library: the run cannot join one opened after it
                let _ = std::fs::remove_dir_all(job.staging());
                job.finish(serde_json::json!({
                    "failed": job.failed.clone(),
                    "error": "the library was switched while the import ran; the downloads were dropped"
                }));
            } else if paths.is_empty() {
                let _ = std::fs::remove_dir_all(job.staging());
                job.finish(serde_json::json!({ "failed": job.failed.clone(), "error": "nothing could be downloaded" }));
            } else {
                job.start_commit(self, paths);
            }
        }
        if let Some(msg) = job.take_commit() {
            self.finish_immich_commit(&mut job, msg);
        }
        self.immich_import = Some(job);
    }

    /// Commit what the commit worker readied — the catalog half of the import, the same steps
    /// `library.import` takes after its own prepare: the album joins, the whole import is one
    /// undo step, and the first imported photo becomes the selection. The staged folder is
    /// removed on every ending — success, a dead commit worker, a missing commit — so a failed
    /// run leaves nothing behind in temp.
    #[cfg(not(target_arch = "wasm32"))]
    fn finish_immich_commit(&mut self, job: &mut crate::cmd::immich::ImmichImportJob, mut msg: crate::cmd::immich::CommitMsg) {
        let mut batch = match &mut msg {
            crate::cmd::immich::CommitMsg::Prepared { batch, cache } => {
                // The worker prepared against the library the run started in. A library opened
                // meanwhile must not receive its photos (photo ids and album ids are per library).
                if job.library() != self.library_generation() {
                    // The old library's catalog is not the live one: defer the files until that
                    // library is open again rather than checking them against this catalog.
                    batch.discard_uncommitted(self);
                    self.import_leftovers.remove_folder(job.staging().to_path_buf());
                    job.finish(serde_json::json!({
                        "failed": job.failed.clone(),
                        "error": "the library was switched while the import ran; the downloads were dropped"
                    }));
                    return;
                }
                // probes the worker read that this import didn't use stay for a later one
                self.import_probes.extend(std::mem::take(cache));
                // the message's drop is a no-op once the batch is out; `commit_prepared` owns it
                std::mem::take(&mut **batch)
            }
            crate::cmd::immich::CommitMsg::Failed(e) => {
                let _ = std::fs::remove_dir_all(job.staging());
                job.finish(serde_json::json!({ "failed": job.failed.clone(), "error": e.clone() }));
                return;
            }
        };
        let (mut opts, now, album, album_name) = match job.commit_parts() {
            Ok(parts) => parts,
            Err(e) => {
                let _ = std::fs::remove_dir_all(job.staging());
                job.finish(serde_json::json!({ "failed": job.failed.clone(), "error": e.to_string() }));
                return;
            }
        };
        // The album may have been deleted while the workers ran. Validate before the photo batch
        // commits: `album.addPhotos` inside `import_batch_done` would otherwise fail after the
        // photos are already in the catalog. The prepared copies have to go with it.
        if let Some(a) = album
            && self.catalog.album(lightcraft_catalog::AlbumId(a)).is_none_or(|al| al.folder || al.is_smart())
        {
            batch.discard_uncommitted(self);
            self.import_leftovers.remove_folder(job.staging().to_path_buf());
            job.finish(serde_json::json!({
                "failed": job.failed.clone(),
                "error": "album must be a regular album",
            }));
            return;
        }
        // The worker prepared against the catalog as it was when it started. Another import may have
        // added the same bytes since (`temporary_sources`: the commit finds those copies again and removes them), or a
        // photo a download matched may be gone (it is prepared again, or its only bytes would go with the staging).
        opts.temporary_sources = true;
        if let Err(e) = batch.reprepare_vanished_duplicates(self, &opts) {
            log::warn!("import: preparing a vanished duplicate again: {e}");
        }
        let commit0 = self.commits();
        let report = self.execute_fn("library.import", |s| {
            let report = crate::import::commit_prepared(s, &opts, &now, batch)?;
            let report = crate::cmd::library::import_batch_done(s, report, album, album_name.as_deref())?;
            crate::cmd::library::import_finished(s, commit0, report)
        });
        let finished = match report {
            Ok(report) => {
                // the bytes are in the library now; the staged copies have no further use
                let _ = std::fs::remove_dir_all(job.staging());
                serde_json::json!({ "report": report, "failed": job.failed.clone() })
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(job.staging());
                serde_json::json!({ "failed": job.failed.clone(), "error": e.to_string() })
            }
        };
        job.finish(finished);
    }

    /// Stop a running background Immich import (the dialog's Cancel): in-flight transfers stop at
    /// the next chunk, no new file is started, and the finished downloads still join the library.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cancel_immich_import(&mut self) {
        if let Some(job) = self.immich_import.as_mut() {
            job.cancel();
        }
    }

    /// The app is closing: stop a running background Immich import and remove its downloads from
    /// the temp folder, which nothing else would do once the process ends. The workers get `wait`
    /// to stop (a download ends at its next chunk, the commit worker between files); what a commit
    /// worker had copied is checked against the catalog like any abandoned batch, however long that takes, and what it
    /// still holds after the wait is left to the operating system, apart from the staging folder.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn stop_immich_import_at_exit(&mut self, wait: std::time::Duration) {
        let deadline = std::time::Instant::now() + wait;
        if let Some(mut job) = self.immich_import.take()
            && job.finished.is_none()
        {
            job.stop_at_exit(self, deadline);
        }
        while !self.retired_immich.is_empty() && std::time::Instant::now() < deadline {
            self.poll_retired_immich();
            if !self.retired_immich.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        for retired in std::mem::take(&mut self.retired_immich) {
            let _ = std::fs::remove_dir_all(&retired.staging);
        }
        // (no later frame removes what is left)
        self.finish_import_cleanup();
    }

    /// Warnings about the open library not handed out yet: its settings files, an upgrade that
    /// kept the files it was, a lock that couldn't be taken, a saved map source that can't be
    /// used, or a stop that could not be saved (the UI shows each once; the CLI and MCP print them on stderr).
    pub fn take_library_warnings(&mut self) -> Vec<String> {
        self.take_library_notices().into_iter().map(|w| w.text).collect()
    }

    /// [`Session::take_library_warnings`] with what each one is about, so a front end can head it
    /// (issue #5658). Shares the same cursor: each warning is handed out once by either.
    pub fn take_library_notices(&mut self) -> Vec<LibraryWarning> {
        let Some(lib) = self.library.as_mut() else { return vec![] };
        let mut new = lib.settings_warnings[lib.warnings_reported..].to_vec();
        lib.warnings_reported = lib.settings_warnings.len();
        if let Some(warning) = lib.carried_prep_stop_warning.take()
            && !new.contains(&warning)
        {
            new.push(warning);
        }
        new
    }

    /// Make room for the previews being prepared and those a previous build left on disk.
    /// In particular the grid can write thumbnails before the loupe first reports its size.
    pub fn automatic_cache_bytes(&self) -> u64 {
        let edge = self.prep.prepared.iter().map(|p| p.edge).fold(self.loupe_edge.max(self.prep.largest_loupe), usize::max);
        let photos = self.catalog.len();
        let browsing = crate::media::preview_extra_bytes(crate::cmd::previews::preview_step(edge)).saturating_mul(photos as u64);
        let reserved = self.prep.reservations.iter().fold(self.prep.retained_extra, |bytes, b| bytes.saturating_add(b.sizes.planned));
        crate::media::disk_cache_bytes(photos, browsing.max(reserved))
    }

    /// A cache hint is not a user edit. Keep it in memory for the next preferences
    /// write if this one fails, without losing an earlier error or blocking a switch.
    pub(crate) fn save_preview_sizes(&mut self) {
        if self.library.as_ref().is_some_and(|l| l.on_disk)
            && let Err(e) = self.save_prefs_or_undo(|_| {})
        {
            log::warn!("preview cache: {e}");
        }
    }

    /// Release temporary space once the last lane stops. A failed photo or a late
    /// cancel doesn't remove the views the build already wrote.
    pub(crate) fn finish_preview_budget(&mut self) {
        self.release_preview_budget(false);
    }

    fn release_preview_budget(&mut self, leaving: bool) {
        use std::sync::atomic::Ordering;
        let before = self.prep.reservations.len();
        self.prep.reservations.retain(|b| {
            if !b.finished.load(Ordering::Acquire) {
                if !leaving {
                    return true;
                }
                b.stop_view_writes();
            }
            false
        });
        let finished = before != self.prep.reservations.len();
        if (finished || leaving) && self.refresh_preview_sizes() {
            self.save_preview_sizes();
        }
        if finished {
            self.fit_disk_cache();
        }
    }

    /// A smaller window doesn't shrink the previews browsing already put on disk.
    pub fn note_loupe_edge(&mut self, edge: usize) {
        self.loupe_edge = edge;
        let previous = self.prep.largest_loupe;
        self.prep.largest_loupe = previous.max(edge);
        if self.cache_mb == 0 && crate::cmd::previews::preview_step(previous) < crate::cmd::previews::preview_step(edge) {
            self.fit_disk_cache();
        }
    }

    /// The preview cache budget in bytes. An explicit size always wins.
    pub fn cache_bytes(&self) -> u64 {
        if self.cache_mb == 0 { self.automatic_cache_bytes() } else { u64::from(self.cache_mb) << 20 }
    }

    /// Bring the disk cache's budget up to date with the library (photos were added since it was
    /// set): cheap, nothing is read or written. Called before previews are built, so it also
    /// looks at the drive's free space when that is due ([`Session::check_disk_space`]).
    pub fn fit_disk_cache(&mut self) {
        let want = self.cache_bytes();
        if let Some(d) = self.media.rendered.disk()
            && d.budget() != want
        {
            d.set_budget(want);
        }
        self.check_disk_space(false);
    }

    /// Change the thumbnail disk cache budget (MB, 0 = default) in place: the cached thumbnails
    /// stay (the next write trims to the new size), and so do the textures shown from them.
    /// Saved with the library preferences.
    pub fn set_cache_mb(&mut self, mb: u32) -> Result<()> {
        let was_explicit = self.cache_mb != 0;
        self.cache_mb = mb;
        if was_explicit && mb == 0 {
            // Save the need to check along with the mode if the last writer hasn't finished.
            if !self.prep.reservations.is_empty() && self.prep.retained_extra != 0 {
                self.prep.verify_on_automatic = true;
            }
            self.refresh_preview_sizes();
        }
        if let Some(lib) = self.library.as_ref().filter(|l| l.on_disk) {
            let (dir, gate) = (lib.thumbs_dir(), disk_gate(lib.folder.as_ref()));
            self.media.set_disk_cache_bytes(&dir, self.cache_bytes(), gate);
        }
        self.save_prefs()
    }

    /// Save, then compact after a change that shrinks the catalog considerably. Compaction is
    /// normally background work natively. A deferred copy repair is installed synchronously.
    /// Errors are logged and reported like other persistence errors (nothing is lost).
    pub fn compact_soon(&mut self) {
        if let Err(e) = self.persist() {
            log::error!("library: {e}");
            return;
        }
        if self.interaction.is_some() {
            return;
        }
        let Some(lib) = self.library.as_mut() else { return };
        if let Err(e) = lib.journal.snapshot_in_background_mut(&mut self.catalog) {
            log::error!("library: compaction: {e}");
            lib.last_error = Some(format!("compaction: {e}"));
        }
        note_upgrade_kept(lib);
    }

    /// Protect presets in preferences as well as smart albums in the log. On a
    /// library that could not upgrade at open, try before changing either one.
    /// A failed upgrade then leaves the log available for older-format edits.
    pub(crate) fn prepare_filter_save(&mut self, filter: &lightcraft_catalog::Filter) -> Result<()> {
        self.prepare_upgrade(|journal| journal.needs_snapshot_for_filter(filter))
    }

    /// Check before writing DNGs. An unavailable upgrade must not strand later edits in memory.
    pub(crate) fn prepare_dng_save(&mut self) -> Result<()> {
        self.prepare_upgrade(Journal::needs_snapshot_for_dng_origin)
    }

    /// Check before giving a photo a country code. An unavailable upgrade must not strand later edits in memory.
    pub(crate) fn prepare_country_code_save(&mut self) -> Result<()> {
        self.prepare_upgrade(Journal::needs_snapshot_for_country_code)
    }

    /// [`Session::prepare_country_code_save`] when `ops` add a photo that has a code (an import's metadata preset
    /// gave it one), and [`Session::prepare_dng_save`] when they record what a DNG was converted from.
    pub(crate) fn prepare_additions(&mut self, ops: &[Op]) -> Result<()> {
        let adds = |of: fn(&lightcraft_catalog::Photo) -> bool| ops.iter().any(|op| matches!(op, Op::AddPhoto { photo } if of(photo)));
        if adds(|p| !p.meta.country_code.is_empty()) {
            self.prepare_country_code_save()?;
        }
        // (an import records it on a new photo, or on a deleted one it restores)
        if adds(|p| p.dng_origin.is_some()) || ops.iter().any(|op| matches!(op, Op::SetDngOrigin { origin: Some(_), .. })) {
            self.prepare_dng_save()?;
        }
        Ok(())
    }

    fn prepare_upgrade(&mut self, needed: impl Fn(&Journal) -> bool) -> Result<()> {
        let Some(lib) = self.library.as_mut().filter(|lib| needed(&lib.journal)) else { return Ok(()) };
        // (asked again: it may have been finished just now)
        if polled_upgrade_under_way(lib) && needed(&lib.journal) {
            return Err(refused_while_upgrading());
        }
        self.persist()?;
        if let Some(lib) = self.library.as_mut()
            && needed(&lib.journal)
        {
            let saved = snapshot_for_upgrade(&mut lib.journal, &mut self.catalog, 0, self.interaction.as_ref());
            note_upgrade_kept(lib);
            saved?;
        }
        Ok(())
    }

    /// A snapshot can repair a family while an Undo or Redo entry is held outside its stack.
    /// Reconcile the entry when replaying it, before applying it to the catalog or logging it.
    pub(crate) fn reconcile_copy_history(&self, entry: &mut UndoEntry) {
        let Some(lib) = self.library.as_ref() else { return };
        let owners = lib.journal.repaired_copy_owners();
        if owners.is_empty() {
            return;
        }
        let promoted_owner = |missing| owners.get(&missing).copied().filter(|_| self.catalog.photo(missing).is_none());
        for op in std::iter::once(&mut entry.op).chain(&mut entry.retry_inverse) {
            repoint_copy_history(op, &promoted_owner);
        }
    }

    /// Upgrade a library in an older format for a copy or move with `opts`, on the snapshot's own thread:
    /// [`crate::import::ImportJob::new`] would otherwise do it, and keep its caller waiting for the drive. A deferred
    /// copy repair is installed synchronously. Ask until this method says `true`: nothing (more) to upgrade.
    /// `started` is the caller's to keep meanwhile, `false` at first. An error is why the library can't be upgraded
    /// now, or its log not reset after that; asked anew, it is tried again.
    pub fn upgrade_for_import(&mut self, opts: &crate::import::ImportOptions, started: &mut bool) -> Result<bool> {
        // (one that was under way already is waited for like its own)
        *started |= self.upgrade_under_way_for(opts);
        let Some(lib) = self.library.as_mut() else { return Ok(true) };
        if *started {
            lib.upgrade_polled = true;
            // (it is done once the log is reset too: until then the drive keeps whoever closes the library waiting)
            if polled_upgrade_under_way(lib) {
                return Ok(false);
            }
            *started = false;
            // (the frame's own save may have been the one to find out: the journal keeps the reason)
            if let Some(why) = lib.journal.upgrade_error() {
                return Err(EngineError::Other(why.into()));
            }
        }
        if !crate::import::needs_upgrade(self, opts) {
            return Ok(true);
        }
        let Some(lib) = self.library.as_mut() else { return Ok(true) };
        // the snapshot is of what the log has, and never of a preview: a change that isn't saved yet goes first
        if !self.pending_log.is_empty() || self.interaction.is_some() {
            return lib.unsaved_error.clone().map_or(Ok(false), |why| Err(EngineError::NotSaved(why)));
        }
        let begun = lib.journal.snapshot_in_background_mut(&mut self.catalog);
        note_upgrade_kept(lib);
        begun?;
        *started = true;
        lib.upgrade_polled = true;
        Ok(!lib.journal.snapshot_running())
    }

    /// Whether an upgrade is under way that a copy or move with `opts` has to wait for, whatever started it: also while only
    /// the log is still to be reset, when the library is in the new format already.
    pub fn upgrade_under_way_for(&self, opts: &crate::import::ImportOptions) -> bool {
        self.library.as_ref().is_some_and(|lib| lib.journal.upgrade_running()) && crate::import::needs_newer_format(self, opts)
    }

    /// Whether the library is being upgraded from an older format on the snapshot's own thread: until that is done, a
    /// switch to another library would wait for the drive. Never waits.
    pub fn upgrade_under_way(&mut self) -> bool {
        let Some(lib) = self.library.as_mut() else { return false };
        poll_compaction(lib);
        lib.journal.upgrade_running()
    }

    /// Compact the log into a snapshot now.
    pub fn compact_library(&mut self) -> Result<()> {
        if self.library.as_mut().is_some_and(polled_upgrade_under_way) {
            return Err(refused_while_upgrading());
        }
        self.persist()?;
        if self.interaction.is_some() {
            return Err(EngineError::Other("can't compact during an interaction".into()));
        }
        if let Some(lib) = self.library.as_mut() {
            let snapshot = lib.journal.snapshot_mut(&mut self.catalog);
            note_upgrade_kept(lib);
            snapshot?;
        }
        Ok(())
    }
}

/// The warning for a library opened without its one-program-at-a-time lock (issue #171): its
/// file system can't lock `catalog.lock` (some network shares), or a link or a folder is at that
/// name (issue #2552). It opens anyway, as documented — refusing would lock the user out — but the
/// user must learn that a second program could open it, and in the second case what to remove.
fn unlocked_warning(lock: Option<&LibraryLock>) -> Option<String> {
    lock.filter(|l| !l.held()).map(|l| {
        if l.refused_entry() {
            return "This library is open without protection against a second program: its catalog.lock is a link, a folder \
                    or something else that isn't a regular file, so LightCraft won't lock it. Remove it and open the library \
                    again. Until then, use it in one LightCraft app or command at a time, or changes made in one of them can \
                    be lost."
                .to_string();
        }
        "This library could not be locked (its catalog.lock file can't be locked where it is stored, e.g. on some network \
         shares), so it is open without protection against a second program: use it in one LightCraft app or command at \
         a time, or changes made in one of them can be lost."
            .to_string()
    })
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    /// A library's background preparation value this build doesn't know reads as none (the
    /// app-wide settings apply) and keeps the rest of `prefs.json`.
    #[test]
    fn an_unknown_background_preparation_value_keeps_the_other_prefs() {
        let v = serde_json::json!({"cacheMb": 77, "prep": {"culling": {"scope": "someday"}}});
        let read: PrefsFile = serde_json::from_value(v).unwrap();
        assert!(read.prep.is_none());
        assert_eq!(read.cache_mb, 77);
    }

    /// `--library <dir>/catalog.snap` failed with the OS's "File exists" (creating a folder over
    /// the file); it opens the library that file belongs to.
    #[test]
    fn a_librarys_own_file_opens_its_folder_and_any_other_file_is_a_clear_error() {
        let dir = std::env::temp_dir().join(format!("lc-resolve-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&dir, false).unwrap();
        s.close_library().unwrap();
        drop(s);
        assert!(is_library(&dir));
        let snap = dir.join(lightcraft_catalog::journal::SNAPSHOT);
        assert_eq!(resolve_dir(&snap).unwrap(), dir);
        let mut s = Session::new().with_fs();
        s.open_library(&snap, false).unwrap();
        assert_eq!(s.library.as_ref().map(|l| l.dir.clone()), Some(dir.clone()));
        drop(s);

        let other = dir.join("notes.txt");
        std::fs::write(&other, b"x").unwrap();
        let e = Session::new().with_fs().open_library(&other, false).err().unwrap().to_string();
        assert!(e.contains("is a file"), "{e}");
        assert!(!e.contains("File exists"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A library's settings files (`presets.json`, `view.json`, `prefs.json`) name the folder that
    /// holds them, like its catalog files do.
    #[test]
    fn a_library_settings_file_opens_its_folder() {
        let dir = std::env::temp_dir().join(format!("lc-resolve-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["presets.json", "view.json", "prefs.json", "PREFS.JSON"] {
            let file = dir.join(name);
            std::fs::write(&file, b"{}").unwrap();
            assert_eq!(resolve_dir(&file).ok(), Some(dir.clone()), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opening a library session with a settings file path (`presets.json`, `view.json`, `prefs.json`)
    /// opens the library folder that holds them, the same as opening its catalog files do.
    #[test]
    fn opening_a_library_via_a_settings_file_opens_the_library_folder() {
        let dir = std::env::temp_dir().join(format!("lc-open-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&dir, false).unwrap();
        s.close_library().unwrap();
        drop(s);
        assert!(is_library(&dir));
        for name in ["presets.json", "view.json", "prefs.json", "PREFS.JSON"] {
            std::fs::write(dir.join(name), b"{}").unwrap();
            let mut s = Session::new().with_fs();
            s.open_library(dir.join(name), false).unwrap();
            assert_eq!(s.library.as_ref().map(|l| l.dir.clone()), Some(dir.clone()), "{name}");
            s.close_library().unwrap();
            drop(s);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A host that ends the process without destructors releases the lock by hand: the owner note
    /// goes and another opener is let in, while the session keeps its library.
    #[test]
    fn release_library_lock_removes_the_owner_note() {
        let dir = std::env::temp_dir().join(format!("lc-release-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&dir, false).unwrap();
        s.close_library().unwrap();
        assert!(dir.join(lightcraft_catalog::lock::OWNER).exists(), "close_library keeps the lock");
        assert!(matches!(LibraryLock::acquire(&dir, "other"), Err(lightcraft_catalog::lock::LockError::InThisProcess(_))));
        s.release_library_lock();
        assert!(!dir.join(lightcraft_catalog::lock::OWNER).exists());
        drop(LibraryLock::acquire(&dir, "other").unwrap());
        s.release_library_lock();
        assert!(s.library.is_some(), "the library stays open");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `check_library` refuses what `open_library` would, without touching the open library.
    #[test]
    fn check_library_refuses_locked_libraries_files_and_lightroom_catalogs() {
        let dir = std::env::temp_dir().join(format!("lc-check-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&b).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&b, false).unwrap();
        s.close_library().unwrap();
        s.open_library(&a, false).unwrap();
        assert_eq!(s.check_library(&a).unwrap(), a, "the open library keeps its lock");
        assert_eq!(s.check_library(&b).unwrap(), b);
        assert_eq!(s.check_library(dir.join("new")).unwrap(), dir.join("new"));
        assert!(!dir.join("new").exists(), "nothing created");
        let held = LibraryLock::acquire(&b, "other").unwrap();
        assert!(matches!(s.check_library(&b), Err(EngineError::LibraryInUse(_))));
        drop(held);
        assert!(s.check_library(&b).is_ok(), "the probe released its lock");
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert!(s.check_library(dir.join("notes.txt")).is_err());
        std::fs::write(dir.join("Cat.lrcat"), b"x").unwrap();
        assert!(matches!(s.check_library(dir.join("Cat.lrcat")), Err(EngineError::LightroomCatalog { .. })));
        assert!(s.library.as_ref().is_some_and(|l| l.dir == a));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_standalone_settings_file_is_not_opened_as_a_library() {
        let dir = std::env::temp_dir().join(format!("lc-standalone-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prefs.json");
        std::fs::write(&file, b"{}").unwrap();
        let mut s = Session::new().with_fs();
        let res = s.open_library(&file, false);
        assert!(res.is_err(), "a standalone settings file must not be adopted as a library: {res:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
