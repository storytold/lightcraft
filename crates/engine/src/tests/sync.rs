//! Synchronize Folder: bring a library folder up to date with what is on disk (see
//! [`crate::sync`]).
//!
//! Scenarios, in the words of someone whose folder changed outside LightCraft:
//!
//! * Given a folder of the library, when files were added to it (or to a folder inside it), the
//!   scan lists them as new; files the library already has, by path or by content, are not new.
//! * When a photo's file was deleted or moved away, the scan lists the photo as missing.
//! * When another app saved a photo's XMP sidecar after the photo came into the library, and the
//!   sidecar says something the library doesn't, the scan lists a metadata update; a sidecar older
//!   than that, or one that agrees with the library, is not an update.
//! * Scanning changes nothing.
//! * Synchronizing imports the new files; it removes missing photos (to Recently Deleted) and
//!   reads metadata updates only when asked. Whatever it does is one undo step.
//! * Only a folder of the library can be synchronized, never the whole startup disk.
//! * Given a library made inside a folder of photos (its catalog beside the photo folders), files
//!   added to those folders are new like anywhere else; the library's own data folders (its
//!   thumbnail cache, the photos copied into it) are never taken for new photos.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::Session;

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-sync-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> String {
        // Fixtures use `/`; rebuild components so expected paths match the native separators
        // returned by directory scans, including for files that have already been removed.
        self.0.join(rel).components().collect::<PathBuf>().to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A small procedural PNG (distinct per seed).
fn write_png(path: &str, seed: u8) {
    let (w, h) = (24usize, 16usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 9) as u8, (i / w * 13) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn sidecar(rating: u8) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/>
</rdf:RDF></x:xmpmeta>"#
    )
}

/// Write `a.xmp` beside `a.png`, dated `age` before now.
fn write_sidecar(png: &str, rating: u8, age: Duration) {
    let xmp = Path::new(png).with_extension("xmp");
    std::fs::write(&xmp, sidecar(rating)).unwrap();
    let f = std::fs::File::options().write(true).open(&xmp).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

/// An original procedural photo and MWG sidecar, initially in agreement with the library.
fn region_library(dir: &Scratch, kind: &str, name: Option<&str>) -> Session {
    write_png(&dir.path("portraits/a.png"), 1);
    let text = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
 <mwg-rs:Regions><rdf:Description><mwg-rs:RegionList><rdf:Bag><rdf:li>
  <rdf:Description mwg-rs:Name="{}" mwg-rs:Type="{kind}">
   <mwg-rs:Area stArea:x="0.5" stArea:y="0.5" stArea:w="0.3" stArea:h="0.4" stArea:unit="normalized"/>
  </rdf:Description>
 </rdf:li></rdf:Bag></mwg-rs:RegionList></rdf:Description></mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#,
        name.unwrap_or_default()
    );
    let xmp = dir.path("portraits/a.xmp");
    std::fs::write(&xmp, text).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("library.import", &json!({"paths": [dir.path("portraits")]})).unwrap();
    // A newer matching sidecar is not news until the catalog's region is edited.
    std::fs::File::options().write(true).open(&xmp).unwrap().set_modified(SystemTime::now()).unwrap();
    s
}

fn sync_after_region_edit_matches_a_fresh_scan(remove: bool) {
    use lightcraft_meta::RegionKind;
    for (kind, expected) in [("Face", RegionKind::Face), ("Pet", RegionKind::Pet)] {
        for (name, tag) in [(Some("Ann"), "named"), (None, "manual")] {
            let dir = Scratch::new(&format!("region-{kind}-{tag}-{remove}"));
            let mut s = region_library(&dir, kind, name);
            let id = s.active().unwrap();
            let original = s.catalog.photo(id).unwrap().meta.regions.clone();
            assert_eq!(original.len(), 1);
            assert_eq!(original[0].kind, expected);
            assert_eq!(original[0].name.as_deref(), name);
            let folder = dir.path("portraits");
            let before = std::fs::read(dir.path("portraits/a.xmp")).unwrap();
            assert!(paths(&scan(&mut s, &folder), "metadata").is_empty(), "matching regions are not news");
            if remove {
                s.execute("photo.removeRegion", &json!({"id": id.0, "index": 0})).unwrap();
            } else {
                s.execute("photo.setRegion", &json!({"id": id.0, "index": 0, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.4, "y1": 0.4}})).unwrap();
            }
            assert_ne!(s.catalog.photo(id).unwrap().meta.regions, original);
            assert_eq!(std::fs::read(dir.path("portraits/a.xmp")).unwrap(), before, "the catalog-only edit did not rewrite XMP");
            // Direct scanning leaves the command's saved scan in place, so synchronization
            // must discard that older result itself and agree with this fresh one.
            let fresh = crate::sync::scan(&mut s, &folder, false).unwrap();
            assert_eq!(fresh.metadata.iter().map(|p| p.id).collect::<Vec<_>>(), [id.0]);
            let synced = s.execute("folder.synchronize", &json!({"path": folder, "readMetadata": true})).unwrap();
            assert_eq!(synced["read"].as_u64(), Some(fresh.metadata.len() as u64), "cached and fresh synchronization agree: {kind}/{tag}: {synced}");
            assert_eq!(s.catalog.photo(id).unwrap().meta.regions, original, "the sidecar's region and box are read back");
        }
    }
}

#[test]
fn removing_a_user_region_refreshes_the_saved_scan() {
    sync_after_region_edit_matches_a_fresh_scan(true);
}

#[test]
fn resizing_a_user_region_refreshes_the_saved_scan() {
    sync_after_region_edit_matches_a_fresh_scan(false);
}

/// A photo whose sidecar holds a named face and a box the detector made, both read at import, with the sidecar newer than
/// the library's last word on the photo. Returns the session, the photo's id and the folder.
fn detector_region_library(dir: &Scratch) -> (Session, lightcraft_catalog::PhotoId, String) {
    write_png(&dir.path("portraits/a.png"), 1);
    let text = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
 <mwg-rs:Regions><rdf:Description><mwg-rs:RegionList><rdf:Bag>
  <rdf:li><rdf:Description mwg-rs:Name="Ann" mwg-rs:Type="Face">
   <mwg-rs:Area stArea:x="0.5" stArea:y="0.5" stArea:w="0.3" stArea:h="0.4" stArea:unit="normalized"/>
  </rdf:Description></rdf:li>
  <rdf:li><rdf:Description mwg-rs:Type="Face">
   <mwg-rs:Description>{}test detector</mwg-rs:Description>
   <mwg-rs:Area stArea:x="0.2" stArea:y="0.2" stArea:w="0.2" stArea:h="0.2" stArea:unit="normalized"/>
  </rdf:Description></rdf:li>
 </rdf:Bag></mwg-rs:RegionList></rdf:Description></mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#,
        crate::cmd::face_detect::MARK
    );
    let xmp = dir.path("portraits/a.xmp");
    std::fs::write(&xmp, text).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("library.import", &json!({"paths": [dir.path("portraits")]})).unwrap();
    // (a minute ahead, so it is newer than the import whatever the clock's resolution)
    std::fs::File::options().write(true).open(&xmp).unwrap().set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
    let id = s.active().unwrap();
    let regions = &s.catalog.photo(id).unwrap().meta.regions;
    assert_eq!(regions.len(), 2, "the sidecar's two regions are read");
    assert!(!crate::cmd::face_detect::detector_made(&regions[0]) && crate::cmd::face_detect::detector_made(&regions[1]), "{regions:?}");
    (s, id, dir.path("portraits"))
}

/// Synchronizing from the saved scan reads what a fresh scan would find.
fn assert_saved_scan_agrees_with_a_fresh_one(s: &mut Session, folder: &str, news: bool) {
    let fresh = crate::sync::scan(s, folder, false).unwrap();
    assert_eq!(!fresh.metadata.is_empty(), news, "the sidecar's regions are news exactly when the catalog's differ");
    let synced = s.execute("folder.synchronize", &json!({"path": folder, "readMetadata": true})).unwrap();
    assert_eq!(synced["read"].as_u64(), Some(fresh.metadata.len() as u64), "{synced}");
}

#[test]
fn removing_a_detected_region_refreshes_the_saved_scan() {
    let dir = Scratch::new("detector-remove");
    let (mut s, id, folder) = detector_region_library(&dir);
    assert!(paths(&scan(&mut s, &folder), "metadata").is_empty(), "matching regions are not news");
    s.execute("photo.removeRegion", &json!({"id": id.0, "index": 1})).unwrap();
    assert_saved_scan_agrees_with_a_fresh_one(&mut s, &folder, true);
}

#[test]
fn resizing_a_detected_region_refreshes_the_saved_scan() {
    let dir = Scratch::new("detector-resize");
    let (mut s, id, folder) = detector_region_library(&dir);
    assert!(paths(&scan(&mut s, &folder), "metadata").is_empty(), "matching regions are not news");
    s.execute("photo.setRegion", &json!({"id": id.0, "index": 1, "rect": {"x0": 0.1, "y0": 0.1, "x1": 0.4, "y1": 0.4}})).unwrap();
    assert_saved_scan_agrees_with_a_fresh_one(&mut s, &folder, true);
}

