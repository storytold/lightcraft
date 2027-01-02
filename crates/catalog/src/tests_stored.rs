//! What a library's missing develop settings read as ([`crate::stored`]): a saved library states
//! them, and a build whose own differ reads the library over them.

use std::sync::Arc;

use lightcraft_develop::DevelopSettings;
use serde::Serialize;
use serde_json::Value;

use crate::journal::{LOG, SNAPSHOT, STATED_DEFAULTS_FORMAT_VERSION, VERSION, encode_record};
use crate::tests_format_version::Refusing;
use crate::*;

/// Settings with nothing stated, as every saved library reads them: every value its default,
/// on the first rendering process (a missing process never means "the default one").
pub(crate) fn base() -> DevelopSettings {
    serde_json::from_str("{}").unwrap()
}

fn plain(id: u64) -> Photo {
    let mut p = Photo::new(
        PhotoId(id),
        Source::File { path: format!("/pictures/2019/trip/IMG_{id:04}.jpg") },
        &format!("IMG_{id:04}.jpg"),
        "JPEG",
        4032,
        3024,
        "2026-10-10T12:00:00",
    );
    p.develop = Arc::new(base());
    p
}

// ---- fixtures (also used, as they are, to write `fixtures/v<N>-catalog.*` with the build of format N)

pub(crate) fn edited(d: impl FnOnce(&mut DevelopSettings)) -> Arc<DevelopSettings> {
    let mut s = base();
    d(&mut s);
    Arc::new(s)
}

/// Settings with lists, choices and optional values: masks of several kinds, curve points,
/// guides, an Upright transform, a locked crop aspect, spots, red eye, point colours.
pub(crate) fn rich() -> DevelopSettings {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, PointColor, RedEye, SegMask, Spot};
    use lightcraft_geom::{Homography, Point};
    let at = |x: f64, y: f64| Point { x, y };
    let seg = |side: u32| SegMask { side, data: "eJxjYAAAAAEAAQ==".into(), rect: Some([0.1, 0.2, 0.6, 0.7]), grid: None };
    let component = |shape: MaskShape| MaskComponent { name: None, op: MaskOp::default(), invert: false, shape };
    let mut s = DevelopSettings { treatment: lightcraft_develop::Treatment::Bw, ..base() };
    s.profile.id = "lc.mono".into();
    s.profile.amount = 150.0;
    s.profile.camera_local_tone = true;
    s.wb.tint = 12.0;
    s.curve.master = vec![at(0.0, 0.0), at(0.4, 0.55), at(1.0, 1.0)];
    s.curve.red = vec![at(0.0, 0.1), at(1.0, 0.9)];
    s.point_colors = vec![PointColor { hue_shift: 20.0, ..Default::default() }];
    s.geometry.guides = vec![(at(0.1, 0.1), at(0.1, 0.9)), (at(0.9, 0.1), at(0.8, 0.9))];
    s.geometry.upright_transform = Some(Homography([1.0, 0.01, 0.0, -0.01, 1.0, 0.0, 0.0, 0.002, 1.0]));
    s.crop.aspect = Some((3, 2));
    s.crop.flip_h = true;
    s.crop.geometry.angle = 1.5;
    s.spots = vec![Spot { points: vec![at(0.3, 0.3), at(0.32, 0.31)], source_offset: Some(at(0.05, 0.0)), ..Default::default() }];
    s.red_eye = vec![RedEye { center: at(0.5, 0.4), catchlight: Some(at(0.1, -0.1)), ..Default::default() }];
    s.masks = vec![
        Mask {
            id: 1,
            name: "Sky".into(),
            components: vec![
                component(MaskShape::Linear { start: at(0.5, 0.0), end: at(0.5, 0.4) }),
                MaskComponent {
                    name: Some("Sun".into()),
                    invert: true,
                    ..component(MaskShape::Radial { center: at(0.7, 0.2), rx: 0.1, ry: 0.1, angle: 0.0, feather: 50.0, invert: false })
                },
                component(MaskShape::LuminanceRange { lo: 0.6, hi: 1.0, lo_feather: 0.1, hi_feather: 0.0 }),
            ],
            refine: 30.0,
            ..Default::default()
        },
        Mask {
            id: 2,
            name: "Boat".into(),
            components: vec![
                component(MaskShape::Object {
                    hint: vec![at(0.4, 0.6)],
                    exclude: vec![at(0.1, 0.1)],
                    seg: Some(seg(256)),
                    detail: vec![seg(128), seg(64)],
                    edge: 2.0,
                }),
                component(MaskShape::Prompt { text: "the red boat".into(), seg: None, detail: Vec::new(), edge: 0.0 }),
                component(MaskShape::ColorRange { samples: vec![[0.5, 0.1, 0.2]], refine: 40.0 }),
                component(MaskShape::People { person: 1, parts: vec!["face".into()] }),
                component(MaskShape::Subject),
            ],
            ..Default::default()
        },
    ];
    s.disabled_sections = vec!["detail".into(), "light".into()];
    s
}

/// A photo with every field set to something other than what [`plain`] has, but for the few that
/// formats after 6 added (the focus point, the camera's and lens's makers, the flash, the exposure bias, the serial
/// number, the History cursor, the preview-only recheck, the country code, the film notes, the Fujifilm recipe).
fn full() -> Photo {
    let look = edited(|s| s.light.contrast = 20.0);
    let now = Arc::new(DevelopSettings { light: lightcraft_develop::Light { exposure: 0.3, ..Default::default() }, ..rich() });
    let mut p = plain(7);
    p.kind = MediaKind::Raw;
    p.file_size = 25_000_000;
    p.captured = Some("2019-07-14T15:21:07".into());
    p.meta = Meta {
        camera: "Camera Model X".into(),
        lens: "24-70mm f/2.8".into(),
        focal_mm: Some(35.0),
        aperture: Some(4.0),
        shutter: "1/250".into(),
        iso: Some(400),
        location: "Old harbour".into(),
        city: "Lisbon".into(),
        state: "Lisboa".into(),
        country: "Portugal".into(),
        gps: Some((38.7, -9.1)),
        title: "Harbour".into(),
        caption: "Boats at dusk".into(),
        alt_text: "Three boats".into(),
        extended_description: "Three boats moored at dusk".into(),
        copyright: "(c) Someone".into(),
        copyright_status: CopyrightStatus::Copyrighted,
        usage_terms: "All rights reserved".into(),
        copyright_url: "https://example.org/rights".into(),
        creator: "Someone".into(),
        keywords: vec!["Places|Lisbon".into(), "boats".into()],
        regions: vec![lightcraft_meta::Region {
            rect: lightcraft_meta::Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.4 },
            kind: lightcraft_meta::RegionKind::Face,
            name: Some("Ana".into()),
            description: None,
        }],
        // (no format with a fixture had these)
        country_code: String::new(),
        film_stock: String::new(),
        film_camera: String::new(),
        film_lens: String::new(),
        fuji_recipe: None,
        fuji_recipe_known: false,
        fuji_recipe_recheck: false,
        exposure_time: None,
        make: String::new(),
        lens_make: String::new(),
        flash: None,
        exposure_bias: None,
        serial_number: String::new(),
        focus: None,
    };
    p.rating = 4;
    p.flag = Flag::Pick;
    p.label = Some(ColorLabel::Green);
    p.develop = now.clone();
    p.edited = Some("2026-10-10T13:00:00".into());
    p.versions = vec![Version { name: "Warm".into(), created: "2026-10-10T12:30:00".into(), settings: look.clone(), auto: true }];
    p.history = vec![
        HistoryStep { label: "Contrast".into(), settings: look.clone(), start: false, control: None },
        HistoryStep { label: "Exposure".into(), settings: now, start: false, control: None },
    ];
    p.deleted = true;
    p.local = true;
    p.duration = Some(12.5);
    p.as_shot_wb = Some((5200.0, 3.0));
    p.content_hash = Some("00000000000000009e3779b97f4a7c15".into());
    p.embedded_lens = Some(Box::new(lightcraft_develop::EmbeddedLens { vignette: Some(Default::default()), ..Default::default() }));
    p.copy_of = Some(PhotoId(3));
    p.copy_name = Some("Copy 1".into());
    p.import_look = Some(look);
    p.analysis = Some(Analysis { sharpness: 71.0, clipped: 0.02, group: Some(4), best: true, rank: None });
    p.preview_only = Some("unsupported raw variant".into());
    p.local_baseline = Some(0xdead_beef);
    p
}

