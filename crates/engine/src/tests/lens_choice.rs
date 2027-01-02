//! Choosing a photo's lens profile by hand (issue #1049): the choice lists the camera mount's lenses, gives the photo
//! that profile as a chosen correction, and keeps it through Reload from Disk, a database lookup and a render.

use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_develop::{EmbeddedLens, EmbeddedWarp, LensSource};
use lightcraft_geom::Orientation;

use crate::Session;
use crate::lens_profiles::{ChosenFor, LensOrder, choices, chosen};

const DB: &str = r#"<lensdatabase>
  <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
  <lens><maker>Testcam</maker><model>Testcam 18-55mm f/3.5-5.6</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="18" k1="-0.02" /><distortion model="poly3" focal="55" k1="0.01" /></calibration></lens>
  <lens><maker>Othercam</maker><model>Othercam 35mm f/2</model><mount>O</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="35" k1="-0.01" /></calibration></lens>
  <camera><maker>Othercam</maker><model>OC-1</model><mount>O</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8</model><mount>O</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="0.03" /></calibration></lens></lensdatabase>"#;

/// A 600 × 400 photo from `camera` at `focal` mm (`focal_35mm` its 35 mm equivalent), as [`chosen`] reads it.
fn shot<'a>(camera: (&'a str, &'a str), focal: Option<f64>, focal_35mm: Option<f64>) -> ChosenFor<'a> {
    ChosenFor { camera, focal, focal_35mm, lens: "", aperture: None, size: (600.0, 400.0), orientation: Orientation::Normal }
}

fn db() -> lightcraft_lensdb::LensDb {
    lightcraft_lensdb::LensDb::parse(DB).unwrap()
}

