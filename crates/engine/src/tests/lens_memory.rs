//! Remembering a hand-chosen lens profile for a lens a file names only by specification (a Nikon DSLR's): the next
//! photo of the same camera and specification gets the profile, another camera or specification does not.

use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_geom::Orientation;

use crate::Session;
use crate::lens_memory::{self, LensKey};
use crate::lens_profiles::{lookup_with, stamp};

const DB: &str = r#"<lensdatabase>
  <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
  <camera><maker>Testcam</maker><model>TC-9</model><mount>U</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam 24-70mm f/2.8E VR</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="24" k1="-0.03" /><distortion model="poly3" focal="70" k1="0.02" /></calibration></lens>
  <lens><maker>Testcam</maker><model>Testcam 24-70mm f/2.8G</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="24" k1="-0.05" /><distortion model="poly3" focal="70" k1="0.04" /></calibration></lens>
  <lens><maker>Testcam</maker><model>Testcam 70-200mm f/2.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="70" k1="0.01" /><distortion model="poly3" focal="200" k1="0.02" /></calibration></lens>
  <lens><maker>Othercam</maker><model>Othercam Zoom</model><model>24-70mm f/2.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="24" k1="0.07" /><distortion model="poly3" focal="70" k1="0.06" /></calibration></lens>
  <lens><maker>Testcam</maker><model>Testcam Alpha</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="100" k1="0.01" /><distortion model="poly3" focal="300" k1="0.02" /></calibration></lens>
</lensdatabase>"#;

const VR: &str = "Testcam 24-70mm f/2.8E VR";
const G: &str = "Testcam 24-70mm f/2.8G";
const SPEC_24_70: &str = "24.0-70.0 mm f/2.8";

fn db() -> lightcraft_lensdb::LensDb {
    lightcraft_lensdb::LensDb::parse(DB).unwrap()
}

/// What a Nikon DSLR's file says: the camera, a specification and no lens name.
fn meta(spec: [f64; 4]) -> lightcraft_meta::Metadata {
    lightcraft_meta::Metadata {
        make: Some("Testcam".into()),
        model: Some("TC-1".into()),
        lens_spec: Some(spec),
        focal_length: Some(35.0),
        f_number: Some(4.0),
        ..Default::default()
    }
}

fn find(m: &lightcraft_meta::Metadata, memory: &lens_memory::Memory) -> Option<lightcraft_develop::EmbeddedLens> {
    lookup_with(&db(), m, 600.0, 400.0, Orientation::Normal, |k| memory.get(k).map(str::to_string))
}

fn key(spec: &str) -> LensKey {
    LensKey::spec("Testcam TC-1", spec).unwrap()
}

/// With nothing remembered, a specification gives only the profile some lens is named by it (an alias; several
/// lenses share the specification, so that is a guess); with a choice for the camera and that specification the
/// choice comes first, and it is the database's profile, not a chosen one. A lens the file names never asks the
/// memory, and a choice for another specification or camera changes nothing.
#[test]
fn a_remembered_choice_gives_the_next_photo_of_that_camera_and_specification_its_profile() {
    let spec = [24.0, 70.0, 2.8, 2.8];
    let mut memory = lens_memory::Memory::default();
    let guess = find(&meta(spec), &memory).expect("the profile named by the specification");

    memory.insert(key(SPEC_24_70), VR).unwrap();
    let got = find(&meta(spec), &memory).expect("the remembered profile");
    assert_eq!(got.source, lightcraft_develop::LensSource::Database);
    assert!(got.warp.is_some());
    assert_ne!(got, guess, "the choice comes before the guess");

    // each specification keeps its own choice, and another choice for the same one replaces it
    memory.insert(key("70.0-200.0 mm f/2.8"), "Testcam 70-200mm f/2.8").unwrap();
    let tele = find(&meta([70.0, 200.0, 2.8, 2.8]), &memory).expect("the other lens");
    assert_ne!(tele, got, "two lenses of one camera stay apart");
    memory.insert(key(SPEC_24_70), G).unwrap();
    let other = find(&meta(spec), &memory);
    assert!(other.is_some() && other != Some(got) && other != Some(guess), "the later choice replaces the first");

    // another specification or camera is not affected, a profile the database lacks falls back to the guess
    assert!(find(&meta([24.0, 105.0, 4.0, 4.0]), &memory).is_none());
    let mut elsewhere = meta(spec);
    elsewhere.model = Some("TC-2".into());
    assert_eq!(find(&elsewhere, &memory), Some(guess), "the choice was for another camera");
    memory.insert(key(SPEC_24_70), "Testcam 1-2mm f/9").unwrap();
    assert_eq!(find(&meta(spec), &memory), Some(guess), "a profile the database doesn't have");

    // a file that names its lens is the database's business, never the memory's
    let mut named = meta(spec);
    named.lens_model = Some("Testcam 70-200mm f/2.8".into());
    let asked = std::cell::Cell::new(false);
    let _ = lookup_with(&db(), &named, 600.0, 400.0, Orientation::Normal, |_| {
        asked.set(true);
        None
    });
    assert!(!asked.get());
}