/// Changes made after the snapshot of the format 6 fixture (they are its log).
fn later_ops() -> Vec<Op> {
    let warm = edited(|s| s.wb.temp += 500.0);
    vec![
        Op::SetDevelop { id: PhotoId(8), settings: warm.clone(), label: "Temperature".into(), edited: Some("2026-10-10T14:00:00".into()) },
        Op::PushHistory { id: PhotoId(8), step: HistoryStep { label: "Temperature".into(), settings: warm, start: false, control: None } },
        Op::SetMeta { id: PhotoId(8), meta: Box::new(Meta { title: "Harbour".into(), keywords: vec!["boats".into()], ..Default::default() }) },
        Op::SetRating { id: PhotoId(9), rating: 3 },
        Op::SetVersions {
            id: PhotoId(9),
            versions: vec![Version { name: "Rich".into(), created: "2026-10-10T14:05:00".into(), settings: Arc::new(rich()), auto: false }],
        },
    ]
}

/// What a fixture of format 7 on holds besides: a camera's as-shot white balance read later, and
/// settings on the Kelvin scale (the format's `Op::SetAsShotWb` and `WhiteBalance.scale`).
fn kelvin_ops() -> Vec<Op> {
    let kelvin = edited(|s| {
        s.wb.scale = lightcraft_develop::WbScale::Kelvin;
        s.wb.temp = 5200.0;
        s.wb.tint = 8.0;
    });
    vec![
        Op::SetAsShotWb { id: PhotoId(8), wb: Some((5200.0, 8.0)) },
        Op::SetDevelop { id: PhotoId(8), settings: kelvin, label: "White Balance".into(), edited: Some("2026-10-11T09:00:00".into()) },
    ]
}

/// The changes a fixture's log holds: [`later_ops`], from format 7 on [`kelvin_ops`], from format 8 on a move of the
/// History cursor, from format 9 on a preview-only recheck, from format 36 on a dated deletion and from
/// format 37 on a photo described by a header probe, from format 38 on a mask's Curve, from format 40 on History
/// export boundaries, from format 41 on a folder made through LightCraft, from format 42 on a mask color grade,
/// from format 43 on a mask's Color Mixer, from format 44 on a virtual-copy relationship change,
/// from format 45 on sidecar provenance, from format 46 on a mask of the whole photo and from format 47 on an ignored face.
fn fixture_ops(version: u32) -> Vec<Op> {
    let mut ops = later_ops();
    if version >= 7 {
        ops.extend(kelvin_ops());
    }
    if version >= 8 {
        ops.push(Op::SetHistoryCursor { id: PhotoId(8), cursor: Some(0) });
    }
    if version >= 9 {
        ops.push(Op::SetContent {
            id: PhotoId(9),
            width: 6000,
            height: 4000,
            file_size: 24_000_000,
            content_hash: None,
            preview_only: Some("unsupported raw variant".into()),
            preview_checked: "0.2.0".into(),
        });
    }
    if version >= crate::journal::DELETION_DATE_FORMAT_VERSION {
        ops.push(Op::SetDeleted { id: PhotoId(8), deleted: true, deleted_at: Some("2026-10-11T10:00:00".into()) });
    }
    if version >= crate::journal::HEADER_PROBE_FORMAT_VERSION {
        let path = "/pictures/2019/trip/IMG_0010.dng".to_owned();
        let mut photo = Photo::new(PhotoId(10), Source::File { path: path.clone() }, "IMG_0010.dng", "DNG", 4032, 3024, "2026-10-11T10:00:00");
        // The stored AddPhoto records V41, even when new photos default to a newer process.
        Arc::make_mut(&mut photo.develop).process = lightcraft_develop::Process::V41.version();
        photo.kind = MediaKind::Raw;
        photo.file_size = 24_000_000;
        photo.header_probe_source = Some(Box::new(HeaderProbeSource { path, modified: std::time::Duration::new(1_602_650_000, 123_456_789) }));
        ops.push(Op::AddPhoto { photo: Box::new(photo) });
    }
    if version >= crate::journal::MASK_CURVE_FORMAT_VERSION {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
        use lightcraft_geom::Point;

        let settings = edited(|d| {
            let shape = MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.4) };
            let component = MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
            let mut mask = Mask { id: 1, components: vec![component], ..Default::default() };
            mask.curve.master = vec![Point::new(0.0, 0.1), Point::new(0.5, 0.6), Point::new(1.0, 1.0)];
            d.masks.push(mask);
        });
        let mut mixed = settings.clone();
        ops.push(Op::SetDevelop { id: PhotoId(10), settings, label: "Curve".into(), edited: Some("2026-10-11T10:30:00".into()) });
        if version >= crate::journal::MASK_MIXER_FORMAT_VERSION {
            Arc::make_mut(&mut mixed).masks[0].mixer.orange.sat = 40.0;
            ops.push(Op::SetDevelop { id: PhotoId(10), settings: mixed, label: "Color Mixer".into(), edited: Some("2026-10-11T11:00:00".into()) });
        }
    }
    if version >= crate::journal::HISTORY_EXPORTS_FORMAT_VERSION {
        let id = PhotoId(8);
        let settings = edited(|s| s.wb.temp += 500.0);
        let control = Some(HistoryControl { id: "wb.temp".into(), serial: 7 });
        ops.push(Op::SetHistoryExports { id, serials: vec![7] });
        ops.push(Op::PushHistory { id, step: HistoryStep { label: "Temp".into(), settings, start: false, control } });
    }
    if version >= crate::journal::MADE_FOLDER_FORMAT_VERSION {
        let folder = "/pictures/2019/new".to_owned();
        let record = crate::FolderRecord { made: Some(folder.clone()), ..Default::default() };
        ops.push(Op::SetFolderRecord { folder, record: Some(record) });
    }
    if version >= crate::journal::MASK_GRADING_FORMAT_VERSION {
        let settings = edited(|s| {
            let mut mask = lightcraft_develop::Mask { id: 1, ..Default::default() };
            mask.grading.shadows.hue = 205.0;
            mask.grading.shadows.sat = 40.0;
            mask.set_section_enabled("grading", false);
            s.masks.push(mask);
        });
        ops.push(Op::SetDevelop { id: PhotoId(9), settings, label: "Mask Color Grading".into(), edited: Some("2026-10-11T11:00:00".into()) });
    }
    if version >= crate::journal::COPY_PROMOTION_FORMAT_VERSION {
        ops.push(Op::SetCopy { id: PhotoId(9), copy_of: None, copy_name: None });
    }
    if version >= crate::journal::SIDECAR_RECORD_FORMAT_VERSION {
        ops.push(Op::SetSidecarReadProfile { id: PhotoId(9), profile: Some(".xmp//.XMP/.dng.xmp/lc.color".into()) });
        ops.push(Op::SetSidecarReadProfile { id: PhotoId(10), profile: Some(String::new()) });
    }
    if version >= crate::journal::WHOLE_PHOTO_MASK_FORMAT_VERSION {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};

        let settings = edited(|d| {
            let component = MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::WholePhoto };
            let mut mask = Mask { id: 1, components: vec![component], ..Default::default() };
            mask.adjust.exposure = 0.5;
            d.masks.push(mask);
        });
        ops.push(Op::SetDevelop { id: PhotoId(10), settings, label: "Add Mask".into(), edited: Some("2026-10-11T10:45:00".into()) });
    }
    if version >= crate::journal::IGNORED_FACES_FORMAT_VERSION {
        let photo = full();
        let mut meta = photo.meta;
        meta.regions[0].kind = lightcraft_meta::RegionKind::IgnoredFace;
        ops.push(Op::SetMeta { id: photo.id, meta: Box::new(meta) });
    }
    ops
}

// ---- end of fixtures