fn raw(id: u64, lens: &str) -> Photo {
    let mut p =
        Photo::new(PhotoId(id), Source::File { path: format!("/photos/{id}.cr3") }, &format!("{id}.cr3"), "CR3", 600, 400, "2026-10-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.make = "Testcam".into();
    p.meta.camera = "Testcam TC-1".into();
    p.meta.lens = lens.into();
    p.meta.focal_mm = Some(18.0);
    p
}

/// Photo `id`, a virtual copy of `original`: it shares its file.
fn copy_of(id: u64, original: &Photo) -> Photo {
    Photo { id: PhotoId(id), copy_of: Some(original.id), ..original.clone() }
}

/// What the photo's file says when it is read: no lens correction of its own, its size and focal length.
fn file(focal: Option<f32>) -> crate::media::ProbeInfo {
    let mut meta = lightcraft_catalog::Meta { focal_mm: focal, ..Default::default() };
    meta.camera = "Testcam TC-1".into();
    crate::media::ProbeInfo { width: 600, height: 400, orientation: Some(Orientation::Normal), meta, ..Default::default() }
}

#[test]
fn the_choice_is_the_camera_mounts_lenses_by_name() {
    let db = db();
    assert_eq!(choices(&db, "Testcam", "Testcam TC-1", LensOrder::Name), ["Testcam 18-55mm f/3.5-5.6", "Testcam 50mm f/1.8"], "the mount's, sorted");
    assert_eq!(choices(&db, "Nobody", "X-1", LensOrder::Name).len(), 3, "a camera the database doesn't know: every lens, each name once");
}

/// A database of Nikon F lenses (and one Sigma between them by name): `models` are `(maker, model)`.
fn nikon_db(models: &[(&str, &str)]) -> lightcraft_lensdb::LensDb {
    let lenses: String = models
        .iter()
        .map(|(maker, model)| {
            format!(
                "<lens><maker>{maker}</maker><model>{model}</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor>\
                 <calibration><distortion model=\"poly3\" focal=\"50\" k1=\"-0.01\" /></calibration></lens>"
            )
        })
        .collect();
    let camera = "<camera><maker>Nikon</maker><model>D850</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor></camera>";
    lightcraft_lensdb::LensDb::parse(&format!("<lensdatabase>{camera}{lenses}</lensdatabase>")).unwrap()
}

#[test]
fn a_name_listed_under_two_makers_appears_once_in_either_order() {
    // (a model that starts with its maker is shown as written, so "Nik" and "Nikon" show the same name)
    let db = nikon_db(&[
        ("Nikon", "Nikon Shared 50mm f/1.8"),
        ("Sigma", "Sigma 24mm f/1.4"),
        ("Nik", "Nikon Shared 50mm f/1.8"),
        ("Nikon", "Nikon 85mm f/1.8"),
    ]);
    for order in [LensOrder::Name, LensOrder::MakerFocal] {
        let list = choices(&db, "Nikon", "D850", order);
        assert_eq!(list.iter().filter(|n| *n == "Nikon Shared 50mm f/1.8").count(), 1, "{order:?}: {list:?}");
        assert_eq!(list.len(), 3, "{order:?}: {list:?}");
    }
}

/// The same display name under two makers, one maker's name being the other's prefix, with a third lens between them
/// in the maker order: the copies are not neighbours after sorting, so only a set-based dedup removes the second.
#[test]
fn a_name_under_two_makers_with_another_lens_between_appears_once() {
    let db = nikon_db(&[
        ("Carl Zeiss", "Carl Zeiss Jena Flektogon 35mm f/2.4"),
        ("Carl Zeiss", "Carl Zeiss Planar 50mm f/1.4"),
        ("Carl Zeiss Jena", "Carl Zeiss Jena Flektogon 35mm f/2.4"),
    ]);
    for order in [LensOrder::Name, LensOrder::MakerFocal] {
        let list = choices(&db, "Nikon", "D850", order);
        assert_eq!(list.len(), 2, "{order:?}: {list:?}");
        assert!(list.iter().any(|n| n.contains("Flektogon")) && list.iter().any(|n| n.contains("Planar")), "{list:?}");
    }
}

#[test]
fn lenses_ordered_by_maker_and_focal_length_keep_a_makers_families_together() {
    let db = nikon_db(&[
        ("Nikon", "Nikon AF-S Nikkor 24-70mm f/2.8E ED VR"),
        ("Nikon", "Nikon AF-S Zoom-Nikkor 24-70mm f/2.8G ED"),
        ("Nikon", "Nikon AF-S Nikkor 14-24mm f/2.8G ED"),
        ("Nikon", "Nikon AF-S Nikkor 85mm f/1.8G"),
        ("Nikon", "Nikon AF-S Fisheye"),
        ("Sigma", "Sigma 24-70mm f/2.8 DG OS HSM | A"),
        ("Nikon", "Nikon AF-S Nikkor 70-200mm f/2.8E FL ED VR"),
    ]);
    let by_name = choices(&db, "Nikon", "D850", LensOrder::Name);
    let by_maker = choices(&db, "Nikon", "D850", LensOrder::MakerFocal);
    let at = |list: &[String], word: &str| list.iter().position(|n| n.contains(word)).unwrap();
    let apart = |list: &[String]| at(list, "24-70mm f/2.8G").abs_diff(at(list, "24-70mm f/2.8E"));
    assert!(apart(&by_name) > 1, "by name, the \"Zoom-\" puts other lenses between them: {by_name:?}");
    assert_eq!(apart(&by_maker), 1, "{by_maker:?}");
    // a maker's lenses come together, by their shortest focal length, one naming no focal length last
    let sigma = at(&by_maker, "Sigma");
    assert!(sigma == 0 || sigma == by_maker.len() - 1, "a maker's lenses are not split by another's: {by_maker:?}");
    for (shorter, longer) in [("14-24mm", "24-70mm f/2.8E"), ("24-70mm f/2.8E", "70-200mm"), ("70-200mm", "85mm"), ("85mm", "Fisheye")] {
        assert!(at(&by_maker, shorter) < at(&by_maker, longer), "{shorter} before {longer}: {by_maker:?}");
    }
    let (mut a, mut b) = (by_name, by_maker);
    a.sort();
    b.sort();
    assert_eq!(a, b, "the same lenses, whichever order");
}

/// lensfun names some lenses without "mm" ("LUMIX G VARIO 35-100/F2.8") and lists the focal length in another name of
/// the same lens: the ordering reads it there, so such a lens doesn't sort after a longer one of its maker.
#[test]
fn a_lens_whose_shown_name_omits_mm_is_ordered_by_the_focal_length_of_another_name() {
    let lens = |models: &[&str]| {
        let names: String = models.iter().map(|m| format!("<model>{m}</model>")).collect();
        format!(
            "<lens><maker>Panasonic</maker>{names}<mount>Nikon F AF</mount><cropfactor>1</cropfactor>\
             <calibration><distortion model=\"poly3\" focal=\"50\" k1=\"-0.01\" /></calibration></lens>"
        )
    };
    let camera = "<camera><maker>Nikon</maker><model>D850</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor></camera>";
    let lenses = [
        lens(&["Panasonic 100-300mm f/4-5.6"]),
        lens(&["LUMIX G VARIO 35-100/F2.8", "Panasonic Lumix G Vario 35-100mm f/2.8"]),
        lens(&["Panasonic 12-35mm f/2.8"]),
        lens(&["LEICA DG 8-18/F2.8-4.0", "Panasonic Leica DG Vario-Elmarit 8-18mm f/2.8-4"]),
        lens(&["Touit 2.8/12"]),
        lens(&["Panasonic Unknown Adapter f/2.8"]),
    ]
    .concat();
    let db = lightcraft_lensdb::LensDb::parse(&format!("<lensdatabase>{camera}{lenses}</lensdatabase>")).unwrap();
    let list = choices(&db, "Nikon", "D850", LensOrder::MakerFocal);
    let at = |word: &str| list.iter().position(|n| n.contains(word)).unwrap_or_else(|| panic!("{word}: {list:?}"));
    for (shorter, longer) in
        [("8-18", "12-35"), ("8-18", "Touit"), ("Touit", "35-100"), ("12-35", "35-100"), ("35-100", "100-300"), ("100-300", "Unknown Adapter")]
    {
        assert!(at(shorter) < at(longer), "{shorter} before {longer}: {list:?}");
    }
}

#[test]
fn a_chosen_profile_is_read_for_the_photos_focal_length() {
    let db = db();
    let cam = ("Testcam", "Testcam TC-1");
    let zoom = "Testcam 18-55mm f/3.5-5.6";
    let at = |f: f64| chosen(&db, zoom, &shot(cam, Some(f), None)).unwrap();
    assert_eq!(at(18.0).source, LensSource::Chosen);
    assert!(at(18.0).warp.is_some());
    assert_ne!(at(18.0), at(55.0), "the zoom's correction follows the focal length");
    // a prime gives its own focal length to a photo that records none; a zoom can't
    assert!(chosen(&db, "Testcam 50mm f/1.8", &shot(cam, None, None)).is_ok());
    assert!(chosen(&db, zoom, &shot(cam, None, None)).unwrap_err().contains("no focal length"));
    assert!(chosen(&db, "Testcam 85mm", &shot(cam, Some(85.0), None)).unwrap_err().contains("no lens profile named"));
}

/// lensfun says which other mounts' lenses fit a body (`<mount><compat>`): an EF-S body is offered EF lenses and
/// adapted M42 ones too, and a name both mounts have picks the body's own mount's calibration first.
#[test]
fn the_choice_includes_the_lenses_of_mounts_that_fit() {
    let db = lightcraft_lensdb::LensDb::parse(
        r#"<lensdatabase>
  <mount><name>Canon EF-S</name><compat>Canon EF</compat><compat>M42</compat></mount>
  <camera><maker>Canon</maker><model>Canon EOS 7D</model><mount>Canon EF-S</mount><cropfactor>1.6</cropfactor></camera>
  <lens><maker>Canon</maker><model>Canon EF-S 18-55mm f/3.5-5.6</model><mount>Canon EF-S</mount><cropfactor>1.6</cropfactor>
    <calibration><distortion model="poly3" focal="18" k1="-0.02" /></calibration></lens>
  <lens><maker>Canon</maker><model>Canon EF 50mm f/1.8</model><mount>Canon EF</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="0.03" /></calibration></lens>
  <lens><maker>Canon</maker><model>Canon EF 50mm f/1.8</model><mount>Canon EF-S</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
  <lens><maker>Canon</maker><model>Canon EF 135mm f/2L USM</model><mount>Canon EF</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="135" k1="0.01" /></calibration></lens>
  <lens><maker>Zeiss</maker><model>Zeiss Tessar 50mm f/2.8</model><mount>M42</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
  <lens><maker>Sony</maker><model>Sony FE 50mm f/1.8</model><mount>Sony E</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    assert_eq!(
        choices(&db, "Canon", "Canon EOS 7D", LensOrder::Name),
        ["Canon EF 135mm f/2L USM", "Canon EF 50mm f/1.8", "Canon EF-S 18-55mm f/3.5-5.6", "Zeiss Tessar 50mm f/2.8"],
        "its own mount's lenses, EF and adapted M42 lenses; not another system's"
    );
    let cam = ("Canon", "Canon EOS 7D");
    for lens in ["Canon EF 135mm f/2L USM", "Zeiss Tessar 50mm f/2.8"] {
        assert_eq!(chosen(&db, lens, &shot(cam, None, None)).unwrap().source, LensSource::Chosen, "{lens}");
    }
    // the EF-S calibration of the name (listed after the EF one) is the one an EF-S body gets
    let own = lightcraft_lensdb::LensDb { lenses: db.lenses.iter().filter(|l| l.mounts == ["Canon EF-S"]).cloned().collect(), ..db.clone() };
    let pick = |db: &lightcraft_lensdb::LensDb| chosen(db, "Canon EF 50mm f/1.8", &shot(cam, Some(50.0), None)).unwrap();
    assert_eq!(pick(&db), pick(&own), "the body's own mount first");
}

/// The photo gets the chosen correction, its Lens field names it and the correction is switched on, for its virtual
/// copies too, as one undo step.
#[test]
fn choosing_gives_the_photo_and_its_copies_the_profile_in_one_undo_step() {
    let mut s = Session::new();
    let copy = copy_of(2, &raw(1, ""));
    for p in [raw(1, ""), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let name = "Testcam 18-55mm f/3.5-5.6";
    let lens = crate::cmd::lens_choice::lens_for(&s, PhotoId(1), &db(), name, &file(Some(18.0))).unwrap();
    let ops = crate::cmd::lens_choice::ops_with_lens(&s, PhotoId(1), name, lens);
    s.commit("Choose Lens Profile", Op::Batch { ops }).unwrap();
    for id in [1, 2] {
        let p = s.catalog.photo(PhotoId(id)).unwrap();
        assert_eq!(p.embedded_lens.as_ref().map(|l| l.source), Some(LensSource::Chosen), "photo {id}");
        assert_eq!(p.meta.lens, "Testcam 18-55mm f/3.5-5.6");
        assert!(p.develop.optics.lens_profile);
    }
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    let p = s.catalog.photo(PhotoId(1)).unwrap();
    assert!(p.embedded_lens.is_none() && p.meta.lens.is_empty() && !p.develop.optics.lens_profile, "undo takes it all back");
    // only raws
    let mut jpeg = raw(3, "");
    jpeg.kind = MediaKind::Image;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(jpeg) }).unwrap();
    assert!(crate::cmd::lens_choice::lens_for(&s, PhotoId(3), &db(), "Testcam 50mm f/1.8", &file(None)).is_err());
}

fn chosen_lens() -> EmbeddedLens {
    EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, -0.02, 0.0, 0.0, 0.0, 0.0]; 3], radius: 0.6, ..Default::default() }),
        source: LensSource::Chosen,
        ..Default::default()
    }
}