#[test]
fn undoing_a_detected_region_edit_refreshes_the_saved_scan() {
    let dir = Scratch::new("detector-undo");
    let (mut s, id, folder) = detector_region_library(&dir);
    s.execute("photo.removeRegion", &json!({"id": id.0, "index": 1})).unwrap();
    assert!(!paths(&scan(&mut s, &folder), "metadata").is_empty(), "the removed box is news to the library");
    s.undo_step().unwrap();
    assert_saved_scan_agrees_with_a_fresh_one(&mut s, &folder, false);
}

#[test]
fn detected_region_edits_only_invalidate_the_scanned_photos() {
    let dir = Scratch::new("detector-scope");
    let (mut s, id, folder) = detector_region_library(&dir);
    // a second folder, whose photo carries the same kind of boxes
    let other = dir.path("others");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::copy(dir.path("portraits/a.xmp"), format!("{other}/b.xmp")).unwrap();
    write_png(&format!("{other}/b.png"), 2);
    s.execute("library.import", &json!({"paths": [other]})).unwrap();
    let other_id = s.active().unwrap();
    assert_ne!(other_id, id);
    assert!(s.catalog.photo(other_id).unwrap().meta.regions.iter().any(crate::cmd::face_detect::detector_made));
    scan(&mut s, &folder);
    s.execute("photo.removeRegion", &json!({"id": other_id.0, "index": 1})).unwrap();
    assert!(s.take_folder_changes(&folder).is_some(), "an edit in an unrelated folder keeps the scan valid");
    scan(&mut s, &folder);
    s.execute("photo.removeRegion", &json!({"id": id.0, "index": 1})).unwrap();
    assert!(s.take_folder_changes(&folder).is_none(), "an edit to a scanned photo invalidates the scan");
}

#[test]
fn opening_another_library_forgets_detected_region_edits_and_the_saved_scan() {
    let dir = Scratch::new("detector-switch");
    let (mut s, id, folder) = detector_region_library(&dir);
    scan(&mut s, &folder);
    assert!(s.folder_changes.is_some(), "the scan is saved");
    s.execute("photo.removeRegion", &json!({"id": id.0, "index": 1})).unwrap();
    assert!(s.detector_region_edits.contains_key(&id), "the edit to the detected box is counted");
    s.open_library(dir.path("other-library"), false).unwrap();
    assert!(s.detector_region_edits.is_empty(), "photo ids are per library, so no count carries over: {:?}", s.detector_region_edits);
    assert!(s.folder_changes.is_none(), "nor does the last library's scan");
}

