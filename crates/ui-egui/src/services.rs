use super::{Session, Value, pick};

pub type PickFiles = Box<dyn FnMut() -> Vec<String>>;

/// Start the clipboard write on the button gesture and report its outcome to the dialog.
pub type CopyFilePaths = Box<dyn Fn(&[String], Box<dyn FnOnce(bool)>)>;

/// A save dialog: suggested file name → chosen path (`None` = cancelled).
pub type SaveFile = Box<dyn FnMut(&str) -> Option<String>>;

pub type WriteFn = Box<dyn FnMut(&str, &[u8]) -> Result<(), String>>;

/// A writer other threads can use (background export).
pub type SharedWrite = std::sync::Arc<dyn Fn(&str, &[u8]) -> Result<(), String> + Send + Sync>;

pub type PngEncode = Box<dyn Fn(&lightcraft_raster::Rgba8) -> Vec<u8>>;

/// A model chooser, with an option to include legacy archives.
pub type PickModelFile = Box<dyn FnMut(bool) -> Vec<String>>;

/// A folder chooser (`None` = cancelled).
pub type PickFolder = Box<dyn FnMut() -> Option<String>>;

/// Reveal one path in the system file manager, on the calling thread: Finder (`open -R`) and
/// Explorer select a file or folder in its parent; on Linux a file is selected through the
/// file manager's `FileManager1` service, or its folder opens, and a folder opens itself.
pub type RevealFn = Box<dyn FnMut(&str) -> Result<(), String>>;

/// What a [`RevealManyFn`] could show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Revealed {
    /// Every path is shown: selected in the file manager, or in the one folder that opened.
    All,
    /// The file manager could not select the files, so only `folder` opened: `missed` of the
    /// paths are in other folders and are not shown.
    OneFolder { folder: String, missed: usize },
}

/// Reveal several paths at once (Linux `FileManager1.ShowItems` selects them in one window).
/// Runs on a worker thread (the D-Bus call and a fallback opener can each take seconds), so it
/// is thread-safe; the UI shows its error, or the paths it could not show, as a toast. None
/// where the host only reveals one path via [`Services::reveal`].
pub type RevealManyFn = std::sync::Arc<dyn Fn(&[String]) -> Result<Revealed, String> + Send + Sync>;

/// Open a URL in the user's browser.
pub type OpenUrlFn = Box<dyn FnMut(&str) -> Result<(), String>>;

/// Open a file in an application (`app` = "" for the system's default one).
pub type OpenWithFn = Box<dyn FnMut(&str, &str) -> Result<(), String>>;

/// Open several files with one start of an application (`app` as for [`OpenWithFn`]).
pub type OpenAllWithFn = Box<dyn FnMut(&[String], &str) -> Result<(), String>>;

/// Linux model-folder work: wait for the default opener on a background task.
#[cfg(target_os = "linux")]
pub type OpenModelFolderFn = std::sync::Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// The ICC profile used in automatic mode.
pub enum ScreenProfile {
    /// Read the profile on the UI thread at a limited rate.
    Poll(Box<dyn FnMut() -> Option<std::sync::Arc<Vec<u8>>>>),
    /// Enable or pause the host watcher. The host requests a repaint on changes.
    Watch(ScreenProfileWatch),
}

/// Returns the latest profile while enabled. `None` means to use sRGB.
/// Disabling discards the snapshot so re-enabling starts with a fresh read.
pub type ScreenProfileWatch = Box<dyn FnMut(bool) -> Option<std::sync::Arc<Vec<u8>>>>;

/// Told when the work that should keep the machine awake changes: `Some(reason)` while a job the person started runs
/// (the reason names it), `None` once nothing needs it. Answers whether the host now does what was asked. Called on a
/// change, and again (not on every frame) while the answer is `false`, always from the UI thread.
pub type KeepAwakeFn = Box<dyn FnMut(Option<&str>) -> bool>;
/// Whether the system asks for reduced motion (`None`: not known).
pub type SystemReduceMotionFn = Box<dyn FnMut() -> Option<bool>>;

/// Whether an external editor can be started (its name as in [`Services::open_with`]); the
/// error says why not and what to do (e.g. PhotoCraft isn't installed). What it found
/// ([`EditorCheck`]) then opens that action's files.
pub type CheckEditorFn = Box<dyn Fn(&str) -> Result<EditorCheck, String>>;

/// What [`CheckEditorFn`] says about an editor.
pub enum EditorCheck {
    /// Known now: `Some` is the editor it found, which then opens that action's files; `None`
    /// leaves them to [`Services::open_with`] and [`Services::open_all_with`].
    Found(Option<Box<dyn FoundEditor>>),
    /// Known only once a lookup that can take a while has finished (in LightCraft's Flatpak it
    /// asks the computer outside the sandbox, whose disks may be slow to answer): run on a worker
    /// thread, so the window keeps answering, and the action goes on with what it found (#4609).
    Lookup(LookupEditor),
}