/// Reload from Disk and a database lookup read the file again; a chosen profile stays, whatever the file says.
#[test]
fn a_chosen_profile_is_kept_when_the_file_is_read_again() {
    let mut p = raw(1, "Testcam 18-55mm f/3.5-5.6");
    p.embedded_lens = Some(Box::new(chosen_lens()));
    let db_lens = EmbeddedLens { source: LensSource::Database, ..chosen_lens() };
    for from_file in [None, Some(db_lens)] {
        let info = crate::media::ProbeInfo { embedded_lens: from_file, ..file(Some(18.0)) };
        assert!(crate::cmd::convert::lens_ops(PhotoId(1), &p, &info).is_empty(), "Reload keeps it ({from_file:?})");
    }
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let again = crate::cmd::lens_refresh::missing(&s.catalog, &db(), None, true);
    assert!(again.is_empty(), "a lookup of every database profile again leaves it out");
}

/// A render uses the chosen profile, over the file's own correction too, and a change of it changes the render keys.
#[test]
fn a_render_uses_the_chosen_profile() {
    use crate::media::DecodedSource;
    let img = Arc::new(lightcraft_raster::Rgb32f::new(4, 4));
    let file_lens = EmbeddedLens { source: LensSource::File, ..chosen_lens() };
    let decoded =
        DecodedSource::new(img, Some(lightcraft_pipeline::SourceInfo { lens: Some(EmbeddedLens { warp: None, ..file_lens }), ..Default::default() }));
    let header = |l: Option<EmbeddedLens>| lightcraft_pipeline::SourceInfo { lens: l, ..Default::default() };
    assert_eq!(decoded.info_or(header(Some(chosen_lens()))).lens, Some(chosen_lens()), "chosen over the file's own");
    // and a chosen profile is in the render keys: choosing one (or another) is never shown from an old render
    let mut s = Session::new();
    let mut p = raw(1, "");
    p.develop = Arc::new(lightcraft_develop::DevelopSettings {
        optics: lightcraft_develop::Optics { lens_profile: true, ..Default::default() },
        ..(*p.develop).clone()
    });
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let id = PhotoId(1);
    let key = |s: &mut Session| s.render_job(id, 800, 600, false, true).unwrap().key;
    let none = key(&mut s);
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(chosen_lens())) }).unwrap();
    let one = key(&mut s);
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(EmbeddedLens { warp: None, ..chosen_lens() })) }).unwrap();
    let other = key(&mut s);
    assert!(none != one && one != other, "{none:?} {one:?} {other:?}");
}