/// A library holding `trip/a.png` and `trip/day1/b.png`, the session clock at a fixed past time.
fn library(dir: &Scratch) -> Session {
    write_png(&dir.path("trip/a.png"), 1);
    write_png(&dir.path("trip/day1/b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("trip")]})).unwrap();
    assert_eq!(s.catalog.len(), 2);
    s
}

#[test]
fn scan_reports_an_original_replaced_at_its_path() {
    let dir = Scratch::new("replaced-original");
    let mut s = library(&dir);
    let folder = dir.path("trip");
    let file = dir.path("trip/a.png");
    assert!(paths(&scan(&mut s, &folder), "changed").is_empty());
    let image = lightcraft_raster::Rgba8::new(64, 48);
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    std::fs::write(&file, bytes).unwrap();
    let changes = scan(&mut s, &folder);
    assert_eq!(paths(&changes, "changed"), [file]);
    assert!(paths(&changes, "new").is_empty() && paths(&changes, "missing").is_empty());
}

fn paths(v: &Value, key: &str) -> Vec<String> {
    let mut out: Vec<String> = v[key].as_array().unwrap().iter().map(|c| c["path"].as_str().unwrap().to_string()).collect();
    out.sort();
    out
}

/// What the library holds: each photo's file, whether it is in the library, and its rating.
fn holdings(s: &Session) -> Vec<(String, bool, u8)> {
    let mut v: Vec<(String, bool, u8)> = s.catalog.photos().map(|p| (p.file_name.clone(), p.in_library(), p.rating)).collect();
    v.sort();
    v
}

fn scan(s: &mut Session, path: &str) -> Value {
    s.execute("folder.scanChanges", &json!({"path": path})).unwrap()
}

#[cfg(unix)]
#[test]
fn distinct_unix_sync_roots_keep_independent_lists_and_missing_photos() {
    let dir = Scratch::new("independent-exclusions");
    let literal = dir.path(r"Library/a\b");
    let nested = dir.path("Library/a/b");
    let first = dir.path(r"Library/a\b/one.png");
    let second = dir.path("Library/a/b/two.png");
    write_png(&first, 1);
    write_png(&second, 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths":[literal, nested]})).unwrap();
    let set = |s: &mut Session, path: &str, names: &[&str]| s.execute("folder.setSyncExclusions", &json!({"path":path,"names":names})).unwrap();
    set(&mut s, &literal, &["Proofs"]);
    set(&mut s, &nested, &["Exports"]);
    std::fs::remove_file(&second).unwrap();
    write_png(&dir.path(r"Library/a\b/Proofs/p.png"), 3);
    write_png(&dir.path("Library/a/b/Exports/e.png"), 4);
    let a = scan(&mut s, &literal);
    assert_eq!(a["excludedSubfolders"], json!(["Proofs"]));
    assert!(paths(&a, "new").is_empty());
    assert!(paths(&a, "missing").is_empty(), "the missing original belongs to the nested root");
    set(&mut s, &literal, &[]);
    let b = s.execute("folder.scanChanges", &json!({"path":nested, "mode":"fast"})).unwrap();
    assert_eq!(b["excludedSubfolders"], json!(["Exports"]));
    assert!(paths(&b, "new").is_empty());
    assert_eq!(paths(&b, "missing"), [second]);
    assert_eq!(paths(&scan(&mut s, &literal), "new").len(), 1);
}

#[cfg(unix)]
#[test]
fn a_sync_preview_cannot_be_confirmed_for_a_different_unix_root() {
    let dir = Scratch::new("review-root");
    let literal = dir.path(r"Library/a\b");
    let nested = dir.path("Library/a/b");
    write_png(&dir.path(r"Library/a\b/one.png"), 1);
    write_png(&dir.path("Library/a/b/two.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths":[literal, nested]})).unwrap();
    write_png(&dir.path(r"Library/a\b/new.png"), 3);
    let id = scan(&mut s, &literal)["scanId"].clone();
    let before = holdings(&s);
    assert!(s.execute("folder.synchronize", &json!({"path":nested, "scanId":id})).is_err());
    assert_eq!(holdings(&s), before);
    let done = s.execute("folder.synchronize", &json!({"path":format!("{literal}/./"), "scanId":id})).unwrap();
    assert_eq!(done["imported"], 1);
}

#[cfg(unix)]
#[test]
fn sync_exclusions_treat_a_backslash_inside_a_directory_as_literal() {
    let dir = Scratch::new("literal-backslash");
    let root = dir.path("Library");
    let literal = dir.path(r"Library/x\EXPORTS/photo.png");
    let skipped = dir.path("Library/x/EXPORTS/other.png");
    write_png(&literal, 1);
    write_png(&skipped, 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths":[root]})).unwrap();
    s.execute("folder.setSyncExclusions", &json!({"path":root, "names":["EXPORTS"]})).unwrap();
    std::fs::remove_file(&literal).unwrap();
    std::fs::remove_file(&skipped).unwrap();
    for mode in ["full", "fast"] {
        let changes = s.execute("folder.scanChanges", &json!({"path":root, "mode":mode})).unwrap();
        assert_eq!(paths(&changes, "missing").as_slice(), std::slice::from_ref(&literal));
    }
    let alias = scan(&mut s, &format!("{root}/x/.."));
    assert_eq!(paths(&alias, "missing"), [literal], "the same exclusions apply with a lexical parent component");
}

#[cfg(unix)]
#[test]
fn sync_exclusions_compare_directory_names_not_drive_letters() {
    let dir = Scratch::new("colon-in-name");
    let mut s = library(&dir);
    let root = dir.path("trip");
    let keep = dir.path("trip/day1/a:EXPORTS/keep.png");
    write_png(&keep, 3);
    write_png(&dir.path("trip/day2/A:EXPORTS/skip.png"), 4);
    let set = |s: &mut Session, names: Value| s.execute("folder.setSyncExclusions", &json!({"path":root,"names":names})).unwrap();
    set(&mut s, json!(["A:EXPORTS"]));
    assert_eq!(paths(&scan(&mut s, &root), "new"), [keep]);
    let both = json!(["A:EXPORTS", "a:EXPORTS"]);
    assert_eq!(set(&mut s, both.clone())["names"], both);
    assert!(paths(&scan(&mut s, &root), "new").is_empty());
}

#[test]
fn a_replacement_scan_cannot_expand_a_reviewed_sync() {
    let dir = Scratch::new("replacement-policy");
    let mut s = library(&dir);
    let root = dir.path("trip");
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    write_png(&dir.path("trip/day1/new.png"), 3);
    let before = holdings(&s);
    s.execute("folder.setSyncExclusions", &json!({"path":root,"names":["day1"]})).unwrap();
    let reviewed = scan(&mut s, &root);
    assert!(paths(&reviewed, "missing").is_empty() && paths(&reviewed, "new").is_empty());
    s.execute("folder.setSyncExclusions", &json!({"path":root,"names":[]})).unwrap();
    let later = scan(&mut s, &root);
    let mut choice = json!({"path":root,"scanned":true,"removeMissing":true});
    assert!(s.execute("folder.synchronize", &choice).is_err(), "an ambiguous confirmation must not use the other scan");
    choice["scanId"] = reviewed["scanId"].clone();
    assert!(s.execute("folder.synchronize", &choice).is_err());
    assert_eq!(holdings(&s), before);
    choice["scanId"] = later["scanId"].clone();
    let done = s.execute("folder.synchronize", &choice).unwrap();
    assert_eq!((done["imported"].as_u64(), done["removed"].as_u64()), (Some(1), Some(1)));
    assert!(s.execute("folder.synchronize", &choice).is_err(), "a review can be used only once");

    // Completing a replacement doesn't rule out a late confirmation from the first caller.
    write_png(&dir.path("trip/day1/another.png"), 4);
    let next = scan(&mut s, &root);
    let before = holdings(&s);
    for late in [json!({"path":root,"scanned":true}), json!({"path":root,"scanId":null})] {
        assert!(s.execute("folder.synchronize", &late).is_err(), "a late confirmation must not apply newer work");
        assert_eq!(holdings(&s), before);
    }
    let applied = s.execute("folder.synchronize", &json!({"path":root,"scanId":next["scanId"]})).unwrap();
    assert_eq!(applied["imported"], 1);
}

#[test]
fn sync_exclusions_prune_new_subtrees_and_protect_catalogued_photos() {
    let dir = Scratch::new("skip-subfolders");
    let root = dir.path("Library");
    let old = dir.path("Library/2025/EXPORTS/old.png");
    write_png(&old, 1);
    write_png(&dir.path("Library/2025/RAW/first.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths":[root]})).unwrap();
    s.execute("folder.label", &json!({"path":root, "label":"green"})).unwrap();
    std::fs::remove_file(&old).unwrap();
    scan(&mut s, &root);
    let earlier = s.folder_changes.clone().unwrap();
    let set = |s: &mut Session, names: Value| s.execute("folder.setSyncExclusions", &json!({"path":root,"names":names}));
    let saved = set(&mut s, json!(["**/EXPORTS/**", "EXPORTS"])).unwrap();
    assert_eq!(saved["names"], json!(["EXPORTS"]));
    assert!(s.catalog.folder_color_label(&root).is_some());
    assert!(crate::sync::synchronize(&mut s, earlier, Default::default()).is_err());
    assert!(s.execute("folder.synchronize", &json!({"path":root,"scanned":true,"removeMissing":true})).is_err());
    assert!(set(&mut s, json!(["EXPORT*"])).is_err());
    assert!(set(&mut s, json!(["../outside"])).is_err());
    let keep = dir.path("Library/2026/Wedding/RAW/second.png");
    let similar = dir.path("Library/2026/EXPORTS-old/proof.png");
    write_png(&keep, 3);
    write_png(&similar, 4);
    write_png(&dir.path("Library/2026/Wedding/EXPORTS/extra/new.png"), 5);
    write_png(&dir.path("Library/2025/EXPORTS/proof.png"), 6);
    s.execute("folder.label", &json!({"path":root,"label":"none"})).unwrap();
    let changes = scan(&mut s, &root);
    assert_eq!(changes["excludedSubfolders"], json!(["EXPORTS"]));
    assert_eq!(changes["missing"], json!([]));
    let found = changes["new"].as_array().unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().any(|f| f["path"] == keep) && found.iter().any(|f| f["path"] == similar));
    let done = s.execute("folder.synchronize", &json!({"path":root,"scanned":true,"removeMissing":true})).unwrap();
    assert_eq!(done["imported"], 2);
    assert_eq!(done["removed"], 0);
    // The same disk paths under a different sync root have their own settings.
    let nested = scan(&mut s, &dir.path("Library/2025"));
    assert_eq!(nested["missing"][0]["path"], old);
    assert_eq!(nested["new"].as_array().unwrap().len(), 1);
    set(&mut s, json!([])).unwrap();
    assert!(s.catalog.folder_record(&root).is_none());
    assert_eq!(scan(&mut s, &root)["missing"][0]["path"], old);
    s.undo_step().unwrap();
    assert_eq!(scan(&mut s, &root)["missing"], json!([]));
}

/// A library made in a folder of photos (`TAKEN/` holds the catalog and `TAKEN/misc/`): a photo
/// added to `misc/` is new, whether `misc/` or the library's whole folder is scanned, and
/// synchronizing imports it. The thumbnail cache and the copied originals beside it are not new
/// photos. Before, the scan never looked inside the library's folder and said it was up to date.
#[test]
fn a_photo_folder_inside_the_library_folder_finds_new_files() {
    let dir = Scratch::new("in-library");
    let library = dir.path("TAKEN");
    let mut s = Session::new().with_fs();
    s.open_library(&library, false).unwrap();
    write_png(&dir.path("TAKEN/misc/a.png"), 1);
    // (the file named on its own, as Import Photos does with files: no folder is walked)
    s.execute("library.import", &json!({"paths": [dir.path("TAKEN/misc/a.png")]})).unwrap();
    assert_eq!(s.catalog.len(), 1);

    write_png(&dir.path("TAKEN/misc/b.png"), 2);
    write_png(&dir.path("TAKEN/thumbs/cached.png"), 3);
    write_png(&dir.path("TAKEN/Originals/copied.png"), 4);
    let new = vec![dir.path("TAKEN/misc/b.png")];
    let r = scan(&mut s, &dir.path("TAKEN/misc"));
    assert_eq!(paths(&r, "new"), new, "{r}");
    let r = scan(&mut s, &library);
    assert_eq!(paths(&r, "new"), new, "{r}");

    s.execute("folder.synchronize", &json!({"path": dir.path("TAKEN/misc")})).unwrap();
    let mut files: Vec<String> = s.catalog.photos().map(|p| p.file_name.clone()).collect();
    files.sort();
    assert_eq!(files, ["a.png", "b.png"]);
    assert!(paths(&scan(&mut s, &dir.path("TAKEN/misc")), "new").is_empty());
}

#[test]
fn an_unchanged_folder_has_no_changes() {
    let dir = Scratch::new("none");
    let mut s = library(&dir);
    let r = scan(&mut s, &dir.path("trip"));
    assert!(paths(&r, "new").is_empty() && paths(&r, "missing").is_empty() && paths(&r, "metadata").is_empty(), "{r}");
}

#[cfg(windows)]
#[test]
fn importing_and_synchronizing_with_different_windows_separators_keeps_photo_identity() {
    for forward_import in [true, false] {
        for import_folder in [true, false] {
            let dir = Scratch::new(&format!("separators-{forward_import}-{import_folder}"));
            let folder = dir.path("trip");
            let a = dir.path("trip/a.png");
            let b = dir.path("trip/day1/b.png");
            write_png(&a, 1);
            write_png(&b, 2);
            let spelling = |path: &str, forward: bool| if forward { path.replace('\\', "/") } else { path.to_string() };
            let import_path = spelling(&folder, forward_import);
            let sync_path = spelling(&folder, !forward_import);
            assert_ne!(import_path, sync_path, "exercise distinct Windows path spellings");
            let inputs = if import_folder { vec![import_path.clone()] } else { vec![spelling(&a, forward_import), spelling(&b, forward_import)] };
            let mut s = Session::new().with_fs();
            let imported = s.execute("library.import", &json!({"paths": inputs})).unwrap();
            assert_eq!(imported["imported"].as_array().unwrap().len(), 2, "{imported}");
            let before = s.execute("catalog.query", &json!({})).unwrap();
            let photos = before["photos"].as_array().unwrap();
            let a_id = photos.iter().find(|p| p["fileName"] == "a.png").unwrap()["id"].clone();
            let b_id = photos.iter().find(|p| p["fileName"] == "b.png").unwrap()["id"].clone();

            let duplicate = s.execute("library.import", &json!({"paths": [sync_path]})).unwrap();
            assert!(duplicate["imported"].as_array().unwrap().is_empty(), "{duplicate}");
            assert_eq!(duplicate["duplicates"].as_array().unwrap().len(), 2, "{duplicate}");
            assert_eq!(s.execute("catalog.query", &json!({})).unwrap(), before, "reimport preserves the photos and their ids");

            std::fs::remove_file(&b).unwrap();
            let c = dir.path("trip/day2/c.png");
            write_png(&c, 3);
            let changes = scan(&mut s, &sync_path);
            assert_eq!(changes["new"].as_array().unwrap().len(), 1, "{changes}");
            assert_eq!(Path::new(changes["new"][0]["path"].as_str().unwrap()), Path::new(&c));
            assert_eq!(changes["missing"].as_array().unwrap().len(), 1, "{changes}");
            assert_eq!(changes["missing"][0]["id"], b_id, "the missing photo keeps its id");
            assert!(changes["moved"].as_array().unwrap().is_empty(), "{changes}");

            // Switching spelling again must consume the confirmed scan of this same folder.
            let synced = s.execute("folder.synchronize", &json!({"path": import_path, "scanned": true, "removeMissing": true})).unwrap();
            assert_eq!(
                (synced["imported"].as_u64(), synced["removed"].as_u64(), synced["relinked"].as_u64()),
                (Some(1), Some(1), Some(0)),
                "{synced}"
            );
            assert!(synced["failed"].as_array().unwrap().is_empty(), "{synced}");
            let after = s.execute("catalog.query", &json!({})).unwrap();
            let photos = after["photos"].as_array().unwrap();
            assert_eq!(photos.len(), 2, "{after}");
            assert!(photos.iter().any(|p| p["id"] == a_id && p["fileName"] == "a.png"), "{after}");
            assert!(photos.iter().any(|p| p["fileName"] == "c.png" && p["id"] != a_id && p["id"] != b_id), "{after}");
            for path in [&import_path, &sync_path] {
                let changes = scan(&mut s, path);
                for kind in ["new", "missing", "moved", "metadata"] {
                    assert!(changes[kind].as_array().unwrap().is_empty(), "{path}: {changes}");
                }
            }
        }
    }
}

#[test]
fn files_added_to_the_folder_or_a_folder_inside_it_are_new() {
    let dir = Scratch::new("new");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    write_png(&dir.path("trip/day2/d.png"), 4);
    // the same bytes as a photo the library has: not new
    std::fs::copy(dir.path("trip/a.png"), dir.path("trip/a-copy.png")).unwrap();
    let before = s.catalog.to_snapshot();
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(paths(&r, "new"), vec![dir.path("trip/c.png"), dir.path("trip/day2/d.png")], "{r}");
    assert_eq!(r["duplicates"], 1, "{r}");
    assert_eq!(s.catalog.to_snapshot(), before, "scanning changes nothing");
}

#[test]
fn a_photo_whose_file_is_gone_is_missing() {
    let dir = Scratch::new("missing");
    let mut s = library(&dir);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(paths(&r, "missing"), vec![dir.path("trip/day1/b.png")], "{r}");
    assert!(r["missing"][0]["id"].is_u64());
}

#[test]
fn a_sidecar_saved_by_another_app_is_a_metadata_update() {
    let dir = Scratch::new("meta");
    let mut s = library(&dir);
    // saved now: after the photo came in (the session clock says 2026-09-30)
    write_sidecar(&dir.path("trip/a.png"), 4, Duration::ZERO);
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(paths(&r, "metadata"), vec![dir.path("trip/a.png")], "{r}");
}

#[test]
fn an_old_sidecar_or_one_that_agrees_is_no_update() {
    let dir = Scratch::new("meta-old");
    let mut s = library(&dir);
    // older than the import: whatever it says, the library has had its say since
    write_sidecar(&dir.path("trip/a.png"), 4, Duration::from_secs(400 * 24 * 3600));
    // new, but says what the library already knows
    write_sidecar(&dir.path("trip/day1/b.png"), 0, Duration::ZERO);
    let r = scan(&mut s, &dir.path("trip"));
    assert!(paths(&r, "metadata").is_empty(), "{r}");
}

#[test]
fn fast_sync_finds_new_and_missing_files_and_leaves_existing_ones_for_a_full_scan() {
    let dir = Scratch::new("fast");
    let mut s = library(&dir);
    let folder = dir.path("trip");
    let known = dir.path("trip/a.png");
    let gone = dir.path("trip/day1/b.png");
    let new = dir.path("trip/day1/c.png");
    write_png(&new, 3);
    std::fs::remove_file(&gone).unwrap();
    std::fs::write(&known, b"replacement").unwrap();
    write_sidecar(&known, 4, Duration::ZERO);
    let full = scan(&mut s, &folder);
    assert_eq!(paths(&full, "changed"), std::slice::from_ref(&known));
    assert_eq!(paths(&full, "metadata"), [known]);
    let fast = json!({"path":folder,"mode":"fast"});
    let changes = s.execute("folder.scanChanges", &fast).unwrap();
    assert_eq!(paths(&changes, "missing"), [gone]);
    assert_eq!(paths(&changes, "new"), [new]);
    assert_eq!(changes["sidecars"], 1);
    assert!(paths(&changes, "changed").is_empty() && paths(&changes, "metadata").is_empty());
    let mut choice = json!({"path":folder,"scanned":true,"removeMissing":true});
    assert!(s.execute("folder.synchronize", &choice).is_err(), "Full and Fast were both previewed");
    choice["scanId"] = changes["scanId"].clone();
    let result = s.execute("folder.synchronize", &choice).unwrap();
    assert_eq!(result["removed"], 1);
    assert_eq!(result["imported"], 1);
    assert!(holdings(&s).contains(&("a.png".into(), true, 0)));
}

#[test]
fn a_reviewed_sync_cannot_change_modes_or_read_unreviewed_sidecar_updates() {
    let dir = Scratch::new("reviewed-mode");
    let mut s = library(&dir);
    let path = dir.path("trip");
    write_png(&dir.path("trip/c.png"), 3);
    write_sidecar(&dir.path("trip/a.png"), 4, Duration::ZERO);
    let before = holdings(&s);
    for choice in [
        json!({"path":path,"scanned":true,"mode":"full"}),
        json!({"path":path,"scanned":true,"readMetadata":true}),
        json!({"path":path,"mode":"partial"}),
    ] {
        s.execute("folder.scanChanges", &json!({"path":path,"mode":"fast"})).unwrap();
        assert!(s.execute("folder.synchronize", &choice).is_err());
        assert_eq!(holdings(&s), before);
    }
}

#[test]
fn synchronizing_imports_new_files_and_leaves_the_rest_unless_asked() {
    let dir = Scratch::new("sync");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    write_sidecar(&dir.path("trip/a.png"), 5, Duration::ZERO);
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!((r["imported"].as_u64(), r["removed"].as_u64(), r["read"].as_u64()), (Some(1), Some(0), Some(0)), "{r}");
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 3, "the missing photo stays");
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap();
    assert_eq!(a.rating, 0, "metadata is read only when asked");
}