fn catalog_of(photos: impl IntoIterator<Item = Photo>) -> Catalog {
    let mut c = Catalog::new();
    for p in photos {
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    c
}

/// The stored record of the catalog's only photo, as JSON.
fn record(c: &Catalog) -> Value {
    let v: Value = serde_json::from_str(&c.to_snapshot()).unwrap();
    v["photos"].as_object().unwrap().values().next().unwrap().clone()
}

/// A record may leave a setting out, so a library depends on what a missing value reads as: if
/// that changed, every photo relying on it would silently change.
/// `develop_defaults.json` is what settings with nothing stated (`{}`) read as.
///
/// If this fails because a setting was **added**, add it to the file (the test prints what it
/// reads now): libraries that never heard of it take its default. If what a missing value reads
/// as **changed**: saved libraries keep the old value, because each states its own defaults and
/// is read over those (`a_library_written_with_other_defaults_reads_as_it_was_written`); change
/// the file with it. A setting that was removed or renamed needs a loader of its own. (A new
/// default rendering process changes nothing here: settings without a process stay on the first
/// one, and photos on the default one state it.)
#[test]
fn what_missing_develop_settings_read_as_is_unchanged() {
    let pinned: Value = serde_json::from_str(include_str!("develop_defaults.json")).unwrap();
    // (what a library states: every setting, also the ones left out of the settings' own JSON)
    let now = stored::base().1.clone();
    // (as text too: `Value`'s own comparison takes -0.0 for 0.0)
    assert_eq!(now.to_string(), pinned.to_string(), "see this test's comment");
    assert_eq!(
        now,
        pinned,
        "what missing develop settings read as changed; see this test's comment. They read as:\n{}",
        serde_json::to_string_pretty(&now).unwrap()
    );
}

// ---- a library says what its missing values read as

/// `catalog.snap` as a build with these defaults would have written it: `photos` are stored
/// records by id.
fn snapshot_stating(defaults: &Value, photos: Value) -> Vec<u8> {
    snapshot_stating_at(VERSION, defaults, photos)
}

/// [`snapshot_stating`] in catalog format `version`.
fn snapshot_stating_at(version: u32, defaults: &Value, photos: Value) -> Vec<u8> {
    let mut catalog: Value = serde_json::from_str(&Catalog::new().to_snapshot()).unwrap();
    catalog["photos"] = photos;
    catalog["next_photo"] = 100.into();
    format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},\"seq\":2,\"defaults\":{defaults},\"catalog\":{catalog}}}\n").into_bytes()
}

fn stated_defaults(m: &MemStore) -> Value {
    let head: Value = serde_json::from_slice(&m.get(SNAPSHOT).unwrap()).unwrap();
    head["defaults"].clone()
}

/// This build's defaults with an Exposure of +1 and a red hue of 5: what a build with other
/// defaults states.
fn other_defaults() -> Value {
    let mut d = stored::base().1.clone();
    d["light"]["exposure"] = 1.0.into();
    d["mixer"]["red"]["hue"] = 5.0.into();
    d
}

/// The stored record of an untouched photo, with these develop settings.
fn stored_record(id: u64, develop: Value) -> Value {
    let mut r = record(&catalog_of([plain(id)]));
    r["id"] = id.into();
    r["develop"] = develop;
    r
}

/// Given a saved library, then its snapshot states what a record's missing develop settings read
/// as: the settings of a record with nothing stated.
#[test]
fn a_library_states_what_missing_settings_read_as() {
    let m = MemStore::new();
    let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    let pinned: Value = serde_json::from_str(include_str!("develop_defaults.json")).unwrap();
    assert_eq!(stated_defaults(&m), pinned, "a new library");
    j.snapshot(&catalog_of([plain(1)])).unwrap();
    assert_eq!(stated_defaults(&m), pinned, "a saved one");
    // and they are what a record with nothing stated reads as, but for the balance choice of a negative's
    // measurement: the library states what a stored conversion that leaves it out has
    let mut read = serde_json::from_value::<DevelopSettings>(pinned).unwrap();
    assert!(read.negative.measure_neutral && !base().negative.measure_neutral);
    read.negative.measure_neutral = base().negative.measure_neutral;
    assert_eq!(read, base());
}

/// Given a library in the last format that states no defaults, when this build opens it, then it
/// is upgraded: builds of that format refuse a snapshot with the statement, so its file as it was
/// is kept for them.
#[test]
fn a_library_that_states_no_defaults_is_upgraded_and_kept_as_it_was() {
    let m = MemStore::new();
    let from = STATED_DEFAULTS_FORMAT_VERSION - 1;
    let catalog = catalog_of([plain(1)]).to_snapshot();
    let snap = format!("{{\"format\":\"lightcraft-catalog\",\"version\":{from},\"seq\":2,\"catalog\":{catalog}}}\n").into_bytes();
    m.set(SNAPSHOT, snap.clone());
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.upgraded_from, r.other_defaults, r.kept.len()), (Some(from), false, 1), "{r:?}");
    assert_eq!(m.get(&r.kept[0]), Some(snap));
    assert_eq!(stated_defaults(&m), stored::base().1);
    assert_eq!(*c.photo(PhotoId(1)).unwrap().develop, base());
}

/// Given a library written by a build whose defaults were an Exposure of +1 and a red hue of 5,
/// when this build opens it, then its photos are as that build left them: a photo that states
/// nothing has that Exposure and hue (not this build's 0), in its settings and in the history
/// step its log added; a photo that states an Exposure of 0 has 0. And the library is rewritten
/// with this build's defaults, so it opens the same again.
#[test]
fn a_library_written_with_other_defaults_reads_as_it_was_written() {
    let m = MemStore::new();
    let photos = serde_json::json!({
        "1": stored_record(1, serde_json::json!({})),
        "2": stored_record(2, serde_json::json!({"light": {"exposure": 0.0}})),
    });
    m.set(SNAPSHOT, snapshot_stating(&other_defaults(), photos));
    let body = r#"{"op":"pushHistory","id":1,"step":{"label":"Import","settings":{}}}"#;
    m.set(LOG, format!("{{\"seq\":3,\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes())).into_bytes());

    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.other_defaults && r.upgraded_from.is_none() && r.kept.is_empty(), "{r:?}");
    assert_eq!((r.replayed, r.failed), (1, 0));
    let (one, two) = (c.photo(PhotoId(1)).unwrap(), c.photo(PhotoId(2)).unwrap());
    assert_eq!((one.develop.light.exposure, one.develop.mixer.red.hue), (1.0, 5.0));
    assert_eq!((one.history[0].settings.light.exposure, one.history[0].settings.mixer.red.hue), (1.0, 5.0));
    assert_eq!((two.develop.light.exposure, two.develop.mixer.red.hue), (0.0, 5.0));
    // everything else is what both builds have
    let mut expected = base();
    expected.light.exposure = 1.0;
    expected.mixer.red.hue = 5.0;
    assert_eq!(*one.develop, expected);

    // rewritten: this build's defaults, no log
    assert_eq!(stated_defaults(&m), stored::base().1);
    assert!(m.get(LOG).unwrap().is_empty());
    let (_, mut again, r) = Journal::open(Box::new(m)).unwrap();
    again.revision = c.revision;
    assert!(!r.other_defaults);
    assert_eq!(again, c);
}

/// Given a library written before a setting existed (its defaults don't state it), when this
/// build opens it, then the setting reads as this build's default, the library is rewritten
/// stating it before anything is appended, and a compact record appended after that is read back
/// by a reader that takes its defaults from the header: the setting is this build's default, not
/// whatever the build that reads it next has (this fails where the header is left as it was: it
/// would state no default for what the compact record leaves out).
#[test]
fn a_library_that_lacks_newer_settings_is_restated_before_a_compact_record_is_appended() {
    let mut older = stored::base().1.clone();
    older.as_object_mut().unwrap().remove("lens_blur").unwrap();
    older["light"].as_object_mut().unwrap().remove("blacks").unwrap();
    let m = MemStore::new();
    let snap = snapshot_stating(&older, serde_json::json!({"1": stored_record(1, serde_json::json!({}))}));
    m.set(SNAPSHOT, snap.clone());
    let (mut j, mut c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.defaults_added && !r.other_defaults, "{r:?}");
    assert_eq!(*c.photo(PhotoId(1)).unwrap().develop, base());
    assert_ne!(m.get(SNAPSHOT), Some(snap), "rewritten");
    assert_eq!(stated_defaults(&m), stored::base().1, "now states every setting");

    // a compact append: the setting at its default is left out of the record, because the header
    // now states it
    let mut edited = (*c.photo(PhotoId(1)).unwrap().develop).clone();
    edited.light.exposure = 0.5;
    let op = Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edited), label: "Exposure".into(), edited: None };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    drop(j);
    let log = String::from_utf8(m.get(LOG).unwrap()).unwrap();
    assert!(!log.contains("lens_blur"), "left out of the record: {log}");
    let (_, again, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(!r.defaults_added, "{r:?}");
    assert_eq!(again.photo(PhotoId(1)).unwrap().develop.light.exposure, 0.5);
    assert_eq!(again.photo(PhotoId(1)).unwrap().develop.lens_blur, base().lens_blur);
    // and read over the header's defaults, as a build with other defaults would read it
    let head = stated_defaults(&m);
    let _over = stored::reading_over(Some(Arc::new(head)));
    let (_, over, _) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(over.photo(PhotoId(1)).unwrap().develop.lens_blur, base().lens_blur);
}