/// The raw is decoded with the profile chosen for it, so its camera look is fitted with the correction the render
/// applies. A source decoded before the choice, or with another one, doesn't stand in once it changes, by Undo too.
#[test]
fn the_raw_is_decoded_with_the_chosen_profile() {
    use crate::media::{RawDecode, SourceRef};
    use std::sync::Mutex;
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw(1, "")) }).unwrap();
    let id = PhotoId(1);
    let seen: Arc<Mutex<Vec<Option<EmbeddedLens>>>> = Arc::default();
    let log = seen.clone();
    s.media.file_loader = Some(Arc::new(move |_: &str, _: usize, with: RawDecode<'_>| {
        log.lock().unwrap().push(with.lens.copied());
        Ok((lightcraft_raster::Rgb32f::new(4, 4), lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() }))
    }));
    // decode and keep the source, as a render does
    let decode = |s: &mut Session| {
        let done = s.render_job(id, 48, 48, false, true).unwrap().run();
        let loaded = done.loaded.clone().expect("decoded from the file");
        s.media.insert_source(id, done.level, loaded);
    };
    let cached = |s: &mut Session| matches!(s.render_job(id, 48, 48, false, true).unwrap().source, SourceRef::Loaded(_));
    decode(&mut s);
    assert!(cached(&mut s), "kept while nothing changed");
    // choosing a profile decodes the raw again, with it
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(chosen_lens())) }).unwrap();
    assert!(!cached(&mut s), "a decode made before the choice doesn't stand in");
    decode(&mut s);
    assert_eq!(seen.lock().unwrap().as_slice(), [None, Some(chosen_lens())]);
    assert!(cached(&mut s), "the decode made with it is kept");
    // another choice, or none again, decodes it again
    let other = EmbeddedLens { warp: None, ..chosen_lens() };
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(other)) }).unwrap();
    assert!(!cached(&mut s), "nor one made with another choice");
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: None }).unwrap();
    assert!(!cached(&mut s), "nor one made with a choice that was taken back");
    // a profile the database or the file gave the photo is the decode's own business, as before
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(EmbeddedLens { source: LensSource::Database, ..chosen_lens() })) }).unwrap();
    decode(&mut s);
    assert_eq!(seen.lock().unwrap().last(), Some(&None), "only a chosen profile is handed to the decode");
}

