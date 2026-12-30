#[cfg(target_os = "linux")]
use super::colord;
use super::platform::{explorer_select_command, file_dialog};
use super::prefs::display_profile_dir;
#[cfg(windows)]
use super::win_screen_profile;
use super::{Launch, LibraryProblem, Services, Session, appearance, editors};
#[cfg(target_os = "macos")]
use super::{keep_awake, reduce_motion, screen_profile};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use lightcraft_ui_egui::ScreenProfile;

/// Storage Craft, with linked copies kept beside the settings. `STORAGE_CRAFT_ORIGIN` names another server for
/// development; the client accepts plain HTTP only from this computer. Off in runs that keep no settings.
fn storage_craft() -> Option<lightcraft_storage::Options> {
    if std::env::var_os("LIGHTCRAFT_NO_PREFS").is_some() {
        return None;
    }
    Some(lightcraft_storage::Options {
        origin: std::env::var("STORAGE_CRAFT_ORIGIN").unwrap_or_else(|_| "https://storage.craft.ing".into()),
        app: "lightcraft".into(),
        callback: "/storage/callback".into(),
        folder: lightcraft_engine::config::config_dir()?.join("Storage Craft"),
        page: Default::default(),
    })
}

/// The platform services; `cc` is the window the file dialogs belong to (its `egui_ctx` repaints
/// when a dialog closes), and `log_file` is for Help ▸ Open Log Folder.
pub(crate) fn services(cc: &eframe::CreationContext<'_>, log_file: Option<&std::path::Path>) -> Services {
    let ctx = cc.egui_ctx.clone();
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows"))]
    super::platform::set_dialog_parent(cc);
    Services {
        local_places: None,
        copy_file_paths: None,
        // Commands' file dialogs run on their own thread (#191): a dialog on the UI thread
        // stopped the window answering the compositor, which then reported the app as hung.
        picker: Some(Box::new(move |req: lightcraft_ui_egui::pick::PickRequest| {
            use lightcraft_ui_egui::pick::PickKind;
            let (tx, rx) = std::sync::mpsc::channel();
            let repaint = ctx.clone();
            // made here, on the main thread, for the macOS menu bar
            let mut d = file_dialog();
            std::thread::Builder::new()
                .name("file-dialog".into())
                .spawn(move || {
                    if let Some(t) = &req.title {
                        d = d.set_title(t);
                    }
                    if let Some((name, exts)) = &req.filter {
                        d = d.add_filter_nocase(name.clone(), exts);
                    }
                    if let Some(n) = &req.file_name {
                        d = d.set_file_name(n);
                    }
                    let s = |p: std::path::PathBuf| p.to_string_lossy().to_string();
                    let paths: Vec<String> = match req.kind {
                        PickKind::Files => d.pick_files().unwrap_or_default().into_iter().map(s).collect(),
                        PickKind::File => d.pick_file().map(s).into_iter().collect(),
                        PickKind::Folder => d.pick_folder().map(s).into_iter().collect(),
                        PickKind::Save => d.save_file().map(s).into_iter().collect(),
                    };
                    // the app may have quit meanwhile: nobody to tell
                    let _ = tx.send(paths);
                    repaint.request_repaint();
                })
                .map_err(|e| format!("could not start the file dialog: {e}"))?;
            Ok(rx)
        })),
        log_file: log_file.map(|p| p.display().to_string()),
        pick_lightroom_catalog: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Import Lightroom Catalog"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Lightroom Classic Catalog"), &["lrcat", "zip"])
                .pick_file()
                .map(|p| p.to_string_lossy().to_string())
        })),
        pick_folder: Some(Box::new(|| {
            file_dialog().set_title(lightcraft_ui_egui::i18n::tr("Open Library")).pick_folder().map(|p| p.to_string_lossy().to_string())
        })),
        #[cfg(target_os = "linux")]
        open_model_folder: Some(std::sync::Arc::new(|path: &str| {
            let mut cmd = std::process::Command::new("xdg-open");
            crate::window_gpu::strip_relaunch_env(&mut cmd);
            cmd.arg(path)
                .status()
                .map_err(|e| e.to_string())
                .and_then(|s| if s.success() { Ok(()) } else { Err(format!("opening folder failed: {s}")) })
        })),
        open_with: Some(Box::new(editors::open_with)),
        open_all_with: Some(Box::new(editors::open_all_with)),
        check_editor: Some(Box::new(editors::check)),
        storage_craft: storage_craft(),
        open_url: Some(Box::new(|url: &str| super::platform::open_url(url))),
        reveal: Some(Box::new(|path: &str| {
            if cfg!(any(target_os = "linux", target_os = "freebsd")) {
                return super::platform::linux_reveal_one(path);
            }
            let status = if cfg!(target_os = "macos") {
                let mut cmd = std::process::Command::new("open");
                crate::window_gpu::strip_relaunch_env(&mut cmd);
                cmd.args(["-R", path]).status()
            } else if cfg!(target_os = "windows") {
                explorer_select_command(path).status()
            } else {
                let dir = std::path::Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_else(|| ".".into());
                let mut cmd = std::process::Command::new("xdg-open");
                crate::window_gpu::strip_relaunch_env(&mut cmd);
                cmd.arg(dir).status()
            };
            status
                .map_err(|e| e.to_string())
                .and_then(|s| if s.success() || cfg!(target_os = "windows") { Ok(()) } else { Err(format!("reveal failed: {s}")) })
        })),
        reveal_many: if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            Some(std::sync::Arc::new(|paths: &[String]| super::platform::linux_reveal_files(paths)))
        } else {
            None
        },
        pick_files: Some(Box::new(|| {
            file_dialog()
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Photos"), lightcraft_engine::import::EXTENSIONS)
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        })),
        pick_denoise_model: Some(Box::new(|allow_archive| {
            let dialog = file_dialog();
            let dialog = if allow_archive {
                dialog.add_filter_nocase(lightcraft_ui_egui::i18n::tr("Denoise model"), &["onnx", "dtmodel"])
            } else {
                dialog.add_filter_nocase(lightcraft_ui_egui::i18n::tr("ONNX model"), &["onnx"])
            };
            dialog.pick_file().map(|p| vec![p.to_string_lossy().into_owned()]).unwrap_or_default()
        })),
        pick_preset_files: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Import Presets"))
                .add_filter_nocase(
                    lightcraft_ui_egui::i18n::tr("Presets & Profiles"),
                    &["lcpreset", "xmp", "lrtemplate", "zip", "dng", "lmp", "mplumpack", "cube"],
                )
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        })),
        pick_model_file: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Add a Face Recognition Model"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Face models (ONNX)"), &["onnx"])
                .pick_file()
                .map(|p| vec![p.to_string_lossy().to_string()])
                .unwrap_or_default()
        })),
        pick_tracklog: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Auto-Tag from Tracklog"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("GPS Track Log"), &["gpx"])
                .pick_file()
                .map(|p| vec![p.to_string_lossy().to_string()])
                .unwrap_or_default()
        })),
        // macOS doesn't colour-manage the window: previews follow the screen's profile (#787)
        #[cfg(target_os = "macos")]
        screen_profile: Some(ScreenProfile::Poll(Box::new(|| screen_profile::icc().map(std::sync::Arc::new)))),
        // Follow System Settings ▸ Accessibility ▸ Display ▸ Reduce motion until the user chooses
        #[cfg(target_os = "macos")]
        system_reduce_motion: Some(Box::new(reduce_motion::system)),
        #[cfg(not(target_os = "macos"))]
        system_reduce_motion: None,
        // Linux: the profile the desktop assigns in colord, read off the UI thread
        #[cfg(target_os = "linux")]
        screen_profile: Some(ScreenProfile::Watch(colord::service(cc.egui_ctx.clone()))),
        // Windows: the profile it uses for the window's monitor, unless it colour-manages the
        // desktop itself (HDR, Auto Color Management)
        #[cfg(windows)]
        screen_profile: win_screen_profile::service(cc),
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        screen_profile: None,
        // macOS: a running job keeps the Mac awake and the window out of App Nap
        #[cfg(target_os = "macos")]
        keep_awake: Some(keep_awake::service()),
        #[cfg(not(target_os = "macos"))]
        keep_awake: None,
        pick_display_profile: Some(Box::new(|| {
            let mut d = file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Choose Monitor Profile"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("ICC Profiles"), &["icc", "icm"]);
            if let Some(dir) = display_profile_dir() {
                d = d.set_directory(dir);
            }
            d.pick_file().map(|p| vec![p.to_string_lossy().to_string()]).unwrap_or_default()
        })),
        save_preset_file: Some(Box::new(|name: &str| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr_ctx(lightcraft_ui_egui::i18n::DEVELOP_PRESETS_CONTEXT, "Export Presets"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("LightCraft Preset"), &["lcpreset"])
                .set_file_name(name)
                .save_file()
                .map(|p| p.to_string_lossy().to_string())
        })),
        pick_keyword_list: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Import Keywords"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Keyword Lists"), &["txt", "utf8"])
                .pick_file()
                .map(|p| vec![p.to_string_lossy().to_string()])
                .unwrap_or_default()
        })),
        save_keyword_list: Some(Box::new(|name: &str| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Export Keywords"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Keyword Lists"), &["txt"])
                .set_file_name(name)
                .save_file()
                .map(|p| p.to_string_lossy().to_string())
        })),
        pick_curve_preset_files: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Import Point Curve Presets"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Point Curve Presets"), &["lccurve", "json"])
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        })),
        save_curve_preset_file: Some(Box::new(|name: &str| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Export Point Curve Presets"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Point Curve Presets"), &["lccurve"])
                .set_file_name(name)
                .save_file()
                .map(|p| p.to_string_lossy().to_string())
        })),
        pick_slideshow_templates: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Import Slideshow Templates"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Slideshow Templates"), &["json"])
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        })),
        save_slideshow_template: Some(Box::new(|name: &str| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Export Slideshow Template"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Slideshow Templates"), &["json"])
                .set_file_name(name)
                .save_file()
                .map(|p| p.to_string_lossy().to_string())
        })),
        pick_print_templates: Some(Box::new(|| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Import Print Templates"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Print Templates"), &[lightcraft_engine::print::template::FILE_EXT])
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        })),
        save_print_template: Some(Box::new(|name: &str| {
            file_dialog()
                .set_title(lightcraft_ui_egui::i18n::tr("Export Print Template"))
                .add_filter_nocase(lightcraft_ui_egui::i18n::tr("Print Templates"), &[lightcraft_engine::print::template::FILE_EXT])
                .set_file_name(name)
                .save_file()
                .map(|p| p.to_string_lossy().to_string())
        })),
        // atomic (temp file + sync + rename): a failed write never leaves a truncated file
        publish_new: lightcraft_engine::export::Disk::native().publish_new,
        write_shared: Some(std::sync::Arc::new(lightcraft_engine::export::write_file)),
        write: Some(Box::new(lightcraft_engine::export::write_file)),
        write_new: Some(Box::new(lightcraft_engine::export::write_file_new)),
        png: Some(Box::new(|img: &lightcraft_raster::Rgba8| {
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &lightcraft_codecs::EncodeMeta::default()).unwrap_or_default()
        })),
        // the library is a folder on disk: backed up with the user's other files
        backup_library: None,
        restore_library: None,
        system_theme: appearance::service(),
    }
}

