//! Build-time channel is distinct from a launch selector. A runtime environment cannot promote a stable build.

use std::ffi::OsString;

pub use craft_nightly::BuildFlavor;

pub const COMPILED: BuildFlavor = if cfg!(lightcraft_nightly_v1) { BuildFlavor::NightlyV1 } else { BuildFlavor::Stable };

pub fn needs_native_error(flavor: BuildFlavor, desktop_session: bool) -> bool {
    desktop_session && flavor == BuildFlavor::NightlyV1
}

/// The help query only, in the same exact form: the CLI help is the same for both channels, so the
/// launch-profile setup must not pre-empt it.
pub fn help_query(args: &[OsString]) -> bool {
    matches!(args, [arg] if arg == "--help" || arg == "-h")
}

pub fn version(flavor: BuildFlavor, stable: &str) -> String {
    match flavor {
        BuildFlavor::Stable => stable.to_owned(),
        BuildFlavor::NightlyV1 => format!("{stable} (nightly-v1)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_nightly::{Profile, ProfileError, StartupOptions, canonical_profile_root, parse_startup};

    #[test]
    fn only_a_nightly_desktop_refusal_requests_a_native_dialog() {
        assert!(needs_native_error(BuildFlavor::NightlyV1, true));
        assert!(!needs_native_error(BuildFlavor::NightlyV1, false));
        assert!(!needs_native_error(BuildFlavor::Stable, true));
        assert!(!needs_native_error(BuildFlavor::Stable, false));
    }

    #[test]
    fn direct_nightly_launch_self_isolates_into_canonical_profile_root() {
        let spec = crate::profile_root::app_profile_spec();
        let expected_root = canonical_profile_root(crate::profile_root::APP_ID).unwrap();
        let launch = parse_startup(BuildFlavor::NightlyV1, &spec, [OsString::from("photo.dng")], &StartupOptions::new()).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(expected_root));
        assert_eq!(launch.passthrough_args, [OsString::from("photo.dng")]);
    }

    #[test]
    fn stable_flavor_rejects_nightly_launch_flags() {
        let spec = crate::profile_root::app_profile_spec();
        let root = if cfg!(windows) { r"C:\NightlyData\profiles\lightcraft" } else { "/nightly-data/profiles/lightcraft" };
        let argv = ["--launch-profile", craft_nightly::NIGHTLY_V1_CONTRACT, "--profile-root", root, "--"].map(OsString::from);
        let result = parse_startup(BuildFlavor::Stable, &spec, argv, &StartupOptions::new());
        assert!(matches!(result, Err(ProfileError::NightlyFlagsInStableBuild)));
    }

    #[test]
    fn the_help_query_is_only_the_bare_flag() {
        assert!(help_query(&["--help".into()]));
        assert!(help_query(&["-h".into()]));
        assert!(!help_query(&[]));
        assert!(!help_query(&["--help".into(), "--library".into()]));
        assert!(!help_query(&["--".into(), "--help".into()]));
    }

    #[test]
    fn nightly_version_query_is_unambiguous_and_never_reinterprets_file_arguments() {
        assert_eq!(version(BuildFlavor::Stable, "0.21.0"), "0.21.0");
        assert_eq!(version(BuildFlavor::NightlyV1, "0.21.0"), "0.21.0 (nightly-v1)");
        let spec = crate::profile_root::app_profile_spec();
        for flag in ["--version", "-V"] {
            let launch = parse_startup(BuildFlavor::NightlyV1, &spec, [OsString::from(flag)], &StartupOptions::new()).unwrap();
            assert!(launch.is_version_query());
        }
        let file_arg =
            parse_startup(BuildFlavor::NightlyV1, &spec, [OsString::from("--"), OsString::from("--version")], &StartupOptions::new()).unwrap();
        assert!(!file_arg.is_version_query());
        let empty = parse_startup(BuildFlavor::NightlyV1, &spec, std::iter::empty(), &StartupOptions::new()).unwrap();
        assert!(!empty.is_version_query());
    }
}
