//! Library preferences: import defaults (raw / other / per camera) applied by import, and their
//! persistence in prefs.json.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::MediaKind;
use lightcraft_develop::Preset;
use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-prefs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn user_preset(id: &str, settings: serde_json::Value) -> Preset {
    Preset { id: id.into(), name: id.into(), group: "User Presets".into(), settings, favorite: false, builtin: false }
}

fn with_presets(s: &mut Session) {
    s.presets.push(user_preset("user.rawlook", json!({"light": {"exposure": 0.5}, "effects": {"clarity": 20.0}})));
    s.presets.push(user_preset("user.canonlook", json!({"light": {"contrast": 35.0}})));
    s.presets.push(user_preset("user.jpeglook", json!({"color": {"vibrance": 15.0}})));
}

fn dng(dir: &Path, name: &str, make: &str, model: &str) {
    let meta = lightcraft_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
    std::fs::write(dir.join(name), crate::tests_xmp::synthetic_dng_with(None, meta)).unwrap();
}

/// A raw whose camera recorded its detail in the file, as a Nikon Z body writes it (`crd:` elements).
fn dng_with_camera_detail(dir: &Path, name: &str) {
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crd="http://ns.adobe.com/camera-raw-defaults/1.0/">
<crd:Sharpness>136</crd:Sharpness><crd:SharpenDetail>15</crd:SharpenDetail><crd:LuminanceSmoothing>27</crd:LuminanceSmoothing>
<crd:Clarity2012>4</crd:Clarity2012><crd:Texture>8</crd:Texture><crd:Contrast2012>-12</crd:Contrast2012>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let meta = lightcraft_meta::Metadata { make: Some("Nikon".into()), model: Some("Z f".into()), ..Default::default() };
    std::fs::write(dir.join(name), crate::tests_xmp::synthetic_dng_with(Some(packet), meta)).unwrap();
}

#[test]
fn a_raw_can_start_from_the_detail_its_camera_recorded() {
    let src = temp_dir("camera-detail");
    dng_with_camera_detail(&src, "zf.dng");
    let file = src.join("zf.dng").to_string_lossy().into_owned();

    // off (the default): the LightCraft raw default
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file]})).unwrap();
    let generic = s.catalog.photos().next().unwrap().develop.clone();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.preferences", &json!({"import": {"cameraDetail": true}})).unwrap();
    assert_eq!(r["import"]["cameraDetail"], true, "{r}");
    s.execute("library.import", &json!({"paths": [file]})).unwrap();
    let p = s.catalog.photos().next().unwrap();
    let d = &p.develop;
    assert!(d.detail.sharpen_amount > generic.detail.sharpen_amount && d.detail.nr_luminance > generic.detail.nr_luminance, "{:?}", d.detail);
    assert!(d.effects.clarity > generic.effects.clarity && d.effects.texture > generic.effects.texture);
    assert_eq!(d.light, generic.light, "the camera's contrast is the fitted look's, not added again");
    assert!(!p.is_edited(), "the camera's detail is the import look, not an edit");

    // an edit, then Reset: back to the camera's detail
    let (id, camera_sharpening) = (p.id, d.detail.sharpen_amount);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "detail.sharpenAmount", "value": 10.0})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.detail.sharpen_amount, camera_sharpening);
    assert!(!p.is_edited());

    // a default preset goes on top of it
    let mut s = Session::new().with_fs();
    with_presets(&mut s);
    s.execute("library.preferences", &json!({"import": {"cameraDetail": true, "rawPreset": "user.rawlook"}})).unwrap();
    s.execute("library.import", &json!({"paths": [file]})).unwrap();
    let d = &s.catalog.photos().next().unwrap().develop;
    assert_eq!((d.effects.clarity, d.detail.sharpen_amount), (20.0, camera_sharpening), "the preset's clarity over the camera's sharpening");
    let _ = std::fs::remove_dir_all(&src);
}

fn png(path: &Path) {
    let (w, h) = (24usize, 16usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i * 7) as u8, (i * 3) as u8, 90, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn photo_named<'a>(s: &'a Session, name: &str) -> &'a lightcraft_catalog::Photo {
    s.catalog.photos().find(|p| p.file_name == name).unwrap_or_else(|| panic!("{name} not imported"))
}

