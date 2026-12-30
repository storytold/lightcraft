//! Sync Settings carried to a mixed-camera selection leaves the photos of another camera their own profile when the
//! profile is made for one camera, and the app says how many did, instead of passing it off as a full sync.

use serde_json::json;

use crate::LightcraftApp;

/// A profile file made for camera `camera` only (synthetic).
pub(super) fn made_for(camera: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:PresetType="Look" crs:UUID="5EED5EED5EED5EED5EED5EED5EED0001" crs:SupportsAmount="True"
   crs:CameraModelRestriction="{camera}" crs:Contrast2012="+20">
  <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Kept Toast</rdf:li></rdf:Alt></crs:Name>
  <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Kept Toast Pack</rdf:li></rdf:Alt></crs:Group>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

#[test]
fn sync_says_how_many_photos_kept_their_own_profile() {
    let dir = std::env::temp_dir().join(format!("lc-ui-kept-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s1.xmp");
    std::fs::write(&file, made_for("Synthetic S1")).unwrap();
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let photos: Vec<(u64, bool)> = app.session.catalog.photos().map(|p| (p.id.0, p.meta.camera.contains("Synthetic S1"))).collect();
    let s1 = photos.iter().find(|p| p.1).unwrap().0;
    let other = photos.iter().find(|p| !p.1).unwrap().0;
    let r = app.run("profile.import", json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    app.run("library.select", json!({"ids": [s1]})).unwrap();
    app.run("develop.profile", json!({"id": id, "amount": 100})).unwrap();
    app.ui.toast = None;
    app.run("library.select", json!({"ids": [s1, other], "active": s1})).unwrap();
    let r = app.run("develop.sync", json!({})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    let toast = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains('1'), "a toast with the count: {toast:?}");
    // a sync every photo takes whole says nothing of the kind
    app.ui.toast = None;
    app.run("library.select", json!({"ids": [s1]})).unwrap();
    app.run("develop.profile", json!({"id": "lc.color", "amount": 100})).unwrap();
    app.run("library.select", json!({"ids": [s1, other], "active": s1})).unwrap();
    let r = app.run("develop.sync", json!({})).unwrap();
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
    assert!(app.ui.toast.as_ref().is_none_or(|t| t.0 != toast), "{:?}", app.ui.toast);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Paste and Paste from Previous (the commands behind Cmd+V, the Edit menu, the toolbar's Paste and Paste Selected
/// Settings) to a photo of another camera: the paste changed it, but it kept its own profile, so the toast says so and
/// does not give way to plain "Settings pasted" (issue #6295).
#[test]
fn a_paste_says_how_many_photos_kept_their_own_profile() {
    let dir = std::env::temp_dir().join(format!("lc-ui-kept-profile-paste-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s1.xmp");
    std::fs::write(&file, made_for("Synthetic S1")).unwrap();
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let photos: Vec<(u64, bool)> = app.session.catalog.photos().map(|p| (p.id.0, p.meta.camera.contains("Synthetic S1"))).collect();
    let s1 = photos.iter().find(|p| p.1).unwrap().0;
    let other = photos.iter().find(|p| !p.1).unwrap().0;
    let r = app.run("profile.import", json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    app.run("library.select", json!({"ids": [s1]})).unwrap();
    app.run("develop.profile", json!({"id": id, "amount": 100})).unwrap();
    // something the other photo does take, so the paste changes it
    app.run("develop.set", json!({"values": {"light.exposure": 0.6}})).unwrap();
    app.run("develop.copy", json!({})).unwrap();
    let kept = crate::app::kept_own_profile_text(1).unwrap();
    for command in ["develop.paste", "develop.pastePrevious"] {
        app.run("library.select", json!({"ids": [s1]})).unwrap();
        app.run("library.select", json!({"ids": [other]})).unwrap();
        app.ui.toast = None;
        let r = app.run(command, json!({})).unwrap();
        assert_eq!(r["keptOwnProfile"], 1, "{command}: {r}");
        assert!(r["changed"].as_u64().is_some_and(|n| n > 0), "{command}: the paste changed the photo: {r}");
        assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(kept.as_str()), "{command}: the notice, not plain success");
        // the next paste starts from the photo as it was
        app.run("edit.undo", json!({})).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Read Metadata from File whose result says both that a photo kept its own profile and that another photo couldn't
/// be read (a mixed result) shows each in its own message: the kept-profile notice stays in the toast and the failure
/// shows on its own line under it, as the kept Auto white balance warning does. Before, the two translated messages
/// were stitched into one toast ("{kept}. {failed}"), a sentence no translation could word.
#[test]
fn a_mixed_metadata_read_shows_the_kept_profile_and_the_failure_apart() {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), services);
    let both = json!({"keptOwnProfile": 1, "failed": [{"id": 7, "error": "no readable sidecar"}]});
    app.after_command("photo.readMetadataFromFile", &json!({}), &Ok(both.clone()));
    let kept = crate::app::kept_own_profile_text(1).unwrap();
    let failed = crate::app::metadata_file_failures("photo.readMetadataFromFile", &both).unwrap();
    assert!(failed.contains("no readable sidecar") && !failed.contains(&kept), "{failed}");
    assert_eq!(app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(kept.as_str()), "the profile notice is the toast");
    assert_eq!(app.ui.metadata_failed_toast.as_ref().map(|t| t.0.as_str()), Some(failed.as_str()), "the failure is its own message");
    let (shown, _) = crate::panels::shown_toast(&app.ui, app.tick_now()).unwrap();
    assert_eq!(shown.lines().collect::<Vec<_>>(), [kept.as_str(), failed.as_str()], "both show, one per line");
    // a read with a failure only: no profile notice
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
    app.after_command("photo.readMetadataFromFile", &json!({}), &Ok(json!({"failed": [{"id": 7, "error": "no readable sidecar"}]})));
    assert!(app.ui.toast.is_none(), "{:?}", app.ui.toast);
    assert_eq!(app.ui.metadata_failed_toast.as_ref().map(|t| t.0.as_str()), Some(failed.as_str()));
    assert_eq!(
        crate::app::metadata_file_failures("photo.readMetadataFromFile", &json!({"keptOwnProfile": 1})),
        None,
        "no failure: the profile notice alone"
    );
}

/// A Read Metadata from File that reads every photo, after one that couldn't read a photo, clears the earlier failure
/// line: the new result shows alone. Before, the earlier failure stayed under it until its own expiry.
#[test]
fn a_clean_metadata_read_clears_an_earlier_failure_line() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
    app.after_command("photo.readMetadataFromFile", &json!({}), &Ok(json!({"failed": [{"id": 7, "error": "no readable sidecar"}]})));
    assert!(app.ui.metadata_failed_toast.is_some());
    app.after_command("photo.readMetadataFromFile", &json!({}), &Ok(json!({"read": [{"id": 7, "from": "/a.xmp"}], "failed": []})));
    assert_eq!(app.ui.metadata_failed_toast, None, "the earlier failure is gone");
    assert!(crate::panels::shown_toast(&app.ui, app.tick_now()).is_none_or(|(shown, _)| !shown.contains("no readable sidecar")));
}