/// Two profiles of the same name for different mounts: the one for the photo's camera's mount is the one chosen, as
/// the list was made for it.
#[test]
fn a_name_picks_the_profile_for_the_cameras_mount() {
    let db = db();
    let at = |cam: (&str, &str)| chosen(&db, "Testcam 50mm f/1.8", &shot(cam, Some(50.0), None)).unwrap();
    let t = at(("Testcam", "Testcam TC-1"));
    let o = at(("Othercam", "Othercam OC-1"));
    assert_ne!(t, o, "each camera gets its own mount's calibration");
    // the T-mount one is the first in the database: a camera on the O mount must not get it
    let only_o = lightcraft_lensdb::LensDb::parse(&DB.replace(
        r#"<mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" />"#,
        r#"<mount>X</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" />"#,
    ))
    .unwrap();
    let o_alone = chosen(&only_o, "Testcam 50mm f/1.8", &shot(("Othercam", "Othercam OC-1"), Some(50.0), None)).unwrap();
    assert_eq!(o, o_alone, "the O-mount calibration");
}

/// A full-frame body shooting a crop records it in its 35 mm equivalent focal length: the profile is read for that
/// smaller frame.
#[test]
fn a_crop_shot_uses_its_35mm_equivalent() {
    let db = db();
    let cam = ("Testcam", "Testcam TC-1");
    let read = |f35: Option<f64>| chosen(&db, "Testcam 50mm f/1.8", &shot(cam, Some(50.0), f35)).unwrap();
    assert_eq!(read(None), read(Some(50.0)), "full frame either way");
    assert_ne!(read(None), read(Some(75.0)), "a 1.5x crop of the frame reads the profile for it");
}

/// A zoom that lensfun calibrated at one focal length only (a partial entry) is still a zoom: a photo that records no
/// focal length can't take it, as the docs say. A prime whose name gives an aperture range still can.
#[test]
fn a_zoom_calibrated_at_one_focal_length_needs_the_photos() {
    let lens = |model: &str| {
        format!(
            r#"<lens><maker>Testcam</maker><model>{model}</model><mount>T</mount><cropfactor>1</cropfactor>
              <calibration><distortion model="poly3" focal="18" k1="-0.02" /></calibration></lens>"#
        )
    };
    let camera = r#"<camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>"#;
    let xml = format!("<lensdatabase>{camera}{}{}</lensdatabase>", lens("Testcam 18-135mm f/3.5-5.6"), lens("Testcam 18mm f/2.8-22"));
    let db = lightcraft_lensdb::LensDb::parse(&xml).unwrap();
    let cam = ("Testcam", "Testcam TC-1");
    let zoom = chosen(&db, "Testcam 18-135mm f/3.5-5.6", &shot(cam, None, None));
    assert!(zoom.unwrap_err().contains("no focal length"), "a zoom by its name");
    assert!(chosen(&db, "Testcam 18-135mm f/3.5-5.6", &shot(cam, Some(18.0), None)).is_ok(), "read at the photo's focal length");
    assert!(chosen(&db, "Testcam 18mm f/2.8-22", &shot(cam, None, None)).is_ok(), "an aperture range doesn't make a zoom");
}

/// lensfun often lists a lens twice for one mount: a name picks the entry the automatic lookup would (one with a known
/// calibration crop, the one nearest the camera's), not whichever comes first.
#[test]
fn a_name_listed_twice_picks_the_entry_with_the_cameras_crop() {
    let lens = |crop: &str, k1: &str| {
        format!(
            r#"<lens><maker>Testcam</maker><model>Testcam 35mm f/2</model><mount>T</mount>{crop}
              <calibration><distortion model="poly3" focal="35" k1="{k1}" /></calibration></lens>"#
        )
    };
    let camera = r#"<camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1.5</cropfactor></camera>"#;
    let db = |lenses: &[String]| lightcraft_lensdb::LensDb::parse(&format!("<lensdatabase>{camera}{}</lensdatabase>", lenses.concat())).unwrap();
    let (unknown, full_frame, own) = (lens("", "0.05"), lens("<cropfactor>1</cropfactor>", "0.03"), lens("<cropfactor>1.5</cropfactor>", "-0.01"));
    let read = |db: &lightcraft_lensdb::LensDb| chosen(db, "Testcam 35mm f/2", &shot(("Testcam", "Testcam TC-1"), Some(35.0), None)).unwrap();
    let wanted = read(&db(std::slice::from_ref(&own)));
    assert_eq!(read(&db(&[unknown.clone(), own.clone()])), wanted, "a known crop over an unknown one listed first");
    assert_eq!(read(&db(&[unknown, full_frame, own])), wanted, "the crop nearest the camera's");
}

/// The command takes the 35 mm equivalent from the file read it already makes (the probe), not from a second read of
/// the whole raw: a crop shot on a full-frame body gets the profile read for that crop.
#[test]
fn choosing_reads_the_35mm_equivalent_from_the_files_header() {
    let db = db();
    let lens_after = |f35: Option<f64>| {
        let mut s = session_with_files(Some(50.0));
        s.media.file_probe = Some(Arc::new(move |_: &str| Ok(crate::media::ProbeInfo { focal_length_35mm: f35, ..file(Some(50.0)) })));
        crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 50mm f/1.8", &[PhotoId(2)]).unwrap();
        s.catalog.photo(PhotoId(2)).unwrap().embedded_lens.as_deref().copied().expect("chosen")
    };
    assert_eq!(lens_after(None), lens_after(Some(50.0)), "full frame either way");
    assert_ne!(lens_after(None), lens_after(Some(75.0)), "a 1.5x crop of the frame");
}