#[test]
fn raw_and_other_defaults_are_applied_on_import() {
    let src = temp_dir("apply");
    dng(&src, "nikon.dng", "Nikon", "Z 9");
    dng(&src, "canon.dng", "Canon", "EOS R5");
    png(&src.join("plain.png"));
    let mut s = Session::new().with_fs();
    with_presets(&mut s);
    let r = s
        .execute(
            "library.preferences",
            &json!({"import": {"rawPreset": "user.rawlook", "otherPreset": "user.jpeglook", "perCamera": true,
                "cameras": [{"camera": "Canon EOS R5", "preset": "user.canonlook"}]}}),
        )
        .unwrap();
    assert_eq!(r["import"]["rawPreset"], "user.rawlook", "{r}");
    assert!(s.execute("library.preferences", &json!({"import": {"rawPreset": "nope"}})).is_err(), "unknown presets are rejected");

    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(s.catalog.len(), 3);
    let nikon = photo_named(&s, "nikon.dng");
    assert_eq!(nikon.kind, MediaKind::Raw);
    assert_eq!(nikon.meta.camera, "Nikon Z 9");
    assert_eq!((nikon.develop.light.exposure, nikon.develop.effects.clarity), (0.5, 20.0), "global raw default");
    assert_eq!(nikon.develop.detail.sharpen_amount, 40.0, "raw camera defaults stay underneath the preset");
    assert!(!nikon.is_edited(), "the default look counts as unedited");
    assert!(!crate::import::has_import_look(nikon), "a preset look isn't what the embedded preview shows");
    let canon = photo_named(&s, "canon.dng");
    assert_eq!((canon.develop.light.contrast, canon.develop.light.exposure), (35.0, 0.0), "per-camera default wins");
    let plain = photo_named(&s, "plain.png");
    assert_eq!((plain.develop.color.vibrance, plain.develop.light.exposure), (15.0, 0.0), "non-raw default");

    // editing then Reset returns to the default look
    let id = nikon.id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
    assert!(s.catalog.photo(id).unwrap().is_edited());
    s.execute("develop.reset", &json!({})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.light.exposure, 0.5);
    assert!(!p.is_edited());

    // per-camera off: the Canon gets the global raw default; clearing it gives the plain defaults
    let mut s2 = Session::new().with_fs();
    with_presets(&mut s2);
    s2.execute("library.preferences", &json!({"camera": {"camera": "canon eos r5", "preset": "user.canonlook"}})).unwrap();
    s2.execute("library.import", &json!({"paths": [src.join("canon.dng").to_string_lossy()]})).unwrap();
    let c = s2.catalog.photos().next().unwrap();
    assert_eq!(c.develop.light.contrast, 0.0, "per-camera defaults are off unless enabled");
    assert!(c.import_look.is_none());
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn preferences_persist_with_the_library() {
    let lib = temp_dir("lib");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        with_presets(&mut s);
        s.persist().unwrap(); // presets.json
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute(
            "library.preferences",
            &json!({"import": {"rawPreset": "user.rawlook", "perCamera": true, "showOnCard": true}, "camera": {"camera": "Canon EOS R5", "preset": "user.canonlook"}, "cacheMb": 512}),
        )
        .unwrap();
        s.close_library().unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.xmp.auto_write);
    assert_eq!(s.import_defaults.raw_preset.as_deref(), Some("user.rawlook"));
    assert!(s.import_defaults.per_camera);
    assert!(s.import_defaults.show_on_card);
    assert_eq!(s.import_defaults.cameras.len(), 1);
    assert_eq!(s.import_defaults.preset_for(true, "Canon EOS R5"), Some("user.canonlook"));
    assert_eq!(s.cache_mb, 512);
    assert_eq!(s.cache_bytes(), 512 << 20);
    let r = s.execute("library.preferences", &json!({})).unwrap();
    assert_eq!(r["cacheMb"], 512);
    assert_eq!(r["persistent"], true);
    // export presets are library preferences too
    s.execute("export.savePreset", &json!({"name": "Proof", "params": {"format": "jpeg", "percent": 25}})).unwrap();
    drop(s); // one session per library (issue #99)
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.export_params(&json!({"preset": "Proof"})).unwrap(), json!({"format": "jpeg", "percent": 25}));
    // older prefs.json files (snake_case `last_export`, no import section) still load
    std::fs::write(lib.join("prefs.json"), r#"{"xmp": {"autoWrite": false}, "last_export": {"format": "png"}}"#).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.last_export, Some(json!({"format": "png"})));
    assert_eq!(s.import_defaults, Default::default());
    let _ = std::fs::remove_dir_all(&lib);
}