/// Given such a library whose rewrite can't be written (the disk is full), when it is opened,
/// then it opens as it was, every record states its develop settings whole (a compact record
/// would leave out a setting the header gives no default for), and once a snapshot can be written
/// the header states every setting and the records are compact.
#[test]
fn a_library_whose_defaults_cannot_be_restated_writes_whole_records_until_it_can() {
    static DISK_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    let mut older = stored::base().1.clone();
    older.as_object_mut().unwrap().remove("lens_blur").unwrap();
    let m = MemStore::new();
    let snap = snapshot_stating(&older, serde_json::json!({"1": stored_record(1, serde_json::json!({}))}));
    m.set(SNAPSHOT, snap.clone());
    let store = Refusing { files: m.clone(), refuse: |name| name == SNAPSHOT && DISK_FULL.load(std::sync::atomic::Ordering::SeqCst) };
    let (mut j, mut c, r) = Journal::open(Box::new(store)).unwrap();
    assert!(r.defaults_added, "{r:?}");
    assert_eq!(m.get(SNAPSHOT), Some(snap), "as it was");

    let edit = |c: &Catalog, exposure: f64| {
        let mut edited = (*c.photo(PhotoId(1)).unwrap().develop).clone();
        edited.light.exposure = exposure;
        Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edited), label: "Exposure".into(), edited: None }
    };
    let op = edit(&c, 0.5);
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    let log = String::from_utf8(m.get(LOG).unwrap()).unwrap();
    assert!(log.contains("lens_blur"), "whole while the header can't give its default: {log}");
    assert!(j.snapshot(&c).is_err(), "still full");
    // closing wants the snapshot that ends the whole records, but only for that: a close whose
    // snapshot fails loses nothing, since the log holds every record (the snapshot is large
    // enough that closing wouldn't rewrite it for any other reason)
    j.policy.close_bytes = 0;
    assert!(j.wants_snapshot_on_close());
    assert!(j.snapshot_on_close_only_restates_header());
    let op = edit(&c, 0.6);
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    assert!(String::from_utf8(m.get(LOG).unwrap()).unwrap().lines().last().unwrap().contains("lens_blur"));

    DISK_FULL.store(false, std::sync::atomic::Ordering::SeqCst);
    j.snapshot(&c).unwrap();
    assert!(!j.wants_snapshot_on_close() && !j.snapshot_on_close_only_restates_header(), "the header is whole again");
    assert_eq!(stated_defaults(&m), stored::base().1, "now states every setting");
    let op = edit(&c, 0.7);
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    let log = String::from_utf8(m.get(LOG).unwrap()).unwrap();
    assert!(!log.contains("lens_blur"), "compact once it does: {log}");
    drop(j);
    let (_, again, r) = Journal::open(Box::new(m)).unwrap();
    assert!(!r.defaults_added, "{r:?}");
    let develop = &again.photo(PhotoId(1)).unwrap().develop;
    assert_eq!(develop.light.exposure, 0.7);
    assert_eq!(develop.lens_blur, base().lens_blur);
}

/// Given a library written with other defaults that can't be rewritten (the disk is full), when
/// it is opened, then it is refused and left as it is: appending to it would leave out values
/// that mean something else in the file.
#[test]
fn a_library_with_other_defaults_that_cannot_be_rewritten_is_refused() {
    struct ReadOnly(MemStore);
    impl Store for ReadOnly {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.0.read(name)
        }
        fn write_atomic(&mut self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::other("disk full"))
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.0.truncate(name, len)
        }
        fn describe(&self) -> String {
            "read-only".into()
        }
    }
    let m = MemStore::new();
    let snap = snapshot_stating(&other_defaults(), serde_json::json!({"1": stored_record(1, serde_json::json!({}))}));
    m.set(SNAPSHOT, snap.clone());
    let e = Journal::open(Box::new(ReadOnly(m.clone()))).err().expect("refused");
    assert!(matches!(&e, CatalogError::Io(why) if why.contains("other develop defaults") && why.contains("disk full")), "{e:?}");
    assert_eq!(m.files.lock().unwrap().clone(), [(SNAPSHOT.to_string(), snap)].into_iter().collect());
}

/// Given a library in an older format that states other defaults, whose upgrade can't be written the first time, when it
/// is opened, then it is refused and left as it is; the next open upgrades it and says what it did.
#[test]
fn an_older_library_with_other_defaults_is_not_upgraded_by_a_second_try() {
    struct FailsOnce {
        files: MemStore,
        failed: bool,
    }
    impl Store for FailsOnce {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.files.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            if name == SNAPSHOT && !std::mem::replace(&mut self.failed, true) {
                return Err(std::io::Error::other("disk full"));
            }
            self.files.write_atomic(name, data)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.files.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.files.truncate(name, len)
        }
        fn remove(&mut self, name: &str) -> std::io::Result<()> {
            self.files.remove(name)
        }
        fn describe(&self) -> String {
            "fails once".into()
        }
    }
    let m = MemStore::new();
    let photos = serde_json::json!({"1": stored_record(1, serde_json::json!({}))});
    let snap = snapshot_stating_at(VERSION - 1, &other_defaults(), photos);
    m.set(SNAPSHOT, snap.clone());
    let e = Journal::open(Box::new(FailsOnce { files: m.clone(), failed: false })).err().expect("refused");
    assert!(matches!(e, CatalogError::Io(_)), "{e:?}");
    assert_eq!(m.files.lock().unwrap().clone(), [(SNAPSHOT.to_string(), snap)].into_iter().collect());

    let (_, c, r) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(r.upgraded_from, Some(VERSION - 1), "{r:?}");
    assert!(r.other_defaults && !r.kept.is_empty(), "{r:?}");
    assert_eq!(c.photo(PhotoId(1)).unwrap().develop.light.exposure, 1.0);
}

/// The same snapshot in both layouts: the one this build writes (read in one pass), and with the
/// defaults after the catalog (read by the checks one by one).
fn both_layouts(defaults: &Value, photos: Value) -> [Vec<u8>; 2] {
    let written = snapshot_stating(defaults, photos.clone());
    let head = format!("{{\"format\":\"lightcraft-catalog\",\"version\":{VERSION},\"seq\":2");
    let text = String::from_utf8(snapshot_stating(&Value::Null, photos)).unwrap();
    let catalog = text.strip_prefix(&format!("{head},\"defaults\":null")).unwrap().strip_suffix("}\n").unwrap();
    [written, format!("{head}{catalog},\"defaults\":{defaults}}}\n").into_bytes()]
}

/// Given a library whose `"defaults"` is not an object, or has a section that is not one, when it
/// is opened, then that states nothing: it is read as it is, however its snapshot is laid out, and
/// rewritten only to state every setting, which records appended to it leave out at its default.
#[test]
fn defaults_that_are_not_an_object_state_nothing() {
    let photos = serde_json::json!({"1": stored_record(1, serde_json::json!({}))});
    for defaults in
        [Value::Null, serde_json::json!([]), serde_json::json!(7), serde_json::json!("x"), serde_json::json!({"light": null, "masks": [{}]})]
    {
        for snap in both_layouts(&defaults, photos.clone()) {
            let m = MemStore::new();
            m.set(SNAPSHOT, snap);
            let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
            assert!(r.defaults_added && !r.other_defaults, "{defaults}: {r:?}");
            assert_eq!(*c.photo(PhotoId(1)).unwrap().develop, base(), "{defaults}");
            assert_eq!(stated_defaults(&m), stored::base().1, "{defaults}: restated");
        }
    }
}

