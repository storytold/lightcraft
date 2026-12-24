use super::*;

mod settings_keyboard_contract;

/// #2643: a GPU-resident view is registered with the sampler the renderer chose: nearest
/// magnification and linear minification for a native-resolution photo past 100 %, linear
/// otherwise (before, the window used one linear sampler for every view).
#[test]
fn gpu_views_use_the_sampler_the_renderer_chose() {
    let nearest = egui::TextureOptions { magnification: egui::TextureFilter::Nearest, ..egui::TextureOptions::LINEAR };
    let s = view_sampler(nearest);
    assert_eq!((s.mag_filter, s.min_filter), (eframe::wgpu::FilterMode::Nearest, eframe::wgpu::FilterMode::Linear));
    let s = view_sampler(egui::TextureOptions::LINEAR);
    assert_eq!((s.mag_filter, s.min_filter), (eframe::wgpu::FilterMode::Linear, eframe::wgpu::FilterMode::Linear));
    assert_eq!(s.address_mode_u, eframe::wgpu::AddressMode::ClampToEdge);
}

#[test]
fn no_update_check_is_a_single_launch_option() {
    let parse = |args: &[&str]| {
        let args = args.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
        app_command(&args, false)
    };
    let AppCommand::Start(default) = parse(&["--memory", "Trip"]).unwrap() else { panic!("expected startup options") };
    assert!(!default.skip_update_check);
    assert_eq!(parse(&["--memory", "--no-update-check", "Trip"]).unwrap(), AppCommand::Start(AppOptions { skip_update_check: true, ..default }));
    let AppCommand::Start(positional) = parse(&["--", "--no-update-check"]).unwrap() else { panic!("expected startup options") };
    assert!(!positional.skip_update_check);
    assert_eq!(positional.files, ["--no-update-check"]);
    let AppCommand::Start(library) = parse(&["--library", "--no-update-check"]).unwrap() else { panic!("expected startup options") };
    assert!(!library.skip_update_check);
    assert_eq!(library.library.as_deref(), Some(std::path::Path::new("--no-update-check")));
    assert!(parse(&["--no-update-check=false"]).is_err());
    assert!(HELP.contains("--no-update-check"));
}

#[test]
fn desktop_clear_color_stays_opaque_with_a_modal_open() {
    let mut app = App(
        LightcraftApp::new(Session::new(), Services::default()),
        PrefsWriter::default(),
        None,
        NightlyExit::none(),
        #[cfg(target_os = "macos")]
        None,
    );
    app.0.run("app.settings", serde_json::json!({})).unwrap();
    assert!(app.0.ui.dialog.is_some());
    for visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
        assert_eq!(eframe::App::clear_color(&app, &visuals)[3], 1.0);
    }
}

/// The launch profile hands the files over after `--` (launch_profile::parse): a file named like
/// an option stays a file, and nothing after `--` is read as an option again.
#[test]
fn the_launch_profile_hands_files_over_after_a_double_dash() {
    let args = ["--", "--version", "--library", "--control", "-h", "photo with spaces.dng"].map(String::from);
    assert_eq!(
        app_command(&args, true).unwrap(),
        AppCommand::Start(AppOptions {
            files: ["--version", "--library", "--control", "-h", "photo with spaces.dng"].map(String::from).to_vec(),
            seed_demo: true,
            ..AppOptions::default()
        })
    );
    // Stable and Nightly share the parser: Nightly consumes and ignores --control with its port.
    assert_eq!(
        app_command(&["--control".to_string(), "7000".to_string()], true).unwrap(),
        AppCommand::Start(AppOptions { seed_demo: true, ..AppOptions::default() })
    );
    assert_eq!(
        app_command(&["--control".to_string(), "7000".to_string()], false).unwrap(),
        AppCommand::Start(AppOptions { control: Some("7000".into()), seed_demo: true, ..AppOptions::default() })
    );
    // The queries stay queries, and an unknown option stays a usage error.
    assert_eq!(app_command(&["--version".to_string()], true).unwrap(), AppCommand::Version);
    assert_eq!(app_command(&["-h".to_string()], true).unwrap(), AppCommand::Help);
    assert!(app_command(&["--bogus".to_string()], true).unwrap_err().contains("unknown option `--bogus`"));
}

