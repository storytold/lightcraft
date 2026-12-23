//! LightCraft-specific `craft-nightly` profile specification and extra security-fence roots.

use std::ffi::OsString;
use std::path::PathBuf;

use craft_nightly::AppProfileSpec;
use lightcraft_engine::config::PORTABLE_MARKERS;
use lightcraft_engine::library::DEFAULT_NAME;

pub const APP_ID: &str = "lightcraft";

pub const PROFILE_FOLDERS: [&str; 9] =
    ["Library", "logs", "slideshow-templates", "lensfun", "models", "denoise-models", "defringe-models", "geonames", "camera-profiles"];

/// Builds the `craft-nightly` isolation specification for LightCraft using the current process environment.
pub fn app_profile_spec() -> AppProfileSpec {
    app_profile_spec_with(|key| std::env::var_os(key), lightcraft_engine::library::pictures_folder())
}

/// The specification for the environment `env`, whose Pictures folder (as the desktop names it,
/// `lightcraft_engine::library::pictures_folder`) is `pictures`.
pub(crate) fn app_profile_spec_with(env: impl Fn(&str) -> Option<OsString>, pictures: Option<PathBuf>) -> AppProfileSpec {
    AppProfileSpec {
        app_id: APP_ID,
        display_name: "LightCraft",
        stable_dir_names: &["LightCraft", "lightcraft"],
        stable_package_id: "ai.storyteller.lightcraft",
        nightly_package_id: "ai.storyteller.lightcraft.nightly",
        profile_root_env: None,
        forbidden_env_vars: &["LIGHTCRAFT_CONFIG_DIR", "LIGHTCRAFT_LIBRARY"],
        portable_markers: &PORTABLE_MARKERS,
        folder_only_entries: &PROFILE_FOLDERS,
        extra_forbidden_roots: extra_forbidden_roots_with(&env, pictures),
    }
}