/// Given a library whose stated defaults hold a list with entries, when this build opens it, then
/// no record gets them: no build states such a list. The rest of the statement still holds.
#[test]
fn a_stated_list_with_entries_is_put_into_no_record() {
    let mut theirs = other_defaults();
    theirs["masks"] = serde_json::to_value([lightcraft_develop::Mask::default()]).unwrap();
    for snap in both_layouts(&theirs, serde_json::json!({"1": stored_record(1, serde_json::json!({}))})) {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap);
        let (_, c, r) = Journal::open(Box::new(m)).unwrap();
        assert!(r.other_defaults, "{r:?}");
        let d = &c.photo(PhotoId(1)).unwrap().develop;
        assert!(d.masks.is_empty(), "{:?}", d.masks);
        assert_eq!(d.light.exposure, 1.0);
    }
}

/// Given a library that states a list with entries for a setting and is otherwise this build's, when it is opened, then
/// that setting counts as not stated: the defaults are restated before anything is appended.
#[test]
fn a_stated_list_with_entries_does_not_state_its_setting() {
    let mut theirs = stored::base().1.clone();
    theirs["light"]["exposure"] = serde_json::json!([1]);
    for snap in both_layouts(&theirs, serde_json::json!({"1": stored_record(1, serde_json::json!({}))})) {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap);
        let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
        assert!(r.defaults_added && !r.other_defaults, "{r:?}");
        assert_eq!(*c.photo(PhotoId(1)).unwrap().develop, base());
        assert_eq!(stated_defaults(&m), stored::base().1, "restated");
    }
}

/// Given stated defaults that would put more into each record than any build states, when the
/// library is opened, then it is refused as corrupt and left as it is. What only takes up room
/// under keys this build doesn't have is put nowhere, so it refuses nothing.
#[test]
fn oversized_stated_defaults_are_refused() {
    // `other_defaults()` with a profile id that brings its text to `len` bytes
    let sized = |len: usize| {
        let mut d = other_defaults();
        d["profile"]["id"] = "".into();
        d["profile"]["id"] = "x".repeat(len - d.to_string().len()).into();
        d
    };
    let max = stored::max_stated();
    assert!(matches!(stored::other_defaults(sized(max)), Ok(Some(_))));
    assert!(stored::other_defaults(sized(max + 1)).is_err());

    let photos = serde_json::json!({"1": stored_record(1, serde_json::json!({}))});
    for snap in both_layouts(&sized(max + 1), photos.clone()) {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap.clone());
        let e = Journal::open(Box::new(m.clone())).err().expect("refused");
        assert!(matches!(e, CatalogError::Corrupt(_)), "{e:?}");
        assert_eq!(m.files.lock().unwrap().clone(), [(SNAPSHOT.to_string(), snap)].into_iter().collect());
    }
    let mut unknown = stored::base().1.clone();
    unknown["aurora"] = "x".repeat(max).into();
    for snap in both_layouts(&unknown, photos) {
        let m = MemStore::new();
        m.set(SNAPSHOT, snap);
        let (_, _, r) = Journal::open(Box::new(m)).unwrap();
        assert!(!r.other_defaults, "{r:?}");
    }
}

/// A reader of one library's defaults leaves the next library read on the thread alone: a record
/// that leaves out the values the library states other defaults for reads as this build's, once
/// the open that read the library is over.
#[test]
fn reading_over_a_librarys_defaults_ends_with_that_library() {
    let m = MemStore::new();
    m.set(SNAPSHOT, snapshot_stating(&other_defaults(), serde_json::json!({"1": stored_record(1, serde_json::json!({}))})));
    let (_, c, r) = Journal::open(Box::new(m)).unwrap();
    assert!(r.other_defaults, "{r:?}");
    assert_eq!(c.photo(PhotoId(1)).unwrap().develop.light.exposure, 1.0, "read over the library's own");
    let plainly: Photo = serde_json::from_value(stored_record(2, serde_json::json!({}))).unwrap();
    assert_eq!(*plainly.develop, base());
}

/// Given a library written by a build whose default for a setting that is left out of the
/// settings' JSON at its default was another one (the HDR section, the camera's local tone,
/// Denoise on or off), when this build opens it, then a photo that states nothing has the
/// library's value, not this build's: the library states those settings too.
#[test]
fn a_default_that_is_never_written_is_stated_all_the_same() {
    let ours = stored::base().1.clone();
    assert!(ours["hdr"].is_object() && ours["profile"]["camera_local_tone"] == false && ours["enhance"]["denoise_on"].is_null(), "{ours}");
    let mut theirs = ours.clone();
    theirs["hdr"]["enabled"] = true.into();
    theirs["profile"]["camera_local_tone"] = true.into();
    theirs["enhance"]["denoise_on"] = true.into();
    let m = MemStore::new();
    m.set(SNAPSHOT, snapshot_stating(&theirs, serde_json::json!({"1": stored_record(1, serde_json::json!({}))})));
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.other_defaults, "{r:?}");
    let d = &c.photo(PhotoId(1)).unwrap().develop;
    assert_eq!((d.hdr.enabled, d.profile.camera_local_tone, d.enhance.denoise_on), (true, true, Some(true)));
    assert_eq!(**d, {
        let mut expected = base();
        expected.hdr.enabled = true;
        expected.profile.camera_local_tone = true;
        expected.enhance.denoise_on = Some(true);
        expected
    });
    // and it opens the same once rewritten with this build's defaults
    let (_, mut again, r) = Journal::open(Box::new(m)).unwrap();
    again.revision = c.revision;
    assert!(!r.other_defaults);
    assert_eq!(again, c);
}

/// Given a library whose default for a setting left out inside a left-out section (the border
/// Convert Negative's measurement leaves out) was another one, when this build opens it, then a
/// photo that states only that the conversion is on has the library's border.
#[test]
fn a_default_inside_a_left_out_section_is_stated_all_the_same() {
    let mut theirs = stored::base().1.clone();
    theirs["negative"]["measure_border"] = 0.2.into();
    let m = MemStore::new();
    let develop = serde_json::json!({"negative": {"enabled": true}});
    m.set(SNAPSHOT, snapshot_stating(&theirs, serde_json::json!({"1": stored_record(1, develop)})));
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(r.other_defaults, "{r:?}");
    let negative = &c.photo(PhotoId(1)).unwrap().develop.negative;
    assert_eq!((negative.enabled, negative.measure_border), (true, 0.2));
    // and it reads the same once rewritten with this build's defaults
    let (_, mut again, r) = Journal::open(Box::new(m)).unwrap();
    again.revision = c.revision;
    assert!(!r.other_defaults);
    assert_eq!(again, c);
}

/// Given a library read over its own defaults, when a photo in it was never converted, then it has this build's
/// balance choice and still counts as unedited, and a stored conversion that leaves the choice out keeps Neutral: the
/// only choice there was when it was stored.
#[test]
fn a_stored_conversion_keeps_neutral_and_an_unconverted_photo_stays_unedited() {
    let mut theirs = stored::base().1.clone();
    theirs["negative"]["measure_border"] = 0.2.into();
    for defaults in [stored::base().1.clone(), theirs] {
        let m = MemStore::new();
        let photos = serde_json::json!({
            "1": stored_record(1, serde_json::json!({})),
            "2": stored_record(2, serde_json::json!({"negative": {"enabled": true}})),
            "3": stored_record(3, serde_json::json!({"negative": {"enabled": true, "measure_neutral": false}})),
        });
        m.set(SNAPSHOT, snapshot_stating(&defaults, photos));
        let (_, c, _) = Journal::open(Box::new(m.clone())).unwrap();
        let neutral = |c: &Catalog, id| c.photo(PhotoId(id)).unwrap().develop.negative.measure_neutral;
        assert_eq!([1, 2, 3].map(|id| neutral(&c, id)), [false, true, false]);
        if defaults == stored::base().1 {
            assert!(c.photo(PhotoId(1)).unwrap().develop.is_unedited());
        }
        // and the choices survive a rewrite
        let (_, again, _) = Journal::open(Box::new(m)).unwrap();
        assert_eq!([1, 2, 3].map(|id| neutral(&again, id)), [false, true, false]);
    }
}