/// Regression test for the Launcher hand-off from `launch_profile::prepare` through `app_command`:
/// forwarded filenames spelled like options (`--library`, `--memory`, `--control`, etc.) must stay
/// positional file paths, while direct Nightly launches keep normal CLI option parsing.
#[test]
fn launcher_forwarded_option_names_stay_files_from_prepare_through_app_command() {
    let base = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let root = base.join(format!("lc-launcher-forwarded-options-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let root_str = root.to_string_lossy().into_owned();

    let launcher_argv = [
        "--launch-profile",
        craft_nightly::NIGHTLY_V1_CONTRACT,
        "--profile-root",
        &root_str,
        "--",
        "--library",
        "--memory",
        "--control",
        "--version",
        "-h",
        "photo with spaces.dng",
    ]
    .map(std::ffi::OsString::from);

    let launch = launch_profile::prepare(launch_profile::BuildFlavor::NightlyV1, launcher_argv).unwrap();
    assert!(launch.has_launcher_separator());
    let args = launch_app_args(&launch);
    assert_eq!(args.first().map(String::as_str), Some("--"));
    assert_eq!(
        app_command(&args, launch.profile.is_nightly()).unwrap(),
        AppCommand::Start(AppOptions {
            files: ["--library", "--memory", "--control", "--version", "-h", "photo with spaces.dng"].map(String::from).to_vec(),
            library: None,
            in_memory: false,
            control: None,
            seed_demo: true,
            skip_update_check: false,
        })
    );
    let _ = std::fs::remove_dir_all(&root);

    // Direct Nightly launches (no Launcher `--` header) still parse CLI options normally.
    let direct_argv = ["--library", "/tmp/custom-lib", "--no-demo", "--memory", "photo.dng"].map(std::ffi::OsString::from);
    let direct = craft_nightly::parse_startup(
        launch_profile::BuildFlavor::NightlyV1,
        &profile_root::app_profile_spec(),
        direct_argv,
        &craft_nightly::StartupOptions::new(),
    )
    .unwrap();
    assert!(!direct.has_launcher_separator());
    assert_eq!(
        app_command(&launch_app_args(&direct), direct.profile.is_nightly()).unwrap(),
        AppCommand::Start(AppOptions {
            files: vec!["photo.dng".to_string()],
            library: Some(std::path::PathBuf::from("/tmp/custom-lib")),
            in_memory: true,
            control: None,
            seed_demo: false,
            skip_update_check: false,
        })
    );
}

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-app-prefs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn startup_headless(
    tag: &str,
    startup_view: lightcraft_ui_egui::state::StartupView,
    seed_demo: bool,
) -> (std::path::PathBuf, lightcraft_ui_egui::headless::Headless) {
    let root = dir(tag);
    let mut session = Session::new().with_fs();
    session.open_library(root.join("library"), seed_demo).unwrap();
    let mut app = LightcraftApp::new(session, Services::default());
    let mut ui = UiState::default();
    ui.settings.startup_view = startup_view;
    app.ui = ui.sanitized();
    (root, lightcraft_ui_egui::headless::Headless::new(app, [1000.0, 700.0], 1.0))
}

fn startup_png(path: &std::path::Path, seed: u8) -> Vec<u8> {
    let image = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[seed, 40, 90, 255]; 64] };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

fn start_launch_photo(h: &mut lightcraft_ui_egui::headless::Headless, path: &std::path::Path) {
    start_launch_files(&mut h.app, vec![path.to_string_lossy().into_owned()]);
    assert!(h.settle(std::time::Duration::from_secs(30)), "launch import did not settle");
    assert!(h.app.import.is_none(), "launch import completed");
}

fn assert_launch_photo(h: &lightcraft_ui_egui::headless::Headless, name: &str) -> u64 {
    let id = h.app.session.selection.active.expect("launch import selects a photo");
    let photo = h.app.session.catalog.photo(id).expect("selected photo is in the catalog");
    assert_eq!(photo.file_name, name);
    id.0
}

#[test]
fn startup_view_detail_with_new_file() {
    use lightcraft_ui_egui::state::{StartupView, ViewMode};
    let (root, mut h) = startup_headless("startup-detail-new", StartupView::Detail, false);
    let file = root.join("new.png");
    let original = startup_png(&file, 25);

    start_launch_photo(&mut h, &file);

    assert_eq!(h.app.ui.view, ViewMode::Detail);
    assert_eq!(h.app.session.catalog.photos().count(), 1);
    assert_launch_photo(&h, "new.png");
    assert_eq!(std::fs::read(&file).unwrap(), original);
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn startup_view_detail_with_existing_file() {
    use lightcraft_ui_egui::state::{StartupView, ViewMode};
    let (root, mut h) = startup_headless("startup-detail-existing", StartupView::Grid, false);
    let file = root.join("existing.png");
    let original = startup_png(&file, 75);
    start_launch_photo(&mut h, &file);
    let original_id = assert_launch_photo(&h, "existing.png");

    let mut ui = h.app.ui.clone();
    ui.settings.startup_view = StartupView::Detail;
    h.app.ui = ui.sanitized();
    start_launch_photo(&mut h, &file);

    assert_eq!(h.app.ui.view, ViewMode::Detail);
    assert_eq!(h.app.session.catalog.photos().count(), 1, "an existing launch argument is not duplicated");
    assert_eq!(assert_launch_photo(&h, "existing.png"), original_id);
    assert_eq!(std::fs::read(&file).unwrap(), original);
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn startup_view_grid_with_file() {
    use lightcraft_ui_egui::state::{StartupView, ViewMode};
    let (root, mut h) = startup_headless("startup-grid-file", StartupView::Grid, false);
    let file = root.join("grid.png");
    let original = startup_png(&file, 120);

    start_launch_photo(&mut h, &file);

    assert_eq!(h.app.ui.view, ViewMode::PhotoGrid);
    assert_eq!(h.app.session.catalog.photos().count(), 1);
    assert_launch_photo(&h, "grid.png");
    assert_eq!(std::fs::read(&file).unwrap(), original);
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}

/// #6404: a launch with files opens the remembered grid, and keeps it remembered.
#[test]
fn startup_view_grid_with_file_keeps_the_remembered_grid() {
    use lightcraft_ui_egui::state::{StartupView, ViewMode};
    for startup in [StartupView::Grid, StartupView::Last] {
        let (root, mut h) = startup_headless("startup-remembered-grid", startup, false);
        let mut ui = h.app.ui.clone();
        ui.view = ViewMode::SquareGrid;
        ui.last_grid = ViewMode::SquareGrid;
        h.app.ui = ui.sanitized();
        let file = root.join("square.png");
        startup_png(&file, 200);

        start_launch_photo(&mut h, &file);
        h.app.ui.note_grid();

        assert_eq!(h.app.ui.view, ViewMode::SquareGrid, "{startup:?}: the launch opens the remembered grid");
        assert_eq!(h.app.ui.last_grid, ViewMode::SquareGrid, "{startup:?}: the remembered grid is kept");
        drop(h);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn startup_view_without_files_preserves_preferences() {
    use lightcraft_ui_egui::state::{StartupView, ViewMode};
    let (root, mut h) = startup_headless("startup-no-files", StartupView::Detail, true);
    assert!(h.app.session.catalog.photos().count() > 0, "the launch library is populated");
    start_launch_files(&mut h.app, Vec::new());
    assert!(h.app.import.is_none());
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn startup_view_last_with_files_preserves_current_policy() {
    use lightcraft_ui_egui::state::{StartupView, ViewMode};
    let (root, mut h) = startup_headless("startup-last-file", StartupView::Last, false);
    let file = root.join("last.png");
    let original = startup_png(&file, 170);

    start_launch_photo(&mut h, &file);

    assert_eq!(h.app.ui.view, ViewMode::PhotoGrid);
    assert_eq!(h.app.session.catalog.photos().count(), 1);
    assert_launch_photo(&h, "last.png");
    assert_eq!(std::fs::read(&file).unwrap(), original);
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}

/// Issue #374: launch arguments that would walk a whole drive or home folder are reported,
/// not imported; empty ones are ignored; the rest are imported as absolute paths.
#[test]
fn launch_arguments_never_walk_a_drive_or_the_home_folder() {
    let home = dir("launch");
    std::fs::create_dir_all(home.join("Trip")).unwrap();
    let args: Vec<String> = ["", "  ", ".", "Trip", &home.to_string_lossy()].iter().map(|s| s.to_string()).collect();
    let LaunchArgs { files, notices, library } = launch_imports_in(&args, Some(&home), Some(&home));
    assert_eq!(library, None);
    assert_eq!(files, [home.join("Trip").to_string_lossy().to_string()]);
    assert_eq!(notices.len(), 2, "{notices:?}");
    // (headed as an import that was refused, not as a library that wasn't opened: CodeRabbit on #5706)
    assert!(
        notices.iter().all(|n| n.text.contains("was not imported") && n.heading == lightcraft_ui_egui::panels::notices::NOT_IMPORTED),
        "{notices:?}"
    );
    // the working folder is a drive root (a launcher's choice): `.` is never the whole drive
    let root = home.ancestors().last().unwrap().to_path_buf();
    let LaunchArgs { files, notices, .. } = launch_imports_in(&[".".to_string()], Some(&root), None);
    assert!(files.iter().all(|f| f.ends_with("DCIM")) && files.len() + notices.len() == 1, "{files:?} {notices:?}");
    let _ = std::fs::remove_dir_all(&home);
}

/// `--library` and `LIGHTCRAFT_LIBRARY` win over a library given as an argument, which is
/// then not remembered either.
#[test]
fn the_library_flag_and_variable_win_over_a_library_argument() {
    use std::path::PathBuf;
    let (flag, env, arg) = (PathBuf::from("flag"), PathBuf::from("env"), PathBuf::from("arg"));
    assert_eq!(launch_library_choice(Some(flag.clone()), Some(&env), Some(arg.clone())), (Some(flag.clone()), false));
    assert_eq!(launch_library_choice(None, Some(&env), Some(arg.clone())), (None, false), "the variable is passed on as itself");
    assert_eq!(launch_library_choice(None, None, Some(arg.clone())), (Some(arg), true));
    assert_eq!(launch_library_choice(None, None, None), (None, false));
    assert_eq!(launch_library_choice(Some(flag.clone()), None, None), (Some(flag), false));
}

/// A library's catalog.snap (double-clicked in Explorer) or its folder given at
/// launch opens that library and is never imported as photos; a second library is left with a notice.
#[test]
fn a_librarys_catalog_given_at_launch_opens_that_library() {
    let home = dir("launch-library");
    let lib = home.join("Wedding LC");
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.close_library().unwrap();
    let snap = lib.join("catalog.snap");
    assert!(snap.is_file(), "a library keeps its catalog.snap");
    let other = home.join("Other LC");
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&other, false).unwrap();
    s.close_library().unwrap();
    for arg in [snap.to_string_lossy().to_string(), lib.to_string_lossy().to_string(), "Wedding LC/catalog.snap".to_string()] {
        let got = launch_imports_in(std::slice::from_ref(&arg), Some(&home), Some(&home.join("elsewhere")));
        assert_eq!(got.library.as_deref(), Some(lib.as_path()), "{arg}");
        assert!(got.files.is_empty() && got.notices.is_empty(), "{arg}: never imported: {got:?}");
    }
    let got = launch_imports_in(&[snap.to_string_lossy().to_string(), other.to_string_lossy().to_string()], Some(&home), None);
    assert_eq!(got.library.as_deref(), Some(lib.as_path()), "the first one");
    assert_eq!(got.notices.len(), 1, "{got:?}");
    let _ = std::fs::remove_dir_all(&home);
}

/// Issue #236: the window answers control requests on its UI thread, so the desktop session
/// adds to Apple Photos on a worker (headless sessions wait instead).
#[test]
fn the_desktop_session_adds_to_apple_photos_in_the_background() {
    let (s, problem) = open_session(true, &Launch::Open { dir: None, alt_asks: false, remembered: false }, false);
    assert!(problem.is_none());
    assert!(s.apple_photos_background);
    assert!(!lightcraft_engine::Session::new().apple_photos_background);
}

/// The Photo Servers are the user's, not a library's: a desktop session that opens no library (the launch that asks, a
/// `--memory` session, a library that failed to open) lists them too, so Settings ▸ Integrations shows them and File ▸
/// Import from Photo Server can be enabled.
#[test]
fn a_session_that_opens_no_library_still_lists_the_saved_photo_servers() {
    let d = dir("no-library-servers");
    let store = d.join("immich.json");
    let mut writer = Session::new().with_fs();
    writer.immich_store = Some(store.clone());
    writer.execute("immich.servers", &serde_json::json!({"add": {"url": "http://127.0.0.1:9", "apiKey": "secret", "name": "Home"}})).unwrap();
    let missing = Launch::Open { dir: Some(d.join("gone").join("Lib")), alt_asks: true, remembered: true };
    let launches = [(false, Launch::Ask), (true, Launch::Open { dir: None, alt_asks: false, remembered: false }), (false, missing)];
    for (in_memory, launch) in launches {
        let (s, _) = crate::session::open_session_with_servers(in_memory, &launch, false, Some(store.clone()));
        assert!(s.library.is_none() || in_memory, "no library is open");
        assert_eq!(s.immich_servers.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Home"], "{launch:?}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #1290: with Settings ▸ At launch ▸ Ask me nothing is opened (nor seeded with demo
/// photos) before the user chooses, and the settings are still saved while the list shows (a
/// removed entry is kept), unlike the failed-library window's temporary session.
#[test]
fn asking_at_launch_opens_nothing_and_still_saves_the_settings() {
    let (s, problem) = open_session(false, &Launch::Ask, true);
    assert!(problem.is_none() && s.library.is_none() && s.catalog.is_empty());
    assert!(s.apple_photos_background, "the same desktop session as an opened one");

    let d = dir("writer-ask");
    let path = d.join("ui.json");
    let mut app = LightcraftApp::new(s, Services::default());
    app.ui.settings.recent_libraries = vec!["/gone/a".into(), "/gone/b".into()];
    app.library_problem = Some(LibraryProblem::choose_later(&app.ui.settings));
    let mut w = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    app.ui.settings.recent_libraries.remove(0);
    w.save(&mut app).unwrap();
    let saved: UiState = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.settings.recent_libraries, ["/gone/b"]);
    // the failed-library window still writes nothing
    app.library_problem = Some(LibraryProblem::new("/gone/b", "not there"));
    app.ui.settings.recent_libraries.clear();
    w.save(&mut app).unwrap();
    let saved: UiState = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.settings.recent_libraries, ["/gone/b"]);
    let _ = std::fs::remove_dir_all(&d);
}

/// Review of #3762: a change to the crop tool's aspect list made after the last logic pass is still in the ui.json
/// written as the app quits.
#[test]
fn the_aspect_list_changed_just_before_quitting_is_saved() {
    let d = dir("exit-aspects");
    let path = d.join("ui.json");
    let mut h = lightcraft_ui_egui::headless::Headless::new(LightcraftApp::new(Session::new(), Services::default()), [800.0, 600.0], 1.0);
    h.step();
    h.app.run("crop.customAspect.save", serde_json::json!({"name": "Story", "aspect": [9, 16]})).unwrap();
    let app = std::mem::replace(&mut h.app, LightcraftApp::new(Session::new(), Services::default()));
    let mut app = App(
        app,
        PrefsWriter { path: Some(path.clone()), ..Default::default() },
        None,
        NightlyExit::none(),
        #[cfg(target_os = "macos")]
        None,
    );
    app.save_settings_at_exit();
    let saved: UiState = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.settings.crop_aspects.custom.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Story"]);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #3239: the library remembered in Settings whose folder is missing at launch (a disk or
/// network share not connected) is reported in the library problem window. Nothing is created
/// there (not the folder, not its parents) and no demo photos are added.
#[test]
fn a_remembered_library_missing_at_launch_is_reported_not_made_anew() {
    let d = dir("missing-library");
    let gone = d.join("gone");
    let lib = gone.join("Lib");
    let launch = Launch::Open { dir: Some(lib.clone()), alt_asks: true, remembered: true };
    let (s, problem) = open_session(false, &launch, true);
    let problem = problem.expect("the missing library is reported");
    assert_eq!(problem.path, lib.to_string_lossy());
    assert!(problem.can_retry, "Try Again once the drive is back");
    assert!(problem.existing_only, "Try Again makes no library there either");
    assert!(!gone.exists(), "nothing is created where the library was");
    assert!(s.library.is_none() && s.catalog.is_empty(), "no library, no demo photos");
    // a remembered folder that is there but holds no library is reported too
    std::fs::create_dir_all(&lib).unwrap();
    let (s, problem) = open_session(false, &launch, true);
    assert!(problem.as_ref().is_some_and(|p| p.existing_only) && s.library.is_none() && s.catalog.is_empty(), "{problem:?}");
    assert!(!lightcraft_engine::library::is_library(&lib), "nothing written in it");
    // the default location (or --library) is still made when it's missing, with the demo photos
    let fresh = d.join("fresh").join("Lib");
    let (s, problem) = open_session(false, &Launch::Open { dir: Some(fresh.clone()), alt_asks: true, remembered: false }, true);
    assert!(problem.is_none() && s.library.is_some() && !s.catalog.is_empty(), "{problem:?}");
    assert!(lightcraft_engine::library::is_library(&fresh));
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #6044: a library made in the default location whose first snapshot can't be written is
/// not remembered while it has no catalog on disk. Once a later change is saved, the settings
/// remember it, so the next launch opens it though the Pictures folder moved. Not when another
/// library is the one open by then.
#[test]
fn a_default_library_is_remembered_once_its_catalog_reaches_the_disk() {
    use lightcraft_engine::library::is_library;
    use lightcraft_ui_egui::panels::library_problem::launch_plan;
    let d = dir("late-catalog");
    let (path, lib, moved) = (d.join("ui.json"), d.join("Afbeeldingen").join("Lib"), d.join("Bilder").join("Lib"));
    // a folder where the snapshot is staged: writing it fails
    let blocked = |lib: &std::path::Path| {
        std::fs::create_dir_all(lib.join("catalog.snap.tmp")).unwrap();
        let launch = launch_plan(false, None, None, None, || Some(lib.to_path_buf()));
        let (s, problem) = open_session(false, &launch, false);
        assert!(problem.is_none() && !is_library(lib), "open, with no catalog yet: {problem:?}");
        let dir = s.library.as_ref().unwrap().dir.clone();
        let writer = PrefsWriter { path: Some(path.clone()), default_library: Some((launch, dir)), ..Default::default() };
        (LightcraftApp::new(s, Services::default()), writer)
    };
    let relaunch = || {
        let (saved, ..) = load_prefs_at(&path, false);
        launch_plan(false, None, None, saved.as_ref().map(|ui| &ui.settings), || Some(moved.clone()))
    };

    let (mut app, mut writer) = blocked(&lib);
    writer.save(&mut app).unwrap();
    assert_eq!(relaunch(), Launch::Open { dir: Some(moved.clone()), alt_asks: true, remembered: false }, "no library to go back to");
    app.run("album.create", serde_json::json!({"name": "Trip"})).unwrap();
    app.session.persist().unwrap();
    let wait = std::time::Instant::now();
    while !is_library(&lib) && wait.elapsed() < std::time::Duration::from_secs(20) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(is_library(&lib), "the change is in the catalog's log");
    writer.save(&mut app).unwrap();
    assert_eq!(relaunch(), Launch::Open { dir: Some(lib.clone()), alt_asks: true, remembered: true });

    // another library is open when the settings are saved: the default one is not remembered
    let late = d.join("Late").join("Lib");
    let (mut app, mut writer) = blocked(&late);
    app.session.open_library(d.join("Other"), false).unwrap();
    std::fs::write(late.join("catalog.log"), b"").unwrap();
    writer.save(&mut app).unwrap();
    assert!(app.ui.settings.library_path.is_empty(), "{}", app.ui.settings.library_path);
    drop(app);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #3239: a remembered library whose folder can't be looked into (no permission) is
/// reported as unreadable at launch, not as gone, and nothing is opened or written there.
#[cfg(unix)]
#[test]
fn a_remembered_library_it_may_not_read_at_launch_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir("denied-library");
    let lib = d.join("Lib");
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.close_library().unwrap();
    drop(s);
    let names = |dir: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name()).collect();
        names.sort();
        names
    };
    let before = names(&lib);
    std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&lib).is_ok() {
        std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&d);
        lightcraft_testkit::skip!(System, "running as root: a folder with mode 000 is still readable");
        return;
    }
    let launch = Launch::Open { dir: Some(lib.clone()), alt_asks: true, remembered: true };
    let (s, problem) = open_session(false, &launch, true);
    std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o755)).unwrap();
    let problem = problem.expect("the unreadable library is reported");
    assert!(problem.error.starts_with("This folder can't be read:"), "{}", problem.error);
    assert!(problem.error.to_lowercase().contains("permission denied"), "{}", problem.error);
    assert!(problem.existing_only, "Try Again makes no library there either");
    assert!(s.library.is_none() && s.catalog.is_empty(), "no library, no demo photos");
    assert_eq!(names(&lib), before, "nothing written there");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #103: a damaged ui.json (which holds the library location) is kept aside and
/// reported, not silently replaced by the defaults.
#[test]
fn damaged_ui_json_is_kept_and_reported() {
    let d = dir("damaged");
    let path = d.join("ui.json");
    std::fs::write(&path, br#"{"settings": {"library_path": "/Volumes/Photos/Lib"#).unwrap();
    let (ui, warning, keep, ..) = load_prefs_at(&path, true);
    assert!(ui.is_none() && !keep);
    let warning = warning.unwrap();
    assert!(warning.contains("damaged") && warning.contains("ui.json.corrupt-"), "{warning}");
    assert!(!path.exists());
    let kept: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert!(kept.len() == 1 && kept[0].starts_with("ui.json.corrupt-"), "{kept:?}");
    // a missing file is just "no settings yet"
    assert_eq!(load_prefs_at(&path, true).1, None);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #164: a `--memory` session reads the settings but writes nothing — a damaged file is
/// reported and left where it is, not set aside.
#[test]
fn memory_session_leaves_a_damaged_ui_json_alone() {
    let d = dir("damaged-memory");
    let path = d.join("ui.json");
    let bytes = br#"{"settings": {"library_path": "/Volumes/Photos/Lib"#;
    std::fs::write(&path, bytes).unwrap();
    let (ui, warning, keep, ..) = load_prefs_at(&path, false);
    assert!(ui.is_none() && keep);
    let warning = warning.unwrap();
    assert!(warning.contains("damaged") && warning.contains("nothing is saved"), "{warning}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(&d);
}

/// A settings file from before the startup dialog existed (no `seenVersion`) belongs to an
/// installation that has been run: its first launch after the update shows What's New, never
/// the first-run tour. A file this version saved before the dialog was presented carries an
/// explicit `null` and is not migrated; only a missing file stays a first run as well.
#[test]
fn legacy_ui_json_shows_whats_new_not_the_first_run_tour() {
    let d = dir("legacy-startup");
    let path = d.join("ui.json");
    std::fs::write(&path, br#"{"language":"en","settings":{"startupView":"detail"}}"#).unwrap();
    let (ui, warning, keep, ..) = load_prefs_at(&path, true);
    assert!(warning.is_none() && !keep);
    let ui = ui.unwrap();
    assert_eq!(ui.seen_version.as_deref(), Some(lightcraft_ui_egui::startup::LEGACY_SEEN_VERSION));
    assert_eq!(
        lightcraft_ui_egui::startup::startup_dialog(ui.seen_version.as_deref(), env!("CARGO_PKG_VERSION")),
        Some(lightcraft_ui_egui::startup::StartupDialog::WhatsNew)
    );
    // a file that already records the running version is migrated nowhere
    std::fs::write(&path, format!(r#"{{"seenVersion":"{}"}}"#, env!("CARGO_PKG_VERSION"))).unwrap();
    let (ui, warning, ..) = load_prefs_at(&path, true);
    assert!(warning.is_none());
    assert_eq!(ui.unwrap().seen_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    // an explicit `null` is this version's "not presented yet" (the launch chooser saves while
    // the tour still waits): it stays a first run, not a pre-feature file
    std::fs::write(&path, br#"{"language":"en","seenVersion":null}"#).unwrap();
    let (ui, warning, ..) = load_prefs_at(&path, true);
    assert!(warning.is_none());
    let ui = ui.unwrap();
    assert_eq!(ui.seen_version, None);
    assert_eq!(
        lightcraft_ui_egui::startup::startup_dialog(ui.seen_version.as_deref(), env!("CARGO_PKG_VERSION")),
        Some(lightcraft_ui_egui::startup::StartupDialog::FirstRun)
    );
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn click_zoom_migration_reports_one_failure_and_retries_before_rollback() {
    let d = dir("click-zoom-retry");
    let path = d.join("ui.json");
    std::fs::write(&path, br#"{"clickZoom":"lastUsed","settings":{"libraryPath":"my-library"}}"#).unwrap();
    let (ui, _, _, migration) = load_prefs_at(&path, true);
    let mut app = LightcraftApp::new(Session::with_demo(), Services::default());
    app.ui = ui.unwrap();
    let mut writer = PrefsWriter { migration, written: serde_json::to_vec_pretty(&app.ui).unwrap(), ..Default::default() };
    writer.finish_migration(&mut app, false);
    assert!(!app.notices.is_empty());
    assert!(writer.migration);
    app.notices.clear();
    writer.path = Some(path.clone());
    // The settings stay readable with their legacy content: only the write fails.
    let fault = lightcraft_engine::catalog::safe_file::fail_writes_after(0);
    writer.finish_migration(&mut app, false);
    assert!(writer.failing);
    writer.finish_migration(&mut app, false);
    assert_eq!(app.notices.len(), 1);
    assert!(app.notices[0].text.contains("saving the app settings failed"), "{}", app.notices[0].text);
    assert!(writer.migration);
    assert_eq!(std::fs::read(&path).unwrap(), br#"{"clickZoom":"lastUsed","settings":{"libraryPath":"my-library"}}"#);
    drop(fault);
    // A second instance saved a different library while our startup write was blocked.
    std::fs::write(&path, br#"{"clickZoom":"lastUsed","settings":{"libraryPath":"new-library"},"extra":42}"#).unwrap();
    app.notices.clear();
    writer.save(&mut app).unwrap();
    assert!(!writer.migration);
    assert_eq!(app.notices.len(), 1);
    writer.save(&mut app).unwrap();
    assert_eq!(app.notices.len(), 1);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(saved["clickZoom"].is_number());
    assert_eq!(saved["settings"]["libraryPath"], "new-library");
    assert_eq!(saved["extra"], 42);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn click_zoom_migration_leaves_replaced_settings_untouched() {
    let d = dir("click-zoom-replaced");
    let path = d.join("ui.json");
    std::fs::write(&path, br#"{"clickZoom":"lastUsed"}"#).unwrap();
    let (ui, _, _, migration) = load_prefs_at(&path, true);
    let ui = ui.unwrap();
    let written = lightcraft_ui_egui::docking::encode_prefs(&ui).unwrap();
    let mut writer = PrefsWriter { path: Some(path.clone()), written, migration, ..Default::default() };
    let damaged = br#"{"clickZoom":"lastUsed","filmstrip":"bad"}"#;
    std::fs::write(&path, damaged).unwrap();
    assert!(writer.save_ui(&ui, false).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
    let current = br#"{ "clickZoom": 200, "settings": {"libraryPath":"another-library"} }"#;
    std::fs::write(&path, current).unwrap();
    writer.save_ui(&ui, false).unwrap();
    assert!(!writer.migration);
    assert_eq!(std::fs::read(&path).unwrap(), current);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn legacy_click_zoom_rewrites_an_unchanged_snapshot_only_when_writable() {
    let d = dir("click-zoom-migration");
    let path = d.join("ui.json");
    let legacy = br#"{"clickZoom":"lastUsed","settings":{"libraryPath":"saved-library"},"extra":42}"#;
    std::fs::write(&path, legacy).unwrap();
    let (ui, warning, keep_file, migration) = load_prefs_at(&path, true);
    assert!(warning.is_none());
    let ui = ui.unwrap();
    assert!(ui.click_zoom_last_used);
    let mut writer =
        PrefsWriter { path: Some(path.clone()), written: serde_json::to_vec_pretty(&ui).unwrap(), keep_file, migration, ..Default::default() };
    writer.save_ui(&ui, true).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), legacy);
    writer.save_ui(&ui, false).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["clickZoom"], UiState::default().click_zoom);
    assert_eq!(saved["settings"]["libraryPath"], "saved-library");
    assert_eq!(saved["extra"], 42);
    assert!(load_prefs_at(&path, true).0.unwrap().click_zoom_last_used);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn last_used_click_zoom_survives_reload_with_a_fresh_manual_level() {
    use lightcraft_ui_egui::state::Zoom;
    use serde_json::json;

    let d = dir("click-zoom-reload");
    let path = d.join("ui.json");
    // Older versions saved the fixed ratio in percent.
    std::fs::write(&path, br#"{"view":"detail","clickZoom":300}"#).unwrap();
    let open = || {
        let (ui, warning, ..) = load_prefs_at(&path, false);
        assert!(warning.is_none(), "{warning:?}");
        let mut app = LightcraftApp::new(Session::with_demo(), Services::default());
        app.ui = ui.unwrap();
        app
    };
    let mut app = open();
    app.run("view.zoomToggle", json!({})).unwrap();
    assert_eq!(app.ui.zoom, Zoom::Percent(300.0));
    app.ui.settings.library_path = "saved-library".into();
    app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    app.run("view.navigate", json!({"zoom": {"percent": 67.375}})).unwrap();
    app.run("view.zoomFit", json!({})).unwrap();
    app.run("view.zoomToggle", json!({})).unwrap();
    assert_eq!(app.ui.zoom, Zoom::Percent(67.375));
    app.run("view.zoomToggle", json!({})).unwrap();
    let mut writer = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    writer.save(&mut app).unwrap();
    drop(app);

    // A rollback must still decode the fixed percentage and reopen the same library.
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["clickZoom"], 300);
    assert_eq!(saved["settings"]["libraryPath"], "saved-library");

    let mut reopened = open();
    assert_eq!(reopened.run("view.clickZoom", json!({})).unwrap()["ratio"], "lastUsed");
    reopened.run("view.zoomToggle", json!({})).unwrap();
    assert_eq!(reopened.ui.zoom, Zoom::Percent(100.0));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn docking_survives_native_settings_file_reload() {
    use lightcraft_ui_egui::docking::Panel;
    let d = dir("docking-reload");
    let path = d.join("ui.json");
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.run("ui.dock", serde_json::json!({"operation":"float", "panel":"tools", "rect":[70,80,310,500]})).unwrap();
    app.run("ui.dock", serde_json::json!({"operation":"close", "panel":"tools"})).unwrap();
    let mut writer = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    writer.save_ui(&app.ui, false).unwrap();
    let (restored, warning, keep, ..) = load_prefs_at(&path, false);
    assert!(warning.is_none());
    assert!(!keep);
    let mut restored_app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    restored_app.ui = restored.unwrap();
    restored_app.run("ui.dock", serde_json::json!({"operation":"open", "panel":"tools"})).unwrap();
    assert_eq!(
        restored_app.ui.docking.as_ref().unwrap().layout().floating.iter().find(|g| g.contains(&Panel::Tools)).unwrap().rect,
        egui::Rect::from_min_size(egui::pos2(70.0, 80.0), egui::vec2(310.0, 500.0))
    );
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn click_zoom_rollback_warning_survives_docking_recovery() {
    let d = dir("click-zoom-docking");
    let path = d.join("ui.json");
    // Keep the current docking version so the loader attempts to recover the invalid layout.
    let mut saved = serde_json::to_value(UiState::default()).unwrap();
    saved["clickZoom"] = serde_json::json!("lastUsed");
    saved["docking"] = serde_json::json!(false);
    let bytes = serde_json::to_vec(&saved).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (ui, warning, keep_file, migration) = load_prefs_at(&path, true);
    assert!(warning.is_some() && keep_file);
    let mut app = LightcraftApp::new(Session::with_demo(), Services::default());
    app.ui = ui.unwrap();
    let mut writer = PrefsWriter { path: Some(path.clone()), keep_file, migration, ..Default::default() };
    let before = app.notices.len();
    writer.finish_migration(&mut app, false);
    assert_eq!(app.notices.len(), before + 1);
    writer.save(&mut app).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn future_docking_preserves_library_settings_and_the_original_preferences_file() {
    let d = dir("future-docking");
    let path = d.join("ui.json");
    let mut ui = UiState { thumb_size: 210.0, filmstrip: false, ..Default::default() };
    ui.settings.library_path = "/Volumes/Photos/Synthetic Library".into();
    for docking in [serde_json::json!({"layout":{"root":{"FutureLayout":{}}}}), serde_json::json!(false)] {
        let mut saved = serde_json::to_value(&ui).unwrap();
        saved["docking"] = docking;
        assert!(serde_json::from_value::<UiState>(saved.clone()).is_err(), "runtime state parsing stays strict");
        let bytes = serde_json::to_vec(&saved).unwrap();
        for set_aside in [false, true] {
            std::fs::write(&path, &bytes).unwrap();
            let (loaded, warning, keep, ..) = load_prefs_at(&path, set_aside);
            let loaded = loaded.unwrap();
            assert_eq!(loaded.settings.library_path, ui.settings.library_path);
            assert_eq!(loaded.thumb_size, ui.thumb_size);
            assert!(!loaded.filmstrip);
            assert!(loaded.docking.is_none());
            assert!(warning.unwrap().contains("Other settings were loaded"));
            assert!(keep);
            let mut writer = PrefsWriter { path: Some(path.clone()), keep_file: keep, ..Default::default() };
            writer.save_ui(&loaded, false).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "a future layout does not rename or replace the settings file");
        }
    }
    std::fs::remove_dir_all(d).unwrap();
}

/// Issue #164: the writer saves changed settings to its file — and nothing at all without one
/// (`--memory`) or while the session is the temporary one offered when the library can't open.
#[test]
fn prefs_writer_writes_nothing_in_a_memory_or_temporary_session() {
    let d = dir("writer");
    let path = d.join("sub").join("ui.json");
    let mut ui = UiState::default();
    // an ordinary session: a change is written, the folder created on the way
    let mut w = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    ui.thumb_size += 50.0;
    w.save_ui(&ui, false).unwrap();
    let saved = std::fs::read(&path).unwrap();
    assert!(String::from_utf8_lossy(&saved).contains("thumbSize"), "{}", String::from_utf8_lossy(&saved));
    // the temporary session (library problem): a further change is not written…
    ui.thumb_size += 50.0;
    w.save_ui(&ui, true).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    // …until a library opens
    w.save_ui(&ui, false).unwrap();
    assert_ne!(std::fs::read(&path).unwrap(), saved);
    // --memory: no path, so no file and no folder, whatever changes
    let d2 = dir("writer-memory");
    let _ = std::fs::remove_dir_all(&d2);
    let mut w = PrefsWriter { path: None, ..Default::default() };
    ui.thumb_size += 50.0;
    w.save_ui(&ui, false).unwrap();
    assert!(w.written.is_empty() && !d2.exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #169: a `--memory` session neither arms the GPU crash sentinel (which would create
/// the settings folder) nor removes a marker a crashed launch left; it still reports it, and
/// the next ordinary launch finds it, reports it and clears it.
#[test]
fn memory_session_leaves_the_gpu_marker_and_folder_alone() {
    let d = dir("gpu-marker-memory");
    let _ = std::fs::remove_dir_all(&d);
    let m = d.join("gpu-init.marker");
    // nothing left behind: no notice, and the folder is not created
    assert_eq!(gpu_crash_check_at(Some(m.clone()), true), None);
    assert!(!d.exists(), "a --memory session must not create the settings folder");
    // a marker left by a crashed launch: reported, kept
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(&m, "GPU device creation started (backends METAL)").unwrap();
    let notice = gpu_crash_check_at(Some(m.clone()), true).unwrap();
    assert!(notice.contains("GPU rendering is now off"), "{notice}");
    assert!(m.exists(), "the marker stays for the next ordinary launch");
    // the next ordinary launch reports it once and removes it
    assert!(gpu_crash_check_at(Some(m.clone()), false).is_some());
    lightcraft_engine::gpu::backend::set_init_marker(None);
    assert!(!m.exists());
    assert_eq!(gpu_crash_check_at(Some(m.clone()), false), None);
    lightcraft_engine::gpu::backend::set_init_marker(None);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #1337: the window stopped drawing after the graphics driver reset the GPU during an
/// export, and the dialog said the window "could not open". The stop is recorded; the next
/// launch says why once and renders on the CPU (a `--memory` session leaves the record).
#[test]
fn a_gpu_lost_while_running_turns_the_gpu_off_next_time() {
    let d = dir("gpu-lost");
    let m = d.join("gpu-lost.marker");
    assert_eq!(gpu_lost_check_at(Some(&m), false), None, "nothing recorded");
    assert_eq!(gpu_lost_check_at(None, false), None, "no settings folder");
    record_gpu_lost(Some(&m), "device lost (Unknown): Device is lost");
    let notice = gpu_lost_check_at(Some(&m), true).unwrap();
    assert!(
        notice.contains("(device lost (Unknown): Device is lost)")
            && notice.contains("GPU rendering is now off")
            && notice.contains("Use the GPU for rendering"),
        "{notice}"
    );
    assert!(m.exists(), "a --memory session leaves it");
    assert!(gpu_lost_check_at(Some(&m), false).is_some());
    assert!(!m.exists());
    assert_eq!(gpu_lost_check_at(Some(&m), false), None, "said once");
    // the message box: LightCraft stopped (not "could not open its window"), and why
    let text = stopped_text("its window stopped drawing (the renderer panicked)", Some("device lost (Unknown): Device is lost"));
    assert!(text.contains("device lost (Unknown)") && text.contains("renders on the CPU from its next start"), "{text}");
    assert_eq!(stopped_text("its window stopped drawing", None), "its window stopped drawing");
    let (title, body) = lightcraft_ui_egui::i18n::stopped_message(&text, Some("/logs/lightcraft.log"));
    assert_eq!(title, "LightCraft stopped");
    assert!(body.starts_with("LightCraft stopped unexpectedly: its window stopped drawing") && body.ends_with("/logs/lightcraft.log"), "{body}");
    let _ = std::fs::remove_dir_all(&d);
}

/// An allocation failure reports the available diagnostic and does not trigger a device-loss restart.
#[test]
fn gpu_out_of_memory_is_not_reported_as_device_loss() {
    let d = dir("gpu-oom");
    let marker = d.join("gpu-lost.marker");
    let reason = "device error: Out of Memory";
    assert!(record_gpu_lost(Some(&marker), reason));
    let notice = gpu_lost_check_at(Some(&marker), false).unwrap();
    let stopped = stopped_text("its window stopped drawing", Some(reason));
    for text in [notice, stopped] {
        assert!(text.contains(reason) && !text.contains("reset") && !text.contains("device was lost"), "{text}");
    }
    let payload: Box<dyn std::any::Any + Send> = Box::new("wgpu error: Out of Memory");
    assert_eq!(lost_device_panic(payload.as_ref(), false), None);
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #1337: the window's own device was lost (DX12 "device instance has been suspended",
/// 0x887A0005) and wgpu-core panicked in `PendingWrites::activate` with `Err(Lost)`; the compute
/// device never noticed, so the stop was not even recognised as a GPU loss. The panic payload says
/// it; other panics are not mistaken for one.
#[test]
fn a_lost_window_device_is_recognised_from_the_panic() {
    let payload: Box<dyn std::any::Any + Send> = Box::new("called `Result::unwrap()` on an `Err` value: Lost".to_string());
    assert_eq!(lost_device_panic(payload.as_ref(), false).as_deref(), Some("the window's GPU device was lost"));
    let payload: Box<dyn std::any::Any + Send> = Box::new("Validation Error\n\nCaused by:\n  Parent device is lost");
    assert!(lost_device_panic(payload.as_ref(), false).is_some());
    let payload: Box<dyn std::any::Any + Send> = Box::new("device lost (Unknown): Device is lost".to_string());
    assert!(lost_device_panic(payload.as_ref(), false).is_some());
    for other in ["index out of bounds: the len is 3 but the index is 7", "called `Result::unwrap()` on an `Err` value: Lost connection to peer"] {
        let payload: Box<dyn std::any::Any + Send> = Box::new(other.to_string());
        assert_eq!(lost_device_panic(payload.as_ref(), false), None, "{other}");
    }
    let payload: Box<dyn std::any::Any + Send> = Box::new(42u32);
    assert_eq!(lost_device_panic(payload.as_ref(), false), None, "not a message");
}

/// Issue #5566: on Linux/Vulkan the window shares its device with the GPU renderer, which got the
/// device-lost callback; egui-wgpu then panicked with a message that does not name the loss. With
/// the shared device reported lost the panic is a lost window device; on a healthy device the same
/// panic is not mistaken for one.
#[test]
fn a_renderer_panic_after_the_shared_device_was_lost_is_a_lost_window_device() {
    let msg = "Failed to create staging buffer for index data. Index count: 70338. Required index buffer size: 281352. Actual size 434064 and capacity: 434064 (bytes)";
    let payload: Box<dyn std::any::Any + Send> = Box::new(msg.to_string());
    assert!(lost_device_panic(payload.as_ref(), true).is_some());
    assert_eq!(lost_device_panic(payload.as_ref(), false), None);
}

/// Issue #1337: the restart keeps the options and the library the launch chose (also one named
/// by a `catalog.snap` or folder argument), but not the files, which were imported already.
#[test]
fn a_gpu_loss_restart_keeps_the_options_and_the_library_not_the_files() {
    let os = |a: &[&str]| -> Vec<std::ffi::OsString> { a.iter().map(Into::into).collect() };
    let lib = std::path::Path::new("D:\\Lib");
    let kept = restart_args(os(&["--control", "7980", "a.jpg", "--library", "E:\\Old", "--no-demo", "b.arw", "--", "--c.jpg"]), Some(lib));
    assert_eq!(kept, os(&["--control", "7980", "--no-demo", "--library", "D:\\Lib"]));
    assert_eq!(restart_args(os(&["x.arw"]), None), os(&[]), "no library chosen: the remembered one opens");
}

/// Issue #1337: a Nightly Launcher start's profile header survives the restart, with its values,
/// and the child's own parser accepts it; the files after the Launcher's `--` do not.
#[test]
fn a_gpu_loss_restart_keeps_the_nightly_header_and_parses_again() {
    let root = if cfg!(windows) { r"C:\NightlyData\profiles\lightcraft" } else { "/nightly-data/profiles/lightcraft" };
    let library = std::path::Path::new(if cfg!(windows) { r"D:\Lib" } else { "/lib" });
    let argv: Vec<std::ffi::OsString> =
        ["--launch-profile", craft_nightly::NIGHTLY_V1_CONTRACT, "--profile-root", root, "--", "a.jpg"].iter().map(Into::into).collect();
    let restarted = restart_args(argv, Some(library));
    let launch = craft_nightly::parse_startup(
        craft_nightly::BuildFlavor::NightlyV1,
        &crate::profile_root::app_profile_spec(),
        restarted,
        &craft_nightly::StartupOptions::new(),
    )
    .unwrap();
    assert!(launch.profile.is_nightly());
    let rest = launch.passthrough_args_with_launcher_separator();
    let at = rest.iter().position(|a| a == "--library").unwrap();
    assert_eq!(rest.get(at + 1).map(std::path::PathBuf::from).as_deref(), Some(library));
    assert!(!rest.iter().any(|a| a == "a.jpg"));
}

/// Issue #1337: a GPU loss soon after a GPU-loss restart is not restarted again.
#[test]
fn a_gpu_loss_right_after_a_restart_is_not_restarted_again() {
    use crate::gpu_crash::{RAPID_REPEAT, lost_again_too_soon};
    assert!(lost_again_too_soon(true, RAPID_REPEAT / 2));
    assert!(!lost_again_too_soon(true, RAPID_REPEAT * 2));
    assert!(!lost_again_too_soon(false, RAPID_REPEAT / 2));
}

/// Issue #136: a GPU init marker left by a crashed launch is reported once and removed.
#[test]
fn gpu_crash_marker_is_reported_once() {
    let d = dir("gpu-marker");
    let m = d.join("gpu-init.marker");
    assert_eq!(lightcraft_engine::gpu::backend::take_init_marker(&m), None);
    std::fs::write(&m, "GPU device creation started (backends VULKAN | DX12)").unwrap();
    let what = lightcraft_engine::gpu::backend::take_init_marker(&m).unwrap();
    let notice = gpu_crash_notice(&what);
    assert!(notice.contains("GPU rendering is now off") && notice.contains("Use the GPU for rendering"), "{notice}");
    assert!(!m.exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// Issues #5813, #5951: the first start on a Mac with an older AMD card has GPU rendering off, once,
/// and says so only when the preference was on; the environment, an earlier start and other cards
/// leave the preference alone.
#[test]
fn the_first_start_on_an_older_amd_card_turns_the_gpu_off_once() {
    let card = || Some("AMD Radeon Pro 560");
    let started = older_amd_start(false, false, false, true, card).unwrap();
    assert!(started.notice.as_deref().is_some_and(|n| n.contains("AMD Radeon Pro 560") && n.contains("Use the GPU for rendering")), "{started:?}");
    assert_eq!(older_amd_start(false, false, false, false, card).map(|s| s.notice), Some(None), "off already: no notice");
    assert_eq!(older_amd_start(false, false, true, true, card), None, "the user's checkbox rules after that");
    assert_eq!(older_amd_start(true, false, false, true, card), None, "LIGHTCRAFT_GPU=0");
    assert_eq!(older_amd_start(false, true, false, true, card), None, "LIGHTCRAFT_GPU=1");
    assert_eq!(older_amd_start(false, false, false, true, || None), None, "another card");
    // the card is not even looked up when the answer does not depend on it
    let looked_up = std::cell::Cell::new(false);
    let spy = || {
        looked_up.set(true);
        card()
    };
    assert_eq!(older_amd_start(true, false, false, true, spy), None);
    assert!(!looked_up.get());
}

/// Only an incomplete GPU image is recorded for the next launch (the GPU renders on the CPU
/// again), and not by a `--memory` session.
#[test]
fn an_incomplete_gpu_image_is_recorded_for_the_next_launch() {
    use crate::gpu_crash::record_incomplete_image;
    let d = dir("gpu-incomplete");
    let m = d.join("gpu-lost.marker");
    let why = "the GPU returned an incomplete image (3 of 100 pixels unwritten)";
    assert!(!record_incomplete_image(None, Some(&m), false), "nothing incomplete");
    assert!(!record_incomplete_image(Some(why), Some(&m), true), "--memory writes nothing");
    assert!(!m.exists());
    assert!(record_incomplete_image(Some(why), Some(&m), false));
    let notice = gpu_lost_check_at(Some(&m), false).unwrap();
    assert!(notice.contains("incomplete image") && notice.contains("GPU rendering is now off"), "{notice}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Issue #136: Windows windows render with DX12 alone (no Vulkan driver loaded) by default.
#[test]
fn window_backends_follow_the_platform_default() {
    let eframe::egui_wgpu::WgpuSetup::CreateNew(n) = window_wgpu_options().wgpu_setup else { panic!("expected CreateNew") };
    let b = n.instance_descriptor.backends;
    if std::env::var_os("LIGHTCRAFT_GPU_BACKEND").is_none() && std::env::var_os("WGPU_BACKEND").is_none() {
        if cfg!(windows) {
            assert_eq!(b, eframe::wgpu::Backends::DX12);
        } else if cfg!(target_os = "macos") {
            assert_eq!(b, eframe::wgpu::Backends::METAL);
        }
    }
    assert!(!b.is_empty());
}

/// Issue #471: the window's DX12 shaders compile with FXC — wgpu's default loaded any
/// `dxcompiler.dll` on the search path, and one without `dxil.dll` kept the window from opening.
#[test]
fn window_compiles_dx12_shaders_with_fxc() {
    let eframe::egui_wgpu::WgpuSetup::CreateNew(n) = window_wgpu_options().wgpu_setup else { panic!("expected CreateNew") };
    if std::env::var_os("WGPU_DX12_COMPILER").is_none() {
        assert!(matches!(n.instance_descriptor.backend_options.dx12.shader_compiler, eframe::wgpu::Dx12Compiler::Fxc));
    }
}

/// Issue #250: the window's device is created without wgpu's indirect-call validation pipeline,
/// which Intel Macs' Metal compiler fails to build (the device was lost, the window never opened).
#[test]
fn window_has_no_indirect_call_validation_pipeline() {
    let eframe::egui_wgpu::WgpuSetup::CreateNew(n) = window_wgpu_options().wgpu_setup else { panic!("expected CreateNew") };
    if std::env::var_os("WGPU_VALIDATION_INDIRECT_CALL").is_none() {
        assert!(!n.instance_descriptor.flags.contains(eframe::wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
    }
}

/// Issue #234: Windows opens links with the URL protocol handler (the default browser), not
/// File Explorer, and passes the whole map link, `?`, `&` and `#` included, as one argument.
#[test]
fn windows_links_open_in_the_browser() {
    let url = "https://www.openstreetmap.org/?mlat=48.856600&mlon=2.352200#map=15/48.856600/2.352200";
    let c = windows_open_url_command(url);
    assert_eq!(c.get_program(), "rundll32");
    let args: Vec<&std::ffi::OsStr> = c.get_args().collect();
    assert_eq!(args, ["url.dll,FileProtocolHandler", url]);
}

/// A scratch directory this test owns: created exclusively under a name no other test or earlier run has used,
/// and removed when dropped, so a failed assertion leaves no handshake files behind.
#[cfg(unix)]
struct Scratch(std::path::PathBuf);

#[cfg(unix)]
impl Scratch {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        loop {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("lc-link-opener-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                // only a name collision is retried; an unwritable or full temp directory fails the test at once
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("cannot create the scratch directory {}: {e}", dir.display()),
            }
        }
    }
}

#[cfg(unix)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The desktop `open_url` handler starts the link opener and leaves it to run: it returns while the opener still
/// waits (an `xdg-open` that stays attached to the browser froze the window; review of #3694), hands the opener the
/// link, and refuses a link that is not `https://` without starting anything. An opener that can't start is an error.
#[test]
#[cfg(unix)]
fn a_link_opener_is_not_waited_for() {
    use crate::platform::{launch, open_url_with};
    let dir = Scratch::new();
    let (gate, passed, seen) = (dir.0.join("gate"), dir.0.join("passed"), dir.0.join("seen"));
    let url = "https://github.com/storytold/lightcraft";
    // a fake opener that records the link it was given, then waits at a gate this test opens only after the
    // handler has returned (but gives up after two minutes, so a failed assertion cannot leave it polling a
    // removed scratch directory for ever); the paths are arguments, so no quoting of the temp path is involved
    let (g, se, pa) = (gate.clone(), seen.clone(), passed.clone());
    let fake = move |link: &str| {
        let mut c = std::process::Command::new("sh");
        c.arg("-c")
            .arg(r#"printf %s "$3" > "$2"; i=0; while [ ! -e "$1" ] && [ "$i" -lt 2400 ]; do sleep 0.05; i=$((i+1)); done; : > "$4""#)
            .arg("opener")
            .arg(&g)
            .arg(&se)
            .arg(link)
            .arg(&pa);
        c
    };
    // a refused link starts no opener
    let built = std::cell::Cell::new(false);
    for refused in ["http://example.com", "file:///etc/passwd"] {
        let r = open_url_with(refused, |_| {
            built.set(true);
            std::process::Command::new("true")
        });
        assert!(r.is_err(), "{refused} is refused");
    }
    assert!(!built.get(), "an opener was built for a refused link");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(open_url_with(url, fake));
    });
    // (a watchdog, not a timing check: an opener that was waited for never returns at all)
    let returned = rx.recv_timeout(std::time::Duration::from_secs(120));
    let still_gated = !passed.exists();
    std::fs::write(&gate, b"").unwrap();
    assert_eq!(returned, Ok(Ok(())), "the handler returned while its opener still waited at the gate");
    assert!(still_gated, "the opener had not got past its gate when the handler returned");
    // and the opener was left running: it gets through the gate afterwards
    for _ in 0..2400 {
        if passed.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(passed.exists(), "the opener kept running after the handler returned");
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), url, "the opener was given the link");
    let missing = launch(std::process::Command::new("lc-no-such-opener"));
    assert!(missing.as_ref().is_err_and(|e| e.starts_with("lc-no-such-opener: ")), "{missing:?}");
}

/// The desktop `open_url` service is the system's browser command started by `launch`: an `https://` link only,
/// handed to the browser command as its last argument.
#[test]
fn open_url_hands_https_links_to_the_browser_command() {
    assert!(crate::platform::open_url("http://example.com").is_err(), "only https links");
    assert!(crate::platform::open_url("file:///etc/passwd").is_err());
    let url = "https://github.com/storytold/lightcraft";
    let c = crate::platform::open_url_command(url);
    assert_eq!(c.get_args().last().map(|a| a.to_string_lossy().to_string()), Some(url.to_string()));
}

/// Issue #272: Explorer gets the file to select quoted after `/select,`, with backslashes and
/// without the verbatim prefix, even when the path has spaces (else it opens Documents).
#[test]
fn explorer_select_quotes_the_path() {
    assert_eq!(explorer_select_arg(r"C:\Users\Me\My Photos\IMG 1.jpg"), r#"/select,"C:\Users\Me\My Photos\IMG 1.jpg""#);
    assert_eq!(explorer_select_arg("D:/Example/Photos/IMG_0001.CR3"), r#"/select,"D:\Example\Photos\IMG_0001.CR3""#);
    assert_eq!(explorer_select_arg(r"\\server\share\My Photos\a.jpg"), r#"/select,"\\server\share\My Photos\a.jpg""#);
    assert_eq!(explorer_select_arg(r"\\?\D:\My Photos\a.jpg"), r#"/select,"D:\My Photos\a.jpg""#);
    assert_eq!(explorer_select_arg(r"\\?\UNC\server\share\a.jpg"), r#"/select,"\\server\share\a.jpg""#);
    // a `"` can't end the quoted path and add arguments to the raw command line
    assert_eq!(explorer_select_arg(r#"C:\a" "C:\b.jpg"#), r#"/select,"C:\a C:\b.jpg""#);
    let c = explorer_select_command(r"C:\My Photos\a.jpg");
    assert_eq!(c.get_program(), "explorer");
    let args: Vec<&std::ffi::OsStr> = c.get_args().collect();
    assert_eq!(args, [r#"/select,"C:\My Photos\a.jpg""#]);
}

/// A native absolute path under the temp dir that nothing creates: `/photos/...` is rooted but
/// not absolute on Windows, where the helpers would prepend the current drive. The temp dir is
/// taken as UTF-8 (lossy) because the tests pass these paths on as `String`s; the native-byte
/// case is covered by `file_uri_keeps_non_utf8_bytes_of_the_base_directory`.
fn reveal_fixture(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::temp_dir().to_string_lossy().into_owned()).join(name)
}

/// Issue #4652: reveal builds `file://` URIs for `FileManager1.ShowItems`, so the file manager
/// selects the file instead of opening its folder. The exact spelling is POSIX.
#[cfg(unix)]
#[test]
fn file_uris_encode_for_show_items() {
    assert_eq!(file_uri("/photos/IMG_0001.CR3"), "file:///photos/IMG_0001.CR3");
    assert_eq!(file_uri("/home/Me/My Photos/IMG 1.jpg"), "file:///home/Me/My%20Photos/IMG%201.jpg");
    assert_eq!(file_uri("/photos/café-étude.jpg"), "file:///photos/caf%C3%A9-%C3%A9tude.jpg");
    assert_eq!(file_uri("/photos/a#b%c.jpg"), "file:///photos/a%23b%25c.jpg");
}

/// Platform-neutral part of the URI contract: a native absolute path stays a `file://` URI whose
/// reserved bytes are percent-encoded, so no space, `#` or non-ASCII byte reaches D-Bus raw.
#[test]
fn file_uris_escape_reserved_bytes_for_native_paths() {
    let path = reveal_fixture("lc-uri-fixture").join("My Photos").join("a#b café.jpg");
    let uri = file_uri(&path);
    assert!(uri.starts_with("file://"), "got {uri}");
    assert!(uri.ends_with("a%23b%20caf%C3%A9.jpg"), "got {uri}");
    assert!(uri.contains("My%20Photos"), "got {uri}");
    assert!(uri.is_ascii() && !uri.contains(' ') && !uri.contains('#'), "got {uri}");
}

/// Review on #4653: a relative path resolves against the working directory before encoding,
/// so Help ▸ Open Log Folder with `LIGHTCRAFT_CONFIG_DIR=settings` never mints
/// `file://settings/...` (`settings` as the URI authority). A missing file still resolves (no
/// `canonicalize`, no existence check).
#[test]
fn relative_paths_resolve_against_the_working_directory() {
    let uri = file_uri("settings/logs/lightcraft.log");
    assert!(!uri.starts_with("file://settings"), "relative path must not mint a URI authority, got {uri}");
    assert!(uri.len() > "file://settings/logs/lightcraft.log".len(), "the working directory must be prepended, got {uri}");
    assert!(uri.ends_with("lightcraft.log"), "suffix must survive, got {uri}");
    // a deleted file still resolves: nothing may require it to exist
    let missing = file_uri("nowhere-lightcraft-relative/a b.jpg");
    assert!(!missing.starts_with("file://nowhere"), "missing file must still resolve, got {missing}");
    assert!(missing.contains("nowhere-lightcraft-relative"), "got {missing}");
    assert!(missing.ends_with("a%20b.jpg"), "got {missing}");
    #[cfg(unix)]
    {
        assert!(uri.starts_with("file:///") && uri.ends_with("/settings/logs/lightcraft.log"), "got {uri}");
        assert_eq!(file_uri("/a/b.jpg"), "file:///a/b.jpg");
    }
}

/// Review on #4653: revealing a deleted relative file falls back to its resolved parent, so the
/// Open Log Folder fallback keeps working when the log is gone.
#[test]
fn deleted_relative_file_falls_back_to_its_resolved_parent() {
    use platform::reveal_files_with;
    use platform::reveal_one_with;
    use std::cell::RefCell;
    let failed = |_: &[String]| Err("no service".to_string());
    let resolved = |dir: &std::path::Path| dir.is_absolute() && dir.ends_with("nowhere-lightcraft-relative");
    // single reveal opens the resolved parent, not the relative one
    let opened = RefCell::new(Vec::new());
    let ok = reveal_one_with("nowhere-lightcraft-relative/a.jpg", failed, |dir: &std::path::Path| {
        opened.borrow_mut().push(dir.to_path_buf());
        Ok(())
    });
    assert!(ok.is_ok());
    assert_eq!(opened.borrow().len(), 1);
    assert!(resolved(&opened.borrow()[0]), "fallback must be resolved, got {}", opened.borrow()[0].display());
    // batch reveal does the same for the first file's folder
    let opened = RefCell::new(Vec::new());
    let paths = ["nowhere-lightcraft-relative/a.jpg", "nowhere-lightcraft-relative/b.jpg"].map(String::from);
    let ok = reveal_files_with(&paths, failed, |dir: &std::path::Path| {
        opened.borrow_mut().push(dir.to_path_buf());
        Ok(())
    });
    assert!(ok.is_ok());
    assert_eq!(opened.borrow().len(), 1);
    assert!(resolved(&opened.borrow()[0]), "fallback must be resolved, got {}", opened.borrow()[0].display());
}

/// Review on #4653 (P2): a failed batch `ShowItems` opens the first file's folder directly —
/// one D-Bus attempt, never a second `ShowItems` for `paths[0]` (an unresponsive file manager
/// would otherwise cost two reply timeouts on one UI command).
#[test]
fn batch_reveal_falls_back_without_a_second_show_items() {
    use platform::{parent_dir_for, reveal_files_with};
    use std::cell::{Cell, RefCell};
    let attempts = Cell::new(0);
    let opened = RefCell::new(Vec::new());
    let folder = reveal_fixture("nowhere-lightcraft-batch");
    let paths = [folder.join("a.jpg"), folder.join("b.jpg")].map(|p| p.to_string_lossy().to_string());
    let result = reveal_files_with(
        &paths,
        |_: &[String]| {
            attempts.set(attempts.get() + 1);
            Err("no service".to_string())
        },
        |dir: &std::path::Path| {
            opened.borrow_mut().push(dir.to_path_buf());
            Ok(())
        },
    );
    assert_eq!(result, Ok(lightcraft_ui_egui::Revealed::All), "the one folder holds every file");
    assert_eq!(attempts.get(), 1, "batch failure must cost one ShowItems, not two");
    assert_eq!(opened.borrow().as_slice(), [parent_dir_for(&paths[0])]);
    assert_eq!(opened.borrow().as_slice(), [folder]);
}

/// Issue #4652: several files are selected with one `ShowItems` call carrying every file's URI,
/// and no folder opens.
#[test]
fn batch_reveal_selects_every_file_in_one_show_items_call() {
    use platform::reveal_files_with;
    use std::cell::RefCell;
    let paths = [reveal_fixture("nowhere-lightcraft-many-a").join("a.jpg"), reveal_fixture("nowhere-lightcraft-many-b").join("b.jpg")]
        .map(|p| p.to_string_lossy().to_string());
    let calls = RefCell::new(Vec::new());
    let opened = RefCell::new(Vec::new());
    let result = reveal_files_with(
        &paths,
        |uris: &[String]| {
            calls.borrow_mut().push(uris.to_vec());
            Ok(())
        },
        |dir: &std::path::Path| {
            opened.borrow_mut().push(dir.to_path_buf());
            Ok(())
        },
    );
    assert_eq!(result, Ok(lightcraft_ui_egui::Revealed::All));
    assert_eq!(calls.borrow().as_slice(), [paths.iter().map(platform::file_uri).collect::<Vec<_>>()]);
    assert!(opened.borrow().is_empty());
}

/// Review on #5137: when `ShowItems` fails for files in two folders, only the first file's folder
/// opens and the result says one file is not shown, instead of plain success.
#[test]
fn batch_fallback_reports_the_files_in_other_folders() {
    use platform::reveal_files_with;
    use std::cell::RefCell;
    let first = reveal_fixture("nowhere-lightcraft-split-a");
    let other = reveal_fixture("nowhere-lightcraft-split-b");
    let paths = [first.join("a.jpg"), other.join("b.jpg"), first.join("c.jpg")].map(|p| p.to_string_lossy().to_string());
    let opened = RefCell::new(Vec::new());
    let result = reveal_files_with(
        &paths,
        |_: &[String]| Err("no service".to_string()),
        |dir: &std::path::Path| {
            opened.borrow_mut().push(dir.to_path_buf());
            Ok(())
        },
    );
    assert_eq!(opened.borrow().as_slice(), std::slice::from_ref(&first), "one window, on the first file's folder");
    assert_eq!(result, Ok(lightcraft_ui_egui::Revealed::OneFolder { folder: first.to_string_lossy().into_owned(), missed: 1 }));
    // an opener that fails is the error, not a partial success
    let failed = reveal_files_with(&paths, |_: &[String]| Err("no service".to_string()), |_: &std::path::Path| Err("no opener".to_string()));
    assert_eq!(failed, Err("no opener".to_string()));
}

/// A single file through the multi-file entry point: one `ShowItems` call with its URI, and when
/// that fails its folder opens, which shows everything that was asked for.
#[test]
fn batch_reveal_of_one_file_selects_or_opens_its_folder() {
    use platform::{parent_dir_for, reveal_files_with};
    use std::cell::RefCell;
    let file = reveal_fixture("nowhere-lightcraft-one").join("a b.jpg").to_string_lossy().to_string();
    for selects in [true, false] {
        let calls = RefCell::new(Vec::new());
        let opened = RefCell::new(Vec::new());
        let result = reveal_files_with(
            std::slice::from_ref(&file),
            |uris: &[String]| {
                calls.borrow_mut().push(uris.to_vec());
                if selects { Ok(()) } else { Err("no service".to_string()) }
            },
            |dir: &std::path::Path| {
                opened.borrow_mut().push(dir.to_path_buf());
                Ok(())
            },
        );
        assert_eq!(result, Ok(lightcraft_ui_egui::Revealed::All));
        assert_eq!(calls.borrow().as_slice(), [vec![platform::file_uri(&file)]]);
        let expected: Vec<std::path::PathBuf> = if selects { Vec::new() } else { vec![parent_dir_for(&file)] };
        assert_eq!(opened.borrow().as_slice(), expected.as_slice());
    }
}

/// A non-UTF-8 base directory keeps its raw bytes in the URI (`%FF`), not U+FFFD.
#[cfg(unix)]
#[test]
fn file_uri_keeps_non_utf8_bytes_of_the_base_directory() {
    use std::os::unix::ffi::OsStrExt;
    let base = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/tmp/lc-\xFF"));
    let uri = platform::file_uri_in(std::path::Path::new("a b.jpg"), base);
    assert_eq!(uri, "file:///tmp/lc-%FF/a%20b.jpg");
}

/// A bare file name's fallback folder is the current directory, not the empty string.
#[test]
fn parent_dir_for_a_bare_name_is_the_current_directory() {
    assert_eq!(platform::parent_dir_for("a.jpg"), std::path::Path::new("."));
}

/// The single-file reveal is unchanged: `ShowItems` success selects, failure opens the parent.
#[test]
fn single_reveal_selects_or_falls_back_to_its_parent() {
    use platform::{parent_dir_for, reveal_one_with};
    use std::cell::{Cell, RefCell};
    let file = reveal_fixture("nowhere-lightcraft-single").join("a.jpg").to_string_lossy().to_string();
    // success: selected, no folder opened
    let attempts = Cell::new(0);
    let opened = RefCell::new(Vec::new());
    let ok = reveal_one_with(
        &file,
        |_: &[String]| {
            attempts.set(attempts.get() + 1);
            Ok(())
        },
        |dir: &std::path::Path| {
            opened.borrow_mut().push(dir.to_path_buf());
            Ok(())
        },
    );
    assert!(ok.is_ok());
    assert_eq!(attempts.get(), 1);
    assert!(opened.borrow().is_empty());
    // failure: one attempt, then the parent opens
    let attempts = Cell::new(0);
    let opened = RefCell::new(Vec::new());
    let ok = reveal_one_with(
        &file,
        |_: &[String]| {
            attempts.set(attempts.get() + 1);
            Err("no service".to_string())
        },
        |dir: &std::path::Path| {
            opened.borrow_mut().push(dir.to_path_buf());
            Ok(())
        },
    );
    assert!(ok.is_ok());
    assert_eq!(attempts.get(), 1);
    assert_eq!(opened.borrow().as_slice(), [parent_dir_for(&file)]);
}

#[test]
fn a_control_port_that_is_not_a_number_is_ignored() {
    assert_eq!(control_port_from("--control", Some("7980".into())), Some(7980));
    assert_eq!(control_port_from("--control", Some(" 18001 ".into())), Some(18001));
    assert_eq!(control_port_from("--control", Some("nope".into())), None);
    assert_eq!(control_port_from("--control", Some(String::new())), None);
    assert_eq!(control_port_from("--control", Some("70000".into())), None);
    assert_eq!(control_port_from("LIGHTCRAFT_CONTROL_PORT", None), None);
}

#[test]
fn ui_json_is_written_atomically() {
    let d = dir("atomic");
    let path = d.join("ui.json");
    std::fs::write(&path, b"old").unwrap();
    write_atomic(&path, b"{\"new\": true}").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"{\"new\": true}");
    assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
    // a failed write leaves the old file
    let missing = d.join("gone").join("ui.json");
    assert!(write_atomic(&missing, b"x").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"{\"new\": true}");
    let ui = UiState::default();
    write_atomic(&path, &serde_json::to_vec_pretty(&ui).unwrap()).unwrap();
    let (loaded, warning, ..) = load_prefs_at(&path, true);
    assert!(loaded.is_some() && warning.is_none());
    let _ = std::fs::remove_dir_all(&d);
}

/// Another program (a virus scanner, the search indexer) has `ui.json` open for a moment, without
/// allowing it to be deleted or renamed: the save waits for it and goes through, rather than
/// failing with "Access is denied" at once.
#[cfg(windows)]
#[test]
fn ui_json_save_waits_for_a_file_another_program_has_open_for_a_moment() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let d = dir("held");
    let path = d.join("ui.json");
    std::fs::write(&path, b"{}").unwrap();
    // (shared for reading and writing, not for deleting)
    let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(&path).unwrap();
    // The file is let go by the writer's own hook, when its first rename was refused and it is about
    // to wait and try again: no timing is involved, and a writer that gave up at once would fail
    // the save (or never reach the hook).
    let held = std::rc::Rc::new(std::cell::RefCell::new(Some(held)));
    let waits = std::rc::Rc::new(std::cell::Cell::new(0_u32));
    let _hook = lightcraft_engine::catalog::safe_file::on_rename_wait({
        let (held, waits) = (held.clone(), waits.clone());
        move || {
            waits.set(waits.get() + 1);
            drop(held.borrow_mut().take());
        }
    });
    let mut ui = UiState::default();
    ui.settings.library_path = "held-library".into();
    let mut writer = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    writer.save_ui(&ui, false).unwrap();
    assert!(waits.get() >= 1, "the save waited for the held file, and then went through");
    assert!(held.borrow().is_none());
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["settings"]["libraryPath"], "held-library");
    std::fs::remove_dir_all(d).unwrap();
}

/// Given what the settings remember of the window, when the app's window is built, then it
/// opens at that size, zoomed if it was, where the system puts it; with nothing remembered it
/// opens at the usual size.
#[test]
fn the_window_opens_as_it_was() {
    use lightcraft_ui_egui::window_place::{DEFAULT_SIZE, WindowPlace};
    let fresh = as_remembered(egui::ViewportBuilder::default(), None, false);
    assert_eq!((fresh.inner_size, fresh.position, fresh.maximized), (Some(egui::Vec2::from(DEFAULT_SIZE)), None, None));
    let b = as_remembered(egui::ViewportBuilder::default(), Some(WindowPlace { size: [1300.0, 800.0], zoomed: true }), false);
    assert_eq!((b.inner_size, b.position, b.maximized), (Some(egui::vec2(1300.0, 800.0)), None, Some(true)));
    // Windows: built at its size, maximized once it shows
    let b = as_remembered(egui::ViewportBuilder::default(), Some(WindowPlace { size: [1300.0, 800.0], zoomed: true }), true);
    assert_eq!((b.inner_size, b.maximized), (Some(egui::vec2(1300.0, 800.0)), None));
    // (not asked to un-zoom: macOS would then resize a window that fills its screen)
    let b = as_remembered(egui::ViewportBuilder::default(), Some(WindowPlace { size: [1300.0, 800.0], zoomed: false }), false);
    assert_eq!((b.inner_size, b.position, b.maximized), (Some(egui::vec2(1300.0, 800.0)), None, None));
}

/// Given a window that rests at a size, when the settings are written and read again, then
/// they hold how it was. A window in the file that is not one (a hand edit, another version's)
/// reads as nothing remembered and costs no other setting; and a window resized just before
/// the app quits is remembered at that size.
#[test]
fn the_settings_keep_how_the_window_was() {
    use lightcraft_ui_egui::window_place::{Seen, WindowPlace};
    let d = dir("window");
    let path = d.join("ui.json");
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.ui.settings.library_path = "/pictures/library".into();
    let mut writer = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    writer.save(&mut app).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("\"window\""), "nothing to remember yet");
    let window = WindowPlace { size: [1300.0, 800.0], zoomed: true };
    app.ui.window = Some(window);
    writer.save(&mut app).unwrap();
    let (restored, warning, ..) = load_prefs_at(&path, false);
    assert_eq!((restored.unwrap().window, warning), (Some(window), None));

    // a window that is no window: the file is read all the same, with its other settings
    let text = std::fs::read_to_string(&path).unwrap();
    for odd in [r#""window": {}"#, r#""window": "wide""#, r#""window": {"size": [1, 2, 3]}"#, r#""window": {"size": [null, 800.0]}"#] {
        let start = text.find("\"window\"").unwrap();
        let end = start + text[start..].find('}').unwrap() + 1;
        std::fs::write(&path, format!("{}{odd}{}", &text[..start], &text[end..])).unwrap();
        let (restored, warning, keep, ..) = load_prefs_at(&path, true);
        let restored = restored.unwrap_or_else(|| panic!("{odd}: {warning:?}"));
        assert_eq!((restored.window, restored.settings.library_path.as_str(), warning, keep), (None, "/pictures/library", None, false), "{odd}");
    }

    // resized, and the app quits a moment later: the new size is what is written
    let mut writer = PrefsWriter { path: Some(path.clone()), ..Default::default() };
    let rest = Some(WindowPlace { size: [1300.0, 800.0], zoomed: false });
    writer.window.note(rest, &Seen { size: Some([1500.0, 900.0]), ..Default::default() }, 0.0);
    writer.window_since = std::time::Instant::now().checked_sub(std::time::Duration::from_millis(400));
    assert!(writer.window_since.is_some());
    assert_eq!(writer.window_at_exit(rest), Some(WindowPlace { size: [1500.0, 900.0], zoomed: false }));
    assert_eq!(PrefsWriter::default().window_at_exit(rest), rest, "a window that was never seen");
    let _ = std::fs::remove_dir_all(&d);
}

/// Given the app's window at a size, when the settings writer looks at it frame after frame,
/// then it asks to be woken while the size has still to rest, remembers the size once it has,
/// and asks for nothing more. A window in the settings that is not one (a script set it) is
/// put right before it is gone by.
#[test]
fn the_writer_follows_the_window_from_frame_to_frame() {
    use lightcraft_ui_egui::window_place::WindowPlace;
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let mut writer = PrefsWriter::default();
    let ctx = egui::Context::default();
    let pass = |look: &mut dyn FnMut(&egui::Context)| {
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1300.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| look(ui.ctx()));
        out.textures_delta.clear();
        out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay)
    };
    // (egui's own first frames ask for another: let them pass)
    for _ in 0..3 {
        pass(&mut |_| {});
    }
    app.ui.window = Some(WindowPlace { size: [f32::NAN, 800.0], zoomed: true });
    let asked = pass(&mut |ctx| writer.tick(&mut app, ctx));
    assert_eq!(app.ui.window, None, "no window, and not yet at rest");
    assert!(asked.is_some_and(|wait| wait <= std::time::Duration::from_secs(1)), "{asked:?}");
    // a second later
    writer.window_since = writer.window_since.and_then(|since| since.checked_sub(std::time::Duration::from_secs(1)));
    pass(&mut |ctx| writer.tick(&mut app, ctx));
    assert_eq!(app.ui.window, Some(WindowPlace { size: [1300.0, 800.0], zoomed: false }));
    let asked = pass(&mut |ctx| writer.tick(&mut app, ctx));
    assert!(asked.is_none_or(|wait| wait > std::time::Duration::from_secs(3600)), "at rest and remembered: {asked:?}");
}

/// #1331: on macOS the process ends inside `on_exit`, before eframe would tear the window down.
/// The check runs in a child (this test binary again), since on macOS it ends the process.
#[test]
fn on_exit_ends_the_process_on_macos() {
    if std::env::var_os("LIGHTCRAFT_TEST_ON_EXIT").is_some() {
        let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        let mut app = App(
            app,
            PrefsWriter::default(),
            None,
            NightlyExit::none(),
            #[cfg(target_os = "macos")]
            None,
        );
        println!("calling on_exit");
        eframe::App::on_exit(&mut app, None);
        println!("on_exit returned");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::on_exit_ends_the_process_on_macos", "--nocapture"])
        .env("LIGHTCRAFT_TEST_ON_EXIT", "1")
        .env("LIGHTCRAFT_NO_PREFS", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("calling on_exit"), "the child didn't run the test: {stdout}");
    assert_eq!(stdout.contains("on_exit returned"), !cfg!(target_os = "macos"), "{stdout}");
}

/// Quitting leaves no `catalog.lock.owner` behind, though the process ends without running
/// destructors (macOS): `on_exit` releases the library's lock itself. The child opens a library
/// and calls `on_exit` (on macOS that ends it); the parent looks at the folder afterwards. Other
/// systems drop the app after `on_exit`, which removes the note anyway.
#[test]
fn on_exit_removes_the_lock_owner_note() {
    if let Some(dir) = std::env::var_os("LIGHTCRAFT_TEST_LOCK_DIR") {
        let mut session = lightcraft_engine::Session::new();
        session.open_library(&dir, false).unwrap();
        let mut app = App(
            LightcraftApp::new(session, Services::default()),
            PrefsWriter::default(),
            None,
            NightlyExit::none(),
            #[cfg(target_os = "macos")]
            None,
        );
        eframe::App::on_exit(&mut app, None);
        return;
    }
    let dir = std::env::temp_dir().join(format!("lc-app-lock-owner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::on_exit_removes_the_lock_owner_note", "--nocapture"])
        .env("LIGHTCRAFT_TEST_LOCK_DIR", &dir)
        .env("LIGHTCRAFT_NO_PREFS", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(dir.join("catalog.snap").exists(), "the child didn't open and save the library: {stdout}");
    assert!(!dir.join("catalog.lock.owner").exists(), "the owner note was left behind");
    assert!(lightcraft_engine::Session::new().open_library(&dir, false).is_ok(), "the library is still locked");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #6044: a default library whose catalog first reaches the disk as the app quits is remembered, though the
/// settings are saved before the library. In a child, as `on_exit` ends the process on macOS.
#[test]
fn on_exit_remembers_a_default_library_it_first_puts_on_disk() {
    use lightcraft_engine::library::is_library;
    use lightcraft_ui_egui::panels::library_problem::launch_plan;
    if let Some(d) = std::env::var_os("LIGHTCRAFT_TEST_EXIT_DEFAULT") {
        let d = std::path::PathBuf::from(d);
        let lib = d.join("Lib");
        // a folder where the snapshot is staged: writing it fails until the app quits
        let staged = lib.join("catalog.snap.tmp");
        std::fs::create_dir_all(&staged).unwrap();
        let launch = launch_plan(false, None, None, None, || Some(lib.clone()));
        let (session, problem) = open_session(false, &launch, false);
        assert!(problem.is_none() && !is_library(&lib), "open, with no catalog yet: {problem:?}");
        let dir = session.library.as_ref().unwrap().dir.clone();
        let writer = PrefsWriter { path: Some(d.join("ui.json")), default_library: Some((launch, dir)), ..Default::default() };
        let mut app = App(
            LightcraftApp::new(session, Services::default()),
            writer,
            None,
            NightlyExit::none(),
            #[cfg(target_os = "macos")]
            None,
        );
        std::fs::remove_dir(&staged).unwrap();
        eframe::App::on_exit(&mut app, None);
        return;
    }
    let d = dir("exit-default");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::on_exit_remembers_a_default_library_it_first_puts_on_disk", "--nocapture"])
        .env("LIGHTCRAFT_TEST_EXIT_DEFAULT", &d)
        .env("LIGHTCRAFT_NO_PREFS", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(is_library(&d.join("Lib")), "quitting saved the library");
    let (saved, ..) = load_prefs_at(&d.join("ui.json"), false);
    let next = launch_plan(false, None, None, saved.as_ref().map(|ui| &ui.settings), || Some(d.join("Moved")));
    assert_eq!(next, Launch::Open { dir: Some(d.join("Lib")), alt_asks: true, remembered: true });
    let _ = std::fs::remove_dir_all(&d);
}

/// Quitting waits for a GPU device warm-up still inside the driver, past the exit wait for renders
/// (issue #620): the process can't end safely until it leaves. Shown with a substitute warm-up held
/// on the gate the real one enters, so no GPU and no race; in a child, since shutting down is
/// process-wide. (`shutdown`, not `on_exit`: this runs on macOS too, where `on_exit` ends the process.)
#[test]
fn quitting_waits_for_a_warm_up_past_the_exit_wait() {
    if std::env::var_os("LIGHTCRAFT_TEST_QUIT_WARM_UP").is_some() {
        let hold = lightcraft_engine::gpu::hold_warm_up_for_test().expect("the warm-up gate is open");
        let (tx, rx) = std::sync::mpsc::channel::<&'static str>();
        let quitting = std::thread::spawn(move || {
            // (built here: the app is not `Send`)
            let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
            tx.send("quitting").unwrap();
            // no time at all for renders: only the warm-up wait can hold this up
            app.shutdown(std::time::Duration::ZERO);
            tx.send("quit").unwrap();
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap(), "quitting");
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout),
            "quitting returned while a warm-up was in flight"
        );
        drop(hold);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap(), "quit");
        quitting.join().unwrap();
        println!("quit after the warm-up");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::quitting_waits_for_a_warm_up_past_the_exit_wait", "--nocapture"])
        .env("LIGHTCRAFT_TEST_QUIT_WARM_UP", "1")
        .env("LIGHTCRAFT_NO_PREFS", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{:?}\n{stdout}{}", out.status, String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("quit after the warm-up"), "the child didn't run the test: {stdout}");
}

/// The host reports an ordinary render still running at its deadline, but an idle shutdown is quiet.
#[test]
fn quit_warns_when_an_ordinary_render_outlasts_the_deadline() {
    use lightcraft_engine::media::SourceRef;
    use lightcraft_ui_egui::render::Slot;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    const TEST: &str = "tests::quit_warns_when_an_ordinary_render_outlasts_the_deadline";
    const CHILD: &str = "LIGHTCRAFT_TEST_QUIT_RENDER_TIMEOUT";
    if std::env::var_os(CHILD).is_some() {
        // The app shutdown gate and logger are process-global. No driver is used: a real
        // render-pool worker waits in its source loader and is released before this child returns.
        logging::install().expect("logger in a fresh test child").no_file();
        let mut session = Session::with_demo();
        let id = session.visible_cloned()[0];
        let mut job = session.render_job(id, 32, 32, false, false).unwrap();
        let mut app = LightcraftApp::new(session, Services::default());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        job.source = SourceRef::File {
            path: "held-render-fixture".into(),
            max_edge: 32,
            loader: Some(Arc::new(move |_, _, _| {
                entered_tx.send(()).unwrap();
                // The sender also drops during unwinding, so a failed assertion won't strand the worker.
                let _ = release_rx.lock().unwrap().recv();
                Err("fixture render released".into())
            })),
            fallback: None,
            denoise: None,
            camera_profile: None,
            outliers: false,
            infrared: false,
            lens: None,
            reduced: None,
        };
        app.renderer.request(Slot::Main, job, 1);
        entered_rx.recv_timeout(Duration::from_secs(30)).expect("the real render worker entered its loader");
        stop_background_work_at_exit(&mut app, Duration::ZERO);
        drop(release_tx);
        assert!(app.renderer.shutdown(Duration::from_secs(30)), "released render drained");
        stop_background_work_at_exit(&mut app, Duration::ZERO);
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env("LIGHTCRAFT_GPU", "0")
        .env("LIGHTCRAFT_NO_PREFS", "1")
        .env("LIGHTCRAFT_LOG", "warn")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}\n{stderr}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(stderr.matches("quit: background work was still running past the exit wait").count(), 1, "{stderr}");
}

/// #6901: a window whose device is lost on its first frame (DX12 out of memory) is closed with
/// its start marker armed, so `main` tries the next renderer; the marker covers the first painted
/// frame, not the library open before it, and a window that painted a frame empties it. A loss
/// after that still closes the window instead of leaving it blank, and text being typed is saved
/// first. One frame presented and the device lost while the window waits, before the next pass
/// (heard on another thread), is a loss while running too; lost on another thread while the first
/// frame's UI is still built (its painted pass, after a discarded one), it is a failed start: the
/// frame never reached the painter. (Not on macOS, whose host window also holds the Apple-event
/// intake.)
#[cfg(not(target_os = "macos"))]
#[test]
fn a_window_device_lost_on_the_first_frame_closes_the_window_as_a_failed_start() {
    use lightcraft_engine::gpu::backend::WindowRenderer;
    // (lost on the first frame, frames painted before the loss, heard on the UI thread, heard
    // while the first frame is built)
    for (case, lost_on_first_frame, painted, on_ui_thread, while_built) in
        [(0, true, 1, true, false), (1, false, 2, true, false), (2, false, 1, false, false), (3, true, 1, false, true)]
    {
        let dir = std::env::temp_dir().join(format!("app-window-watch-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = std::sync::Arc::new(window_gpu::Files::new(Some(dir.clone())));
        files.arm(WindowRenderer::Glow);
        // what the app creator does once the window's renderer is up, before the library opens
        files.started(WindowRenderer::Glow);
        assert!(!files.armed(), "the library open is not covered");
        let watch = window_gpu::WindowWatch::default();
        let ctx = egui::Context::default();
        let start = WindowStart { watch: watch.clone(), files: files.clone(), renderer: WindowRenderer::Glow, quit: Default::default() };
        let mut app = App(
            LightcraftApp::new(Session::new(), Services::default()),
            PrefsWriter::default(),
            Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }),
            NightlyExit::none(),
        );
        // one painted frame, as eframe runs it; `true`: it asked to close the window. The first
        // frame takes two passes (its first asks to be discarded, as the library-problem shield
        // does on the frame it is made): the frame is painted only after the second.
        let mut frames = 0;
        let mut pass = |app: &mut App| {
            let first_frame = frames == 0;
            frames += 1;
            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                if app.watch_window(ui.ctx()) {
                    app.0.logic(ui.ctx());
                }
                // what `App::ui` does around the app's own UI
                let builds = !app.closing_on_loss();
                if builds {
                    app.watch_painting();
                }
                if first_frame && ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("a first pass discarded");
                }
                if while_built && first_frame && ui.ctx().current_pass_index() == 1 {
                    // a driver reset heard by the photo renderer while the UI is built
                    let w = watch.clone();
                    std::thread::spawn(move || w.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "driver reset")).join().unwrap();
                }
                if builds {
                    app.watch_handoff(ui.ctx());
                }
            });
            let closes = out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::Close));
            out.drop_without_applying_deltas();
            closes
        };
        assert!(!pass(&mut app));
        assert!(files.armed(), "the first frame is covered, through all its passes");
        if painted == 2 {
            assert!(!pass(&mut app));
            assert!(!files.armed(), "a painted frame ends the start");
        }
        if while_built {
            // heard in the pass above
        } else if on_ui_thread {
            // what wgpu does when a frame can't be recorded for want of memory
            watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
        } else {
            // a driver reset heard by the photo renderer while the first frame is on screen
            let w = watch.clone();
            std::thread::spawn(move || w.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "driver reset")).join().unwrap();
        }
        assert!(pass(&mut app), "the window closes instead of staying blank");
        assert_eq!(watch.closed_on_loss(), Some(lost_on_first_frame), "only a loss before the first frame is a failed start ({case})");
        if painted == 2 {
            assert!(!files.armed(), "a loss while running does not blame the renderer");
        } else {
            assert!(files.armed(), "armed until `main` decides ({case})");
        }
        assert!(!pass(&mut app), "asked once");
        drop(app);
        files.disarm();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// #6901: a window closed on a lost device saves the text being typed first, as the close button
/// does (the app's logic, which would save it, does not run then).
#[cfg(not(target_os = "macos"))]
#[test]
fn a_window_closed_on_a_lost_device_saves_the_text_being_typed() {
    use lightcraft_ui_egui::headless::Headless;
    use serde_json::json;
    const T: std::time::Duration = std::time::Duration::from_secs(30);
    let mut h = Headless::new(LightcraftApp::new(Session::with_demo(), Services::default()), [1200.0, 900.0], 1.0);
    h.settle(T);
    let steps = |h: &mut Headless| {
        for _ in 0..4 {
            h.step();
        }
    };
    let ok = |r: serde_json::Value| assert_eq!(r["ok"], true, "{r}");
    ok(h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "import"}}), T));
    h.settle(T);
    steps(&mut h);
    ok(h.request("ui.clickWidget", json!({"id": "field:settings.copyright", "button": "left"}), T));
    steps(&mut h);
    ok(h.request("ui.text", json!({"text": "Example Name"}), T));
    steps(&mut h);
    let copyright = |app: &mut LightcraftApp| app.run("library.preferences", json!({})).unwrap()["import"]["copyright"].clone();
    assert_eq!(copyright(&mut h.app), json!(""), "nothing is saved while the edit is under way");

    let ctx = h.view.ctx.clone();
    let watch = window_gpu::WindowWatch::default();
    let files = std::sync::Arc::new(window_gpu::Files::new(None));
    let start =
        WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: Default::default() };
    let inner = std::mem::replace(&mut h.app, LightcraftApp::new(Session::new(), Services::default()));
    let mut app = App(inner, PrefsWriter::default(), Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }), NightlyExit::none());
    watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
    assert!(!app.watch_window(&ctx), "closing on the loss");
    assert_eq!(copyright(&mut app.0), json!("Example Name"), "the typed text was dropped as the window closed");
    std::mem::swap(&mut h.app, &mut app.0);
}

/// #6901: a device lost as the window came up, before the first pass armed the start marker, is
/// a failed start too: the window closes with the marker armed, so the next renderer is tried.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_window_device_lost_before_the_first_pass_closes_the_window_as_a_failed_start() {
    use lightcraft_engine::gpu::backend::WindowRenderer;
    let dir = std::env::temp_dir().join(format!("app-window-watch-before-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let files = std::sync::Arc::new(window_gpu::Files::new(Some(dir.clone())));
    files.arm(WindowRenderer::Glow);
    files.started(WindowRenderer::Glow);
    let watch = window_gpu::WindowWatch::default();
    // what `WindowWatch::install` records for a device already lost
    watch.record_loss(eframe::wgpu::DeviceLostReason::Destroyed, "");
    let ctx = egui::Context::default();
    let start = WindowStart { watch: watch.clone(), files: files.clone(), renderer: WindowRenderer::Glow, quit: Default::default() };
    let mut app = App(
        LightcraftApp::new(Session::new(), Services::default()),
        PrefsWriter::default(),
        Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }),
        NightlyExit::none(),
    );
    assert!(!app.watch_window(&ctx), "closing on the loss");
    assert_eq!(watch.closed_on_loss(), Some(true));
    assert!(files.armed(), "the failed start is marked for the next renderer");
    drop(app);
    files.disarm();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every write fails while `fail` is set (an unplugged drive), and panics while `panic` is set;
/// `flushes` counts the waits for the log.
#[derive(Clone, Default)]
struct Unplugged {
    files: lightcraft_catalog::MemStore,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    panic: std::sync::Arc<std::sync::atomic::AtomicBool>,
    flushes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Unplugged {
    fn check(&self) -> std::io::Result<()> {
        assert!(!self.panic.load(std::sync::atomic::Ordering::SeqCst), "the store panics");
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) { Err(std::io::Error::other("drive unplugged")) } else { Ok(()) }
    }
}

impl lightcraft_catalog::Store for Unplugged {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "unplugged".into()
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flushes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// #6901: a window closed on a lost device saves the library by the close's own rule, retrying
/// what could not be written as the close button does. Changes it still cannot write are kept
/// from a restart and from the next renderer (either would open the library as it is on disk,
/// without them), a quit is not quiet then, and the stop message names them. Written on the retry,
/// the restart goes ahead.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_window_closed_on_a_lost_device_does_not_start_again_over_unsaved_changes() {
    use std::sync::atomic::Ordering;
    for drive_back in [false, true] {
        let store = Unplugged::default();
        let mut session = Session::new();
        let stores = lightcraft_engine::library::LibraryStores {
            dir: "unplugged".into(),
            catalog: Box::new(store.clone()),
            files: Box::new(lightcraft_catalog::MemStore::new()),
            on_disk: false,
        };
        session.open_library_in(stores, false).unwrap();
        let watch = window_gpu::WindowWatch::default();
        let ctx = egui::Context::default();
        let files = std::sync::Arc::new(window_gpu::Files::new(None));
        let start =
            WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: Default::default() };
        let mut app = App(
            LightcraftApp::new(session, Services::default()),
            PrefsWriter::default(),
            Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }),
            NightlyExit::none(),
        );
        store.fail.store(true, Ordering::SeqCst);
        let _ = app.0.session.execute("album.create", &serde_json::json!({"name": "Kept"}));
        assert!(app.0.session.unsaved().is_some(), "a change only in memory");
        store.fail.store(!drive_back, Ordering::SeqCst);
        watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
        assert!(!app.watch_window(&ctx), "closing on the loss");
        let after =
            |quit| window_gpu::after_loss(window_gpu::Loss { first_frame: true, quit, unsaved: watch.unsaved().is_some(), ..Default::default() });
        if drive_back {
            assert_eq!(watch.unsaved(), None, "the close's save retried and wrote it");
            assert!(app.0.session.unsaved().is_none());
            assert!(after(false).restart && after(false).next_renderer && after(true).quiet);
        } else {
            let unsaved = watch.unsaved().expect("the change the close could not write is recorded");
            assert!(unsaved.contains("drive unplugged"), "{unsaved}");
            assert!(!after(false).restart && !after(false).next_renderer, "nothing starts without it");
            assert!(!after(true).quiet, "a quit is told what was not saved");
            let what = with_unsaved(window_gpu::lost_window_stop(true).into(), watch.unsaved().as_deref());
            assert!(what.contains("couldn't be written to disk"), "{what}");
        }
    }
}

/// A Trash that is a folder; each move waits for `go` after saying it `arrived`, and says when it
/// `moved` the file. Only where this build has a Trash ([`lightcraft_engine::trash::available`]).
#[cfg(all(unix, not(target_os = "macos")))]
struct HeldBin {
    dir: std::path::PathBuf,
    arrived: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    moved: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
}

#[cfg(all(unix, not(target_os = "macos")))]
impl lightcraft_engine::trash::Bin for HeldBin {
    fn trash(&self, path: &std::path::Path) -> Result<Option<std::path::PathBuf>, lightcraft_engine::trash::BinError> {
        let _ = self.arrived.lock().unwrap().send(());
        let _ = self.go.lock().unwrap().recv();
        let to = self.dir.join(path.file_name().unwrap());
        std::fs::rename(path, &to).map_err(|e| lightcraft_engine::trash::BinError::Failed(e.to_string()))?;
        let _ = self.moved.lock().unwrap().send(());
        Ok(Some(to))
    }

    fn trash_here(&self, _folder: &std::path::Path) -> lightcraft_engine::trash::TrashHere {
        lightcraft_engine::trash::TrashHere::Unknown
    }
}

#[test]
fn a_panic_only_device_loss_is_timed_before_unwind() {
    use std::time::Instant;

    struct ExitWork<'a>(&'a mut Option<Instant>);
    impl Drop for ExitWork<'_> {
        fn drop(&mut self) {
            *self.0 = Some(Instant::now());
        }
    }

    let (_, unrelated) = gpu_crash::catch_window_panic(|| panic!("ordinary panic"));
    assert_eq!(unrelated, None);
    let mut cleanup = None;
    let (result, heard) = gpu_crash::catch_window_panic(|| {
        let _work = ExitWork(&mut cleanup);
        panic!("the device is lost");
    });
    assert!(result.is_err());
    let heard = heard.expect("the hook heard the loss without a device callback");
    let cleanup = cleanup.unwrap();
    assert!(heard <= cleanup);
    let limit = gpu_crash::RAPID_REPEAT;
    let started = heard - limit + std::time::Duration::from_secs(30);
    let after_cleanup = cleanup + std::time::Duration::from_secs(40);
    assert!(lost_again_too_soon(true, heard.duration_since(started)));
    assert!(!lost_again_too_soon(true, after_cleanup.duration_since(started)));
    assert!(!lost_again_too_soon(true, limit));
    assert_eq!(gpu_crash::catch_window_panic(|| ()).1, None);
}

#[cfg(all(unix, not(target_os = "macos")))]
struct HeldTrash {
    app: App,
    watch: window_gpu::WindowWatch,
    photo: std::path::PathBuf,
    id: lightcraft_catalog::PhotoId,
    go: std::sync::mpsc::Sender<()>,
    moved: std::sync::mpsc::Receiver<()>,
    arrived: std::sync::mpsc::Receiver<()>,
}

#[cfg(all(unix, not(target_os = "macos")))]
fn lost_window_with_held_trash(dir: &std::path::Path, store: impl lightcraft_catalog::Store + 'static) -> HeldTrash {
    let mut held = window_with_held_trash(dir, store);
    let ctx = held.app.2.as_ref().unwrap().ctx.clone();
    held.watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
    assert!(!held.app.watch_window(&ctx), "closing on the loss");
    assert_eq!(held.watch.unsaved(), None, "the close's save in the pass that found the loss wrote everything");
    held
}

#[cfg(all(unix, not(target_os = "macos")))]
fn window_with_held_trash(dir: &std::path::Path, store: impl lightcraft_catalog::Store + 'static) -> HeldTrash {
    use lightcraft_ui_egui::headless::Headless;
    use serde_json::json;
    const T: std::time::Duration = std::time::Duration::from_secs(30);
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::create_dir_all(dir.join("photos")).unwrap();
    let photo = dir.join("photos/a.jpg");
    std::fs::write(&photo, "x").unwrap();

    let mut session = Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: dir.join("lib"),
        catalog: Box::new(store),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, false).unwrap();
    let (arrived_tx, arrived) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel();
    let (moved_tx, moved) = std::sync::mpsc::channel();
    session.trash = std::sync::Arc::new(HeldBin {
        dir: dir.join("bin"),
        arrived: std::sync::Mutex::new(arrived_tx),
        go: std::sync::Mutex::new(go_rx),
        moved: std::sync::Mutex::new(moved_tx),
    });
    let id = session.catalog.alloc_photo_id();
    let source = lightcraft_catalog::Source::File { path: photo.to_string_lossy().into_owned() };
    let p = lightcraft_catalog::Photo::new(id, source, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();

    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    let ok = |r: serde_json::Value| assert_eq!(r["ok"], true, "{r}");
    ok(h.request("ui.set", json!({"view": "photoGrid"}), T));
    ok(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T));
    ok(h.request("engine.execute", json!({"command": "dialog.trashFiles", "params": {}}), T));
    h.settle(T);
    ok(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T));
    // the worker holds the file; no pass takes its result from here on
    assert!(h.step_until(T, |_| arrived.try_recv().is_ok()), "the move started");

    let ctx = h.view.ctx.clone();
    let watch = window_gpu::WindowWatch::default();
    let files = std::sync::Arc::new(window_gpu::Files::new(None));
    let start =
        WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: Default::default() };
    let inner = std::mem::replace(&mut h.app, LightcraftApp::new(Session::new(), Services::default()));
    let app = App(inner, PrefsWriter::default(), Some(HostWindow { ctx, textures: None, start: Some(start) }), NightlyExit::none());
    assert!(app.0.trash_run.is_some(), "the Trash work is still under way");
    HeldTrash { app, watch, photo, id, go, moved, arrived }
}

/// #6901: whether LightCraft starts again after its window closed on a lost device is decided on
/// what the exit's last save left unsaved, not on the close's save in the pass that found the
/// loss. Trash work that the worker hands back only as the app exits is written to the catalog
/// then; when the drive has gone meanwhile, the change is not on disk, and nothing starts a copy
/// that would open the library without it (the file has moved already): the message says why.
/// Needs a Trash, which Windows builds do not have yet.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_trash_result_the_exit_cannot_write_keeps_a_lost_window_from_starting_again() {
    use std::sync::atomic::Ordering;
    let dir = std::env::temp_dir().join(format!("lightcraft-exit-trash-{}", std::process::id()));
    let store = Unplugged::default();
    let HeldTrash { mut app, watch, photo, id, go, moved, .. } = lost_window_with_held_trash(&dir, store.clone());

    // the drive goes; the file moves, and its result reaches the catalog only as the app exits
    store.fail.store(true, Ordering::SeqCst);
    go.send(()).unwrap();
    moved.recv_timeout(std::time::Duration::from_secs(30)).expect("the file moved");
    eframe::App::on_exit(&mut app, None);
    assert!(!photo.exists() && app.0.session.catalog.photo(id).is_none(), "the move was applied at exit");

    let after =
        |quit| window_gpu::after_loss(window_gpu::Loss { first_frame: false, quit, unsaved: watch.unsaved().is_some(), ..Default::default() });
    let unsaved = watch.unsaved().expect("what the exit could not write is the answer");
    assert!(unsaved.contains("drive unplugged"), "{unsaved}");
    assert!(!after(false).restart, "no copy opens the library without the change");
    assert!(!after(true).quiet, "a quit is told what was not saved");
    let what = with_unsaved(window_gpu::lost_window_stop(false).into(), watch.unsaved().as_deref());
    assert!(what.contains("drive unplugged"), "{what}");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_control_quit_during_the_exit_trash_wait_keeps_a_lost_window_from_starting_again() {
    use crate::control_server::tests::SocketClient;
    use lightcraft_ui_egui::ControlRequest;
    use serde_json::json;
    const T: std::time::Duration = std::time::Duration::from_secs(30);
    let dir = std::env::temp_dir().join(format!("lightcraft-exit-trash-quit-{}", std::process::id()));
    let HeldTrash { mut app, watch, go, .. } = window_with_held_trash(&dir, lightcraft_catalog::MemStore::new());
    watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "driver reset");
    assert_eq!(watch.check(false), window_gpu::Check::Lost);
    let window = app.2.as_ref().unwrap();
    let ctx = window.ctx.clone();
    let quit = window.start.as_ref().unwrap().quit.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let inner = std::mem::replace(&mut app.0, LightcraftApp::new(Session::new(), Services::default()));
    app.0 = inner.with_control(rx);

    let (first, initial_drain) = ControlRequest::new("ui.inspect", json!({}));
    assert!(control_server::enqueue(&ctx, &tx, first));
    std::thread::scope(|scope| {
        let sender_ctx = ctx.clone();
        let worker = scope.spawn(move || {
            // Exit has taken the first request and cannot finish while this worker holds the file.
            assert_eq!(initial_drain.recv_timeout(T).unwrap()["ok"], false);
            let mut client = SocketClient::new_in_context(tx, sender_ctx, T);
            client.send(1, "app.quit", json!({}));
            // Keep the file held until the real transport replies. An unanswered request would
            // reach the socket's no-frames timeout rather than succeeding after exit settled.
            assert_eq!(client.replies.recv_timeout(T).unwrap(), json!({"id": 1, "ok": true, "result": null}));
            client.send(2, "ui.inspect", json!({}));
            let reply = client.replies.recv_timeout(T).unwrap();
            assert_eq!(reply["id"], 2);
            assert_eq!(reply["ok"], false);
            assert!(reply["error"].as_str().unwrap().contains("window is closing"));
            go.send(()).unwrap();
        });
        eframe::App::on_exit(&mut app, None);
        worker.join().unwrap();
    });

    assert_eq!(watch.unsaved(), None, "the finished Trash move was saved");
    let after =
        window_gpu::after_loss(window_gpu::Loss { first_frame: watch.closed_on_loss() == Some(true), quit: quit.asked(), ..Default::default() });
    assert!(after.quiet && !after.restart && !after.next_renderer, "the late Quit prevents recovery from restarting LightCraft");
    let (request, _) = ControlRequest::new("app.quit", json!({}));
    let (still_connected, _receiver) = std::sync::mpsc::channel();
    assert!(!control_server::enqueue(&ctx, &still_connected, request), "exit closed intake before deciding whether to restart");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Trash work that does not end (a share that stopped answering) holds the exit after a lost
/// window only until its limit: the library still closes, the message says what to look for, and
/// no copy starts again over files left half moved.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn trash_work_the_exit_gives_up_on_keeps_a_lost_window_from_starting_again() {
    use lightcraft_ui_egui::headless::Headless;
    use serde_json::json;
    const T: std::time::Duration = std::time::Duration::from_secs(30);
    let dir = std::env::temp_dir().join(format!("lightcraft-exit-trash-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::create_dir_all(dir.join("photos")).unwrap();
    let photo = dir.join("photos/a.jpg");
    std::fs::write(&photo, "x").unwrap();

    let mut session = Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: dir.join("lib"),
        catalog: Box::new(lightcraft_catalog::MemStore::new()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, false).unwrap();
    let (arrived_tx, arrived) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel();
    let (moved_tx, _moved) = std::sync::mpsc::channel();
    session.trash = std::sync::Arc::new(HeldBin {
        dir: dir.join("bin"),
        arrived: std::sync::Mutex::new(arrived_tx),
        go: std::sync::Mutex::new(go_rx),
        moved: std::sync::Mutex::new(moved_tx),
    });
    let id = session.catalog.alloc_photo_id();
    let source = lightcraft_catalog::Source::File { path: photo.to_string_lossy().into_owned() };
    let p = lightcraft_catalog::Photo::new(id, source, "a.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();

    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    let ok = |r: serde_json::Value| assert_eq!(r["ok"], true, "{r}");
    ok(h.request("ui.set", json!({"view": "photoGrid"}), T));
    ok(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T));
    ok(h.request("engine.execute", json!({"command": "dialog.trashFiles", "params": {}}), T));
    h.settle(T);
    ok(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T));
    assert!(h.step_until(T, |_| arrived.try_recv().is_ok()), "the move started");

    let ctx = h.view.ctx.clone();
    let watch = window_gpu::WindowWatch::default();
    let files = std::sync::Arc::new(window_gpu::Files::new(None));
    let start =
        WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: Default::default() };
    let mut inner = std::mem::replace(&mut h.app, LightcraftApp::new(Session::new(), Services::default()));
    inner.exit_file_work_wait = std::time::Duration::from_millis(200);
    let mut app = App(inner, PrefsWriter::default(), Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }), NightlyExit::none());
    watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
    assert!(!app.watch_window(&ctx), "closing on the loss");
    assert_eq!(watch.unsaved(), None);
    // the move never ends
    eframe::App::on_exit(&mut app, None);
    assert!(app.0.session.trash_busy() && photo.exists(), "the work is still held");

    let after =
        |quit| window_gpu::after_loss(window_gpu::Loss { first_frame: false, quit, unsaved: watch.unsaved().is_some(), ..Default::default() });
    let told = watch.unsaved().expect("the half-done work is told");
    assert!(told.contains("Trash") && told.contains("missing"), "{told}");
    assert!(!after(false).restart, "no copy opens the library over it");
    assert!(!after(true).quiet);
    // Keep the worker blocked until both on_exit and Drop have returned.
    let bin = std::sync::Arc::clone(&app.0.session.trash);
    drop(app);
    assert!(photo.exists());
    go.send(()).unwrap();
    let t0 = std::time::Instant::now();
    while std::sync::Arc::strong_count(&bin) > 1 && t0.elapsed() < T {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(std::sync::Arc::strong_count(&bin), 1, "the detached worker finished");
    assert!(photo.exists(), "the detached worker put the original back");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #6901: the other way round: a change the close could not write in the pass that found the loss,
/// written by the exit's last save once the drive is back, keeps nothing from starting again.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_change_the_exit_writes_after_a_failed_first_save_lets_a_lost_window_start_again() {
    use std::sync::atomic::Ordering;
    let store = Unplugged::default();
    let mut session = Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "unplugged".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, false).unwrap();
    let watch = window_gpu::WindowWatch::default();
    let ctx = egui::Context::default();
    let files = std::sync::Arc::new(window_gpu::Files::new(None));
    let start =
        WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: Default::default() };
    let mut app = App(
        LightcraftApp::new(session, Services::default()),
        PrefsWriter::default(),
        Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }),
        NightlyExit::none(),
    );
    store.fail.store(true, Ordering::SeqCst);
    let _ = app.0.session.execute("album.create", &serde_json::json!({"name": "Kept"}));
    watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
    assert!(!app.watch_window(&ctx), "closing on the loss");
    assert!(watch.unsaved().is_some(), "the first save could not write it");
    store.fail.store(false, Ordering::SeqCst);
    eframe::App::on_exit(&mut app, None);
    assert_eq!(watch.unsaved(), None, "the exit's last save wrote it");
    assert!(app.0.session.unsaved().is_none());
    let after = window_gpu::after_loss(window_gpu::Loss { quit: false, unsaved: watch.unsaved().is_some(), ..Default::default() });
    assert!(after.restart, "nothing is left unsaved: LightCraft starts again");
}

/// An app over `store`'s library, with a window watched by `watch` when given.
#[cfg(not(target_os = "macos"))]
fn app_over(store: &Unplugged, watch: Option<&window_gpu::WindowWatch>) -> App {
    let mut session = Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "unplugged".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, false).unwrap();
    let start = watch.map(|watch| WindowStart {
        watch: watch.clone(),
        files: std::sync::Arc::new(window_gpu::Files::new(None)),
        renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow,
        quit: Default::default(),
    });
    App(
        LightcraftApp::new(session, Services::default()),
        PrefsWriter::default(),
        Some(HostWindow { ctx: egui::Context::default(), textures: None, start }),
        NightlyExit::none(),
    )
}

/// #6901: the exit's last save stops part way (a panic in the store as the library closes) after
/// the pass that found the loss saved everything: what that save did not write may be lost, so
/// LightCraft does not start a copy over the library on disk.
#[cfg(not(target_os = "macos"))]
#[test]
fn an_exit_that_stops_while_saving_keeps_a_lost_window_from_starting_again() {
    use std::sync::atomic::Ordering;
    let store = Unplugged::default();
    let watch = window_gpu::WindowWatch::default();
    let mut app = app_over(&store, Some(&watch));
    let ctx = app.2.as_ref().unwrap().ctx.clone();
    watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "out of memory");
    assert!(!app.watch_window(&ctx), "closing on the loss");
    assert_eq!(watch.unsaved(), None, "the close's save in the pass that found the loss wrote everything");
    store.fail.store(true, Ordering::SeqCst);
    let _ = app.0.session.execute("album.create", &serde_json::json!({"name": "Kept"}));
    assert!(app.0.session.unsaved().is_some(), "a change only in memory");
    store.panic.store(true, Ordering::SeqCst);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eframe::App::on_exit(&mut app, None)));
    assert!(stopped.is_err(), "the exit stopped while saving");
    store.panic.store(false, Ordering::SeqCst);
    assert!(watch.unsaved().is_some(), "a save that did not finish counts as unsaved");
    let after = window_gpu::after_loss(window_gpu::Loss { quit: false, unsaved: watch.unsaved().is_some(), ..Default::default() });
    assert!(!after.restart, "no copy opens the library without the change");
}

#[cfg(not(target_os = "macos"))]
mod loss_startup_and_requests {
    use super::*;
    use lightcraft_ui_egui::ControlRequest;
    use serde_json::json;
    use std::sync::atomic::Ordering;

    #[test]
    fn a_panic_during_the_first_loss_save_keeps_recovery_from_starting() {
        let store = Unplugged::default();
        let watch = window_gpu::WindowWatch::default();
        let mut app = app_over(&store, Some(&watch));
        let ctx = app.2.as_ref().unwrap().ctx.clone();
        store.fail.store(true, Ordering::SeqCst);
        let _ = app.0.session.execute("album.create", &json!({"name": "Pending"}));
        assert!(app.0.session.unsaved().is_some());
        store.panic.store(true, Ordering::SeqCst);
        watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "driver reset");
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.watch_window(&ctx)));
        store.panic.store(false, Ordering::SeqCst);
        assert!(stopped.is_err());
        let unsaved = watch.unsaved().expect("the first save was incomplete");
        assert!(unsaved.contains("saving the library"), "{unsaved}");
        for first_frame in [false, true] {
            let after = window_gpu::after_loss(window_gpu::Loss { first_frame, unsaved: true, ..Default::default() });
            assert!(!after.restart && !after.next_renderer);
        }
    }

    #[test]
    fn an_unread_control_quit_survives_a_painter_panic_without_a_callback() {
        for abandon in [false, true] {
            let watch = window_gpu::WindowWatch::default();
            let mut app = app_over(&Unplugged::default(), Some(&watch));
            let window = app.2.as_ref().unwrap();
            let ctx = window.ctx.clone();
            let quit = window.start.as_ref().unwrap().quit.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let inner = std::mem::replace(&mut app.0, LightcraftApp::new(Session::new(), Services::default()));
            app.0 = inner.with_control(rx);
            let (request, reply) = ControlRequest::new("app.quit", json!({}));
            if abandon {
                assert!(ControlRequest::abandon(&request.state));
            }
            let (other, other_reply) = ControlRequest::new("ui.inspect", json!({}));
            let (result, heard) = gpu_crash::catch_window_panic(move || {
                let _app = app;
                assert!(control_server::enqueue(&ctx, &tx, request));
                assert!(control_server::enqueue(&ctx, &tx, other));
                panic!("the device is lost");
            });
            assert!(result.is_err() && heard.is_some());
            assert_eq!(watch.lost(), None);
            assert_eq!(quit.asked(), !abandon);
            if abandon {
                assert!(reply.try_recv().is_err());
            } else {
                assert_eq!(reply.try_recv().unwrap()["ok"], true);
            }
            assert_eq!(other_reply.try_recv().unwrap()["ok"], false);
            let after = window_gpu::after_loss(window_gpu::Loss { first_frame: true, quit: quit.asked(), ..Default::default() });
            assert_eq!(after.quiet, !abandon);
            assert_eq!(after.next_renderer, abandon);
        }
    }
}