/// Applying a JPEG's embedded edits is off until the library asks for it, is saved with the library, and takes only true
/// or false.
#[test]
fn the_embedded_jpeg_edits_choice_persists_with_the_library() {
    let lib = temp_dir("jpeg-develop-pref");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert!(!s.xmp.jpeg_develop);
        assert!(s.execute("library.xmpPreferences", &json!({"autoWrite": true, "jpegDevelop": "yes"})).is_err());
        assert!(!s.xmp.jpeg_develop && !s.xmp.auto_write, "a refused call changes nothing");
        assert_eq!(s.execute("library.xmpPreferences", &json!({"jpegDevelop": true})).unwrap()["jpegDevelop"], true);
        s.close_library().unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.xmp.jpeg_develop);
    s.close_library().unwrap();
}

/// The face region frame is a library preference: it survives closing and reopening, an older `prefs.json` without it
/// reads as the default, and a value the command doesn't know is refused.
#[test]
fn the_face_region_frame_persists_with_the_library() {
    use lightcraft_meta::RegionFrame;
    let lib = temp_dir("region-frame");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert_eq!(s.xmp.region_frame, RegionFrame::Detect);
        let r = s.execute("library.xmpPreferences", &json!({"regionFrame": "stored"})).unwrap();
        assert_eq!(r["regionFrame"], "stored");
        assert!(s.execute("library.xmpPreferences", &json!({"regionFrame": "sideways"})).is_err());
        assert_eq!(s.xmp.region_frame, RegionFrame::Stored, "a refused value changes nothing");
        // every preference is checked before any is set: one unknown value or wrong type refuses the whole call
        let before = s.xmp;
        for refused in [
            json!({"autoWrite": true, "naming": "full", "regionFrame": "sideways"}),
            json!({"autoWrite": true, "naming": "full", "regionFrame": 1}),
            json!({"naming": "full", "regionFrame": "detect", "autoWrite": "yes"}),
            json!({"autoWrite": true, "regionFrame": "detect", "naming": ["full"]}),
        ] {
            assert!(s.execute("library.xmpPreferences", &refused).is_err(), "{refused}");
            assert_eq!(s.xmp, before, "nothing of {refused} is applied");
        }
        s.close_library().unwrap();
    }
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert_eq!(s.xmp.region_frame, RegionFrame::Stored);
        s.close_library().unwrap();
    }
    std::fs::write(lib.join("prefs.json"), r#"{"xmp": {"autoWrite": true}}"#).unwrap();
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert_eq!(s.xmp.region_frame, RegionFrame::Detect);
        s.close_library().unwrap();
    }
    // a frame this build doesn't know reads as detect, and the rest of prefs.json still loads
    std::fs::write(lib.join("prefs.json"), r#"{"xmp": {"autoWrite": true, "naming": "full", "regionFrame": "sideways"}, "cacheMb": 321}"#).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(
        s.xmp,
        crate::sidecar::XmpPrefs {
            auto_write: true,
            naming: crate::sidecar::SidecarNaming::Full,
            region_frame: RegionFrame::Detect,
            jpeg_develop: false
        }
    );
    assert_eq!(s.cache_mb, 321);
    let warnings = s.take_library_warnings();
    assert!(!warnings.iter().any(|w| w.contains("prefs.json")), "{warnings:?}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn last_merge_settings_persist_with_the_library() {
    let lib = temp_dir("merge");
    let opts = json!({"align": false, "deghost": "high"});
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.last_merge.insert("merge.hdr".into(), opts.clone());
        s.save_prefs().unwrap();
        s.close_library().unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.last_merge.get("merge.hdr"), Some(&opts));
    assert!(!s.last_merge.contains_key("merge.panorama"));
    drop(s);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn default_copyright_and_creator_fill_gaps_on_import() {
    let dir = temp_dir("copyright");
    let lib = dir.join("lib");
    png(&dir.join("plain.png"));
    // a DNG that names its own artist keeps it
    let meta = lightcraft_meta::Metadata { artist: Some("Someone Else".into()), ..Default::default() };
    std::fs::write(dir.join("own.dng"), crate::tests_xmp::synthetic_dng_with(None, meta)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.preferences", &json!({"import": {"copyright": " © 2026 Me ", "creator": "Me"}})).unwrap();
    assert_eq!(r["import"]["copyright"], "© 2026 Me");
    s.execute("library.import", &json!({"paths": [dir.join("plain.png").to_string_lossy(), dir.join("own.dng").to_string_lossy()]})).unwrap();
    let plain = photo_named(&s, "plain.png");
    assert_eq!((plain.meta.copyright.as_str(), plain.meta.creator.as_str()), ("© 2026 Me", "Me"));
    let own = photo_named(&s, "own.dng");
    assert_eq!(own.meta.creator, "Someone Else", "the file's own creator wins");
    assert_eq!(own.meta.copyright, "© 2026 Me");
    // saved with the library
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.import_defaults.creator, "Me");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn metadata_presets_apply_to_photos_and_imports() {
    let dir = temp_dir("metapresets");
    let lib = dir.join("lib");
    png(&dir.join("new.png"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("metadata.savePreset", &json!({"name": "Studio", "fields": {"copyright": "© Studio", "creator": "Ann", "keywords": ["studio"]}}))
        .unwrap();
    assert!(s.execute("metadata.savePreset", &json!({"name": "Bad", "fields": {"iso": "100"}})).is_err());
    // on import
    s.execute("library.preferences", &json!({"import": {"metadataPreset": "studio"}})).unwrap();
    assert!(s.execute("library.preferences", &json!({"import": {"metadataPreset": "nope"}})).is_err());
    s.execute("library.import", &json!({"paths": [dir.join("new.png").to_string_lossy()]})).unwrap();
    let p = photo_named(&s, "new.png");
    assert_eq!((p.meta.copyright.as_str(), p.meta.creator.as_str(), p.meta.keywords.clone()), ("© Studio", "Ann", vec!["studio".to_string()]));
    let id = p.id;
    // applied to a photo: text replaces, keywords add (one undo step)
    s.execute("photo.setMeta", &json!({"ids": [id.0], "keywords": ["mine"], "creator": "Bob"})).unwrap();
    s.execute("metadata.applyPreset", &json!({"name": "Studio", "ids": [id.0]})).unwrap();
    let m = &s.catalog.photo(id).unwrap().meta;
    assert_eq!(m.creator, "Ann");
    assert_eq!(m.keywords, vec!["mine".to_string(), "studio".to_string()]);
    // from the active photo, then persisted
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.setMeta", &json!({"city": "Lyon"})).unwrap();
    s.execute("metadata.savePreset", &json!({"name": "Here"})).unwrap();
    let saved = s.metadata_presets.iter().find(|m| m.name == "Here").unwrap().fields.clone();
    assert_eq!(saved, json!({"copyright": "© Studio", "creator": "Ann", "city": "Lyon"}));
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.metadata_presets.len(), 2);
    assert_eq!(s.import_defaults.metadata_preset.as_deref(), Some("studio"));
    s.execute("metadata.deletePreset", &json!({"name": "STUDIO"})).unwrap();
    assert!(s.import_defaults.metadata_preset.is_none(), "deleting the import preset clears it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn curve_presets_save_apply_export_import_and_persist() {
    let lib = temp_dir("curves");
    let file = lib.join("out").join("looks");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        let r = s.execute("curve.presets", &json!({})).unwrap();
        let names: Vec<&str> = r["presets"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
        assert_eq!(names, ["Linear", "Medium Contrast", "Strong Contrast"]);
        assert_eq!(r["current"], "Linear", "a fresh photo has linear point curves");
        // built-in: an S-curve on the master channel, parametric untouched
        s.execute("develop.set", &json!({"control": "curve.shadows", "value": 20})).unwrap();
        s.execute("curve.applyPreset", &json!({"name": "strong contrast"})).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        assert_eq!(d.curve.master.len(), 5);
        assert!(d.curve.master[1].y < 0.25 && d.curve.master[3].y > 0.75, "an S-curve");
        assert_eq!(d.curve.shadows, 20.0);
        assert_eq!(s.execute("curve.presets", &json!({})).unwrap()["current"], "Strong Contrast");
        // save a custom one (with a red channel)
        s.execute("develop.curve", &json!({"channel": "red", "points": [[0.0, 0.1], [1.0, 0.9]]})).unwrap();
        assert!(s.execute("curve.savePreset", &json!({"name": "Linear"})).is_err(), "built-in names are reserved");
        s.execute("curve.savePreset", &json!({"name": "Faded Red"})).unwrap();
        assert_eq!(s.execute("curve.presets", &json!({})).unwrap()["current"], "Faded Red");
        // Linear resets every point channel
        s.execute("curve.applyPreset", &json!({"name": "Linear"})).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        assert!(d.curve.master.is_empty() && d.curve.red.is_empty());
        s.execute("curve.applyPreset", &json!({"name": "Faded Red"})).unwrap();
        assert_eq!(s.develop_of(s.active().unwrap()).unwrap().curve.red.len(), 2);
        // export (extension added), delete, re-import
        let r = s.execute("curve.exportPresets", &json!({"path": file.to_string_lossy()})).unwrap();
        assert_eq!(r["count"], 1);
        let path = r["path"].as_str().unwrap().to_string();
        assert!(path.ends_with(".lccurve"));
        assert!(s.execute("curve.deletePreset", &json!({"name": "Medium Contrast"})).is_err());
        s.execute("curve.deletePreset", &json!({"name": "faded red"})).unwrap();
        assert!(s.curve_presets.is_empty());
        let r = s.execute("curve.importPresets", &json!({"path": path})).unwrap();
        assert_eq!(r["imported"], json!(["Faded Red"]));
        assert_eq!(s.curve_presets.len(), 1);
        // a file carrying a built-in name doesn't shadow it; junk fails cleanly
        let other = lib.join("one.lccurve");
        std::fs::write(&other, r#"{"name": "Linear", "master": [[0, 0.05], [1, 1]]}"#).unwrap();
        let junk = lib.join("junk.lccurve");
        std::fs::write(&junk, "not json").unwrap();
        let r = s.execute("curve.importPresets", &json!({"paths": [other.to_string_lossy(), junk.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"], json!(["Linear (imported)"]));
        assert_eq!(r["failed"].as_array().unwrap().len(), 1);
        s.close_library().unwrap();
    }
    // saved with the library preferences
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let names: Vec<String> = s.curve_presets.iter().map(|p| p.name.clone()).collect();
    assert_eq!(names, ["Faded Red", "Linear (imported)"]);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        Scratch(temp_dir(tag))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Issue #2570: a curve-preset file is read under a byte cap (through the opened regular file), so a
/// huge file, a device or a FIFO named as one fails cleanly instead of being read whole.
#[test]
fn curve_import_refuses_a_file_over_its_cap() {
    let dir = Scratch::new("curve-cap");
    let big = dir.0.join("big.lccurve");
    std::fs::File::create(&big).unwrap().set_len(crate::cmd::curves::MAX_PRESET_FILE + 1).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("curve.importPresets", &json!({"path": big.to_string_lossy()})).unwrap();
    assert!(r["imported"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
    let why = r["failed"][0][1].as_str().unwrap_or_default();
    assert!(!why.is_empty() && !why.contains("not a curve preset file"), "refused for its size, before parsing: {r}");
}

/// A file of many presets can't grow the user's presets without bound: the ones past the cap fail.
#[test]
fn curve_import_keeps_at_most_the_preset_cap() {
    use crate::cmd::curves::MAX_CURVE_PRESETS;
    let dir = Scratch::new("curve-count");
    let written = MAX_CURVE_PRESETS + 5;
    let presets: Vec<_> = (0..written).map(|i| json!({"name": format!("p{i}")})).collect();
    let file = dir.0.join("many.lccurve");
    std::fs::write(&file, serde_json::to_vec(&presets).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("curve.importPresets", &json!({"path": file.to_string_lossy()})).unwrap();
    assert!(s.curve_presets.len() <= MAX_CURVE_PRESETS, "{}", s.curve_presets.len());
    assert!(r["imported"].as_array().unwrap().len() < written, "{r}");
    assert!(!r["failed"].as_array().unwrap().is_empty(), "{r}");
}

#[test]
fn mask_effects_import_apply_save_export_and_persist() {
    let lib = temp_dir("effects");
    let src = lib.join("Local Adjustment Presets");
    std::fs::create_dir_all(&src).unwrap();
    // a Lightroom local adjustment preset (synthetic values) and a develop template beside it
    std::fs::write(
        src.join("Brighten.lrtemplate"),
        "s = {\n\ttitle = \"Brighten\",\n\ttype = \"LocalizedAdjustmentPreset\",\n\tvalue = {\n\t\texposure2012 = 0.25,\n\t\tshadows2012 = 0.2,\n\t\tgrain = 0.3,\n\t},\n\tversion = 0,\n}",
    )
    .unwrap();
    std::fs::write(src.join("Look.lrtemplate"), "s = { title = \"Look\", type = \"Develop\", value = { settings = { Exposure2012 = 0.5 } } }")
        .unwrap();
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        // the general preset import routes the local one to the effects
        let r = s.execute("preset.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 1, "the develop template stays a develop preset");
        assert_eq!(r["effects"][0]["name"], "Brighten");
        assert_eq!(r["effects"][0]["unmapped"], json!([]), "grain is a local slider now");
        assert_eq!(s.mask_effects.len(), 1);
        // apply to a mask: every slider set, Amount kept
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
        s.execute("mask.adjust", &json!({"values": {"clarity": 30, "amount": 70}})).unwrap();
        assert!(s.execute("mask.applyEffect", &json!({"name": "nope"})).is_err());
        s.execute("mask.applyEffect", &json!({"name": "brighten"})).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        let a = d.masks.last().unwrap().adjust;
        assert_eq!((a.exposure, a.shadows, a.clarity, a.amount), (1.0, 20.0, 0.0, 70.0));
        assert_eq!(s.execute("mask.effects", &json!({})).unwrap()["current"], "Brighten");
        // save the mask's sliders under a new name, export, delete, re-import
        s.execute("mask.adjust", &json!({"values": {"dehaze": 15}})).unwrap();
        s.execute("mask.saveEffect", &json!({"name": "Brighten + Dehaze"})).unwrap();
        let r = s.execute("mask.exportEffects", &json!({"path": lib.join("out").join("mine").to_string_lossy()})).unwrap();
        assert_eq!(r["count"], 2);
        let path = r["path"].as_str().unwrap().to_string();
        assert!(path.ends_with(".lceffect"));
        s.execute("mask.deleteEffect", &json!({"name": "brighten + dehaze"})).unwrap();
        assert!(s.execute("mask.deleteEffect", &json!({"name": "brighten + dehaze"})).is_err());
        let r = s.execute("mask.importEffects", &json!({"path": path})).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 2);
        assert_eq!(s.mask_effects.len(), 2, "same-named effects are replaced");
        s.close_library().unwrap();
    }
    // saved with the library preferences
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let names: Vec<String> = s.mask_effects.iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["Brighten", "Brighten + Dehaze"]);
    assert_eq!(s.mask_effects[1].adjust.dehaze, 15.0);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn resizing_the_disk_cache_keeps_the_cache_and_its_thumbnails() {
    let lib = temp_dir("resize");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let cache = s.media.rendered.clone();
    let key = lightcraft_preview::hash_bytes(b"thumbnail");
    let img = lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[10, 20, 30, 255]; 16] };
    cache.put(key, Arc::new(img));
    let generation = cache.generation();
    s.execute("library.preferences", &json!({"cacheMb": 300})).unwrap();
    // the same cache object (the UI keeps its textures), the same generation, the new budget
    assert!(Arc::ptr_eq(&cache, &s.media.rendered));
    assert_eq!(s.media.rendered.generation(), generation);
    assert_eq!(s.media.rendered.disk().unwrap().budget(), 300 << 20);
    assert!(s.media.rendered.get(key).is_some());
    // an explicit clear still invalidates
    s.execute("library.clearPreviews", &json!({})).unwrap();
    assert_ne!(s.media.rendered.generation(), generation);
    assert!(s.media.rendered.get(key).is_none());
    drop(s);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn reopening_a_library_retires_the_old_cache_so_its_jobs_cannot_write_after_a_clear() {
    let lib = temp_dir("reopen-writer");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    // a thumbnail job still holding the first open's cache object
    let job = s.thumb_job(id, 128).unwrap();
    let (old, key) = job.cache.clone().unwrap();
    // a thumbnail written before the reopen is still valid afterwards
    let kept = lightcraft_preview::hash_bytes(b"kept thumbnail");
    let img = lightcraft_raster::Rgba8 { width: 4, height: 4, data: vec![[10, 20, 30, 255]; 16] };
    old.put(kept, Arc::new(img.clone()));
    s.open_library(&lib, false).unwrap();
    assert!(!Arc::ptr_eq(&old, &s.media.rendered));
    assert!(s.media.rendered.get(kept).is_some(), "a plain reopen keeps the disk cache");
    s.execute("library.clearPreviews", &json!({})).unwrap();
    // the old job finishes: its render must not land in the cleared directory
    let r = job.run();
    assert!(r.rendered.is_ok());
    old.put(kept, Arc::new(img));
    let fresh = lightcraft_preview::PreviewCache::with_disk(1 << 20, &lib.join("thumbs"), 1 << 30);
    assert!(fresh.get(key).is_none(), "stale thumbnail written through the replaced cache");
    assert!(fresh.get(kept).is_none(), "stale put through the replaced cache");
    assert!(s.media.rendered.get(key).is_none());
    drop(s);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn slideshow_playback_settings_persist_with_the_library() {
    let lib = temp_dir("slideshow");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let r = s.execute("slideshow.playback", &json!({})).unwrap();
        assert_eq!(r["slideDuration"], 4.0, "defaults: {r}");
        let r = s
            .execute(
                "slideshow.playback",
                &json!({"slideDuration": 6, "fadeDuration": 2.5, "fadeColor": "#000000", "randomOrder": true, "repeat": false, "manual": true, "panAndZoom": true, "panAndZoomAmount": 0.25}),
            )
            .unwrap();
        assert_eq!(r["fadeColor"], "#000000");
        // a hostile value changes nothing
        assert!(s.execute("slideshow.playback", &json!({"slideDuration": "soon", "repeat": true})).is_err());
        assert!(!s.slideshow.repeat);
        drop(s);
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("slideshow.playback", &json!({})).unwrap();
    assert_eq!(
        r,
        json!({"slideDuration": 6.0, "fadeDuration": 2.5, "fadeColor": "#000000", "randomOrder": true, "repeat": false, "preparePreviews": true, "manual": true, "panAndZoom": true, "panAndZoomAmount": 0.25})
    );
    drop(s);
    // out-of-range values written by hand are clamped when the library opens
    std::fs::write(lib.join("prefs.json"), r#"{"slideshow": {"slideDuration": 1e9, "fadeDuration": -3}}"#).unwrap();
    let s = {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s
    };
    assert_eq!((s.slideshow.slide_duration, s.slideshow.fade_duration), (120.0, 0.0));
    drop(s);
    let _ = std::fs::remove_dir_all(&lib);
}