/// The settings whose JSON is left out at their default are exactly the ones the library
/// states by hand (`stored::UNWRITTEN`), and the rendering process, which has no default to
/// state. A setting given `skip_serializing_if` later fails here until it is stated too.
#[test]
fn every_setting_left_out_of_its_json_is_stated() {
    let mut skipped = Skipped::default();
    let settings = base();
    settings.serialize(&mut skipped).unwrap();
    // a section that is itself left out isn't walked into above: walk each on its own
    // (a conversion leaves its balance choice out at the value that means "not stated", not at the default)
    let unstated = lightcraft_develop::Negative { measure_neutral: lightcraft_develop::MEASURE_NEUTRAL_UNSTATED, ..settings.negative.clone() };
    skipped.section("negative", &unstated);
    skipped.section("hdr", &settings.hdr);
    skipped.section("channel_mixer", &settings.channel_mixer);
    let mut expected: Vec<String> = stored::UNWRITTEN.iter().map(|(path, _)| path.join(".")).collect();
    expected.push("process".into());
    expected.sort();
    skipped.found.sort();
    assert_eq!(skipped.found, expected);
    // and with them, the library states every leaf of the settings
    let stated = &stored::base().1;
    for (path, _) in stored::UNWRITTEN {
        assert!(path.iter().try_fold(stated, |v, k| v.get(*k)).is_some(), "{path:?}");
    }
    // the sections walked above are all the left-out ones: a new one must be walked too
    let sections: Vec<&str> = stored::UNWRITTEN
        .iter()
        .filter_map(|(path, _)| match path {
            [name] if stated[*name].is_object() => Some(*name),
            _ => None,
        })
        .collect();
    assert_eq!(sections, ["hdr", "negative", "channel_mixer"]);
}