/// A slow lookup of an editor ([`EditorCheck::Lookup`]), run on a worker thread: what
/// [`EditorCheck::Found`] would have held, or why the editor can't be started.
pub type LookupEditor = Box<dyn FnOnce() -> Result<Option<Box<dyn FoundEditor>>, String> + Send>;

/// An editor [`CheckEditorFn`] found, kept for one action (Edit In, Open Original) so its files
/// open without looking for the editor again, however many there are: a lookup can be slow (in
/// LightCraft's Flatpak it asks the computer outside the sandbox). Not kept longer, so an editor
/// installed later is found. `Send`: a slow lookup finds it on a worker thread.
pub trait FoundEditor: Send {
    /// Open one file in it (as [`Services::open_with`]).
    fn open(&mut self, path: &str) -> Result<(), String>;
    /// Open several files with one start of it (as [`Services::open_all_with`]).
    fn open_all(&mut self, paths: &[String]) -> Result<(), String>;
    /// Why it can't be given `path` (`None`: it can), told before anything starts, so the other
    /// files of a selection still open (an editor outside LightCraft's Flatpak sandbox can't open
    /// a file only the sandbox has).
    fn refuses(&self, _path: &str) -> Option<String> {
        None
    }
    /// The starts made since the last call whose success shows only a moment later (in
    /// LightCraft's Flatpak an editor outside the sandbox is started through a helper, which
    /// starts at once even when the editor then can't): what waits for that, to be run on a worker
    /// thread. `None` when every start already said whether it worked.
    fn confirm(&mut self) -> Option<ConfirmStarts> {
        None
    }
}

/// Waits (on a worker thread, for a moment) to see whether starts of an editor failed: each that
/// did, with the files it was given and why. The editor itself is never stopped or waited for.
pub type ConfirmStarts = Box<dyn FnOnce() -> Vec<(Vec<String>, String)> + Send>;

/// Something the host does with the session (web: back up or restore the library in browser
/// storage); the work may finish asynchronously.
pub type HostAction = Box<dyn FnMut(&mut Session) -> Result<Value, String>>;

/// The system's dark/light appearance where egui doesn't report one (Linux desktops whose
/// windowing layer says nothing, e.g. many Wayland compositors). The host answers from what it
/// last heard and wakes the UI itself when that changes; it is never polled for changes.
pub type SystemThemeFn = Box<dyn Fn(&egui::Context) -> Option<egui::Theme>>;