/// The library session with the folders face models (`<config>/models`) and slideshow templates
/// (`<config>/slideshow-templates`) are kept in. With [`Launch::Ask`] no library is opened yet:
/// the window lists the recent ones.
pub(crate) fn open_session(in_memory: bool, launch: &Launch, seed_demo: bool) -> (Session, Option<LibraryProblem>) {
    open_session_with_servers(in_memory, launch, seed_demo, None)
}

/// [`open_session`], reading the Photo Servers from `immich_store` instead of the per-user settings file when it is given
/// (tests, so they never read the real file).
pub(crate) fn open_session_with_servers(
    in_memory: bool,
    launch: &Launch,
    seed_demo: bool,
    immich_store: Option<std::path::PathBuf>,
) -> (Session, Option<LibraryProblem>) {
    let (mut s, problem) = match launch {
        Launch::Ask => (Session::new().with_fs().with_default_denoise_models().with_default_map_cache().with_system_clock(), None),
        Launch::Open { dir, remembered, .. } => open_library_session(in_memory, dir.clone(), *remembered, seed_demo),
    };
    // lens profiles from the app's own lensfun copy, offered on the first launch (not for a throwaway session)
    if !in_memory {
        s = s.with_default_lens_database().with_lens_auto_download();
    }
    s.face_models_dir = lightcraft_engine::config::default_face_models_dir();
    s.slide_templates_dir = lightcraft_engine::config::config_dir().map(|d| d.join(lightcraft_engine::slide_template::DIR_NAME));
    // Control requests are answered on the UI thread: Add to Apple Photos must not wait there
    s.apple_photos_background = true;
    // The Photo Servers are per-user settings, not the library's: a session that opens no library (the launch that asks,
    // `--memory`, a library that failed to open) lists and offers them as well. Opening a library loads them too.
    if immich_store.is_some() {
        s.immich_store = immich_store;
    }
    s.load_immich();
    (s, problem)
}

