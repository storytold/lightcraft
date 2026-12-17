//! Release and source Flatpaks must allow release checks and host update helpers.
fn finish_args(manifest: &str) -> Vec<&str> {
    manifest
        .split("finish-args:")
        .nth(1)
        .unwrap_or_default()
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with(' ') || line.starts_with('#'))
        .filter_map(|line| line.trim().strip_prefix("- "))
        .map(|arg| arg.trim_matches(['\'', '"']))
        .collect()
}

#[test]
fn flatpak_update_permissions() {
    let manifests = [
        include_str!("../../../packaging/linux/flatpak/ai.storyteller.lightcraft.bundle.yml"),
        include_str!("../../../packaging/linux/flatpak/ai.storyteller.lightcraft.yml"),
    ];
    let args = manifests.map(finish_args);
    assert_eq!(args[0], args[1], "source and release permissions must agree");
    for permissions in args {
        for required in ["--share=network", "--talk-name=org.freedesktop.Flatpak"] {
            assert!(permissions.contains(&required), "missing update permission: {required}");
        }
    }
}

#[test]
fn oci_push_keeps_token_out_of_argv() {
    let script = include_str!("../../../packaging/linux/flatpak-oci.sh");
    assert!(!script.contains("--dest-creds"), "the registry token must not be passed on the skopeo command line");
    assert!(script.contains("--dest-authfile"), "the push must authenticate through an auth file");
    assert!(script.contains("rm -f \"$AUTH_FILE\""), "the auth file must be removed on exit");
}