/// #6901: an ordinary quit (a watched window, no lost device) waits for the catalog log no more
/// often than one without the watch, and leaves no answer for a restart.
#[cfg(not(target_os = "macos"))]
#[test]
fn an_ordinary_quit_waits_for_the_log_as_often_as_without_the_watch() {
    use std::sync::atomic::Ordering;
    let flushes = |watched: bool| {
        let store = Unplugged::default();
        let watch = window_gpu::WindowWatch::default();
        let mut app = app_over(&store, watched.then_some(&watch));
        let _ = app.0.session.execute("album.create", &serde_json::json!({"name": "Kept"}));
        let before = store.flushes.load(Ordering::SeqCst);
        eframe::App::on_exit(&mut app, None);
        assert_eq!(watch.unsaved(), None, "nothing is left for a restart to decide on");
        store.flushes.load(Ordering::SeqCst) - before
    };
    let plain = flushes(false);
    assert!(plain > 0, "the quit waits for the log at least once");
    assert_eq!(flushes(true), plain, "the watch adds no wait");
}

/// #6901: launch files keep the restart guard up from the library chooser to the end of their
/// import: handed on to the waiting queue, then accepted by the importer (both queues are empty
/// then, but reopening the library would not resume the import). An import the person started
/// holds no launch files.
#[test]
fn launch_files_keep_the_restart_guard_through_their_import() {
    let mut app = LightcraftApp::new(Session::new(), Services::default());
    assert!(!launch_files_held(&app, false));
    let photo = std::env::temp_dir().join("lightcraft-launch-held.dng").to_string_lossy().into_owned();
    let mut problem = LibraryProblem::new("missing", "not found");
    problem.pending_import = vec![photo];
    app.library_problem = Some(problem);
    assert!(launch_files_held(&app, false), "at the chooser");
    // the chooser hands them on
    let files = app.library_problem.take().map(|p| p.pending_import).unwrap_or_default();
    app.waiting_import.files.extend(files);
    assert!(launch_files_held(&app, true), "waiting for the importer");
    // the importer accepts them
    let files = std::mem::take(&mut app.waiting_import.files);
    lightcraft_ui_egui::import::start_paths(&mut app, files).unwrap();
    assert!(app.import.is_some() && app.waiting_import.files.is_empty() && app.library_problem.is_none());
    assert!(launch_files_held(&app, true), "accepted, not finished");
    assert!(!launch_files_held(&app, false), "an import that held no launch files");
    // finished
    app.import = None;
    assert!(!launch_files_held(&app, true));
}