fn raw(id: u64) -> Photo {
    let mut p =
        Photo::new(PhotoId(id), Source::File { path: format!("/photos/{id}.nef") }, &format!("{id}.nef"), "NEF", 600, 400, "2026-12-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.make = "Testcam".into();
    p.meta.camera = "Testcam TC-1".into();
    p.meta.lens = SPEC_24_70.into();
    p.meta.focal_mm = Some(35.0);
    p
}

/// A session whose files read as `lens` (the lens field the import gives them); `by_spec` when the file names no lens
/// model and the field is made from its specification.
fn session(lens: &'static str, by_spec: bool) -> Session {
    let mut s = Session::new();
    for id in [1, 2] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id)) }).unwrap();
    }
    s.media.file_probe = Some(Arc::new(move |_: &str| {
        let mut meta = lightcraft_catalog::Meta { focal_mm: Some(35.0), ..Default::default() };
        meta.camera = "Testcam TC-1".into();
        meta.lens = lens.into();
        Ok(crate::media::ProbeInfo {
            width: 600,
            height: 400,
            orientation: Some(Orientation::Normal),
            meta,
            lens_by_spec: by_spec,
            ..Default::default()
        })
    }));
    s.media.file_bytes = Some(Arc::new(|_: &str| Err("not read in tests".to_string())));
    s
}

/// Choosing a profile for a photo that names no lens remembers it; for a photo that names its lens it doesn't;
/// forgetting takes it back, and says how many there were.
#[test]
fn choosing_remembers_only_for_a_lens_the_file_names_by_specification_and_forgetting_takes_it_back() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    lens_memory::forget_all().unwrap();
    let db = db();
    let mut s = session(SPEC_24_70, true);
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, VR, &[PhotoId(1)]).unwrap();
    assert_eq!(r["remembered"], 1, "{r}");
    assert_eq!(lens_memory::get(&key(SPEC_24_70)).as_deref(), Some(VR));
    let again = crate::cmd::lens_choice::choose_from(&mut s, &db, VR, &[PhotoId(2)]).unwrap();
    assert_eq!(again["remembered"], 0, "the same choice again changes nothing: {again}");

    lens_memory::forget_all().unwrap();
    let mut named = session("Testcam 24-70mm f/2.8E VR", false);
    let r = crate::cmd::lens_choice::choose_from(&mut named, &db, VR, &[PhotoId(1)]).unwrap();
    assert_eq!(r["remembered"], 0, "{r}");
    assert!(lens_memory::get(&key(SPEC_24_70)).is_none());
    // a lens model that only looks like a specification is still a name the file gave
    let mut spec_text = session(SPEC_24_70, false);
    let r = crate::cmd::lens_choice::choose_from(&mut spec_text, &db, VR, &[PhotoId(1)]).unwrap();
    assert_eq!(r["remembered"], 0, "{r}");
    assert!(lens_memory::get(&key(SPEC_24_70)).is_none());

    crate::cmd::lens_choice::choose_from(&mut s, &db, VR, &[PhotoId(1)]).unwrap();
    let forgot = s.execute("lens.forgetChoices", &serde_json::json!({})).unwrap();
    assert_eq!(forgot["forgotten"], 1, "{forgot}");
    assert!(lens_memory::get(&key(SPEC_24_70)).is_none());
}

/// Photos read before a choice found nothing and are stamped so; the choice changes the stamp and makes the database
/// know their lens, so the next lookup reads them again. Without any choice the stamp is what it was.
#[test]
fn a_choice_makes_photos_that_found_nothing_be_read_again() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    lens_memory::forget_all().unwrap();
    let db = db();
    let before = stamp(&db);
    // a body whose mount has no lens of its own, so only a choice tells the database which lens it is
    let spec = "100.0-300.0 mm f/5.6";
    let coverage = || crate::cmd::lens_refresh::coverage(&db, "Testcam TC-9", "", spec);
    assert!(coverage() == crate::cmd::lens_refresh::Coverage::Unknown);
    lens_memory::remember(LensKey::spec("Testcam TC-9", spec).unwrap(), "Testcam Alpha").unwrap();
    assert_ne!(stamp(&db), before, "photos stamped before are read again");
    assert!(coverage() == crate::cmd::lens_refresh::Coverage::Known, "and are listed");
    lens_memory::forget_all().unwrap();
    assert_eq!(stamp(&db), before, "nothing remembered, the stamps are as they were");
}