/// Platform services injected by the host app (desktop or web).
#[derive(Default)]
pub struct Services {
    /// Local's built-in places as (label, path). None uses the host's home folder.
    pub local_places: Option<Vec<(String, String)>>,
    /// Native file dialogs for commands, shown off the UI thread and answered later
    /// (`pick`; #191). With it, the synchronous pickers below serve only the buttons inside
    /// dialogs; without it (the web, tests) they answer the commands too.
    pub picker: Option<pick::Picker>,
    /// Show an open dialog for photos; returns paths.
    pub pick_files: Option<PickFiles>,
    /// Open a local model. The caller allows a legacy archive only for AI Denoise.
    pub pick_denoise_model: Option<PickModelFile>,
    /// Open dialog for a face model (`.onnx`; Settings ▸ Faces ▸ Add a model file…).
    pub pick_model_file: Option<PickFiles>,
    /// Open dialog for preset files (`.lcpreset`, `.xmp`, `.lrtemplate`, `.zip`, `.dng`, Luminar `.lmp` / `.mplumpack`).
    pub pick_preset_files: Option<PickFiles>,
    /// Open dialog for a GPS track log (`.gpx`; Photo ▸ Metadata ▸ Auto-Tag from Tracklog…).
    pub pick_tracklog: Option<PickFiles>,
    /// Open dialog for a monitor ICC profile (`.icc` / `.icm`; Settings ▸ Display; desktop only).
    pub pick_display_profile: Option<PickFiles>,
    /// The profile of the screen showing the window, used while none is chosen in Settings ▸
    /// Display: macOS's screen profile (its windows aren't colour-managed: issue #787), colord's on
    /// Linux, and on Windows the monitor's (none while Windows colour-manages the desktop itself).
    pub screen_profile: Option<ScreenProfile>,
    /// The system's Reduce Motion setting (macOS), followed while Settings ▸ Interface ▸ Reduce motion
    /// has not been changed by the user; read at most once a second, on frames the app draws (an idle
    /// window notices on its next input), as people switch it while the app runs.
    pub system_reduce_motion: Option<SystemReduceMotionFn>,
    /// Save dialog for an exported `.lcpreset` file.
    pub save_preset_file: Option<SaveFile>,
    /// Open dialog for a keyword list file (`.txt`, Photo Supreme's `.utf8`; File ▸ Import Keywords…).
    pub pick_keyword_list: Option<PickFiles>,
    /// Save dialog for an exported keyword list (File ▸ Export Keywords…).
    pub save_keyword_list: Option<SaveFile>,
    /// Open dialog for point-curve preset files (`.lccurve`).
    pub pick_curve_preset_files: Option<PickFiles>,
    /// Save dialog for an exported `.lccurve` file.
    pub save_curve_preset_file: Option<SaveFile>,
    /// Open dialog for slideshow template files (`.json`; Settings ▸ Slideshow ▸ Templates ▸ Import…).
    pub pick_slideshow_templates: Option<PickFiles>,
    /// Save dialog for an exported slideshow template (`.json`).
    pub save_slideshow_template: Option<SaveFile>,
    /// Open dialog for print template files (`.lcprint`; File ▸ Print… ▸ Templates ▸ Import…).
    pub pick_print_templates: Option<PickFiles>,
    /// Save dialog for an exported print template (`.lcprint`).
    pub save_print_template: Option<SaveFile>,
    /// Browser clipboard access can be denied. The host reports the outcome and offers a file via `write`.
    pub copy_file_paths: Option<CopyFilePaths>,
    pub write: Option<WriteFn>,
    /// Native no-replace group writer. Browser downloads and virtual writers leave this unset.
    pub publish_new: Option<lightcraft_engine::export::PublishNew>,
    /// Create-new writer (never replaces an existing path), for screenshots of destinations that
    /// did not exist when the request was admitted. Required for such captures: falling back to
    /// [`Self::write`] would reopen the admission-to-write race.
    pub write_new: Option<WriteFn>,
    /// Thread-safe writer: with it, UI-started exports run in the background (desktop only).
    pub write_shared: Option<SharedWrite>,
    /// PNG encoder (the host links an image encoder; the UI crate stays codec-free).
    pub png: Option<PngEncode>,
    /// Show a file in the system file manager (desktop only).
    pub reveal: Option<RevealFn>,
    /// Show several paths at once, on a worker thread (desktop only, Linux). Where it is set,
    /// Show in File Manager, Open Log Folder and the sidebar's folder reveal use it, not `reveal`.
    pub reveal_many: Option<RevealManyFn>,
    /// The host's current log file (`<settings>/logs/lightcraft.log`), which Help ▸ Open Log
    /// Folder reveals (#260). None where no log is kept: the web, `--memory`, `LIGHTCRAFT_NO_PREFS`.
    pub log_file: Option<String>,
    /// Choose a folder (Settings → General → Open Library…; desktop only).
    pub pick_folder: Option<PickFolder>,
    /// Open a Lightroom Classic `.lrcat` catalog for read-only import.
    pub pick_lightroom_catalog: Option<PickFolder>,
    /// Open a web link in the browser (Help menu, About, Discord button).
    pub open_url: Option<OpenUrlFn>,
    /// Open a file in an external editor (Edit in External Editor; desktop only).
    pub open_with: Option<OpenWithFn>,
    /// Open several files with one start of the editor (Open Original; desktop only): an editor
    /// that keeps one window takes them all. None = [`Services::open_with`] for each.
    pub open_all_with: Option<OpenAllWithFn>,
    /// Optional worker-safe model-folder opener alongside `open_with` (Linux desktop only).
    #[cfg(target_os = "linux")]
    pub open_model_folder: Option<OpenModelFolderFn>,
    /// Checked before Edit In renders a copy, so a missing editor leaves no copy behind (none =
    /// assume it can).
    pub check_editor: Option<CheckEditorFn>,
    /// File ▸ Back Up Library…: save the whole library (catalog and originals) as one file the
    /// user keeps (web only: there the library lives in browser storage, which the browser may
    /// clear; on the desktop it is a folder backed up like any other).
    pub backup_library: Option<HostAction>,
    /// File ▸ Restore Library from Backup… (web only; keeps the current library).
    pub restore_library: Option<HostAction>,
    /// The system appearance for Appearance Mode ▸ Auto, ahead of egui's own report.
    pub system_theme: Option<SystemThemeFn>,
    /// Keep the system from sleeping or throttling the app while a long job runs (macOS App Nap and idle sleep).
    pub keep_awake: Option<KeepAwakeFn>,
}