/// #6901: once the window closes on a lost device it runs nothing, and every way of asking to
/// quit that it would have read goes through one rule (`App::note_quit_while_closing`): in the pass
/// that finds the loss, in a closing pass after it, and as the window exits, before either way out
/// decides. The person's key for Quit; Quit over the control channel, which is answered (any other
/// request is answered and not run); the close button, pressed in the pass that finds the loss.
/// Asked nowhere, LightCraft starts again; so it does after a closing pass whose close is the
/// window's own.
#[cfg(not(target_os = "macos"))]
#[test]
fn every_quit_asked_while_the_window_closes_on_a_loss_is_obeyed() {
    use serde_json::json;
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Source {
        None,
        Key,
        Control,
        CloseButton,
    }
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum When {
        LossPass,
        ClosingPass,
        Exit,
    }
    let cases = [
        (Source::None, When::LossPass, false),
        (Source::Key, When::LossPass, true),
        (Source::Key, When::ClosingPass, true),
        (Source::Control, When::LossPass, true),
        (Source::Control, When::ClosingPass, true),
        (Source::Control, When::Exit, true),
        (Source::CloseButton, When::LossPass, true),
        // the window's own close sets the same flag in the passes after the loss
        (Source::CloseButton, When::ClosingPass, false),
    ];
    for (source, when, quit) in cases {
        let case = format!("{source:?} in the {when:?}");
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = LightcraftApp::new(Session::new(), Services::default()).with_control(rx);
        let ctx = egui::Context::default();
        let watch = window_gpu::WindowWatch::default();
        let intent = quit_intent::QuitIntent::default();
        let files = std::sync::Arc::new(window_gpu::Files::new(None));
        let start =
            WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: intent.clone() };
        let mut app =
            App(inner, PrefsWriter::default(), Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }), NightlyExit::none());
        let view = app.0.ui.view;
        // what the pass brings: the source's input when it is the pass's, and a request that is no quit
        let input = |at: When| {
            let mut input = egui::RawInput::default();
            if at == when && source == Source::Key {
                let m = egui::Modifiers::COMMAND;
                input.events.push(egui::Event::Key {
                    key: egui::Key::Q,
                    physical_key: Some(egui::Key::Q),
                    pressed: true,
                    repeat: false,
                    modifiers: m,
                });
            }
            if at == when && source == Source::CloseButton || at == When::ClosingPass {
                // (after the loss pass the window's own Close is in every pass)
                input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
            }
            input
        };
        let send = |at: When, method: &str| {
            let (req, reply) = lightcraft_ui_egui::control::ControlRequest::new(method, json!({"command": "view.gridToggle"}));
            if at == when && source == Source::Control || method != "app.quit" {
                tx.send(req).unwrap();
            }
            reply
        };
        let other = send(When::LossPass, "engine.execute");
        let asked = send(When::LossPass, "app.quit");
        watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "driver reset");
        let mut runs = true;
        ctx.run_ui(input(When::LossPass), |ui| runs = app.watch_window(ui.ctx())).drop_without_applying_deltas();
        assert!(!runs, "{case}: closing on the loss");
        let other_reply = other.try_recv().expect("answered in the pass");
        assert_eq!(other_reply["ok"], false, "{case}: not run, and told why: {other_reply}");
        let asked = if when == When::ClosingPass { send(When::ClosingPass, "app.quit") } else { asked };
        let mut runs = true;
        ctx.run_ui(input(When::ClosingPass), |ui| runs = app.watch_window(ui.ctx())).drop_without_applying_deltas();
        assert!(!runs, "{case}: still closing");
        let asked = if when == When::Exit { send(When::Exit, "app.quit") } else { asked };
        eframe::App::on_exit(&mut app, None);
        // what both ways out decide
        let after = window_gpu::after_loss(window_gpu::Loss { quit: intent.asked(), unsaved: watch.unsaved().is_some(), ..Default::default() });
        assert_eq!((after.quiet, after.restart), (quit, !quit), "{case}");
        if source == Source::Control {
            assert_eq!(asked.try_recv().map(|r| r["ok"].clone()), Ok(json!(true)), "{case}: answered");
        }
        assert_eq!(app.0.ui.view, view, "{case}: nothing else was run");
    }
}