/// A choice added makes photos that took a profile from the database be read again (it may be another one now);
/// forgetting only lets photos that found nothing be read again: those that have a profile keep it.
#[test]
fn forgetting_choices_leaves_photos_that_have_a_profile_alone() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    lens_memory::forget_all().unwrap();
    let (added, generation) = (crate::lens_profiles::choices_added(), crate::lens_profiles::generation());
    lens_memory::remember(key(SPEC_24_70), VR).unwrap();
    assert_ne!(crate::lens_profiles::choices_added(), added, "a new choice may change a profile the database gave");
    assert!(crate::lens_profiles::replaced_by_choices(added));
    let (added, generation_before) = (crate::lens_profiles::choices_added(), crate::lens_profiles::generation());
    assert_ne!(generation_before, generation);
    assert_eq!(lens_memory::forget_all().unwrap(), 1);
    assert_eq!(crate::lens_profiles::choices_added(), added, "forgetting replaces no profile");
    assert!(!crate::lens_profiles::replaced_by_choices(0), "and a choice that was forgotten has nothing left to replace them with");
    assert_ne!(crate::lens_profiles::generation(), generation_before, "but photos with none are looked up again");
}

/// What is saved is read back: a choice that would make the file larger than the largest file read is refused, and
/// the choices kept so far stay.
#[test]
fn the_remembered_choices_stay_within_what_is_read_back() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    lens_memory::forget_all().unwrap();
    let long = "x".repeat(200_000);
    let mut kept = 0;
    for i in 0..100 {
        let key = LensKey::Spec { camera: format!("cam {i}"), lens: SPEC_24_70.into() };
        match lens_memory::remember(key, &long) {
            Ok(changed) => assert!(changed),
            Err(_) => break,
        }
        kept += 1;
    }
    assert!(kept > 0 && kept < 100, "the byte budget ends it: {kept}");
    assert_eq!(lens_memory::forget_all().unwrap(), kept, "everything accepted is still there");
}

/// When no more choices fit, choosing still gives the photo its profile, and the reply says that it wasn't remembered
/// instead of reading like a choice that was remembered already. A choice kept before can still be changed.
#[test]
fn a_choice_that_no_longer_fits_is_applied_and_said_not_to_be_remembered() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    lens_memory::forget_all().unwrap();
    let mut full = 0;
    while lens_memory::remember(LensKey::Spec { camera: format!("cam {full}"), lens: SPEC_24_70.into() }, VR).is_ok() {
        full += 1;
        assert!(full < 100_000, "the choices are bounded");
    }
    let db = db();
    let mut s = session(SPEC_24_70, true);
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, VR, &[PhotoId(1)]).unwrap();
    assert_eq!((&r["chosen"], &r["remembered"]), (&serde_json::json!([1]), &serde_json::json!(0)), "{r}");
    assert!(r["notRemembered"].is_string(), "{r}");
    assert!(lens_memory::get(&key(SPEC_24_70)).is_none());
    let kept = LensKey::Spec { camera: "cam 0".into(), lens: SPEC_24_70.into() };
    assert!(lens_memory::remember(kept.clone(), G).unwrap());
    assert_eq!(lens_memory::get(&kept).as_deref(), Some(G));
    assert_eq!(lens_memory::forget_all().unwrap(), full);
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lightcraft-lens-memory-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn on_disk(dir: &std::path::Path) -> lens_memory::Memory {
    lens_memory::Memory::load(dir)
}

/// The desktop app and headless tools share the file: a change is made to what the file holds now, so a choice another
/// process remembered stays, and one it forgot doesn't come back.
#[test]
fn a_choice_is_applied_to_the_choices_on_disk_not_to_what_this_process_read_at_its_start() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("shared");
    lens_memory::use_dir(Some(dir.clone()));
    let (a, b, c) =
        (key(SPEC_24_70), LensKey::spec("Testcam TC-9", "70.0-200.0 mm f/2.8").unwrap(), LensKey::spec("Testcam TC-2", "50.0 mm f/1.8").unwrap());
    assert!(lens_memory::remember(a.clone(), VR).unwrap());
    // another process, started with the same file, remembers another lens
    let mut other = on_disk(&dir);
    other.insert(b.clone(), "Testcam Alpha").unwrap();
    other.save(&dir).unwrap();
    assert!(lens_memory::remember(c.clone(), G).unwrap());
    let kept = on_disk(&dir);
    assert_eq!([&a, &b, &c].map(|k| kept.get(k).is_some()), [true; 3], "no choice is lost: {kept:?}");
    assert_eq!(lens_memory::len(), 3, "this process knows what the other remembered too");
    // another process forgets everything; this one, which still holds the old choices, remembers one more
    lens_memory::Memory::default().save(&dir).unwrap();
    assert!(lens_memory::remember(a.clone(), G).unwrap());
    let kept = on_disk(&dir);
    assert_eq!((kept.len(), kept.get(&a)), (1, Some(G)), "a forgotten choice doesn't come back: {kept:?}");
    assert_eq!(lens_memory::len(), 1);
    assert_eq!(lens_memory::forget_all().unwrap(), 1);
    assert!(on_disk(&dir).is_empty());
    lens_memory::use_dir(None);
    let _ = std::fs::remove_dir_all(dir);
}

