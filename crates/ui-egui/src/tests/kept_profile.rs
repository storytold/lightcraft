//! Sync Settings carried to a mixed-camera selection leaves the photos of another camera their own profile when the
//! profile is made for one camera, and the app says how many did, instead of passing it off as a full sync.

use serde_json::json;

use crate::LightcraftApp;

/// A profile file made for camera `camera` only (synthetic).
fn made_for(camera: &str) -> String {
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

/// Read Metadata from File whose result says both that a photo kept its own profile and that another photo couldn't
/// be read (a mixed result) shows one error toast with both: the failure's toast doesn't replace the profile notice.
/// Before, the failure alone was shown.
#[test]
fn a_mixed_metadata_read_says_the_kept_profile_and_the_failure() {
    let both = json!({"keptOwnProfile": 1, "failed": [{"id": 7, "error": "no readable sidecar"}]});
    let toast = crate::app::metadata_read_toast(&both).unwrap();
    let kept = crate::app::kept_own_profile_text(1).unwrap();
    assert!(toast.contains(&kept) && toast.contains("no readable sidecar"), "{toast}");
    let failed = json!({"failed": [{"id": 7, "error": "no readable sidecar"}]});
    let toast = crate::app::metadata_read_toast(&failed).unwrap();
    assert!(!toast.contains(&kept) && toast.contains("no readable sidecar"), "{toast}");
    assert_eq!(crate::app::metadata_read_toast(&json!({"keptOwnProfile": 1})), None, "no failure: the profile notice alone");
}