/// The persistent library session, or with `--memory` an in-memory one (demo photos).
///
/// If the library can't be opened the session is empty and in memory — never seeded with the
/// demo photos, never written anywhere — and the problem is returned: the window then says so
/// and offers Try Again / Choose Another Library… / Continue Without Saving / Quit (issue #100).
/// So is a `remembered` library (the one last opened) that isn't there any more: opening would
/// make a new, empty one in its place, e.g. on an unmounted drive's path (issue #3239).
fn open_library_session(in_memory: bool, dir: Option<std::path::PathBuf>, remembered: bool, seed_demo: bool) -> (Session, Option<LibraryProblem>) {
    if in_memory {
        return (
            if seed_demo { Session::with_demo() } else { Session::new() }
                .with_fs()
                .with_default_denoise_models()
                .with_default_map_cache()
                .with_system_clock(),
            None,
        );
    }
    let unopened = || Session::new().with_fs().with_default_denoise_models().with_default_map_cache().with_system_clock();
    let Some(dir) = dir else {
        log::warn!("no library location (set --library or LIGHTCRAFT_LIBRARY)");
        return (unopened(), Some(LibraryProblem::new("", "There is no home folder to keep the library in. Choose a folder for it.")));
    };
    if remembered && let Some(why) = lightcraft_ui_egui::panels::library_problem::missing_library_reason(&dir) {
        log::error!("library {} can't be opened: {why}", dir.display());
        // Try Again must not make one there either (an empty mount point, issue #3239)
        return (unopened(), Some(LibraryProblem { existing_only: true, ..LibraryProblem::new(dir.to_string_lossy(), why) }));
    }
    let t0 = std::time::Instant::now();
    let mut s = Session::new().with_fs().with_default_denoise_models().with_default_map_cache().with_system_clock();
    match s.open_library(&dir, seed_demo && !remembered) {
        Ok(r) => {
            let (replayed, torn) = (r.replayed, r.torn_bytes);
            log::info!(
                "library {}: {} photos, {replayed} log records replayed{} ({:.1} ms)",
                dir.display(),
                s.catalog.len(),
                if torn > 0 { ", torn tail repaired" } else { "" },
                t0.elapsed().as_secs_f64() * 1000.0
            );
            (s, None)
        }
        Err(e) => {
            log::error!("can't open library {}: {e}", dir.display());
            (unopened(), Some(LibraryProblem::new(dir.to_string_lossy(), e.to_string())))
        }
    }
}