#[test]
fn synchronizing_everything_is_one_undo_step() {
    let dir = Scratch::new("sync-all");
    let mut s = library(&dir);
    let before = holdings(&s);
    write_png(&dir.path("trip/c.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    write_sidecar(&dir.path("trip/a.png"), 5, Duration::ZERO);
    let r =
        s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "importNew": true, "removeMissing": true, "readMetadata": true})).unwrap();
    assert_eq!((r["imported"].as_u64(), r["removed"].as_u64(), r["read"].as_u64()), (Some(1), Some(1), Some(1)), "{r}");
    let library: Vec<String> = s.catalog.photos().filter(|p| p.in_library()).map(|p| p.file_name.clone()).collect();
    assert_eq!(library.len(), 2, "b went to Recently Deleted: {library:?}");
    assert_eq!(s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().rating, 5, "the sidecar was read");
    let undo = s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(undo["undone"], "Synchronize Folder");
    assert_eq!(holdings(&s), before, "one undo step puts everything back");
}

#[test]
fn a_folder_with_no_changes_synchronizes_without_an_undo_step() {
    let dir = Scratch::new("sync-none");
    let mut s = library(&dir);
    let steps = s.undo.len();
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "removeMissing": true, "readMetadata": true})).unwrap();
    assert_eq!((r["imported"].as_u64(), r["removed"].as_u64(), r["read"].as_u64()), (Some(0), Some(0), Some(0)), "{r}");
    assert_eq!(s.undo.len(), steps);
}

#[test]
fn only_a_folder_of_the_library_is_synchronized() {
    let dir = Scratch::new("refused");
    let mut s = library(&dir);
    std::fs::create_dir_all(dir.0.join("elsewhere")).unwrap();
    for (cmd, p, why) in [
        ("folder.scanChanges", json!({}), "missing path"),
        ("folder.scanChanges", json!({"path": "  "}), "blank path"),
        ("folder.scanChanges", json!({"path": dir.path("elsewhere")}), "no photo was imported from it"),
        ("folder.scanChanges", json!({"path": "/"}), "the startup disk"),
        ("folder.synchronize", json!({"path": dir.path("elsewhere")}), "no photo was imported from it"),
        ("folder.synchronize", json!({"path": "/"}), "the startup disk"),
    ] {
        assert!(s.execute(cmd, &p).is_err(), "{cmd}: {why}");
    }
}

#[test]
fn synchronizing_acts_on_the_changes_just_scanned() {
    let dir = Scratch::new("cached");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(paths(&r, "new").len(), 1);
    // arrived after the scan the person was shown: not part of what they agreed to
    write_png(&dir.path("trip/d.png"), 4);
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!(r["imported"], 1, "{r}");
    // the scan is used once; the next synchronize looks again
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!(r["imported"], 1, "d.png now: {r}");
}

#[test]
fn a_scan_is_stale_once_the_library_changed() {
    let dir = Scratch::new("stale");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    scan(&mut s, &dir.path("trip"));
    // c.png comes in some other way between the scan and the synchronize
    s.execute("library.import", &json!({"paths": [dir.path("trip/c.png")]})).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!(r["imported"], 0, "the library changed: it looked again: {r}");
}