/// A call that names its photo works with nothing selected and no active photo (an agent, a script); a photo the
/// library doesn't have is refused as such, never as "nothing selected".
#[test]
fn a_named_photo_needs_no_selection() {
    use crate::EngineError;
    use serde_json::json;
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw(1, "")) }).unwrap();
    assert!(s.selected().is_empty(), "nothing selected, no active photo");
    let profiles = s.execute("lens.profiles", &json!({"id": 1})).expect("the named photo's profiles");
    assert!(profiles["profiles"].is_array());
    // without a lens database (or a file to read) the choice can still fail here, but not for want of a selection
    let chose = s.execute("photo.chooseLensProfile", &json!({"ids": [1], "lens": "Testcam 50mm f/1.8"}));
    assert!(!matches!(chose, Err(EngineError::Disabled(..))), "{chose:?}");
    // without a database the error says where to get one
    if let Err(EngineError::BadParams { msg, .. }) = &chose
        && msg.contains("no lens database")
    {
        assert!(msg.contains("Settings → General → Lens profiles"), "{msg}");
    }
    for order in ["name", "maker"] {
        s.execute("lens.profiles", &json!({"id": 1, "order": order})).unwrap_or_else(|e| panic!("{order}: {e:?}"));
    }
    assert!(matches!(s.execute("lens.profiles", &json!({"id": 1, "order": "size"})), Err(EngineError::BadParams { .. })), "an order it doesn't know");
    for (cmd, params) in [("lens.profiles", json!({"id": 9})), ("photo.chooseLensProfile", json!({"ids": [1, 9], "lens": "Testcam 50mm f/1.8"}))] {
        match s.execute(cmd, &params) {
            Err(EngineError::BadParams { msg, .. }) => assert!(msg.contains("no such photo 9"), "{cmd}: {msg}"),
            other => panic!("{cmd}: {other:?}"),
        }
    }
    assert!(s.catalog.photo(PhotoId(1)).unwrap().embedded_lens.is_none(), "a refused call changes nothing");
}

/// A session whose files read as [`file`] says (`focal` mm, no 35 mm equivalent), holding photos 1 and 2 (raws at
/// /photos/1.cr3 and /photos/2.cr3) and photo 3, a virtual copy of photo 1, all selected.
fn session_with_files(focal: Option<f32>) -> Session {
    let mut s = Session::new();
    let copy = copy_of(3, &raw(1, ""));
    for p in [raw(1, ""), raw(2, ""), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.media.file_probe = Some(Arc::new(move |_: &str| Ok(file(focal))));
    s.media.file_bytes = Some(Arc::new(|_: &str| Err("not read in tests".to_string())));
    s.execute("library.select", &serde_json::json!({"ids": [1, 2, 3]})).unwrap();
    s
}

fn is_chosen(s: &Session, id: u64) -> bool {
    s.catalog.photo(PhotoId(id)).unwrap().embedded_lens.as_ref().is_some_and(|l| l.source == LensSource::Chosen)
}

/// The command reads each target's file, gives the photo and its copies the profile in one undo step and changes
/// nothing else, whatever else is selected; a photo the profile can't be read for is reported, not changed.
#[test]
fn choosing_reads_the_file_and_changes_only_the_photos_named() {
    let db = db();
    let mut s = session_with_files(Some(18.0));
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(1)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([1, 3]), "{r}");
    assert!(is_chosen(&s, 1) && is_chosen(&s, 3) && !is_chosen(&s, 2), "photo 2 is selected but not named");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert!(!is_chosen(&s, 1) && !is_chosen(&s, 3), "one undo step");
    // a zoom needs the focal length neither the file nor the library records
    let mut s = session_with_files(None);
    let mut meta = s.catalog.photo(PhotoId(2)).unwrap().meta.clone();
    meta.focal_mm = None;
    s.catalog.apply(Op::SetMeta { id: PhotoId(2), meta: Box::new(meta) }).unwrap();
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(2)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([]), "{r}");
    assert!(r["skipped"][0]["why"].as_str().unwrap().contains("no focal length"), "{r}");
    assert!(!is_chosen(&s, 2));
}