/// A folder that can't be written is an error the person can retry, and nothing changes, in memory or in the file:
/// the choices are still there, and Forget doesn't say it forgot them.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_keeps_the_choices_and_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("readonly");
    lens_memory::use_dir(Some(dir.clone()));
    assert!(lens_memory::remember(key(SPEC_24_70), VR).unwrap());
    let writable = std::fs::metadata(&dir).unwrap().permissions();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    // (a process that may write anywhere, such as root, can't make the folder unwritable)
    let probe = std::fs::File::create(dir.join("probe"));
    if probe.is_ok() {
        std::fs::set_permissions(&dir, writable).unwrap();
        lens_memory::forget_all().unwrap();
        lens_memory::use_dir(None);
        let _ = std::fs::remove_dir_all(dir);
        return;
    }
    let forgot = lens_memory::forget_all();
    let remembered = lens_memory::remember(key("70.0-200.0 mm f/2.8"), G);
    std::fs::set_permissions(&dir, writable).unwrap();
    assert!(forgot.is_err() && remembered.is_err(), "{forgot:?} {remembered:?}");
    assert_eq!(lens_memory::get(&key(SPEC_24_70)).as_deref(), Some(VR), "the choice is still remembered");
    assert!(lens_memory::get(&key("70.0-200.0 mm f/2.8")).is_none(), "and the one that couldn't be saved isn't");
    assert_eq!(on_disk(&dir).len(), 1);
    // the command says so too
    let mut s = session(SPEC_24_70, true);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let reply = s.execute("lens.forgetChoices", &serde_json::json!({}));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(reply.is_err(), "{reply:?}");
    assert_eq!(lens_memory::forget_all().unwrap(), 1, "forgetting works again once the folder can be written");
    lens_memory::use_dir(None);
    let _ = std::fs::remove_dir_all(dir);
}

/// A file that can't be read now (damaged, or not readable) is not "no choices": a change would replace what it holds
/// with only the new choice, and Forget would say it forgot nothing while they come back with the file.
#[test]
fn a_file_that_cannot_be_read_is_left_as_it_is_and_the_change_says_so() {
    let _lock = lens_memory::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("unreadable");
    lens_memory::use_dir(Some(dir.clone()));
    assert!(lens_memory::remember(key(SPEC_24_70), VR).unwrap());
    let good = std::fs::read(dir.join(lens_memory::FILE)).unwrap();
    // damaged after this process started
    std::fs::write(dir.join(lens_memory::FILE), b"{not json").unwrap();
    assert!(lens_memory::remember(key("70.0-200.0 mm f/2.8"), G).is_err());
    assert!(lens_memory::forget_all().is_err());
    assert_eq!(std::fs::read(dir.join(lens_memory::FILE)).unwrap(), b"{not json", "the file is not replaced");
    assert_eq!(lens_memory::get(&key(SPEC_24_70)).as_deref(), Some(VR), "this process still has its choices");
    assert!(lens_memory::get(&key("70.0-200.0 mm f/2.8")).is_none());
    // a file that is not a file at all
    std::fs::remove_file(dir.join(lens_memory::FILE)).unwrap();
    std::fs::create_dir(dir.join(lens_memory::FILE)).unwrap();
    assert!(lens_memory::forget_all().is_err());
    std::fs::remove_dir(dir.join(lens_memory::FILE)).unwrap();
    // readable again
    std::fs::write(dir.join(lens_memory::FILE), good).unwrap();
    assert_eq!(lens_memory::forget_all().unwrap(), 1);
    assert!(on_disk(&dir).is_empty());
    // and a missing file is nothing, not an error
    std::fs::remove_file(dir.join(lens_memory::FILE)).unwrap();
    assert!(lens_memory::remember(key(SPEC_24_70), G).unwrap());
    assert_eq!(lens_memory::forget_all().unwrap(), 1);
    lens_memory::use_dir(None);
    let _ = std::fs::remove_dir_all(dir);
}