/// Given a library written by a build that knew a setting this build doesn't, when this build
/// opens it, then it reads it as it is (the setting is not this build's to read, whatever it is
/// read over) and does not rewrite it for that.
#[test]
fn a_library_that_knows_more_settings_is_read_as_it_is() {
    let mut newer = stored::base().1.clone();
    newer["light"]["glow"] = 7.0.into();
    newer["aurora"] = serde_json::json!({"amount": 1.0});
    let m = MemStore::new();
    let snap = snapshot_stating(&newer, serde_json::json!({"1": stored_record(1, serde_json::json!({}))}));
    m.set(SNAPSHOT, snap.clone());
    let (_, c, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert!(!r.other_defaults, "{r:?}");
    assert_eq!(*c.photo(PhotoId(1)).unwrap().develop, base());
    assert_eq!(m.get(SNAPSHOT), Some(snap), "not rewritten");
}

/// Walks a value and collects the struct fields it leaves out (`skip_serializing_if`), by path.
#[derive(Default)]
struct Skipped {
    path: Vec<&'static str>,
    found: Vec<String>,
}

type Walked = std::result::Result<(), std::fmt::Error>;

impl Skipped {
    /// Walk `section` as the field `name`.
    fn section(&mut self, name: &'static str, section: &impl Serialize) {
        self.path.push(name);
        section.serialize(&mut *self).unwrap();
        self.path.pop();
    }
}

impl serde::Serializer for &mut Skipped {
    type Ok = ();
    type Error = std::fmt::Error;
    type SerializeSeq = serde::ser::Impossible<(), std::fmt::Error>;
    type SerializeTuple = serde::ser::Impossible<(), std::fmt::Error>;
    type SerializeTupleStruct = serde::ser::Impossible<(), std::fmt::Error>;
    type SerializeTupleVariant = serde::ser::Impossible<(), std::fmt::Error>;
    type SerializeMap = serde::ser::Impossible<(), std::fmt::Error>;
    type SerializeStruct = Self;
    type SerializeStructVariant = serde::ser::Impossible<(), std::fmt::Error>;

    fn serialize_struct(self, _: &'static str, _: usize) -> std::result::Result<Self, Self::Error> {
        Ok(self)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Walked {
        v.serialize(self)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, v: &T) -> Walked {
        v.serialize(self)
    }
    // (lists and choices hold no setting with a default of its own: not walked)
    fn serialize_seq(self, _: Option<usize>) -> std::result::Result<Self::SerializeSeq, Self::Error> {
        Err(std::fmt::Error)
    }
    fn serialize_tuple(self, _: usize) -> std::result::Result<Self::SerializeTuple, Self::Error> {
        Err(std::fmt::Error)
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> std::result::Result<Self::SerializeTupleStruct, Self::Error> {
        Err(std::fmt::Error)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> std::result::Result<Self::SerializeTupleVariant, Self::Error> {
        Err(std::fmt::Error)
    }
    fn serialize_map(self, _: Option<usize>) -> std::result::Result<Self::SerializeMap, Self::Error> {
        Err(std::fmt::Error)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> std::result::Result<Self::SerializeStructVariant, Self::Error> {
        Err(std::fmt::Error)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(self, _: &'static str, _: u32, _: &'static str, _: &T) -> Walked {
        Ok(())
    }
    fn serialize_bool(self, _: bool) -> Walked {
        Ok(())
    }
    fn serialize_i8(self, _: i8) -> Walked {
        Ok(())
    }
    fn serialize_i16(self, _: i16) -> Walked {
        Ok(())
    }
    fn serialize_i32(self, _: i32) -> Walked {
        Ok(())
    }
    fn serialize_i64(self, _: i64) -> Walked {
        Ok(())
    }
    fn serialize_u8(self, _: u8) -> Walked {
        Ok(())
    }
    fn serialize_u16(self, _: u16) -> Walked {
        Ok(())
    }
    fn serialize_u32(self, _: u32) -> Walked {
        Ok(())
    }
    fn serialize_u64(self, _: u64) -> Walked {
        Ok(())
    }
    fn serialize_f32(self, _: f32) -> Walked {
        Ok(())
    }
    fn serialize_f64(self, _: f64) -> Walked {
        Ok(())
    }
    fn serialize_char(self, _: char) -> Walked {
        Ok(())
    }
    fn serialize_str(self, _: &str) -> Walked {
        Ok(())
    }
    fn serialize_bytes(self, _: &[u8]) -> Walked {
        Ok(())
    }
    fn serialize_none(self) -> Walked {
        Ok(())
    }
    fn serialize_unit(self) -> Walked {
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Walked {
        Ok(())
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Walked {
        Ok(())
    }
}

impl serde::ser::SerializeStruct for &mut Skipped {
    type Ok = ();
    type Error = std::fmt::Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, v: &T) -> Walked {
        self.path.push(key);
        // (a list or a choice: nothing in it to walk)
        let _ = v.serialize(&mut **self);
        self.path.pop();
        Ok(())
    }
    fn skip_field(&mut self, key: &'static str) -> Walked {
        self.found.push(self.path.iter().chain([&key]).copied().collect::<Vec<_>>().join("."));
        Ok(())
    }
    fn end(self) -> Walked {
        Ok(())
    }
}

/// The library the fixture of format `version` holds (`fixtures/v<N>-catalog.*`): three photos
/// in the snapshot, with a log of later changes.
pub(crate) fn fixture_library(version: u32) -> Catalog {
    let mut library = fixture_snapshot();
    for op in fixture_ops(version) {
        library.apply(op).unwrap();
    }
    // (what the builds up to format 9 wrote differs from what this one makes of the same library; later builds write
    // both themselves)
    if version < 10 {
        // (they were written before a mask could stay on the photo, `Mask.on_photo` of main's format 10: their masks
        // read as drawn on the corrected image, which is not how the masks built here are)
        library = Catalog::from_snapshot(&library.to_snapshot().replace("\"on_photo\":true", "\"on_photo\":false")).unwrap();
        // (photo nine's baseline is the fingerprint of its settings as they worked it out: this build gets another
        // number for the same settings, since main's develop code changed after them)
        if let Some(p) = library.photos.get_mut(&PhotoId(9)) {
            Arc::make_mut(p).local_baseline = Some(5_167_973_575_965_256_545);
        }
    }
    // Photo 7's fixture carries `copy_of: Some(PhotoId(3))` with no photo 3; opening repairs it (#6868).
    library.repair_orphaned_copies();
    library
}

/// What the fixtures' snapshot holds: a photo with every field set, an untouched one, and a
/// Local record with rich develop settings.
fn fixture_snapshot() -> Catalog {
    let mut rich_photo = plain(9);
    rich_photo.develop = Arc::new(rich());
    rich_photo.local = true;
    rich_photo.set_local_baseline();
    catalog_of([full(), plain(8), rich_photo])
}

/// Writes this build's fixture, `fixtures/v<VERSION>-catalog.*`: the fixture library as this
/// build saves it, snapshot and log. Run it once, when a format is new:
/// 1. add what the format adds to `fixture_ops`, gated from its number on (the snapshot takes no
///    version, so without this the fixture holds nothing the format added, and the fixture test
///    still passes);
/// 2. add the format's arm to `tests_format_version::fixture`, naming the two files (without it
///    `every_format_has_a_fixture_that_opens_as_it_was` fails with "has no fixture", and the
///    writer refuses to run once the files are written);
/// 3. put the two empty files there (the arm includes them), then run
///    `cargo test -p lightcraft-catalog write_this_formats_fixture -- --ignored`.
///
/// The files are then what that build wrote, and are never written again.
#[test]
#[ignore = "writes fixtures/v<VERSION>-catalog.*"]
fn write_this_formats_fixture() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fixtures");
    let (snap, log) = (dir.join(format!("v{VERSION}-catalog.snap.json")), dir.join(format!("v{VERSION}-catalog.log.jsonl")));
    let written = |f: &std::path::Path| std::fs::metadata(f).is_ok_and(|m| m.len() > 0);
    assert!(!written(&snap) && !written(&log), "format {VERSION} has its fixture: a fixture is what that build wrote");
    let m = MemStore::new();
    let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    // the snapshot first, then the later changes as the log beside it
    let mut library = fixture_snapshot();
    let photos: Vec<Op> = library.photos().map(|p| Op::AddPhoto { photo: Box::new((**p).clone()) }).collect();
    j.append(&photos).unwrap();
    j.snapshot(&library).unwrap();
    for op in fixture_ops(VERSION) {
        library.apply(op.clone()).unwrap();
        j.append(&[op]).unwrap();
    }
    drop(j);
    std::fs::write(snap, m.get(SNAPSHOT).unwrap()).unwrap();
    std::fs::write(log, m.get(LOG).unwrap()).unwrap();
}

// ---- the stored form of photos and metadata

/// [`full`] with the fields it leaves unset set as well: those that formats after 6 added.
fn everything() -> Photo {
    let mut p = full();
    let m = &mut p.meta;
    m.make = "Camera Maker".into();
    m.lens_make = "Lens Maker".into();
    m.exposure_time = Some(0.004);
    m.flash = Some(true);
    m.exposure_bias = Some(-0.5);
    m.serial_number = "1234567".into();
    m.country_code = "PT".into();
    m.film_stock = "Film 400".into();
    m.film_camera = "Film Camera".into();
    m.film_lens = "50mm f/1.8".into();
    m.fuji_recipe = Some(lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Classic Chrome".into() }],
    });
    m.fuji_recipe_known = true;
    m.fuji_recipe_recheck = true;
    m.focus = Some(lightcraft_meta::FocusPoint {
        rect: lightcraft_meta::Rect { x0: 0.4, y0: 0.4, x1: 0.5, y1: 0.5 },
        mode: Some("AF-C".into()),
        area: Some("Wide".into()),
        tracking: None,
    });
    p.history_cursor = Some(0);
    p.deleted_at = Some("2026-10-11T10:00:00".into());
    p.source_relative_wb = Some(true);
    let path = "/pictures/2019/trip/IMG_0007.dng".to_owned();
    p.header_probe_source = Some(Box::new(HeaderProbeSource { path, modified: std::time::Duration::new(1_602_650_000, 123_456_789) }));
    p.dng_origin = Some(Box::new(("00000000000000000000000000000001".into(), "00000000000000000000000000000002".into())));
    p.lens_checked = "lens rules 1".into();
    p.proraw_local_tone = true;
    p.sidecar_read_profile = Some("lc.vivid".into());
    p.preview_checked = "0.8.0".into();
    p.sensor_promoted = true;
    p
}

/// The catalog saved and read again (counting changes like the one it was read from). Every
/// photo must also read back with the same public JSON, which tells apart what `==` doesn't
/// (-0.0 and 0.0) and is what a photo's fingerprint and its preview-cache key are made from.
fn reopened(c: &Catalog) -> Catalog {
    let mut r = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    r.revision = c.revision;
    // and it reads the same over the defaults a library states (the path a library written with
    // other defaults takes) as it does plainly: every setting is a value in a struct
    {
        let _over = stored::reading_over(Some(Arc::new(stored::base().1.clone())));
        let mut filled = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
        filled.revision = c.revision;
        assert_eq!(filled, r, "read over the library's defaults");
    }
    for (a, b) in c.photos().zip(r.photos()) {
        assert_eq!(serde_json::to_string(a.as_ref()).unwrap(), serde_json::to_string(b.as_ref()).unwrap());
        assert_eq!((a.fingerprint(), a.develop.hash64()), (b.fingerprint(), b.develop.hash64()));
    }
    r
}

/// The stored record of the catalog's only photo (id 1), as it is written.
fn stored_text(c: &Catalog) -> String {
    let snapshot = c.to_snapshot();
    let start = snapshot.find(r#""1":{"#).unwrap() + 4;
    let end = snapshot.find(r#"},"albums""#).unwrap();
    snapshot[start..end].to_string()
}

/// Given a photo nobody edited or described, when the library is saved, then its record holds
/// what identifies the file and nothing else.
#[test]
fn an_untouched_photo_is_stored_without_defaults() {
    let c = catalog_of([plain(1)]);
    let r = record(&c);
    let keys: Vec<&str> = r.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["develop", "file_name", "format", "height", "id", "imported", "source", "width"]);
    assert_eq!(r["develop"], serde_json::json!({}));
    assert_eq!(reopened(&c), c);
}

/// The stored form leaves out a photo's fields that are unset, so libraries depend on what
/// "unset" reads as. If this fails because the record of an untouched photo changed, or one of
/// these defaults did: that is a new catalog format ([`journal::VERSION`]) whose loader gives
/// the photos of older libraries the old value.
#[test]
fn the_record_of_an_untouched_photo_is_pinned() {
    let c = catalog_of([plain(1)]);
    assert_eq!(
        stored_text(&c),
        r#"{"id":1,"source":{"type":"file","path":"/pictures/2019/trip/IMG_0001.jpg"},"file_name":"IMG_0001.jpg","format":"JPEG","width":4032,"height":3024,"imported":"2026-10-10T12:00:00","develop":{}}"#
    );
    let unset = plain(1);
    assert_eq!(
        (unset.kind, unset.flag, unset.rating, unset.file_size, unset.deleted, unset.local),
        (MediaKind::Image, Flag::None, 0, 0, false, false)
    );
    assert_eq!((MediaKind::default(), Flag::default(), CopyrightStatus::default()), (MediaKind::Image, Flag::None, CopyrightStatus::Unknown));
    assert_eq!(Meta::default().copyright_status, CopyrightStatus::Unknown);
}

/// Given a photo with a title only, then the stored metadata is the title only.
#[test]
fn metadata_is_stored_field_by_field() {
    let mut p = plain(1);
    p.meta.title = "Harbour".into();
    let c = catalog_of([p]);
    assert_eq!(record(&c)["meta"], serde_json::json!({"title": "Harbour"}));
    assert_eq!(reopened(&c), c);
}

/// Given an edited photo, then its record holds its settings, history steps, versions and import
/// look as what differs from the defaults.
#[test]
fn a_photos_record_holds_every_settings_as_a_difference() {
    let mut p = plain(1);
    p.develop = edited(|s| s.light.exposure = 0.3);
    p.history = vec![HistoryStep { label: "Exposure".into(), settings: p.develop.clone(), start: false, control: None }];
    p.versions = vec![Version { name: "V".into(), created: "2026-10-10".into(), settings: p.develop.clone(), auto: false }];
    p.import_look = Some(edited(|s| s.light.contrast = 20.0));
    let c = catalog_of([p]);
    let r = record(&c);
    let exposure = serde_json::json!({"light": {"exposure": 0.3}});
    assert_eq!(r["develop"], exposure);
    assert_eq!(r["history"][0]["settings"], exposure);
    assert_eq!(r["versions"][0]["settings"], exposure);
    assert_eq!(r["import_look"], serde_json::json!({"light": {"contrast": 20.0}}));
    assert_eq!(reopened(&c), c);
}

/// [`everything`] sets every field of the photo's and the metadata's public form (and the listed
/// ones that form leaves out when unset): a field added to [`Photo`] or [`Meta`] that is always
/// written must be set in it before this passes. (A new field that is left out when unset is
/// still stated by the stored form at compile time: `StoredPhoto` and `StoredMeta` list every
/// field.)
#[test]
fn the_full_fixture_sets_every_field() {
    let (f, b) = (serde_json::to_value(everything()).unwrap(), serde_json::to_value(plain(1)).unwrap());
    for (k, v) in f.as_object().unwrap() {
        if !["format", "width", "height", "imported"].contains(&k.as_str()) {
            assert_ne!(Some(v), b.get(k), "`everything` leaves `{k}` at its default");
        }
    }
    let empty = serde_json::to_value(Meta::default()).unwrap();
    for (k, v) in f["meta"].as_object().unwrap() {
        assert_ne!(Some(v), empty.get(k), "`everything` leaves `meta.{k}` at its default");
    }
    // fields left out of the public form when unset are set too
    let left_out_when_unset = [
        "history_cursor",
        "deleted_at",
        "local",
        "source_relative_wb",
        "content_hash",
        "header_probe_source",
        "dng_origin",
        "embedded_lens",
        "lens_checked",
        "proraw_local_tone",
        "copy_of",
        "copy_name",
        "import_look",
        "sidecar_read_profile",
        "analysis",
        "preview_only",
        "preview_checked",
        "sensor_promoted",
        "local_baseline",
    ];
    for k in left_out_when_unset {
        assert!(f.get(k).is_some(), "`{k}`");
    }
    let meta_left_out_when_unset = [
        "make",
        "lens_make",
        "exposure_time",
        "flash",
        "exposure_bias",
        "serial_number",
        "country_code",
        "copyright_status",
        "usage_terms",
        "copyright_url",
        "film_stock",
        "film_camera",
        "film_lens",
        "regions",
        "focus",
        "fuji_recipe",
        "fuji_recipe_known",
        "fuji_recipe_recheck",
    ];
    for k in meta_left_out_when_unset {
        assert!(f["meta"].get(k).is_some(), "`meta.{k}`");
    }
}

/// Given a photo with everything set, when the library is saved and reopened, nothing is lost.
#[test]
fn a_photo_with_everything_set_reads_back_exactly() {
    // Include photo 3 so photo 7's `copy_of: Some(PhotoId(3))` and `copy_name` round-trip without
    // being promoted as an orphan on reopen (#6868).
    let c = catalog_of([plain(3), everything(), plain(8)]);
    assert_eq!(reopened(&c), c);
}

/// Every change that carries a photo, settings or metadata reads back from the log as it was.
#[test]
fn log_records_read_back_exactly_and_are_stored_compactly() {
    let p = everything();
    let ops = [
        Op::AddPhoto { photo: Box::new(p.clone()) },
        Op::AddPhoto { photo: Box::new(plain(9)) },
        Op::SetDevelop { id: p.id, settings: p.develop.clone(), label: "Exposure".into(), edited: None },
        Op::SetDevelop { id: p.id, settings: Arc::new(DevelopSettings::default()), label: "Reset".into(), edited: None },
        Op::SetMeta { id: p.id, meta: Box::new(p.meta.clone()) },
        Op::SetMeta { id: p.id, meta: Box::default() },
        Op::SetVersions { id: p.id, versions: p.versions.clone() },
        Op::SetHistory { id: p.id, history: p.history.clone() },
        Op::PushHistory { id: p.id, step: p.history[0].clone() },
        Op::Batch { ops: vec![Op::AddPhoto { photo: Box::new(plain(10)) }] },
    ];
    for (i, op) in ops.iter().enumerate() {
        let line = encode_record(i as u64 + 1, op);
        assert_eq!(crate::journal::decode_record(&line), Some((i as u64 + 1, op.clone())), "{line}");
    }
    let reset = encode_record(1, &ops[3]);
    assert!(reset.len() < 200, "a reset stores no settings: {reset}");
    let added = encode_record(1, &ops[1]);
    assert!(added.len() < 320, "{added}");
    let cleared = encode_record(1, &ops[5]);
    assert!(cleared.len() < 80, "{cleared}");
}

/// A photo's negative zero is stored, so a Local record browsed with one (a raw whose as-shot tint
/// rounded to -0.0) is still untouched after the library is reopened.
#[test]
fn an_untouched_local_photo_with_a_negative_zero_stays_untouched() {
    let mut p = plain(2);
    p.kind = MediaKind::Raw;
    p.format = "DNG".into();
    p.as_shot_wb = Some((5200.0, (-0.3f64).round()));
    p.develop = edited(|s| {
        s.wb.temp = 5200.0;
        s.wb.tint = (-0.3f64).round();
    });
    p.local = true;
    p.set_local_baseline();
    assert!(p.untouched_local());
    let c = catalog_of([p]);
    assert!(reopened(&c).photos().next().unwrap().untouched_local());
}

/// What other parts of the program read (the photo as JSON, and the Local browse fingerprint
/// made from it) is not the stored form: it still states every field.
#[test]
fn the_public_form_of_a_photo_still_states_every_field() {
    let v = serde_json::to_value(plain(1)).unwrap();
    for k in
        ["kind", "file_size", "captured", "meta", "rating", "flag", "label", "edited", "versions", "history", "deleted", "duration", "as_shot_wb"]
    {
        assert!(v.get(k).is_some(), "`{k}`");
    }
    assert_eq!(v["develop"], serde_json::to_value(base()).unwrap());
    assert_eq!(v["meta"], serde_json::to_value(Meta::default()).unwrap());
}

/// A Local record browsed by an earlier version still counts as untouched: its fingerprint is
/// made from the public form, which did not change. (The number is what the format 6 build
/// computes for this record.)
#[test]
fn local_fingerprints_are_unchanged() {
    let mut p = plain(1);
    p.local = true;
    assert_eq!(p.fingerprint(), FINGERPRINT_OF_PLAIN_LOCAL_1);
}
const FINGERPRINT_OF_PLAIN_LOCAL_1: u64 = 18_354_247_549_712_272_181;

/// Given a library saved by the format 6 build (every field of every record written out; the
/// files in `fixtures/` were written by that build from the fixtures above, with a log of later
/// changes), when it is opened, then it reads as it was and is rewritten in the compact form.
#[test]
fn a_v6_library_loads_and_is_upgraded() {
    let old = include_str!("fixtures/v6-catalog.snap.json");
    let log = include_str!("fixtures/v6-catalog.log.jsonl");
    assert!(old.starts_with(r#"{"format":"lightcraft-catalog","version":6,"#) && log.lines().count() == later_ops().len());
    let expected = fixture_library(6);

    let m = MemStore::new();
    m.set(SNAPSHOT, old.as_bytes().to_vec());
    m.set(LOG, log.as_bytes().to_vec());
    let (_, mut loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!((r.replayed, r.failed, r.upgraded_from), (later_ops().len(), 0, Some(6)));
    loaded.revision = expected.revision;
    assert_eq!(loaded, expected);
    let public = |c: &Catalog| c.photos().map(|p| serde_json::to_string(p.as_ref()).unwrap()).collect::<Vec<_>>();
    assert_eq!(public(&loaded), public(&expected));
    // the Local record browsed with format 6 is still untouched (rating it since made it touched
    // in both: compare the fingerprint of its state)
    assert_eq!(loaded.photo(PhotoId(9)).unwrap().fingerprint(), expected.photo(PhotoId(9)).unwrap().fingerprint());

    // rewritten in this format, compactly, and it reads the same again
    let new = m.get(SNAPSHOT).unwrap();
    let head: Value = serde_json::from_slice(&new).unwrap();
    assert_eq!(head["version"].as_u64(), Some(u64::from(VERSION)));
    assert!(m.get(LOG).unwrap().is_empty());
    // (The file is smaller, but not by half: a snapshot's masks refer to its table of shared grids (#2154), which a difference from the
    // defaults doesn't read back, so settings that hold a mask are written whole in it, and two of the fixture's three photos hold one.
    // The stored form, which is what a log record and a library without that table hold, is what is held to half.)
    assert!(new.len() < old.len() + log.len(), "{} + {} -> {}", old.len(), log.len(), new.len());
    let compact = loaded.to_snapshot().len() + stored::base().0.len();
    assert!(compact * 2 < old.len() + log.len(), "{} + {} -> {compact}", old.len(), log.len());
    let (_, mut again, r) = Journal::open(Box::new(m)).unwrap();
    again.revision = expected.revision;
    assert_eq!((again, r.upgraded_from), (expected, None));
}