/// A photo only browsed under Local is edited in place, so it gets the profile too (issue #5950); a deleted one doesn't.
#[test]
fn choosing_reaches_a_local_photo_but_not_a_deleted_one() {
    let db = db();
    let mut s = session_with_files(Some(18.0));
    let local = Photo { local: true, ..raw(4, "") };
    s.catalog.apply(Op::AddPhoto { photo: Box::new(local) }).unwrap();
    s.catalog.apply(Op::SetDeleted { id: PhotoId(2), deleted: true, deleted_at: None }).unwrap();
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(4), PhotoId(2)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([4]), "{r}");
    assert!(is_chosen(&s, 4) && !is_chosen(&s, 2), "{r}");
    assert!(s.catalog.photo(PhotoId(4)).unwrap().local, "it stays a Local photo");
    assert_eq!(r["skipped"][0]["id"], 2, "{r}");
    // a deleted virtual copy of a live photo gets nothing, and naming it doesn't edit its original
    s.catalog.apply(Op::SetDeleted { id: PhotoId(3), deleted: true, deleted_at: None }).unwrap();
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(3)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([]), "{r}");
    assert_eq!(r["skipped"][0]["id"], 3, "{r}");
    assert!(!is_chosen(&s, 1) && !is_chosen(&s, 3), "{r}");
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(1)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([1]), "{r}");
    assert!(is_chosen(&s, 1) && !is_chosen(&s, 3), "{r}");
}

/// A virtual copy shares its original's file and lens: choosing on the copy (the Optics panel showing it) gives the
/// original and every copy the profile, and a call naming both does so once each.
#[test]
fn choosing_on_a_virtual_copy_gives_its_original_and_copies_the_profile() {
    let db = db();
    for ids in [vec![PhotoId(3)], vec![PhotoId(1), PhotoId(3)]] {
        let mut s = session_with_files(Some(18.0));
        let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &ids).unwrap();
        assert_eq!(r["chosen"], serde_json::json!([1, 3]), "{ids:?}: {r}");
        assert!(is_chosen(&s, 1) && is_chosen(&s, 3) && !is_chosen(&s, 2), "{ids:?}");
    }
    // a copy relinked to a file of its own stands alone
    let mut s = session_with_files(Some(18.0));
    s.catalog
        .apply(Op::Relink {
            id: PhotoId(3),
            file_name: "3.cr3".into(),
            source: Source::File { path: "/photos/3.cr3".into() },
            format: None,
            kind: None,
        })
        .unwrap();
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(1)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([1]), "{r}");
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 50mm f/1.8", &[PhotoId(3)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([3]), "{r}");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().meta.lens, "Testcam 18-55mm f/3.5-5.6", "the original keeps its own");
}

/// A copy the profile can't be read for is reported by its own id, the one the call named, not its original's.
#[test]
fn a_skipped_virtual_copy_is_reported_by_the_id_named() {
    let db = db();
    let mut s = session_with_files(None);
    let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
    meta.focal_mm = None;
    s.catalog.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(3)]).unwrap();
    assert_eq!(r["chosen"], serde_json::json!([]), "{r}");
    assert_eq!(r["skipped"][0]["id"], 3, "{r}");
    assert!(r["skipped"][0]["why"].as_str().unwrap().contains("no focal length"), "{r}");
}