#[test]
fn a_cancelled_scan_stops_checking_files() {
    let dir = Scratch::new("cancel");
    let mut s = library(&dir);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let input = crate::sync::SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = crate::sync::SyncProgress::default();
    progress.files.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let c = crate::sync::scan_with(input, &progress);
    assert!(c.missing.is_empty() && c.metadata.is_empty(), "{c:?}");
}

/// While the folder is listed, before a single photo can be checked, the scan says how far the
/// listing is: a folder tree on a network share takes minutes to list, and "0 of 64,085" all
/// that while looks like a scan that has stopped.
#[test]
fn a_scan_says_how_many_folders_and_files_it_has_listed() {
    let dir = Scratch::new("listed");
    let mut s = library(&dir);
    write_png(&dir.path("trip/day2/c.png"), 3);
    std::fs::write(dir.path("trip/day2/notes.txt"), "not a photo").unwrap();
    let input = crate::sync::SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = crate::sync::SyncProgress::default();
    assert_eq!(progress.listing(), Some((0, 0)), "listing is the first thing a scan does");
    crate::sync::scan_with(input, &progress);
    assert_eq!(progress.listing(), None, "the listing is done once the scan is");
    let (folders, files) =
        (progress.folders_listed.load(std::sync::atomic::Ordering::Relaxed), progress.files_listed.load(std::sync::atomic::Ordering::Relaxed));
    // trip, trip/day1, trip/day2; a.png, b.png, c.png and the note (every file is listed, photo or not)
    assert_eq!((folders, files), (3, 4));
}

/// ✕ on a scan's row stops the listing too, not only the checks after it.
#[test]
fn a_cancelled_scan_stops_listing_the_folders() {
    let dir = Scratch::new("cancel-listing");
    let mut s = library(&dir);
    for i in 0..20u8 {
        write_png(&dir.path(&format!("trip/more/{i}/x.png")), i);
    }
    let input = crate::sync::SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = crate::sync::SyncProgress::default();
    progress.files.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::sync::scan_with(input, &progress);
    assert_eq!(progress.folders_listed.load(std::sync::atomic::Ordering::Relaxed), 1, "the walk stopped after the folder it was in");
}

#[test]
fn many_photos_are_checked_in_parallel_with_the_same_answer() {
    let dir = Scratch::new("many");
    for i in 0..40u8 {
        write_png(&dir.path(&format!("big/{i:02}.png")), i);
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("big")]})).unwrap();
    for i in (0..40u8).step_by(3) {
        std::fs::remove_file(dir.path(&format!("big/{i:02}.png"))).unwrap();
    }
    for i in (1..40u8).step_by(5) {
        write_sidecar(&dir.path(&format!("big/{i:02}.png")), 2, Duration::ZERO);
    }
    let r = scan(&mut s, &dir.path("big"));
    let expect_missing: Vec<String> = (0..40u8).step_by(3).map(|i| dir.path(&format!("big/{i:02}.png"))).collect();
    let expect_meta: Vec<String> = (1..40u8).step_by(5).filter(|i| i % 3 != 0).map(|i| dir.path(&format!("big/{i:02}.png"))).collect();
    assert_eq!(paths(&r, "missing"), expect_missing);
    assert_eq!(paths(&r, "metadata"), expect_meta);
}

#[test]
fn a_folder_that_is_not_there_is_not_scanned_as_if_everything_went_missing() {
    let dir = Scratch::new("offline");
    let mut s = library(&dir);
    // an unplugged disk, or a folder moved away whole
    std::fs::rename(dir.0.join("trip"), dir.0.join("trip-elsewhere")).unwrap();
    for cmd in ["folder.scanChanges", "folder.synchronize"] {
        let e = s.execute(cmd, &json!({"path": dir.path("trip"), "removeMissing": true})).unwrap_err().to_string();
        assert!(e.contains("not there"), "{cmd}: {e}");
    }
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 2, "nothing was removed");
}

#[test]
fn a_whole_disk_or_a_folder_holding_disks_is_synchronized_only_on_request() {
    let dir = Scratch::new("disks");
    let mut s = library(&dir);
    // a library photo on another disk makes the scratch folder's root look like it holds disks
    let id = s.catalog.alloc_photo_id();
    let p = lightcraft_catalog::Photo::new(
        id,
        lightcraft_catalog::Source::File { path: "/Volumes/nas/x.jpg".into() },
        "x.jpg",
        "JPEG",
        6,
        4,
        "2026-01-01",
    );
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    if std::path::Path::new("/Volumes").is_dir() {
        let e = s.execute("folder.scanChanges", &json!({"path": "/Volumes"})).unwrap_err().to_string();
        assert!(e.contains("disk: true"), "{e}");
    }
    // a folder inside one disk needs nothing more
    assert!(s.execute("folder.scanChanges", &json!({"path": dir.path("trip")})).is_ok());
}

#[test]
fn a_file_only_browsed_in_local_is_new_and_joins_the_library() {
    let dir = Scratch::new("local");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    // looking at the folder in Local catalogues c.png as a browse record, not a library photo
    s.execute("library.browse", &json!({"path": dir.path("trip")})).unwrap();
    assert!(s.catalog.photos().any(|p| p.file_name == "c.png" && p.local));
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(paths(&r, "new"), vec![dir.path("trip/c.png")], "{r}");
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!(r["imported"], 1, "{r}");
    assert!(s.catalog.photos().any(|p| p.file_name == "c.png" && p.in_library()));
}

#[test]
fn a_file_renamed_or_moved_inside_the_folder_is_relinked_not_lost() {
    let dir = Scratch::new("moved");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 4})).unwrap();
    std::fs::rename(dir.path("trip/a.png"), dir.path("trip/day1/a-renamed.png")).unwrap();
    let r = scan(&mut s, &dir.path("trip"));
    assert!(paths(&r, "missing").is_empty() && paths(&r, "new").is_empty(), "{r}");
    assert_eq!(r["moved"][0]["id"], a.0, "{r}");
    assert_eq!(r["moved"][0]["to"], dir.path("trip/day1/a-renamed.png"), "{r}");
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "removeMissing": true})).unwrap();
    assert_eq!((r["relinked"].as_u64(), r["removed"].as_u64(), r["imported"].as_u64()), (Some(1), Some(0), Some(0)), "{r}");
    let p = s.catalog.photo(a).unwrap();
    assert!(p.in_library() && p.rating == 4, "the same photo, edits and all");
    assert_eq!(p.source, lightcraft_catalog::Source::File { path: dir.path("trip/day1/a-renamed.png") });
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().source, lightcraft_catalog::Source::File { path: dir.path("trip/a.png") });
}

#[test]
fn synchronizing_is_one_undo_step_even_with_a_full_undo_history() {
    let dir = Scratch::new("full-undo");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    // a long session: the history is at its limit and drops its oldest steps
    for i in 0..1005u32 {
        s.execute("photo.rate", &json!({"ids": [a.0], "rating": i % 5})).unwrap();
    }
    let before = holdings(&s);
    write_png(&dir.path("trip/c.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "removeMissing": true})).unwrap();
    assert_eq!((r["imported"].as_u64(), r["removed"].as_u64()), (Some(1), Some(1)), "{r}");
    let undo = s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(undo["undone"], "Synchronize Folder");
    assert_eq!(holdings(&s), before, "one step undoes the import and the removal");
}

#[test]
fn a_scan_stays_current_while_only_other_folders_change() {
    let dir = Scratch::new("current");
    let mut s = library(&dir);
    write_png(&dir.path("other/x.png"), 9);
    s.execute("library.import", &json!({"paths": [dir.path("other")]})).unwrap();
    write_png(&dir.path("trip/c.png"), 3);
    scan(&mut s, &dir.path("trip"));
    // something elsewhere in the library changes while the dialog is open (a background import…)
    let x = s.catalog.photos().find(|p| p.file_name == "x.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [x.0], "rating": 3})).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "scanned": true})).unwrap();
    assert_eq!(r["imported"], 1, "{r}");
}

#[test]
fn a_change_to_the_folders_photos_makes_the_scan_stale() {
    let dir = Scratch::new("stale-folder");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    scan(&mut s, &dir.path("trip"));
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 2})).unwrap();
    // the dialog asks for exactly what it showed: refused, never redone on the spot
    let e = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "scanned": true})).unwrap_err().to_string();
    assert!(e.contains("scan again"), "{e}");
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 2, "nothing was done");
    // an agent that just asks to synchronize gets a fresh scan
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!(r["imported"], 1, "{r}");
}

#[test]
fn the_progress_counts_the_photos_checked_too() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = Scratch::new("progress");
    let mut s = library(&dir);
    let input = crate::sync::SyncInput::new(&mut s, &dir.path("trip"), false).unwrap();
    let progress = crate::sync::SyncProgress::default();
    crate::sync::scan_with(input, &progress);
    assert_eq!((progress.checked.load(Relaxed), progress.to_check.load(Relaxed)), (2, 2));
    let (done, total) = progress.counts();
    assert!(done == total && total >= 2, "{done}/{total}");
}