fn non_empty_abs(env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    let value = env(key)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

fn extra_forbidden_roots_with(env: &impl Fn(&str) -> Option<OsString>, pictures: Option<PathBuf>) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    #[cfg(target_os = "windows")]
    {
        // The MSI's default per-machine folder (lightcraft.wxs); a per-user install goes under
        // Programs, and a custom folder is fenced by `craft-nightly` via the executable directory.
        if let Some(local) = non_empty_abs(env, "LOCALAPPDATA") {
            roots.push(local.join("Programs").join("ArtCraft").join("LightCraft"));
        }
        for key in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = non_empty_abs(env, key) {
                roots.push(base.join("ArtCraft").join("LightCraft"));
            }
        }
        // (from HOME when USERPROFILE isn't set, as Stable finds it: `library::default_dir`)
        if let Some(home) = non_empty_abs(env, "USERPROFILE").or_else(|| non_empty_abs(env, "HOME")) {
            roots.push(home.join("Pictures").join(DEFAULT_NAME));
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        roots.extend(["/usr/bin/lightcraft", "/usr/local/bin/lightcraft", "/opt/lightcraft"].map(PathBuf::from));
        if let Some(home) = non_empty_abs(env, "HOME") {
            // The stable Flatpak keeps its data in its own per-app folder.
            roots.push(home.join(".var/app/ai.storyteller.lightcraft"));
            // Stable's default library (`lightcraft_engine::library::default_dir`).
            roots.push(home.join("Pictures").join(DEFAULT_NAME));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = non_empty_abs(env, "HOME") {
            let library = home.join("Library");
            roots.push(library.join("Preferences/ai.storyteller.lightcraft.plist"));
            roots.push(library.join("Saved Application State/ai.storyteller.lightcraft.savedState"));
            roots.push(home.join("Applications/LightCraft.app"));
            roots.push(home.join("Pictures").join(DEFAULT_NAME));
        }
        roots.push(PathBuf::from("/Applications/LightCraft.app"));
    }

    // Stable's default library in the desktop's Pictures folder too, when that is another folder
    // (translated or moved, issue #6044): the one in ~/Pictures above stays Stable's while it is there
    #[cfg(any(unix, target_os = "windows"))]
    if let Some(library) = pictures.map(|p| p.join(DEFAULT_NAME)).filter(|l| l.is_absolute() && !roots.contains(l)) {
        roots.push(library);
    }

    #[cfg(not(any(unix, target_os = "windows")))]
    let _ = (env, pictures);

    roots
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_nightly::{ProfileError, validate_and_prepare_root};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = loop {
                let candidate = std::env::temp_dir().join(format!(
                    "lightcraft-profile-spec-{label}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => break std::fs::canonicalize(candidate).unwrap(),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create temp dir: {error}"),
                }
            };
            Self(root)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn app_profile_spec_preserves_lightcraft_isolation_contract() {
        let mut env = BTreeMap::<String, OsString>::new();
        let fake_home = if cfg!(windows) { PathBuf::from(r"C:\Users\Skylar") } else { PathBuf::from("/home/skylar") };
        env.insert("HOME".into(), fake_home.clone().into_os_string());
        env.insert("USERPROFILE".into(), fake_home.clone().into_os_string());
        env.insert("LOCALAPPDATA".into(), fake_home.join("AppData").join("Local").into_os_string());
        env.insert("ProgramFiles".into(), PathBuf::from(r"C:\Program Files").into_os_string());

        let translated = fake_home.join("Afbeeldingen");
        let spec = app_profile_spec_with(|key| env.get(key).cloned(), Some(translated.clone()));
        assert_eq!(spec.app_id, "lightcraft");
        assert_eq!(spec.display_name, "LightCraft");
        assert_eq!(spec.stable_dir_names, &["LightCraft", "lightcraft"]);
        assert_eq!(spec.stable_package_id, "ai.storyteller.lightcraft");
        assert_eq!(spec.nightly_package_id, "ai.storyteller.lightcraft.nightly");
        assert_eq!(spec.profile_root_env, None);
        assert_eq!(spec.forbidden_env_vars, &["LIGHTCRAFT_CONFIG_DIR", "LIGHTCRAFT_LIBRARY"]);
        assert_eq!(spec.portable_markers, &["portable.txt", "LightCraft.portable"]);
        assert_eq!(spec.folder_only_entries, &PROFILE_FOLDERS);
        assert!(
            spec.extra_forbidden_roots.contains(&fake_home.join("Pictures").join("LightCraft Library")),
            "stable default library must be fenced: {:?}",
            spec.extra_forbidden_roots
        );
        assert!(
            spec.extra_forbidden_roots.contains(&translated.join("LightCraft Library")),
            "stable default library in a translated Pictures folder must be fenced: {:?}",
            spec.extra_forbidden_roots
        );

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            assert!(spec.extra_forbidden_roots.contains(&fake_home.join(".var/app/ai.storyteller.lightcraft")));
            assert!(spec.extra_forbidden_roots.contains(&PathBuf::from("/opt/lightcraft")));
        }

        #[cfg(target_os = "macos")]
        {
            assert!(spec.extra_forbidden_roots.contains(&fake_home.join("Library/Preferences/ai.storyteller.lightcraft.plist")));
            assert!(spec.extra_forbidden_roots.contains(&fake_home.join("Library/Saved Application State/ai.storyteller.lightcraft.savedState")));
            assert!(spec.extra_forbidden_roots.contains(&PathBuf::from("/Applications/LightCraft.app")));
        }

        #[cfg(target_os = "windows")]
        {
            assert!(
                spec.extra_forbidden_roots.contains(&fake_home.join("AppData").join("Local").join("Programs").join("ArtCraft").join("LightCraft"))
            );
            assert!(spec.extra_forbidden_roots.contains(&PathBuf::from(r"C:\Program Files").join("ArtCraft").join("LightCraft")));
        }
    }

    #[test]
    fn nightly_profile_reopens_after_saving_settings_and_session_state() {
        let tmp = TempDir::new("reopen");
        let private = tmp.0.join("nightly-profile");
        let spec = app_profile_spec();
        assert_eq!(validate_and_prepare_root(&private, &spec).unwrap(), private);
        for name in ["ui.json", "nightly-session.lock", "nightly-session.json"] {
            std::fs::write(private.join(name), b"saved profile data").unwrap();
        }
        for name in PROFILE_FOLDERS {
            std::fs::create_dir(private.join(name)).unwrap();
        }
        assert_eq!(validate_and_prepare_root(&private, &spec).unwrap(), private);
        for name in ["ui.json", "nightly-session.lock", "nightly-session.json"] {
            assert_eq!(std::fs::read(private.join(name)).unwrap(), b"saved profile data");
        }
        assert!(PROFILE_FOLDERS.iter().all(|name| private.join(name).is_dir()));
    }

    #[test]
    fn failed_profile_preparation_does_not_start_with_stable() {
        let tmp = TempDir::new("file-root");
        let root = tmp.0.join("not-a-directory");
        std::fs::write(&root, b"an ordinary file").unwrap();
        let argv = craft_nightly::launch_arguments(&root, &[]);
        let result = crate::launch_profile::prepare(craft_nightly::BuildFlavor::NightlyV1, argv);
        assert!(matches!(result, Err(ProfileError::NotADirectory(_))));
        assert_eq!(std::fs::read(&root).unwrap(), b"an ordinary file");
    }

    #[test]
    fn validate_and_prepare_root_enforces_folder_only_and_extra_forbidden_roots() {
        if std::env::var_os("LIGHTCRAFT_CONFIG_DIR").is_some() || std::env::var_os("LIGHTCRAFT_LIBRARY").is_some() {
            return;
        }
        let tmp = TempDir::new("validate");
        let forbidden = tmp.0.join("Pictures").join("LightCraft Library");
        let mut spec = app_profile_spec();
        spec.extra_forbidden_roots.push(forbidden.clone());

        let overlap = validate_and_prepare_root(&forbidden.join("nightly"), &spec);
        assert!(matches!(overlap, Err(ProfileError::ForbiddenRootOverlap { .. })));
        assert!(!forbidden.exists());

        let private = tmp.0.join("nightly-profile");
        let prepared = validate_and_prepare_root(&private, &spec).unwrap();
        assert_eq!(prepared, private);

        std::fs::write(prepared.join("Library"), b"not a directory").unwrap();
        let bad_entry = validate_and_prepare_root(&prepared, &spec);
        assert!(matches!(bad_entry, Err(ProfileError::ExpectedDirectoryEntry(_))));
    }
}