/// #6901: a window lost while it carries out a quit ends quietly, as the person asked: a quit
/// asked for through the control channel and not run yet, one waiting for their answer in the quit
/// prompt, one whose close is under way, and the close button pressed just before the pass that
/// finds the loss. A quit taken back by Cancel counts as none, and the loss starts LightCraft again
/// then.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_window_lost_while_it_quits_does_not_start_again() {
    use lightcraft_ui_egui::{QuitPrompt, headless::Headless};
    use serde_json::json;
    const T: std::time::Duration = std::time::Duration::from_secs(30);
    let click = |h: &mut Headless, button: &str| {
        assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(id, _)| id == button)), "{button}");
        h.step();
        assert_eq!(h.request("ui.clickWidget", json!({"id": button}), T)["ok"], true);
        for _ in 0..4 {
            h.step();
        }
    };
    for (case, quitting) in [("asked", true), ("prompt", true), ("closing", true), ("close button", true), ("cancelled", false), ("never", false)] {
        let mut h = Headless::new(LightcraftApp::new(Session::new(), Services::default()), [1200.0, 900.0], 1.0);
        h.step();
        match case {
            "asked" => {
                h.app.run("app.quit", json!({})).unwrap();
            }
            "prompt" | "cancelled" => {
                // what Quit raises while a task runs
                h.app.quit_prompt = Some(QuitPrompt::Tasks("1 task is still running: Import. Quitting stops it.".into()));
                assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(id, _)| id == "button:quitCancel")));
                if case == "cancelled" {
                    click(&mut h, "button:quitCancel");
                    assert!(h.app.quit_prompt.is_none());
                }
            }
            "closing" => {
                h.app.run("app.quit", json!({})).unwrap();
                assert!(h.step_until(T, Headless::quit_requested), "the close was allowed");
            }
            _ => {}
        }
        let ctx = h.view.ctx.clone();
        let watch = window_gpu::WindowWatch::default();
        let quit = quit_intent::QuitIntent::default();
        let files = std::sync::Arc::new(window_gpu::Files::new(None));
        let start = WindowStart { watch: watch.clone(), files, renderer: lightcraft_engine::gpu::backend::WindowRenderer::Glow, quit: quit.clone() };
        let inner = std::mem::replace(&mut h.app, LightcraftApp::new(Session::new(), Services::default()));
        let mut app =
            App(inner, PrefsWriter::default(), Some(HostWindow { ctx: ctx.clone(), textures: None, start: Some(start) }), NightlyExit::none());
        // what both ways out decide once the window is gone
        let after = || window_gpu::after_loss(window_gpu::Loss { quit: quit.asked(), unsaved: watch.unsaved().is_some(), ..Default::default() });
        app.note_quitting();
        if case != "close button" {
            assert_eq!(after().quiet, quitting, "as of the last pass, for a renderer that panics ({case})");
        }
        // (the pass that finds the loss notes it itself)
        quit.note_window(false);
        watch.record_loss(eframe::wgpu::DeviceLostReason::Unknown, "driver reset");
        // the pass that finds the loss; the close button was pressed just before it
        let mut input = egui::RawInput::default();
        if case == "close button" {
            input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        }
        let mut runs = true;
        ctx.run_ui(input, |ui| runs = app.watch_window(ui.ctx())).drop_without_applying_deltas();
        assert!(!runs, "closing on the loss");
        let after = after();
        assert_eq!((after.quiet, after.restart), (quitting, !quitting), "{case}");
        std::mem::swap(&mut h.app, &mut app.0);
    }
}