#[test]
fn a_sidecar_the_library_wrote_itself_is_no_update() {
    let dir = Scratch::new("autowrite");
    let mut s = library(&dir);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 3})).unwrap();
    s.execute("photo.label", &json!({"ids": [a.0], "label": "green"})).unwrap();
    assert!(Path::new(&dir.path("trip/a.xmp")).exists(), "auto-write wrote the sidecar");
    let r = scan(&mut s, &dir.path("trip"));
    assert!(paths(&r, "metadata").is_empty(), "{r}");
}

#[test]
fn a_renamed_photo_with_no_content_hash_is_relinked_when_its_file_is_unmistakable() {
    // as photos taken over from a Lightroom catalog are: no hash on record
    let dir = Scratch::new("nohash");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    let mut p = (**s.catalog.photo(a).unwrap()).clone();
    p.content_hash = None;
    s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: a }).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    std::fs::rename(dir.path("trip/a.png"), dir.path("trip/a-renamed.png")).unwrap();
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(r["moved"][0]["to"], dir.path("trip/a-renamed.png"), "{r}");
    assert!(paths(&r, "missing").is_empty() && paths(&r, "new").is_empty(), "{r}");
}

#[test]
fn renamed_duplicates_are_each_relinked() {
    let dir = Scratch::new("dups");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("photo.duplicate", &json!({"ids": [a.0]})).unwrap();
    assert!(Path::new(&dir.path("trip/a-copy.png")).exists());
    std::fs::rename(dir.path("trip/a.png"), dir.path("trip/one.png")).unwrap();
    std::fs::rename(dir.path("trip/a-copy.png"), dir.path("trip/two.png")).unwrap();
    let r = scan(&mut s, &dir.path("trip"));
    assert_eq!(r["moved"].as_array().map(Vec::len), Some(2), "{r}");
    assert!(paths(&r, "missing").is_empty(), "{r}");
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip")})).unwrap();
    assert_eq!(r["relinked"], 2, "{r}");
}

#[test]
fn face_regions_found_meanwhile_leave_the_scan_current() {
    let dir = Scratch::new("faces");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    let detected = |x| lightcraft_meta::Region {
        rect: lightcraft_meta::Rect { x0: x, y0: 0.2, x1: x + 0.2, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: None,
        description: Some(format!("{}test detector", crate::cmd::face_detect::MARK)),
    };
    // The detector can add, reposition or replace its own unnamed boxes without making the
    // scan stale. Use its real provenance marker, not an unmarked box drawn by a person.
    for (i, regions) in [vec![detected(0.1)], vec![detected(0.3), detected(0.6)], vec![]].into_iter().enumerate() {
        write_png(&dir.path(&format!("trip/new-{i}.png")), i as u8 + 3);
        scan(&mut s, &dir.path("trip"));
        let mut meta = s.catalog.photo(a).unwrap().meta.clone();
        meta.regions = regions;
        s.catalog.apply(lightcraft_catalog::Op::SetMeta { id: a, meta: Box::new(meta) }).unwrap();
        let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "scanned": true})).unwrap();
        assert_eq!(r["imported"], 1, "detector-only change {i} kept the saved scan current: {r}");
    }
}

/// Synchronizing in halves, as the app does it: readied on the UI thread without touching the
/// disk, the work (every file read) on a worker, each step committed back on the UI thread.
fn sync_in_halves(s: &mut Session, path: &str, choice: crate::sync::SyncChoice) -> crate::sync::SyncReport {
    let changes = crate::sync::scan(s, path, false).unwrap();
    let (work, mut commit) = crate::sync::SyncJob::start(s, changes, choice).unwrap();
    let progress = crate::sync::SyncProgress::default();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || work.run(&progress, |step| tx.send(step).is_ok())).join().unwrap();
    for step in rx {
        commit.apply(s, step);
    }
    commit.finish(s)
}

#[test]
fn the_work_of_synchronizing_runs_apart_from_its_commits() {
    let dir = Scratch::new("halves");
    let mut s = library(&dir);
    let before = holdings(&s);
    write_png(&dir.path("trip/c.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    write_sidecar(&dir.path("trip/a.png"), 5, Duration::ZERO);
    let choice = crate::sync::SyncChoice { import_new: true, relink_moved: true, remove_missing: true, read_metadata: true };
    let r = sync_in_halves(&mut s, &dir.path("trip"), choice);
    assert_eq!((r.imported, r.removed, r.read), (1, 1, 1), "{r:?}");
    assert_eq!(s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().rating, 5);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(holdings(&s), before, "still one undo step");
}

#[test]
fn the_work_checks_again_that_a_new_file_is_still_there() {
    let dir = Scratch::new("ready");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    let changes = crate::sync::scan(&mut s, &dir.path("trip"), false).unwrap();
    // the file goes away between readying (UI thread) and the work (worker): the work finds out
    let (work, mut commit) = crate::sync::SyncJob::start(&mut s, changes, crate::sync::SyncChoice::default()).unwrap();
    std::fs::remove_file(dir.path("trip/c.png")).unwrap();
    let mut steps = Vec::new();
    work.run(&crate::sync::SyncProgress::default(), |step| {
        steps.push(step);
        true
    });
    for step in steps {
        commit.apply(&mut s, step);
    }
    let r = commit.finish(&mut s);
    assert_eq!(r.imported, 0, "{r:?}");
    assert_eq!(r.failed.len(), 1, "{r:?}");
}

#[test]
fn a_cancelled_synchronize_does_nothing_more() {
    let dir = Scratch::new("cancel-run");
    let mut s = library(&dir);
    let steps_before = s.undo.len();
    write_png(&dir.path("trip/c.png"), 3);
    let changes = crate::sync::scan(&mut s, &dir.path("trip"), false).unwrap();
    let (work, commit) = crate::sync::SyncJob::start(&mut s, changes, crate::sync::SyncChoice::default()).unwrap();
    let progress = crate::sync::SyncProgress::default();
    progress.files.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut sent = 0;
    work.run(&progress, |_| {
        sent += 1;
        true
    });
    assert_eq!(sent, 0);
    let r = commit.finish(&mut s);
    assert_eq!((r.imported, s.undo.len()), (0, steps_before));
}

/// Do the work of synchronizing a new file that grew after the scan, so the work reads it again
/// instead of reusing the scan's probe; `during` runs as the file is read. How many steps it
/// handed over; `progress` says how far it got.
fn sync_work_rereading_a_file(tag: &str, progress: &crate::sync::SyncProgress, during: impl Fn() + Send + Sync + 'static) -> usize {
    let dir = Scratch::new(tag);
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    let changes = crate::sync::scan(&mut s, &dir.path("trip"), false).unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(dir.path("trip/c.png")).unwrap();
    std::io::Write::write_all(&mut file, b"\0").unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |_: &str| {
        during();
        Ok(crate::media::ProbeInfo { format: "PNG".into(), ..Default::default() })
    }));
    let (work, _commit) = crate::sync::SyncJob::start(&mut s, changes, crate::sync::SyncChoice::default()).unwrap();
    let mut sent = 0;
    work.run(progress, |_| {
        sent += 1;
        true
    });
    sent
}

#[test]
fn a_batch_that_cancel_cut_short_is_not_counted_as_done() {
    let progress = crate::sync::SyncProgress::default();
    let cancel = progress.files.cancel.clone();
    // Cancel while the work reads the batch's file
    sync_work_rereading_a_file("cut-short", &progress, move || cancel.store(true, std::sync::atomic::Ordering::Relaxed));
    assert_eq!(progress.counts(), (0, 1), "the file was left undone: done must be less than total");
}

#[test]
fn a_batch_that_ran_to_its_end_is_counted_as_done() {
    let progress = crate::sync::SyncProgress::default();
    let sent = sync_work_rereading_a_file("whole-batch", &progress, || {});
    assert_eq!((progress.counts(), sent), ((1, 1), 1));
}

/// Ready a synchronize of the trip folder and do its work, keeping the steps for the test to
/// commit when it likes.
fn readied(s: &mut Session, dir: &Scratch, choice: crate::sync::SyncChoice) -> (Vec<crate::sync::SyncStep>, crate::sync::SyncCommit) {
    readied_of(s, &dir.path("trip"), choice)
}

fn readied_of(s: &mut Session, folder: &str, choice: crate::sync::SyncChoice) -> (Vec<crate::sync::SyncStep>, crate::sync::SyncCommit) {
    let changes = crate::sync::scan(s, folder, false).unwrap();
    let (work, commit) = crate::sync::SyncJob::start(s, changes, choice).unwrap();
    let mut steps = Vec::new();
    work.run(&crate::sync::SyncProgress::default(), |step| {
        steps.push(step);
        true
    });
    (steps, commit)
}

