//! Nightly-v1 bootstrap backed by `craft-nightly`. Selected before logging, updates, fonts or
//! saved state. Stable launches retain their original arguments and directory policy.

use std::ffi::OsString;

pub use craft_nightly::{BuildFlavor, Launch, Profile, ProfileError};

static STABLE: Profile = Profile::Stable;

pub fn current() -> &'static Profile {
    craft_nightly::current().unwrap_or(&STABLE)
}

pub fn prepare(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    let spec = crate::profile_root::app_profile_spec();
    craft_nightly::prepare_launch(flavor, &spec, args, &craft_nightly::StartupOptions::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_nightly::{NIGHTLY_V1_CONTRACT, StartupOptions, canonical_profile_root, parse_startup};
    use std::path::PathBuf;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn absolute() -> &'static str {
        if cfg!(windows) { r"C:\NightlyData\profiles\lightcraft" } else { "/nightly-data/profiles/lightcraft" }
    }

    fn nightly() -> Vec<OsString> {
        args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--"])
    }

    #[test]
    fn stable_arguments_and_directory_policy_are_unchanged() {
        let spec = crate::profile_root::app_profile_spec();
        for argv in [args(&[]), args(&["--library", "a.lclib"]), args(&["--", "--launch-profile", "file.jpg"])] {
            let launch = parse_startup(BuildFlavor::Stable, &spec, argv.clone(), &StartupOptions::new()).unwrap();
            assert_eq!(launch.profile, Profile::Stable);
            assert_eq!(launch.passthrough_args, argv);
        }
    }

    #[test]
    fn direct_nightly_launch_self_isolates_and_preserves_user_arguments() {
        let spec = crate::profile_root::app_profile_spec();
        let canonical = canonical_profile_root(crate::profile_root::APP_ID).unwrap();
        for argv in [args(&[]), args(&["--no-demo", "photo with spaces.dng"])] {
            let launch = parse_startup(BuildFlavor::NightlyV1, &spec, argv.clone(), &StartupOptions::new()).unwrap();
            assert_eq!(launch.profile, Profile::NightlyV1(canonical.clone()));
            assert_eq!(launch.passthrough_args, argv);
            assert_eq!(launch.passthrough_args_with_launcher_separator(), argv);
        }
    }

    #[test]
    fn explicit_launcher_arguments_are_parsed_without_reinterpreting_file_names() {
        let spec = crate::profile_root::app_profile_spec();
        let mut argv = nightly();
        argv.extend(args(&["--profile-root", "image with spaces.dng"]));
        let launch = parse_startup(BuildFlavor::NightlyV1, &spec, argv, &StartupOptions::new()).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(PathBuf::from(absolute())));
        assert_eq!(launch.passthrough_args, args(&["--profile-root", "image with spaces.dng"]));
        assert_eq!(launch.passthrough_args_with_launcher_separator(), args(&["--", "--profile-root", "image with spaces.dng"]));
    }

    #[test]
    fn missing_duplicate_unknown_and_conflicting_profile_arguments_are_refused() {
        let spec = crate::profile_root::app_profile_spec();
        for argv in [
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT]),
            args(&["--profile-root", absolute()]),
            args(&["--launch-profile", "future-v2", "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", "", "--"]),
            args(&["photo.dng", "--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute()]),
        ] {
            assert!(parse_startup(BuildFlavor::NightlyV1, &spec, argv, &StartupOptions::new()).is_err());
        }
    }

    #[test]
    fn version_query_never_creates_a_profile_root() {
        let missing = std::env::temp_dir().join(format!("lightcraft-version-query-never-created-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);
        let missing_str = missing.to_string_lossy().into_owned();
        for argv in [
            args(&["--version"]),
            args(&["-V"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", &missing_str, "--version"]),
            args(&["--profile-root", &missing_str, "--launch-profile", NIGHTLY_V1_CONTRACT, "-V"]),
        ] {
            let launch = prepare(BuildFlavor::NightlyV1, argv).unwrap();
            assert!(launch.is_version_query());
            assert!(!missing.exists());
        }
    }
}