// These regressions use the desktop fixture that starts a Trash move through the UI.
#[cfg(all(unix, not(target_os = "macos")))]
mod panic_trash {
    use super::*;

    #[test]
    fn a_panic_before_exit_keeps_the_trash_timeout_verdict() {
        let root = dir("panic-trash-timeout");
        let HeldTrash { mut app, watch, photo, go, moved, .. } = window_with_held_trash(&root, lightcraft_catalog::MemStore::new());
        let bin = std::sync::Arc::clone(&app.0.session.trash);
        app.0.exit_file_work_wait = std::time::Duration::ZERO;
        let (result, panic_at) = gpu_crash::catch_window_panic(move || {
            let _app = app;
            panic!("the device is lost");
        });
        assert!(result.is_err() && panic_at.is_some());
        assert!(photo.exists(), "the mover is still held");
        let told = watch.unsaved().expect("the timeout still reaches the host after Drop");
        assert!(told.contains("Trash") && told.contains("missing"), "{told}");
        go.send(()).unwrap();
        moved.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        let started = std::time::Instant::now();
        while std::sync::Arc::strong_count(&bin) > 1 && started.elapsed() < std::time::Duration::from_secs(30) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(std::sync::Arc::strong_count(&bin), 1, "the detached worker completed rollback");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_panic_before_exit_settles_trash_history_and_answers_control() {
        use lightcraft_ui_egui::control::{Outcome, handle};
        use serde_json::json;
        const T: std::time::Duration = std::time::Duration::from_secs(30);
        for undo in [true, false] {
            let command = if undo { "edit.undo" } else { "edit.redo" };
            let root = dir(command);
            let HeldTrash { mut app, watch, photo, id, go, moved, arrived } = window_with_held_trash(&root, lightcraft_catalog::MemStore::new());
            let ctx = app.2.as_ref().unwrap().ctx.clone();
            let collect = |app: &mut App| {
                let started = std::time::Instant::now();
                while app.0.session.trash_busy() {
                    ctx.run_ui(egui::RawInput::default(), |ui| app.0.logic(ui.ctx())).drop_without_applying_deltas();
                    assert!(started.elapsed() < T, "the Trash result should be collected");
                    std::thread::yield_now();
                }
            };
            go.send(()).unwrap();
            moved.recv_timeout(T).unwrap();
            collect(&mut app);
            assert!(!photo.exists() && app.0.session.catalog.photo(id).is_none());
            if !undo {
                app.0.run("edit.undo", json!({})).unwrap();
                collect(&mut app);
                assert!(photo.exists());
            }
            let (request, reply) = lightcraft_ui_egui::ControlRequest::new("engine.execute", json!({"command": command}));
            assert!(request.take());
            assert!(matches!(handle(&mut app.0, &ctx, &request), Outcome::Later));
            if !undo {
                arrived.recv_timeout(T).unwrap();
                go.send(()).unwrap();
            }
            assert!(app.0.trash_run.is_none() && app.0.session.trash_busy(), "only the history task holds the lease");
            let (result, _) = gpu_crash::catch_window_panic(move || {
                let _app = app;
                panic!("the device is lost");
            });
            assert!(result.is_err());
            assert_eq!(reply.try_recv().unwrap()["ok"], true);
            assert_eq!(photo.exists(), undo);
            assert_eq!(watch.unsaved(), None);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

#[test]
fn custom_title_bar_logo_modes_persist_across_restart_and_sync_deterministically() {
    use lightcraft_ui_egui::state::TitleBarLogoMode;

    // Verify full ui.json save -> load round-trip preserves both custom modes.
    for mode in [TitleBarLogoMode::AstronomicalRed, TitleBarLogoMode::Transparent] {
        let d = dir(&format!("logo-mode-restart-{}", mode.id()));
        let path = d.join("ui.json");
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        app.ui.settings.title_bar_logo_mode = mode;
        let mut writer = PrefsWriter { path: Some(path.clone()), ..Default::default() };
        writer.save(&mut app).unwrap();
        let (restored, warning, keep) = load_prefs_at(&path, false);
        assert!(warning.is_none() && !keep, "{warning:?}");
        assert_eq!(restored.unwrap().settings.title_bar_logo_mode, mode);
        let _ = std::fs::remove_dir_all(&d);
    }

    // Exercise sync_main_title_bar_logo directly across startup, steady-state refresh, and mode changes.
    let ctx = egui::Context::default();
    let scale_bits = ctx.native_pixels_per_point().unwrap_or_else(|| ctx.pixels_per_point()).to_bits();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.ui.settings.title_bar_logo_mode = TitleBarLogoMode::FullColor;

    let mut calls = 0usize;
    sync_main_title_bar_logo(&mut app, &ctx, || {
        calls += 1;
        None
    });
    assert_eq!(calls, 1, "initial FullColor sync queries the native window");
    app.applied_title_bar_logo = Some((TitleBarLogoMode::FullColor, scale_bits));
    sync_main_title_bar_logo(&mut app, &ctx, || {
        calls += 1;
        None
    });
    assert_eq!(calls, 1, "steady-state FullColor does not re-query the native window");

    // Custom modes apply on change and check refresh_native_window on subsequent frames so any
    // lazy startup ICON_SMALL overwrite is recovered deterministically.
    for mode in [TitleBarLogoMode::AstronomicalRed, TitleBarLogoMode::Transparent] {
        app.ui.settings.title_bar_logo_mode = mode;
        app.applied_title_bar_logo = None;
        let before = calls;
        sync_main_title_bar_logo(&mut app, &ctx, || {
            calls += 1;
            None
        });
        assert_eq!(calls, before + 1, "switching to {mode:?} applies immediately");
        app.applied_title_bar_logo = Some((mode, scale_bits));
        sync_main_title_bar_logo(&mut app, &ctx, || {
            calls += 1;
            None
        });
        assert_eq!(calls, before + 2, "custom mode {mode:?} invokes refresh check on subsequent frames");
    }
}