#[test]
fn a_policy_change_does_not_undo_work_already_committed() {
    let dir = Scratch::new("mid-run-exclusions");
    let mut s = library(&dir);
    write_png(&dir.path("trip/new.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let choice = crate::sync::SyncChoice { remove_missing: true, ..Default::default() };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    let mut pending = steps.into_iter();
    s.execute("folder.setSyncExclusions", &json!({"path":dir.path("trip/day1"), "names":["Proofs"]})).unwrap();
    let before = holdings(&s);
    commit.apply(&mut s, pending.next().unwrap());
    let with_import = holdings(&s);
    assert_ne!(before, with_import, "changing a different root does not stop this sync");
    let root = dir.path("trip");
    s.execute("folder.setSyncExclusions", &json!({"path":root, "names":["day1"]})).unwrap();
    for step in pending {
        commit.apply(&mut s, step);
    }
    let report = commit.finish(&mut s);
    assert_eq!((report.imported, report.removed), (1, 0), "{report:?}");
    assert_eq!(holdings(&s), with_import);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.sync_exclusions(&root).is_empty());
    assert_eq!(holdings(&s), with_import, "undoing the list change leaves the import alone");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(holdings(&s), before);
}

#[test]
fn queued_steps_are_dropped_if_the_reviewed_exclusions_change() {
    let dir = Scratch::new("queued-exclusions");
    let mut s = library(&dir);
    write_png(&dir.path("trip/day1/new.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let choice = crate::sync::SyncChoice { remove_missing: true, ..Default::default() };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    assert!(steps.len() >= 2, "both import and removal are queued");
    let root = dir.path("trip");
    let before = holdings(&s);
    s.execute("folder.setSyncExclusions", &json!({"path":root, "names":["day1"]})).unwrap();
    let mut pending = steps.into_iter();
    commit.apply(&mut s, pending.next().unwrap());
    assert_eq!(holdings(&s), before, "the queued import must not enter the excluded folder");
    // Undoing the list change must not revive the abandoned scan.
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.sync_exclusions(&root).is_empty());
    for step in pending {
        commit.apply(&mut s, step);
    }
    let report = commit.finish(&mut s);
    assert_eq!(holdings(&s), before);
    assert_eq!((report.imported, report.removed), (0, 0));
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].1.contains("exclusions"), "{report:?}");
}

#[test]
fn restoring_the_list_before_the_first_poll_cannot_revive_a_sync() {
    let dir = Scratch::new("restored-exclusions");
    let mut s = library(&dir);
    write_png(&dir.path("trip/day1/new.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let choice = crate::sync::SyncChoice { remove_missing: true, ..Default::default() };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    let before = holdings(&s);
    let root = dir.path("trip");
    s.execute("folder.setSyncExclusions", &json!({"path":root, "names":["day1"]})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.sync_exclusions(&root).is_empty());
    for step in steps {
        commit.apply(&mut s, step);
    }
    let report = commit.finish(&mut s);
    assert_eq!((report.imported, report.removed), (0, 0), "{report:?}");
    assert_eq!(holdings(&s), before);
    assert_eq!(report.failed.len(), 1);
}

#[cfg(unix)]
#[test]
fn clearing_exclusions_after_a_move_keeps_the_portable_label() {
    let dir = Scratch::new("moved-exclusions");
    let mut s = library(&dir);
    let trip = dir.path("trip");
    let into = dir.path(r"archive/a\b");
    std::fs::create_dir_all(&into).unwrap();
    s.execute("folder.label", &json!({"path":trip, "label":"green"})).unwrap();
    s.execute("folder.setSyncExclusions", &json!({"path":trip, "names":["day1"]})).unwrap();
    s.execute("folder.move", &json!({"path":trip, "into":into})).unwrap();
    let moved = dir.path(r"archive/a\b/trip");
    assert_eq!(s.catalog.sync_exclusions(&moved), ["day1"]);
    let clear = s.execute("folder.setSyncExclusions", &json!({"path":moved, "names":[]})).unwrap();
    assert_eq!(clear["names"], json!([]));
    assert!(s.catalog.folder_color_label(&moved).is_some());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.sync_exclusions(&moved), ["day1"]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.sync_exclusions(&trip), ["day1"]);
    assert!(s.catalog.folder_color_label(&trip).is_some());
}

#[test]
fn steps_for_a_library_that_was_closed_meanwhile_are_not_applied() {
    let dir = Scratch::new("switched");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let choice = crate::sync::SyncChoice { remove_missing: true, ..Default::default() };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    // File › Open Library while the work runs: another catalog, whose photo ids mean other photos
    s.library_identity = std::sync::Arc::new(());
    let before = holdings(&s);
    let undo = s.undo.len();
    for step in steps {
        commit.apply(&mut s, step);
    }
    let r = commit.finish(&mut s);
    assert_eq!(holdings(&s), before, "nothing landed in the other library");
    assert_eq!(s.undo.len(), undo);
    assert_eq!((r.imported, r.removed), (0, 0), "{r:?}");
    assert!(!r.failed.is_empty() && r.library_changed, "and the report says why: {r:?}");
}

/// A scan of another folder that ends late is still a good answer; it only doesn't replace the newer one's changes.
#[test]
fn a_late_scan_of_another_folder_leaves_the_newer_scan_kept() {
    let dir = Scratch::new("late-scan");
    let mut s = library(&dir);
    let begin = |s: &mut Session, folder: &str| crate::sync::SyncInput::new(s, &dir.path(folder), false).unwrap();
    let (late, newer) = (begin(&mut s, "trip"), begin(&mut s, "trip/day1"));
    for input in [newer, late] {
        s.keep_folder_changes(crate::sync::scan_with(input, &Default::default())).unwrap();
    }
    assert!(s.take_folder_changes(&dir.path("trip/day1")).is_some());
}

/// Also when the changes kept are another folder's by then.
#[test]
fn a_scan_that_ends_after_a_newer_one_of_its_folder_is_refused() {
    let dir = Scratch::new("superseded-scan");
    let mut s = library(&dir);
    let [older, newer, other] = ["trip", "trip", "trip/day1"].map(|f| crate::sync::SyncInput::new(&mut s, &dir.path(f), false).unwrap());
    let kept = [newer, other, older].map(|input| s.keep_folder_changes(crate::sync::scan_with(input, &Default::default())).is_ok());
    assert_eq!(kept, [true, true, false]);
}

/// The work runs apart from its commits, so a photo can be relinked to another file in between: what the work found out
/// about the file the photo had then is not done to the one it has now.
#[test]
fn a_photo_relinked_while_its_folder_is_synchronized_is_left_as_it_is() {
    let dir = Scratch::new("relinked-mid");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    s.execute("library.import", &json!({"paths": [dir.path("trip/c.png")]})).unwrap();
    // a has metadata to read, b is gone, c was moved
    write_sidecar(&dir.path("trip/a.png"), 5, Duration::ZERO);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    std::fs::rename(dir.path("trip/c.png"), dir.path("trip/day1/moved.png")).unwrap();
    let choice = crate::sync::SyncChoice { import_new: true, relink_moved: true, remove_missing: true, read_metadata: true };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    assert_eq!(steps.len(), 3, "a move, a removal and a sidecar");
    for (name, seed) in [("a.png", 1), ("b.png", 2), ("c.png", 3)] {
        let id = s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
        let to = dir.path(&format!("elsewhere/{name}"));
        write_png(&to, seed);
        s.execute("photo.relink", &json!({"id": id.0, "path": to})).unwrap();
    }
    let files = |s: &Session| s.catalog.photos().map(|p| (p.library_file().map(str::to_string), p.rating)).collect::<Vec<_>>();
    let before = files(&s);
    for step in steps {
        commit.apply(&mut s, step);
    }
    let r = commit.finish(&mut s);
    assert_eq!(files(&s), before, "each photo keeps the file and the rating it has now: {r:?}");
    assert_eq!((r.relinked, r.removed, r.read, r.failed.len()), (0, 0, 0, 3), "and the report names all three: {r:?}");
}

/// A sidecar read before the user's edit does not replace it.
#[test]
fn a_photo_edited_while_its_folder_is_synchronized_keeps_the_edit() {
    let dir = Scratch::new("edited-mid");
    let mut s = library(&dir);
    write_sidecar(&dir.path("trip/a.png"), 5, Duration::ZERO);
    let choice = crate::sync::SyncChoice { read_metadata: true, ..Default::default() };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 2})).unwrap();
    for step in steps {
        commit.apply(&mut s, step);
    }
    let r = commit.finish(&mut s);
    assert_eq!(s.catalog.photo(a).unwrap().rating, 2, "{r:?}");
    assert_eq!((r.read, r.failed.len()), (0, 1), "and the report says so: {r:?}");
}

/// The boxes face detection made are edits too once the user changed them.
#[test]
fn a_detected_box_removed_while_its_folder_is_synchronized_stays_removed() {
    let dir = Scratch::new("box-mid");
    let (mut s, id, folder) = detector_region_library(&dir);
    let xmp = dir.path("portraits/a.xmp");
    std::fs::write(&xmp, std::fs::read_to_string(&xmp).unwrap().replace("\"Ann\"", "\"Anna\"")).unwrap();
    std::fs::File::options().write(true).open(&xmp).unwrap().set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
    let choice = crate::sync::SyncChoice { read_metadata: true, ..Default::default() };
    let (steps, mut commit) = readied_of(&mut s, &folder, choice);
    assert_eq!(steps.len(), 1, "the sidecar");
    s.execute("photo.removeRegion", &json!({"id": id.0, "index": 1})).unwrap();
    for step in steps {
        commit.apply(&mut s, step);
    }
    let r = commit.finish(&mut s);
    assert_eq!((s.catalog.photo(id).unwrap().meta.regions.len(), r.failed.len()), (1, 1), "{r:?}");
}