/// Choosing a lens profile for another photo leaves an open Color Mixer drag alive; only a target whose file family
/// includes the dragged photo settles its drag first, and a skipped target leaves it open too (issue #7744).
#[test]
fn choosing_for_another_photo_keeps_an_open_mixer_drag_alive() {
    use serde_json::json;
    let db = db();

    // Open Color Mixer drag on photo 1: choosing for unrelated photo 2 keeps the drag open, and cancelling restores photo 1.
    let mut s = session_with_files(Some(18.0));
    s.execute("library.select", &json!({"ids": [1, 2, 3], "active": 1})).unwrap();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Color Mixer"})).unwrap()["interaction"].as_u64().expect("serial");
    s.execute("develop.set", &json!({"control": "mixer.red.sat", "value": 40.0, "interaction": serial})).unwrap();
    let undo_before = s.undo.len();

    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(2)]).unwrap();
    assert_eq!(r["chosen"], json!([2]), "{r}");
    assert_eq!(s.interaction_serial(), Some(serial), "photo 1's drag stays open");
    assert_eq!(s.undo.len(), undo_before + 1, "only Choose Lens Profile committed");
    assert_eq!(s.develop_of(PhotoId(1)).unwrap().mixer.red.sat, 40.0);
    assert!(is_chosen(&s, 2) && !is_chosen(&s, 1));

    // A skipped target on the dragged photo itself (unknown profile) also leaves the drag open.
    let skipped = crate::cmd::lens_choice::choose_from(&mut s, &db, "No Such Lens", &[PhotoId(1)]).unwrap();
    assert_eq!(skipped["chosen"], json!([]), "{skipped}");
    assert_eq!(skipped["skipped"][0]["id"], 1, "{skipped}");
    assert_eq!(s.interaction_serial(), Some(serial), "a bad profile skips without ending the drag");
    assert_eq!(s.undo.len(), undo_before + 1);

    s.execute("develop.cancelInteraction", &json!({"interaction": serial})).unwrap();
    assert_eq!(s.interaction_serial(), None);
    assert_eq!(s.develop_of(PhotoId(1)).unwrap().mixer.red.sat, 0.0);
    assert!(is_chosen(&s, 2) && s.develop_of(PhotoId(2)).unwrap().optics.lens_profile);

    // A skipped target due to missing focal length on the dragged photo also leaves the drag open.
    let mut s = session_with_files(None);
    let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
    meta.focal_mm = None;
    s.catalog.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
    s.execute("library.select", &json!({"ids": [1, 2, 3], "active": 1})).unwrap();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Color Mixer"})).unwrap()["interaction"].as_u64().expect("serial");
    s.execute("develop.set", &json!({"control": "mixer.red.sat", "value": 25.0, "interaction": serial})).unwrap();
    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(1)]).unwrap();
    assert_eq!(r["chosen"], json!([]), "{r}");
    assert!(r["skipped"][0]["why"].as_str().unwrap().contains("no focal length"), "{r}");
    assert_eq!(s.interaction_serial(), Some(serial), "missing focal length skips without ending the drag");

    // Choosing for same-file virtual copy photo 3 settles photo 1's drag first, and undoing Choose Lens Profile keeps the drag.
    let mut s = session_with_files(Some(18.0));
    s.execute("library.select", &json!({"ids": [1, 2, 3], "active": 1})).unwrap();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Color Mixer"})).unwrap()["interaction"].as_u64().expect("serial");
    s.execute("develop.set", &json!({"control": "mixer.red.sat", "value": 35.0, "interaction": serial})).unwrap();
    let undo_before = s.undo.len();

    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(3)]).unwrap();
    assert_eq!(r["chosen"], json!([1, 3]), "{r}");
    assert_eq!(s.interaction_serial(), None, "writing to photo 1's copy family settled the drag");
    assert_eq!(s.undo.len(), undo_before + 2, "settled drag + Choose Lens Profile");
    assert_eq!(s.develop_of(PhotoId(1)).unwrap().mixer.red.sat, 35.0, "SetDevelop preserved the settled drag");
    assert!(is_chosen(&s, 1) && is_chosen(&s, 3) && s.develop_of(PhotoId(1)).unwrap().optics.lens_profile);

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!is_chosen(&s, 1) && !is_chosen(&s, 3) && !s.develop_of(PhotoId(1)).unwrap().optics.lens_profile, "undid Choose Lens Profile");
    assert_eq!(s.develop_of(PhotoId(1)).unwrap().mixer.red.sat, 35.0, "the settled Color Mixer drag stays");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(PhotoId(1)).unwrap().mixer.red.sat, 0.0, "a second undo takes back the Color Mixer drag");

    // Open Color Mixer drag on same-file virtual copy photo 3: choosing for original photo 1 settles photo 3's drag too.
    let mut s = session_with_files(Some(18.0));
    s.execute("library.select", &json!({"ids": [1, 2, 3], "active": 3})).unwrap();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Color Mixer"})).unwrap()["interaction"].as_u64().expect("serial");
    s.execute("develop.set", &json!({"control": "mixer.red.sat", "value": 40.0, "interaction": serial})).unwrap();
    let undo_before = s.undo.len();

    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(1)]).unwrap();
    assert_eq!(r["chosen"], json!([1, 3]), "{r}");
    assert_eq!(s.interaction_serial(), None, "writing to photo 1's copy family settled photo 3's drag");
    assert_eq!(s.undo.len(), undo_before + 2, "settled drag + Choose Lens Profile");
    assert_eq!(s.develop_of(PhotoId(3)).unwrap().mixer.red.sat, 40.0, "SetDevelop preserved photo 3's settled drag");
    assert!(is_chosen(&s, 1) && is_chosen(&s, 3) && s.develop_of(PhotoId(3)).unwrap().optics.lens_profile);

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!is_chosen(&s, 1) && !is_chosen(&s, 3) && !s.develop_of(PhotoId(3)).unwrap().optics.lens_profile, "undid Choose Lens Profile");
    assert_eq!(s.develop_of(PhotoId(3)).unwrap().mixer.red.sat, 40.0, "photo 3's settled Color Mixer drag stays");

    // Open Color Mixer drag on relinked virtual copy photo 3 (its own file): choosing for photo 1 keeps photo 3's drag open.
    let mut s = session_with_files(Some(18.0));
    s.catalog
        .apply(Op::Relink {
            id: PhotoId(3),
            file_name: "3.cr3".into(),
            source: Source::File { path: "/photos/3.cr3".into() },
            format: None,
            kind: None,
        })
        .unwrap();
    s.execute("library.select", &json!({"ids": [1, 2, 3], "active": 3})).unwrap();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Color Mixer"})).unwrap()["interaction"].as_u64().expect("serial");
    s.execute("develop.set", &json!({"control": "mixer.red.sat", "value": -20.0, "interaction": serial})).unwrap();

    let r = crate::cmd::lens_choice::choose_from(&mut s, &db, "Testcam 18-55mm f/3.5-5.6", &[PhotoId(1)]).unwrap();
    assert_eq!(r["chosen"], json!([1]), "{r}");
    assert_eq!(s.interaction_serial(), Some(serial), "relinked copy stands alone, so its drag stays open");
    assert!(is_chosen(&s, 1) && !is_chosen(&s, 3));
    assert_eq!(s.develop_of(PhotoId(3)).unwrap().mixer.red.sat, -20.0);
    s.execute("develop.cancelInteraction", &json!({"interaction": serial})).unwrap();
    assert_eq!(s.develop_of(PhotoId(3)).unwrap().mixer.red.sat, 0.0);
    assert!(is_chosen(&s, 1));
}