/// The library can also be closed after the last step.
#[test]
fn a_synchronize_that_ends_in_another_library_says_so() {
    let dir = Scratch::new("switched-late");
    let mut s = library(&dir);
    let (_, commit) = readied(&mut s, &dir, Default::default());
    s.library_identity = std::sync::Arc::new(());
    assert!(commit.finish(&mut s).library_changed);
}

#[test]
fn finishing_sync_does_not_relabel_a_replacement_at_the_same_undo_depth() {
    let dir = Scratch::new("sync-replaced");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    write_png(&dir.path("trip/c.png"), 3);
    let (steps, mut commit) = readied(&mut s, &dir, Default::default());
    for step in steps {
        commit.apply(&mut s, step);
    }
    let depth = s.undo.len();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 4})).unwrap();
    assert_eq!(s.undo.len(), depth);
    let label = s.undo.last().unwrap().label.clone();
    commit.finish(&mut s);
    assert_eq!(s.undo.last().unwrap().label, label);
}

#[test]
fn an_undo_pressed_while_synchronizing_is_not_folded_into_it() {
    let dir = Scratch::new("undo-mid");
    let mut s = library(&dir);
    let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [a.0], "rating": 4})).unwrap();
    write_png(&dir.path("trip/c.png"), 3);
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let choice = crate::sync::SyncChoice { remove_missing: true, ..Default::default() };
    let (mut steps, mut commit) = readied(&mut s, &dir, choice);
    assert!(steps.len() >= 2, "an import step and a remove step");
    let first = steps.remove(0);
    commit.apply(&mut s, first);
    // the person presses Undo between two steps of the run
    s.execute("edit.undo", &json!({})).unwrap();
    for step in steps {
        commit.apply(&mut s, step);
    }
    commit.finish(&mut s);
    // undoing the run's last step never takes the rating with it
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(a).unwrap().rating, 4, "the earlier, unrelated step stays");
}

#[test]
fn sidecar_namings_for_many_photos_agree_with_one_at_a_time() {
    let dir = Scratch::new("namings");
    let mut s = library(&dir);
    // a raw beside its JPEG: the raw owns IMG_1.xmp, the JPEG's is IMG_1.JPG.xmp
    for name in ["IMG_1.CR3", "IMG_1.JPG", "IMG_2.JPG"] {
        let id = s.catalog.alloc_photo_id();
        let p = lightcraft_catalog::Photo::new(
            id,
            lightcraft_catalog::Source::File { path: dir.path(&format!("trip/{name}")) },
            name,
            "X",
            6,
            4,
            "2026-01-01",
        );
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let ids: Vec<lightcraft_catalog::PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    let one_by_one: Vec<_> = ids.iter().map(|id| s.sidecar_naming(*id)).collect();
    assert_eq!(s.sidecar_namings(&ids), one_by_one);
    assert!(one_by_one.contains(&crate::sidecar::SidecarNaming::Full), "the case that matters is there");
}

/// ✕ set after the listing, while the scan goes through the files: the probes a preceding scan
/// kept are not checked against the disk one by one (a round trip per file on a network share);
/// the files not reached come back as errors.
#[test]
fn a_cancelled_scan_does_not_check_the_cached_probes_against_the_disk() {
    let dir = Scratch::new("cancel-cached");
    let mut s = library(&dir);
    write_png(&dir.path("trip/new.png"), 9);
    let found = crate::import::scan(&mut s, &[dir.path("trip")]);
    assert!(found.iter().any(|c| c.name == "new.png" && c.error.is_none()), "{found:?}");
    assert!(!s.import_probes.is_empty(), "the scan kept the new file's probe");
    let (input, paths) = crate::import::ScanInput::new(&mut s, &[dir.path("trip")]);
    let progress = crate::import::ScanProgress::default();
    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let out = crate::import::scan_with(input, &paths, &progress);
    let new = out.candidates.iter().find(|c| c.name == "new.png").expect("new.png is a candidate");
    assert!(new.error.is_some(), "the cached probe was used after ✕: {new:?}");
}

#[test]
fn removing_missing_photos_takes_them_out_of_their_stacks() {
    let dir = Scratch::new("remove-stacked");
    let mut s = library(&dir);
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (a, b) = (id(&s, "a.png"), id(&s, "b.png"));
    let group = s.catalog.group_ops(a, &[b], true).unwrap();
    s.catalog.apply(group).unwrap();
    assert!(s.catalog.stack_of(b).is_some());
    std::fs::remove_file(dir.path("trip/day1/b.png")).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": dir.path("trip"), "removeMissing": true})).unwrap();
    assert_eq!(r["removed"].as_u64(), Some(1), "{r}");
    assert!(s.catalog.photo(b).unwrap().deleted);
    assert!(s.catalog.stack_of(b).is_none(), "like photo.delete, a removed photo leaves its stack: {:?}", s.catalog.stack_of(b));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.stack_of(b).is_some(), "one undo step puts b back in its stack");
}

/// The focus-point reader and a lens lookup store what they find while the folder is synchronized: not edits.
#[test]
fn what_the_app_fills_in_while_a_folder_is_synchronized_is_not_an_edit() {
    let dir = Scratch::new("filled-mid");
    let mut s = library(&dir);
    write_sidecar(&dir.path("trip/a.png"), 5, Duration::ZERO);
    let choice = crate::sync::SyncChoice { read_metadata: true, ..Default::default() };
    let (steps, mut commit) = readied(&mut s, &dir, choice);
    let p = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().clone();
    let mut meta = p.meta.clone();
    meta.focus = Some(lightcraft_meta::FocusPoint {
        rect: lightcraft_geom::Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 },
        mode: None,
        area: None,
        tracking: None,
    });
    meta.lens = "Synthetic 35mm".into();
    let mut develop = (*p.develop).clone();
    develop.optics.lens_profile = true;
    let ops = vec![
        lightcraft_catalog::Op::SetMeta { id: p.id, meta: Box::new(meta) },
        lightcraft_catalog::Op::SetEmbeddedLens { id: p.id, lens: Some(Box::default()) },
        lightcraft_catalog::Op::SetDevelop {
            id: p.id,
            settings: std::sync::Arc::new(develop),
            label: "Lens Corrections".into(),
            edited: p.edited.clone(),
        },
    ];
    s.execute_fn("test.bookkeeping", |s| s.apply_system(lightcraft_catalog::Op::Batch { ops }).map(|()| Value::Null)).unwrap();
    for step in steps {
        commit.apply(&mut s, step);
    }
    let r = commit.finish(&mut s);
    assert_eq!((r.read, r.failed.len()), (1, 0), "{r:?}");
    assert_eq!(s.catalog.photo(p.id).unwrap().rating, 5);
}

/// A synchronize that can't use the reviewed scan leaves it for the one that can, also when it is refused.
#[test]
fn a_synchronize_that_scans_for_itself_leaves_the_reviewed_scan() {
    let dir = Scratch::new("reviewed-kept");
    let mut s = library(&dir);
    write_png(&dir.path("trip/c.png"), 3);
    let path = dir.path("trip");
    s.execute("folder.scanChanges", &json!({"path": path, "mode": "fast"})).unwrap();
    write_png(&dir.path("trip/d.png"), 4);
    // without `mode` it is a Full one, which scans for itself
    s.execute("folder.synchronize", &json!({"path": path, "importNew": false})).unwrap();
    // nor is it lost to one that asks of a Fast scan what it can't do
    assert!(s.execute("folder.synchronize", &json!({"path": path, "scanned": true, "readMetadata": true})).is_err());
    let r = s.execute("folder.synchronize", &json!({"path": path, "scanned": true})).unwrap();
    assert_eq!(r["imported"], 1, "what the Fast scan showed: {r}");
}

/// A synchronize that scans a second time knows its photos as they were when the first scan began. One that joined the
/// folder since may have been edited after it came, so its sidecar is not read.
#[test]
fn a_photo_that_joins_the_folder_while_it_is_synchronized_keeps_its_edits() {
    let dir = Scratch::new("joined-mid");
    let mut s = library(&dir);
    let folder = dir.path("trip");
    let asked = crate::sync::scan(&mut s, &folder, false).unwrap().photos();
    write_png(&dir.path("trip/c.png"), 3);
    s.execute("library.import", &json!({"paths": [dir.path("trip/c.png")]})).unwrap();
    let c = s.catalog.photos().find(|p| p.file_name == "c.png").unwrap().id;
    s.execute("photo.rate", &json!({"ids": [c.0], "rating": 2})).unwrap();
    write_sidecar(&dir.path("trip/c.png"), 5, Duration::ZERO);
    let changes = crate::sync::scan(&mut s, &folder, false).unwrap().asked_with(asked);
    let choice = crate::sync::SyncChoice { read_metadata: true, ..Default::default() };
    let r = crate::sync::synchronize(&mut s, changes, choice).unwrap();
    assert_eq!(s.catalog.photo(c).unwrap().rating, 2, "{r:?}");
    assert_eq!((r.read, r.failed.len()), (0, 1), "and the report says so: {r:?}");
}
