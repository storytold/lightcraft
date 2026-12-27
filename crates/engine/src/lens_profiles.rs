//! Lens profile corrections from a lens database ([`lightcraft_lensdb`]).
//!
//! When a raw carries no lens correction of its own (DNG opcodes, or a camera correction a raw reader converts,
//! [`crate::files::embedded_lens`]), the lens named in its EXIF is looked up in a lensfun-format database. The
//! database is lensfun's `data/db` (CC BY-SA 3.0): never bundled with the app, it is downloaded at run time into the
//! app's data folder ([`crate::lensfun_download`], which the desktop app offers on its first launch and Settings can start), or it is the
//! directory in `LIGHTCRAFT_LENSFUN_DIR` (which wins). The profile is converted to the same
//! [`lightcraft_develop::EmbeddedLens`] form (marked [`LensSource::Database`]), so "Enable Profile Corrections", its
//! amount sliders, the GPU path and DNG export treat both alike. Without a database nothing changes.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use lightcraft_develop::{EmbeddedLens, LensSource};
use lightcraft_lensdb::{LensDb, Shot};

/// The environment variable naming the lens database directory.
pub const ENV: &str = "LIGHTCRAFT_LENSFUN_DIR";

/// The database folder a host set up ([`use_dir`]), read when `LIGHTCRAFT_LENSFUN_DIR` is not set.
static HOST_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
/// The loaded database and the folder it was read from (`None` inside: nothing usable there).
static LOADED: RwLock<Option<(PathBuf, Option<Arc<LensDb>>)>> = RwLock::new(None);
/// Bumped whenever the database in use changes ([`reload`]): photos looked up before may now find a profile.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Bumped when the database's files were replaced ([`replaced`]): profiles found before may now be different.
static REPLACED: AtomicU64 = AtomicU64::new(0);
/// Bumped when a choice was remembered ([`choices_added`]).
static CHOICES_ADDED: AtomicU64 = AtomicU64::new(0);

/// Use `dir` (the app's downloaded lensfun data, [`crate::lensfun_download::default_dir`]) when
/// `LIGHTCRAFT_LENSFUN_DIR` is not set. Hosts with a file system call it; tests and sessions that don't stay
/// without a database.
pub fn use_dir(dir: Option<PathBuf>) {
    *HOST_DIR.write().unwrap_or_else(PoisonError::into_inner) = dir;
    reload();
}

/// The database's files were replaced (a download put a new database in place): read it again, and photos whose
/// profile came from the old one are looked up again too ([`replacements`]).
pub fn replaced() {
    REPLACED.fetch_add(1, Ordering::Relaxed);
    reload();
}

/// Changes whenever the database's files were replaced ([`replaced`]); selecting a folder ([`use_dir`]) or reading
/// it again doesn't change it, so photos with a profile are not read again at every start.
pub fn replacements() -> u64 {
    REPLACED.load(Ordering::Relaxed)
}

/// Changes whenever a choice was remembered ([`crate::lens_memory`]): a profile the database gave may be another one
/// now, so photos with one are looked up again, as after [`replacements`]. Unlike a replacement it is not a reason when
/// the choices were forgotten meanwhile: they are the only thing that could change a profile, and photos that have one
/// keep it. A host compares it with [`crate::lens_memory::len`] ([`replaced_by_choices`]).
pub fn choices_added() -> u64 {
    CHOICES_ADDED.load(Ordering::Relaxed)
}

/// Whether a lookup made when [`choices_added`] was `since` leaves photos with a database profile to be read again
/// for the choices: one was remembered since, and some are still remembered.
pub fn replaced_by_choices(since: u64) -> bool {
    choices_added() != since && crate::lens_memory::len() > 0
}

/// The folder the host selected ([`use_dir`]), whatever `LIGHTCRAFT_LENSFUN_DIR` says.
pub fn host_dir() -> Option<PathBuf> {
    HOST_DIR.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Read the database again (after a download or an update): the next lookup sees the new data.
pub fn reload() {
    // under the cache lock, so a load of the old files that finishes meanwhile can't be published ([`database`])
    let mut loaded = LOADED.write().unwrap_or_else(PoisonError::into_inner);
    *loaded = None;
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// The remembered choices changed ([`crate::lens_memory`]): photos looked up before may now find a profile, as when the
/// database changed ([`generation`]). With `changed` a choice was added, so a profile the database gave before may be
/// another one now: photos with one are looked up again too ([`choices_added`]). Reading the choices at the start and
/// forgetting them are not such a change: photos that have a profile keep it.
pub(crate) fn note_choices_changed(changed: bool) {
    if changed {
        CHOICES_ADDED.fetch_add(1, Ordering::Relaxed);
    }
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Changes whenever the database in use may have changed.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// The folder the database is read from: `LIGHTCRAFT_LENSFUN_DIR`, else the host's ([`use_dir`]).
pub fn dir() -> Option<PathBuf> {
    source().map(|(d, _)| d)
}

/// [`dir`], and whether it is the app's own downloaded folder (read only when whole, [`crate::lensfun_download::complete`])
/// rather than the user's.
fn source() -> Option<(PathBuf, bool)> {
    match std::env::var_os(ENV).filter(|v| !v.is_empty()) {
        Some(d) => Some((PathBuf::from(d), false)),
        None => HOST_DIR.read().unwrap_or_else(PoisonError::into_inner).clone().map(|d| (d, true)),
    }
}

/// The database in use, read once per folder (and again after [`reload`]); `None` when none is configured, the
/// folder is missing or it holds no lenses.
pub fn database() -> Option<Arc<LensDb>> {
    let (dir, downloaded) = source()?;
    if let Some((d, db)) = LOADED.read().unwrap_or_else(PoisonError::into_inner).as_ref()
        && *d == dir
    {
        return db.clone();
    }
    let generation = generation();
    // the app's own folder without its marker is a download that never finished: not read (the start fetches it)
    let db = if downloaded && !crate::lensfun_download::complete(&dir) {
        // info, not a warning: before the first download this is every user's state (logged once per reload)
        log::info!("lens database: no finished download in {} yet; lens profiles are not applied", dir.display());
        None
    } else {
        load(&dir, downloaded)
    };
    let mut loaded = LOADED.write().unwrap_or_else(PoisonError::into_inner);
    // a reload while the files were read: they may be the old ones, so they aren't kept (the next call reads again)
    if GENERATION.load(Ordering::Relaxed) == generation {
        *loaded = Some((dir, db.clone()));
    }
    db
}

fn load(dir: &Path, downloaded: bool) -> Option<Arc<LensDb>> {
    let whose = if downloaded { "downloaded" } else { ENV };
    if !dir.is_dir() {
        log::warn!("lens database: {} ({whose}) is missing or not a folder", dir.display());
        return None;
    }
    match LensDb::load_dir(dir) {
        Ok((db, errors)) => {
            let n_files = std::fs::read_dir(dir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("xml"))).count()
                })
                .unwrap_or(0);
            log::info!("lens database: {files} files, {profiles} profiles", files = n_files, profiles = db.lenses.len());
            for (file, e) in errors {
                log::warn!("lens database: skipped {file}: {e}");
            }
            let (level, line) = summary(dir, whose, &db);
            log::log!(level, "{line}");
            (!db.lenses.is_empty()).then(|| Arc::new(db))
        }
        Err(e) => {
            log::warn!("{e}");
            None
        }
    }
}

/// The log line for a database read from `dir`: where it is and how many lenses and cameras it has, so a user
/// setting up `LIGHTCRAFT_LENSFUN_DIR` can see whether it was found; a folder without lenses is a warning.
fn summary(dir: &Path, whose: &str, db: &LensDb) -> (log::Level, String) {
    let (lenses, cameras) = (db.lenses.len(), db.cameras.len());
    if lenses == 0 {
        (
            log::Level::Warn,
            format!("lens database: no lenses in {} ({whose}): lenses 0, cameras {cameras}; lens profiles are not applied", dir.display()),
        )
    } else {
        (log::Level::Info, format!("lens database: read {} ({whose}): lenses {lenses}, cameras {cameras}", dir.display()))
    }
}

/// The database's camera for `camera`, the make and model as the library shows them ("Canon PowerShot G7 X"). The
/// make can have several words ("RICOH IMAGING COMPANY, LTD. RICOH GR III"), so each split is tried, first word first;
/// a file without a make leaves the model alone ("DSC-RX100M2").
fn camera_named<'a>(db: &'a LensDb, camera: &str) -> Option<&'a lightcraft_lensdb::Camera> {
    let first = camera.split_once(' ').map(|(first, _)| first);
    camera
        .match_indices(' ')
        .find_map(|(i, _)| db.find_camera(camera.get(..i)?, camera.get(i + 1..)?))
        .or_else(|| db.find_camera(first?, camera))
        .or_else(|| db.find_camera("", camera))
}

/// Whether the database may have the built-in lens of `camera` (the make and model as the library shows them): its
/// mount marks a fixed lens and has a profile. Which profile, if any, [`lookup`] decides from the file, whose lens
/// specification picks among several (the lens alone, the lens with a converter).
pub fn has_built_in_lens(db: &LensDb, camera: &str) -> bool {
    camera_named(db, camera).is_some_and(|cam| cam.mount.starts_with(char::is_lowercase) && db.lenses.iter().any(|l| l.mounts.contains(&cam.mount)))
}

/// The lens specification behind a lens name the library made from one ([`lightcraft_meta::lens_spec_name`]:
/// "8.8-36.8 mm f/1.8-2.8", for a file that names no lens model); `None` for a name written any other way.
pub(crate) fn spec_of(lens: &str) -> Option<[f64; 4]> {
    let range = |s: &str| -> Option<(f64, f64)> {
        let (lo, hi) = s.split_once('-').unwrap_or((s, s));
        Some((lo.parse().ok()?, hi.parse().ok()?))
    };
    let (focal, aperture) = lens.split_once(" mm f/")?;
    let ((short, long), (wide, narrow)) = (range(focal)?, range(aperture)?);
    let spec = [short, long, wide, narrow];
    (lightcraft_meta::lens_spec_name(spec).as_deref() == Some(lens)).then_some(spec)
}

/// The database's name for the lens a photo's file calls `lens` (taken with `camera`, the make and model as the
/// library shows them): "Canon EF 70-200mm f/2.8L IS II USM". For a file that names no lens, or only its
/// specification, also the camera's built-in lens [`lookup`] takes ([`LensDb::find_built_in_lens`]), a profile named
/// by focal length included. `None` without a database or a match.
pub fn profile_name(db: &LensDb, camera: &str, lens: &str) -> Option<String> {
    display_name(profile_for(db, camera, "", lens)?)
}

/// The candidate for a catalog lookup, by the lens maker too (empty: any). Only probing the file can confirm the fit
/// for a particular shot.
pub(crate) fn profile_for<'a>(db: &'a LensDb, camera: &str, lens_make: &str, lens: &str) -> Option<&'a lightcraft_lensdb::Profile> {
    let cam = camera_named(db, camera);
    let lens = lens.trim();
    let p = match (lens, spec_of(lens)) {
        ("", _) => db.find_built_in_lens("", cam?)?,
        // a compact's lens named by its specification: what `lookup` takes (a profile named exactly by it, else the
        // built-in lens), not another maker's lens of that specification on another mount, which scores high by name
        (_, Some(spec)) if cam.is_some_and(|c| c.mount.starts_with(char::is_lowercase)) => {
            let name = lightcraft_lensdb::spec_name(spec);
            db.find_lens_named(Some(lens_make), &name, cam)
                .or_else(|| db.find_built_in_lens(&name, cam?))
                .or_else(|| db.find_lens(Some(lens_make), lens, cam))?
        }
        (_, spec) => db.find_lens(Some(lens_make), lens, cam).or_else(|| db.find_built_in_lens(&lightcraft_lensdb::spec_name(spec?), cam?))?,
    };
    Some(p)
}

/// Bump when a file could gain a missing profile or part of one. A different database also retries those files.
const LOOKUP_RULES: u32 = 5;

/// Stamp for a file read against `db` that gave no profile or only a partial one
/// ([`lightcraft_catalog::Photo::lens_checked`]): the hash of the database's contents ([`cache_key_for`]) and
/// [`LOOKUP_RULES`].
pub fn stamp(db: &LensDb) -> String {
    let base = format!("{LOOKUP_RULES}:{:016x}", cache_key_for(Some(db)));
    // the remembered choices ([`crate::lens_memory`]) are part of it only once there are some, so a library that has
    // none keeps the stamps it has
    match crate::lens_memory::digest() {
        0 => base,
        choices => format!("{base}:{choices:016x}"),
    }
}

/// Whether a stamp ([`stamp`]) was made while hand choices were remembered ([`crate::lens_memory`]), and the stamp
/// without them: the profile such a photo has may be one of those choices.
pub(crate) fn stamp_parts(stamp: &str) -> (&str, bool) {
    // "{rules}:{database}" and, with choices, ":{choices}" after it
    match stamp.match_indices(':').nth(1) {
        Some((at, _)) => (&stamp[..at], true),
        None => (stamp, false),
    }
}

/// Identity of exactly the database this process uses, not files that may have changed since it
/// was loaded. The loader bounds file count/size and sorts paths; vector order is significant
/// because equally good matches use the first profile. No directory path or timestamps enter it.
///
/// The profiles remembered from hand choices ([`crate::lens_memory`]) are part of it once there are some: they decide
/// which profile a photo's fit uses, so a smart preview or render fitted with another one is not current. With none
/// the key is the database's alone, so a library that has none keeps the keys it has.
pub(crate) fn cache_key() -> u64 {
    static KEY: RwLock<Option<(Arc<LensDb>, u64)>> = RwLock::new(None);
    let Some(db) = database() else { return 0 };
    let base = {
        let mut key = KEY.write().unwrap_or_else(PoisonError::into_inner);
        match key.as_ref() {
            Some((snapshot, value)) if Arc::ptr_eq(snapshot, &db) => *value,
            _ => {
                let value = cache_key_for(Some(&db));
                *key = Some((db, value));
                value
            }
        }
    };
    with_choices(base, crate::lens_memory::digest())
}

/// `base`, the database's key, with the digest of the remembered choices ([`crate::lens_memory::digest`]): `base`
/// itself when there are none.
fn with_choices(base: u64, choices: u64) -> u64 {
    match choices {
        0 => base,
        choices => (lightcraft_preview::Hasher128::new().str("lens-choices-v1").u64(base).u64(choices).finish().0 as u64).max(1),
    }
}

fn cache_key_for(db: Option<&LensDb>) -> u64 {
    use lightcraft_lensdb::{Distortion, Tca};
    let Some(db) = db else { return 0 };
    let mut h = lightcraft_preview::Hasher128::new();
    // Lookup rules belong in the retry stamp only. The database key is shared by every cached preview.
    h.str("lens-db-v2").u64(db.cameras.len() as u64);
    for c in &db.cameras {
        h.str(&c.maker).str(&c.model).str(&c.mount).u64(c.crop_factor.map(f64::to_bits).unwrap_or(0));
    }
    h.u64(db.lenses.len() as u64);
    for p in &db.lenses {
        h.str(&p.maker).u64(p.models.len() as u64);
        for name in &p.models {
            h.str(name);
        }
        h.u64(p.mounts.len() as u64);
        for mount in &p.mounts {
            h.str(mount);
        }
        h.u64(p.crop_factor.map(f64::to_bits).unwrap_or(0)).u64(p.aspect_ratio.to_bits()).u64(u64::from(p.rectilinear));
        h.u64(p.distortion.len() as u64);
        for (focal, model) in &p.distortion {
            h.u64(focal.to_bits());
            match *model {
                Distortion::Poly3 { k1 } => {
                    h.u64(0).u64(k1.to_bits());
                }
                Distortion::Poly5 { k1, k2 } => {
                    h.u64(1).u64(k1.to_bits()).u64(k2.to_bits());
                }
                Distortion::PtLens { a, b, c } => {
                    h.u64(2).u64(a.to_bits()).u64(b.to_bits()).u64(c.to_bits());
                }
            }
        }
        h.u64(p.tca.len() as u64);
        for (focal, model) in &p.tca {
            h.u64(focal.to_bits());
            match *model {
                Tca::Linear { kr, kb } => {
                    h.u64(0).u64(kr.to_bits()).u64(kb.to_bits());
                }
                Tca::Poly3 { vr, vb, cr, cb, br, bb } => {
                    h.u64(1).u64(vr.to_bits()).u64(vb.to_bits()).u64(cr.to_bits()).u64(cb.to_bits()).u64(br.to_bits()).u64(bb.to_bits());
                }
            }
        }
        h.u64(p.vignetting.len() as u64);
        for v in &p.vignetting {
            h.u64(v.focal.to_bits()).u64(v.aperture.to_bits()).u64(v.distance.to_bits());
            h.u64(v.model.k1.to_bits()).u64(v.model.k2.to_bits()).u64(v.model.k3.to_bits());
        }
    }
    // Reserve zero for a process with no usable database.
    (h.finish().0 as u64).max(1)
}

/// The database profile for a photo with metadata `m`, for its `w × h` (unoriented, default-cropped) image,
/// re-expressed after `orientation`. Without a lens name, a fixed-lens camera's own mount may identify it: by the
/// lens specification's focal range, or as the mount's only profile when the file has no specification (or one with
/// an unknown value).
/// `None` without a database, focal length or unambiguous matching profile.
pub fn lookup(db: &LensDb, m: &lightcraft_meta::Metadata, w: f64, h: f64, orientation: lightcraft_geom::Orientation) -> Option<EmbeddedLens> {
    lookup_with(db, m, w, h, orientation, crate::lens_memory::get)
}

/// [`lookup`] with `remembered` saying which profile a person chose by hand for a camera and a lens specification
/// ([`crate::lens_memory::get`]). It is asked only for a file that names no lens model and whose specification no
/// profile is named by, so a lens the database knows is never replaced by a choice.
pub fn lookup_with(
    db: &LensDb,
    m: &lightcraft_meta::Metadata,
    w: f64,
    h: f64,
    orientation: lightcraft_geom::Orientation,
    remembered: impl Fn(&crate::lens_memory::LensKey) -> Option<String>,
) -> Option<EmbeddedLens> {
    let focal = m.focal_length.filter(|f| f.is_finite() && *f > 0.0)?;
    let camera = db.find_camera(m.make.as_deref().unwrap_or_default(), m.model.as_deref().unwrap_or_default());
    let lens = match m.lens_model.as_deref() {
        Some(model) => db.find_lens(m.lens_make.as_deref(), model, camera)?,
        // Nikon DSLRs record only the lens specification ("24-70mm f/2.8"): the profile the person chose for this
        // camera and specification, else one named exactly that (a user's alias), since the specification fits other
        // makers' lenses too. A compact's lens can't be changed, so its camera's own mount narrows the choice to that
        // lens's profiles (an RX100 II ARW).
        None => match m.lens_spec {
            Some(spec) => {
                let name = lightcraft_lensdb::spec_name(spec);
                // a specification with an unknown value (EXIF writes 0 for an aperture it doesn't know) is no lens
                // text: the library shows none, and the built-in lens is found as without one
                let built_in = if lightcraft_meta::lens_spec_name(spec).is_some() { name.as_str() } else { "" };
                // what the person chose for this camera and specification comes first: a profile some other lens is
                // named by that specification ("24-70mm f/2.8" is a Sigma's alias in lensfun) is only a guess
                if let Some(chosen) = remembered_profile(db, m, spec, (w, h), orientation, remembered) {
                    return Some(chosen);
                }
                db.find_lens_named(m.lens_make.as_deref(), &name, camera).or_else(|| db.find_built_in_lens(built_in, camera?))?
            }
            None => db.find_built_in_lens("", camera?)?,
        },
    };
    let crop = frame_crop_factor(camera.and_then(|c| c.crop_factor), focal, m.focal_length_35mm, m.lens_model.as_deref().unwrap_or_default());
    let shot = Shot { focal, aperture: m.f_number, distance: None, crop_factor: crop, width: w, height: h };
    let corr = lens.correction(&shot)?;
    Some(EmbeddedLens { source: LensSource::Database, ..lightcraft_pipeline::optics::reorient_lens(&corr, orientation, w, h) })
}

/// Whether `db` has a profile shown as `name` (one of [`choices`]).
pub fn has_profile_named(db: &LensDb, name: &str) -> bool {
    db.lenses.iter().any(|l| display_name(l).as_deref() == Some(name))
}

/// The camera as the library shows it: the make and the model, as the catalog's `camera` field says.
pub(crate) fn camera_text(m: &lightcraft_meta::Metadata) -> String {
    [m.make.clone().unwrap_or_default(), m.model.clone().unwrap_or_default()].join(" ").trim().to_string()
}

/// The profile chosen by hand for this camera and `spec` ([`crate::lens_memory`]), for the photo's size: the same
/// correction the choice gave, marked as the database's, since the file named no lens.
fn remembered_profile(
    db: &LensDb,
    m: &lightcraft_meta::Metadata,
    spec: [f64; 4],
    size: (f64, f64),
    orientation: lightcraft_geom::Orientation,
    remembered: impl Fn(&crate::lens_memory::LensKey) -> Option<String>,
) -> Option<EmbeddedLens> {
    let camera = camera_text(m);
    let lens = lightcraft_meta::lens_spec_name(spec)?;
    let name = remembered(&crate::lens_memory::LensKey::spec(&camera, &lens)?)?;
    let make = m.make.clone().unwrap_or_default();
    let shot = ChosenFor {
        camera: (&make, &camera),
        focal: m.focal_length,
        focal_35mm: m.focal_length_35mm,
        lens: &lens,
        aperture: m.f_number,
        size,
        orientation,
    };
    chosen(db, &name, &shot).ok().map(|lens| EmbeddedLens { source: LensSource::Database, ..lens })
}

/// The crop factor of the recorded frame, which scales the profile's radii: the body's (`camera`), else what the
/// 35 mm equivalent focal length implies. A body shooting a crop of its sensor (a full-frame camera in APS-C /
/// Super 35 mode, or switched there by an APS-C lens) records a larger 35 mm equivalent than its own crop factor
/// gives; the frame's corners are then nearer the optical axis, so that crop wins. Within 10 % of the body's, the
/// difference is the tag's whole-millimetre rounding and the body's value stands.
///
/// Canon's files record no 35 mm equivalent, but its full-frame bodies always crop for a `lens` made for APS-C, so
/// the lens name says it (issue #7048).
fn frame_crop_factor(camera: Option<f64>, focal: f64, focal_35mm: Option<f64>, lens: &str) -> Option<f64> {
    let frame = focal_35mm.map(|f35| f35 / focal).filter(|c| c.is_finite() && (0.1..=20.0).contains(c));
    let by_lens = || (camera.is_some() && canon_aps_c_lens(lens)).then_some(CANON_APS_C_CROP);
    match (camera, frame.or_else(by_lens)) {
        (Some(body), Some(frame)) if frame > body * 1.1 => Some(frame),
        (body, frame) => body.or(frame),
    }
}

/// The crop factor of Canon's APS-C frame.
const CANON_APS_C_CROP: f64 = 1.6;

/// Whether `lens` is one of Canon's EF-S or RF-S lenses, as files ("EF-S55-250mm f/4-5.6 IS STM") and databases
/// ("Canon EF-S 55-250mm f/4-5.6 IS STM") write them.
fn canon_aps_c_lens(lens: &str) -> bool {
    lens.split_whitespace().any(|word| {
        let mount = word.get(..4).is_some_and(|m| m.eq_ignore_ascii_case("EF-S") || m.eq_ignore_ascii_case("RF-S"));
        mount && word.chars().nth(4).is_none_or(|c| c.is_ascii_digit())
    })
}

/// [`crate::files::embedded_lens`], else the database profile ([`lookup`]) for a raw with metadata `meta`.
pub fn for_raw(raw: &lightcraft_raw::RawInfo, meta: impl FnOnce() -> lightcraft_meta::Metadata) -> Option<EmbeddedLens> {
    crate::files::embedded_lens(raw).or_else(|| {
        let db = database()?;
        let (w, h) = raw.developed_size();
        lookup(&db, &meta(), w as f64, h as f64, raw.orientation)
    })
}

/// The name a profile is shown and chosen by: its maker, then its first model, unless the model already starts with
/// the maker ("Canon EF 70-200mm f/2.8L IS II USM").
pub(crate) fn display_name(p: &lightcraft_lensdb::Profile) -> Option<String> {
    let model = p.models.first()?;
    Some(if model.to_lowercase().starts_with(&p.maker.to_lowercase()) || p.maker.is_empty() { model.clone() } else { format!("{} {model}", p.maker) })
}

/// The camera a photo's `make` and `camera` (the model, as the library shows it) name in the database.
fn camera_of<'a>(db: &'a LensDb, make: &str, camera: &str) -> Option<&'a lightcraft_lensdb::Camera> {
    db.find_camera(make, camera).or_else(|| camera.split_once(' ').and_then(|(mk, model)| db.find_camera(mk, model)))
}

/// The mounts whose lenses fit the camera `make` / `camera`, its own first ([`LensDb::mounts_fitting`]); `None` when
/// the database doesn't know the camera or its mount.
fn mounts_of<'a>(db: &'a LensDb, make: &str, camera: &str) -> Option<Vec<&'a str>> {
    camera_of(db, make, camera).map(|c| c.mount.as_str()).filter(|m| !m.is_empty()).map(|m| db.mounts_fitting(m))
}

/// Whether the profile `l` is made for `mount`.
fn made_for(l: &lightcraft_lensdb::Profile, mount: &str) -> bool {
    l.mounts.iter().any(|lm| lm.eq_ignore_ascii_case(mount))
}

/// The profiles a photo taken with the camera `make` / `camera` can be given by hand (issue #1049), by
/// [`display_name`], sorted, once each: the lenses that fit the camera's mount (its own, and the ones lensfun lists as
/// compatible with it: EF lenses on an EF-S body, adapted M42 lenses) when the database knows the camera and has
/// lenses for them, else every lens.
pub fn choices(db: &LensDb, make: &str, camera: &str) -> Vec<String> {
    let mounts = mounts_of(db, make, camera);
    let fits = |l: &&lightcraft_lensdb::Profile| mounts.as_ref().is_none_or(|ms| ms.iter().any(|m| made_for(l, m)));
    let mut names: Vec<String> = db.lenses.iter().filter(fits).filter_map(display_name).collect();
    if names.is_empty() && mounts.is_some() {
        names = db.lenses.iter().filter_map(display_name).collect();
    }
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

/// Whether the lens name `model` states a focal range ("18-55mm", "70 - 200 mm"), not one focal length: an aperture
/// range ("f/3.5-5.6") is not one.
fn names_a_zoom(model: &str) -> bool {
    /// The number `s` ends with (spaces after it aside) and what comes before it.
    fn number_before(s: &str) -> Option<(f64, &str)> {
        let s = s.trim_end();
        // (just past the last character that is no part of the number, which may be more than one byte long)
        let start = s.char_indices().rev().find(|(_, c)| !(c.is_ascii_digit() || *c == '.')).map_or(0, |(i, c)| i + c.len_utf8());
        s[start..].parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0).map(|v| (v, &s[..start]))
    }
    let lower = model.to_ascii_lowercase();
    lower.match_indices("mm").any(|(at, _)| {
        number_before(&lower[..at])
            .is_some_and(|(long, rest)| rest.trim_end().strip_suffix(['-', '–']).and_then(number_before).is_some_and(|(short, _)| short < long))
    })
}

/// A photo as [`chosen`] reads a profile for it.
#[derive(Clone, Copy, Debug)]
pub struct ChosenFor<'a> {
    /// The camera's make and model, as the library shows them.
    pub camera: (&'a str, &'a str),
    /// The focal length in mm, when the photo records one.
    pub focal: Option<f64>,
    /// Its 35 mm equivalent, when the file records it: a full-frame body shooting a crop says so this way.
    pub focal_35mm: Option<f64>,
    /// The lens the file names, if any: a full-frame Canon body crops for an APS-C lens without recording it otherwise.
    pub lens: &'a str,
    pub aperture: Option<f64>,
    /// The unoriented, default-cropped image's `w × h`.
    pub size: (f64, f64),
    pub orientation: lightcraft_geom::Orientation,
}

/// The profile named `name` (one of [`choices`]) for the photo `shot` describes, re-expressed after its orientation
/// and marked [`LensSource::Chosen`] (issue #1049). A photo without a focal length takes a prime's (a profile
/// calibrated at one focal length). `Err` says why there is none.
pub fn chosen(db: &LensDb, name: &str, shot: &ChosenFor<'_>) -> Result<EmbeddedLens, String> {
    let ChosenFor { camera: (make, camera), focal, focal_35mm, lens: file_lens, aperture, size: (w, h), orientation } = *shot;
    let cam = camera_of(db, make, camera);
    // the profile [`choices`] listed under this name: the one for the camera's own mount, else for a mount that fits
    // it (in lensfun's order), else any
    let named = |l: &&lightcraft_lensdb::Profile| display_name(l).as_deref() == Some(name);
    // lensfun often lists a lens more than once: as the automatic lookup does (`LensDb::best_lens`), one with a known
    // calibration crop is taken over one without, here the one nearest the camera's crop
    let camera_crop = cam.and_then(|c| c.crop_factor);
    let off = |l: &lightcraft_lensdb::Profile| match (l.crop_factor, camera_crop) {
        (Some(lens), Some(camera)) => (lens - camera).abs(),
        _ => 0.0,
    };
    let best = |mount: Option<&str>| {
        let mut on = db.lenses.iter().filter(named).filter(|l| mount.is_none_or(|m| made_for(l, m))).peekable();
        let first = *on.peek()?;
        on.filter(|l| l.crop_factor.is_some()).min_by(|a, b| off(a).total_cmp(&off(b))).or(Some(first))
    };
    let mounts = mounts_of(db, make, camera).unwrap_or_default();
    let lens = mounts.iter().find_map(|m| best(Some(m))).or_else(|| best(None)).ok_or_else(|| format!("no lens profile named {name}"))?;
    let focal = match focal.filter(|f| f.is_finite() && *f > 0.0) {
        Some(f) => f,
        None => {
            let mut focals =
                lens.distortion.iter().map(|(f, _)| *f).chain(lens.tca.iter().map(|(f, _)| *f)).chain(lens.vignetting.iter().map(|v| v.focal));
            let first = focals.next().ok_or_else(|| format!("{name} has no calibration"))?;
            // a zoom calibrated at one focal length only is still a zoom: its name says so ("18-55mm")
            if focals.any(|f| (f - first).abs() > 1e-6) || lens.models.iter().any(|m| names_a_zoom(m)) {
                return Err("the photo records no focal length, and this lens is a zoom".into());
            }
            first
        }
    };
    // a full-frame body shooting a crop says so by its 35 mm equivalent focal length or its lens
    let crop = frame_crop_factor(cam.and_then(|c| c.crop_factor), focal, focal_35mm, file_lens);
    let shot = Shot { focal, aperture, distance: None, crop_factor: crop, width: w, height: h };
    let corr = lens.correction(&shot).ok_or_else(|| format!("{name} gives no correction for this photo"))?;
    Ok(EmbeddedLens { source: LensSource::Chosen, ..lightcraft_pipeline::optics::reorient_lens(&corr, orientation, w, h) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_geom::Orientation;

    const DB: &str = r#"<lensdatabase>
      <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1.5</cropfactor></camera>
      <lens><maker>Testcam</maker><model>Testcam 18-55mm f/3.5-5.6</model><mount>T</mount><cropfactor>1.5</cropfactor>
        <calibration>
          <distortion model="poly3" focal="18" k1="-0.03" />
          <vignetting model="pa" focal="18" aperture="3.5" distance="1000" k1="-0.4" k2="0" k3="0" />
        </calibration>
      </lens></lensdatabase>"#;

    /// A lens named with a dash that is more than one byte ("24–70mm") is read as a zoom, not a panic on a
    /// character boundary, and so is a number right after any other multi-byte character.
    #[test]
    fn a_lens_name_with_a_multibyte_character_before_its_number_is_read_without_panicking() {
        assert!(names_a_zoom("Testcam EF 24–70mm f/2.8"), "an en dash is a range");
        assert!(names_a_zoom("Testcam 18-55mm"));
        assert!(!names_a_zoom("Testcam ×50mm"), "one focal length behind a multiplication sign");
        assert!(!names_a_zoom("Testcam Ω50mm f/1.4"));
    }

    /// A fit made with one remembered profile is not current for another, and a library with no choices keeps its keys.
    #[test]
    fn the_cache_key_follows_the_remembered_choices() {
        assert_eq!(with_choices(1234, 0), 1234, "no choices, the database's key as it was");
        assert_ne!(with_choices(1234, 7), 1234);
        assert_ne!(with_choices(1234, 7), with_choices(1234, 8), "another choice");
        assert_ne!(with_choices(1234, 7), with_choices(4321, 7), "another database");
        assert_eq!(with_choices(1234, 7), with_choices(1234, 7));
        assert_ne!(with_choices(0, 7), 0, "never the no-database identity");
    }

    #[test]
    fn stamps_say_whether_choices_were_remembered() {
        assert_eq!(stamp_parts("4:00ff"), ("4:00ff", false));
        assert_eq!(stamp_parts("4:00ff:1234"), ("4:00ff", true));
        assert_eq!(stamp_parts(""), ("", false));
    }

    #[test]
    fn public_cache_key_hashes_the_configured_database() {
        const CHILD: &str = "LIGHTCRAFT_TEST_LENS_CACHE_KEY_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = std::env::temp_dir().join(format!("lc-lens-key-wiring-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("lens.xml"), DB).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "lens_profiles::tests::public_cache_key_hashes_the_configured_database", "--nocapture"])
                .env(CHILD, "1")
                .env(ENV, &dir)
                .env("LIGHTCRAFT_CAMERA_PROFILES", &dir)
                .env("LIGHTCRAFT_CONFIG_DIR", &dir)
                .output()
                .unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let loaded = database().expect("fixture database was loaded by the public loader");
        assert_eq!(*loaded, LensDb::parse(DB).unwrap());
        assert_ne!(cache_key(), 0, "configured nonempty database cannot use the no-database identity");
        assert_eq!(cache_key(), cache_key_for(Some(&loaded)), "public lens key hashes the actual loaded snapshot");
        let first = cache_key();
        let file = PathBuf::from(std::env::var_os(ENV).unwrap()).join("lens.xml");
        std::fs::write(&file, DB.replace("-0.03", "-0.05")).unwrap();
        assert_eq!(cache_key(), first, "files alone do not mutate the loaded snapshot");
        replaced();
        let replacement = cache_key();
        assert_ne!(replacement, first, "a runtime replacement invalidates the fitted look");
        assert_eq!(cache_key_for(Some(&loaded)), first, "the previous snapshot stays immutable");
        std::fs::write(&file, DB).unwrap();
        reload();
        assert_eq!(cache_key(), first, "identical semantic data restores the same identity");
        std::fs::remove_file(&file).unwrap();
        reload();
        assert_eq!(cache_key(), 0, "removing the database restores the no-database identity");
    }

    #[test]
    fn lookup_retries_preserve_the_installed_database_cache_identity() {
        let db = LensDb::parse(
            r#"<lensdatabase><camera><maker>Test</maker><model>Body</model><mount>T</mount>
            <cropfactor>1</cropfactor></camera></lensdatabase>"#,
        )
        .unwrap();
        // The on-disk preview key before the new lookup rules, for one body and no lenses.
        let old =
            lightcraft_preview::Hasher128::new().str("lens-db-v2").u64(1).str("Test").str("Body").str("T").u64(1.0_f64.to_bits()).u64(0).finish().0
                as u64;
        assert_eq!(cache_key_for(Some(&db)), old);
        assert_ne!(stamp(&db), format!("2:{old:016x}"), "old misses need another lookup");
    }

    #[test]
    fn database_identity_tracks_loaded_geometry_not_xml_formatting() {
        let db = LensDb::parse(DB).unwrap();
        let key = cache_key_for(Some(&db));
        assert_ne!(key, cache_key_for(None), "installing a database invalidates no-database fits");
        assert_eq!(key, cache_key_for(Some(&LensDb::parse(&DB.replace("<camera>", "\n  <camera> ")).unwrap())));
        let changed = LensDb::parse(&DB.replace("-0.03", "-0.05")).unwrap();
        assert_ne!(key, cache_key_for(Some(&changed)), "equal-length calibration changes matter");
        assert_eq!(key, cache_key_for(Some(&db)), "an already-loaded snapshot stays unchanged");
        let mut changed = db.clone();
        changed.cameras[0].mount = "other-fixed-mount".into();
        assert_ne!(key, cache_key_for(Some(&changed)), "camera matching affects the fit too");
        changed = db.clone();
        changed.lenses[0].aspect_ratio = 2.0;
        assert_ne!(key, cache_key_for(Some(&changed)), "calibration frame changes matter");
        changed = db.clone();
        changed.lenses[0].vignetting[0].model.k1 = -0.8;
        assert_ne!(key, cache_key_for(Some(&changed)), "vignetting is a fit dependency");
    }

    #[test]
    fn database_identity_uses_the_loaders_sorted_file_order() {
        let dir = std::env::temp_dir().join(format!("lc-lens-identity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let changed = DB.replace("-0.03", "-0.05");
        std::fs::write(dir.join("b.xml"), &changed).unwrap();
        std::fs::write(dir.join("a.xml"), DB).unwrap();
        let first = LensDb::load_dir(&dir).unwrap().0;
        std::fs::remove_file(dir.join("a.xml")).unwrap();
        std::fs::remove_file(dir.join("b.xml")).unwrap();
        std::fs::write(dir.join("a.xml"), DB).unwrap();
        std::fs::write(dir.join("b.xml"), &changed).unwrap();
        let second = LensDb::load_dir(&dir).unwrap().0;
        assert_eq!(cache_key_for(Some(&first)), cache_key_for(Some(&second)), "directory enumeration order is irrelevant");
        let mut reversed = first.clone();
        reversed.lenses.reverse();
        assert_ne!(cache_key_for(Some(&first)), cache_key_for(Some(&reversed)), "tie-breaking profile order matters");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn meta() -> lightcraft_meta::Metadata {
        lightcraft_meta::Metadata {
            make: Some("Testcam".into()),
            model: Some("TC-1".into()),
            lens_model: Some("18-55mm F3.5-5.6".into()),
            focal_length: Some(18.0),
            f_number: Some(3.5),
            ..Default::default()
        }
    }

    /// The log says where the database was read from and what it holds, and warns when it holds no lenses (#2511).
    #[test]
    fn the_log_names_the_folder_and_what_it_holds() {
        let dir = Path::new("/lensfun/db");
        let (level, line) = summary(dir, ENV, &LensDb::parse(DB).unwrap());
        assert_eq!(level, log::Level::Info);
        assert!(line.contains("lenses 1, cameras 1") && line.contains("/lensfun/db") && line.contains(ENV), "{line}");
        let (level, line) = summary(dir, "downloaded", &LensDb::parse("<lensdatabase></lensdatabase>").unwrap());
        assert_eq!(level, log::Level::Warn);
        assert!(line.contains("no lenses") && line.contains("downloaded") && line.contains("lenses 0, cameras"), "{line}");
    }

    #[test]
    fn unnamed_fixed_lens_requires_unique_exact_lowercase_mount() {
        let mut db = LensDb::parse(DB).unwrap();
        db.cameras[0].mount = "compact-tc1".into();
        db.lenses[0].mounts = vec!["compact-tc1".into()];
        let unnamed = lightcraft_meta::Metadata { lens_model: None, lens_spec: None, ..meta() };
        let at = |db: &LensDb, m: &lightcraft_meta::Metadata| lookup(db, m, 6000.0, 4000.0, Orientation::Normal);
        let expected = at(&db, &meta()).unwrap();
        assert_eq!(at(&db, &unnamed), Some(expected));
        // the Optics panel names the profile a file that names no lens got
        assert_eq!(profile_name(&db, "Testcam TC-1", "").as_deref(), Some("Testcam 18-55mm f/3.5-5.6"));
        let mut changed = db.clone();
        changed.lenses.push(changed.lenses[0].clone());
        assert!(at(&changed, &unnamed).is_none(), "duplicate profiles are ambiguous");
        assert_eq!(at(&changed, &meta()), Some(expected), "named route keeps existing behaviour");
        changed = db.clone();
        changed.lenses[0].mounts = vec!["Compact-tc1".into()];
        assert!(at(&changed, &unnamed).is_none(), "mount identity is case sensitive");
        changed.lenses[0].mounts = vec!["compact-other".into()];
        assert!(at(&changed, &unnamed).is_none(), "another fixed mount is not compatible");
        changed.lenses[0].mounts.clear();
        assert!(at(&changed, &unnamed).is_none(), "missing mount is not an identity");
        for mount in ["Interchangeable", "", "1fixed"] {
            changed = db.clone();
            changed.cameras[0].mount = mount.into();
            changed.lenses[0].mounts = vec![mount.into()];
            assert!(at(&changed, &unnamed).is_none(), "only lowercase initial fixed mounts qualify: {mount}");
        }
        changed = db.clone();
        changed.cameras.clear();
        assert!(at(&changed, &unnamed).is_none(), "no camera means no fixed mount");
        let specified = lightcraft_meta::Metadata { lens_spec: Some([18.0, 55.0, 3.5, 5.6]), ..unnamed };
        assert_eq!(at(&db, &specified), Some(expected), "the mount identifies the lens, also when its profile is named by focal length");
        for spec in [[100.0, 400.0, 4.5, 5.6], [18.0, 55.0, 2.8, 4.0], [18.0, 18.0, 3.5, 3.5], [18.0, 55.0, 3.5, 3.5]] {
            let misfit = lightcraft_meta::Metadata { lens_spec: Some(spec), ..specified.clone() };
            assert!(at(&db, &misfit).is_none(), "unmatched specification does not fall back to a fixed mount: {spec:?}");
        }
        // a specification with an unknown value is no specification: the mount's only profile, as without the tag
        for spec in [[18.0, 55.0, 0.0, 0.0], [0.0; 4]] {
            let incomplete = lightcraft_meta::Metadata { lens_spec: Some(spec), ..specified.clone() };
            assert_eq!(at(&db, &incomplete), Some(expected), "{spec:?}");
        }
        let wrongly_named = lightcraft_meta::Metadata { lens_model: Some("Unknown 1000mm".into()), ..meta() };
        assert!(at(&db, &wrongly_named).is_none(), "unmatched lens name does not fall back");
        assert!(profile_name(&db, "Testcam TC-1", "Unknown 1000mm").is_none());
    }

    #[test]
    fn exif_lens_is_found_and_converted() {
        let db = LensDb::parse(DB).unwrap();
        let lens = lookup(&db, &meta(), 6000.0, 4000.0, Orientation::Normal).unwrap();
        assert!(lens.warp.is_some() && lens.vignette.is_some());
        assert_eq!(lens.source, LensSource::Database, "the Optics panel says where it came from");
        assert_eq!(profile_name(&db, "Testcam TC-1", "18-55mm F3.5-5.6").as_deref(), Some("Testcam 18-55mm f/3.5-5.6"));
        assert_eq!(profile_name(&db, "Testcam TC-1", "70-200mm F4"), None);
        let rotated = lookup(&db, &meta(), 6000.0, 4000.0, Orientation::Rotate90).unwrap();
        assert_eq!(rotated.warp.unwrap().center, lightcraft_geom::Point::new(0.5, 0.5));
        // no lens name, no focal length, an unknown lens: nothing
        assert!(lookup(&db, &lightcraft_meta::Metadata { lens_model: None, ..meta() }, 6000.0, 4000.0, Orientation::Normal).is_none());
        assert!(lookup(&db, &lightcraft_meta::Metadata { focal_length: None, ..meta() }, 6000.0, 4000.0, Orientation::Normal).is_none());
        let other = lightcraft_meta::Metadata { lens_model: Some("70-200mm F4".into()), ..meta() };
        assert!(lookup(&db, &other, 6000.0, 4000.0, Orientation::Normal).is_none());
    }

    /// A Nikon DSLR raw names no lens, only its specification (maker note `0x0084`): it is looked up by the name
    /// built from it, and only a profile named exactly that is used, never another maker's lens that merely shares
    /// the focal range and aperture.
    #[test]
    fn lens_specification_needs_a_profile_named_by_it() {
        let nikon = lightcraft_meta::Metadata { lens_model: None, lens_spec: Some([18.0, 55.0, 3.5, 5.6]), ..meta() };
        let at = |db: &LensDb| lookup(db, &nikon, 6000.0, 4000.0, Orientation::Normal);
        // "Testcam 18-55mm f/3.5-5.6" fits the specification, but so would any maker's 18-55 f/3.5-5.6: refused
        assert!(at(&LensDb::parse(DB).unwrap()).is_none());
        let aliased = LensDb::parse(
            &DB.replace("<model>Testcam 18-55mm f/3.5-5.6</model>", "<model>Testcam 18-55mm f/3.5-5.6</model><model>18-55mm f/3.5-5.6</model>"),
        )
        .unwrap();
        let lens = at(&aliased).unwrap();
        assert!(lens.warp.is_some() && lens.vignette.is_some());
        assert_eq!(Some(lens), lookup(&aliased, &meta(), 6000.0, 4000.0, Orientation::Normal), "same profile as by its name");
        // a lens model, when the file has one, still decides
        let named_other = lightcraft_meta::Metadata { lens_model: Some("70-200mm F4".into()), ..nikon.clone() };
        assert!(lookup(&aliased, &named_other, 6000.0, 4000.0, Orientation::Normal).is_none());
    }

    /// A compact's raw may name no lens at all: a PowerShot G7 X CR2 has neither a lens model nor a lens
    /// specification. The database gives the built-in lens the camera's own mount, and that is enough to find it
    /// (issue #3855). A specification, when the file has one, picks among several profiles on that mount.
    #[test]
    fn a_compact_that_names_no_lens_gets_its_built_in_lens() {
        const COMPACT: &str = r#"<lensdatabase>
          <camera><maker>Testcam</maker><model>Testcam Compact C1</model><mount>testcamC1</mount><cropfactor>2.7</cropfactor></camera>
          <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1.5</cropfactor></camera>
          <lens><maker>Testcam</maker><model>Testcam Compact C1 &amp; compatibles</model><model lang="en">fixed lens</model>
            <mount>testcamC1</mount><cropfactor>2.7</cropfactor>
            <calibration>
              <distortion model="poly3" focal="8.8" k1="-0.03" />
              <distortion model="poly3" focal="36.8" k1="0.004" />
            </calibration>
          </lens>
          <lens><maker>Testcam</maker><model>Testcam 18-55mm f/3.5-5.6</model><mount>T</mount><cropfactor>1.5</cropfactor>
            <calibration><distortion model="poly3" focal="18" k1="-0.03" /></calibration>
          </lens></lensdatabase>"#;
        let db = LensDb::parse(COMPACT).unwrap();
        let compact = lightcraft_meta::Metadata {
            make: Some("Testcam".into()),
            model: Some("Testcam Compact C1".into()),
            lens_model: None,
            lens_spec: None,
            focal_length: Some(8.8),
            f_number: Some(4.0),
            ..Default::default()
        };
        let at = |db: &LensDb, m: &lightcraft_meta::Metadata| lookup(db, m, 5472.0, 3648.0, Orientation::Normal);
        let lens = at(&db, &compact).expect("the camera's built-in lens");
        assert!(lens.warp.is_some());
        assert_eq!(lens.source, LensSource::Database);
        // the same profile when the file records only the lens's specification
        let with_spec = lightcraft_meta::Metadata { lens_spec: Some([8.8, 36.8, 1.8, 2.8]), ..compact.clone() };
        assert_eq!(at(&db, &with_spec), Some(lens));
        // a body with interchangeable lenses that names none still gets nothing: any of its mount's lenses could be on it
        let body = lightcraft_meta::Metadata { model: Some("TC-1".into()), focal_length: Some(18.0), ..compact.clone() };
        assert!(at(&db, &body).is_none());
        // nor does a camera the database doesn't list
        let unknown = lightcraft_meta::Metadata { model: Some("Testcam Compact C9".into()), ..compact.clone() };
        assert!(at(&db, &unknown).is_none());
        // two profiles on the compact's mount: the specification's focal range decides, and without one neither is taken
        let second = r#"<lens><maker>Testcam</maker><model>Testcam Compact C1 with tele converter</model><mount>testcamC1</mount>
            <cropfactor>2.7</cropfactor><calibration><distortion model="poly3" focal="62" k1="0.01" /></calibration></lens></lensdatabase>"#;
        let two = LensDb::parse(&COMPACT.replace("</lensdatabase>", second)).unwrap();
        assert_eq!(two.lenses.len(), 3);
        assert_eq!(at(&two, &with_spec), at(&db, &with_spec));
        assert!(at(&two, &compact).is_none());
    }

    /// A compact's raw that records only its lens's specification ("28 mm f/2.8") gets its built-in lens. Another
    /// maker's 28mm f/2.8 on another mount scores high by name, but the Optics panel names the profile the file got.
    #[test]
    fn a_compacts_specification_names_its_built_in_lens_not_another_makers() {
        const DB2: &str = r#"<lensdatabase>
          <camera><maker>Testcam</maker><model>Compact C2</model><mount>testcamC2</mount><cropfactor>2.7</cropfactor></camera>
          <lens><maker>Otherco</maker><model>Otherco 28mm f/2.8</model><mount>Otherco X</mount><cropfactor>1</cropfactor>
            <calibration><distortion model="poly3" focal="28" k1="0.02" /></calibration></lens>
          <lens><maker>Testcam</maker><model>Compact C2 &amp; compatibles</model><mount>testcamC2</mount><cropfactor>2.7</cropfactor>
            <calibration><distortion model="poly3" focal="28" k1="-0.03" /></calibration></lens></lensdatabase>"#;
        let db = LensDb::parse(DB2).unwrap();
        let spec = [28.0, 28.0, 2.8, 2.8];
        let name = lightcraft_meta::lens_spec_name(spec).unwrap();
        let file = lightcraft_meta::Metadata {
            make: Some("Testcam".into()),
            model: Some("Compact C2".into()),
            lens_spec: Some(spec),
            focal_length: Some(28.0),
            f_number: Some(2.8),
            ..Default::default()
        };
        let mut built_in_only = db.clone();
        built_in_only.lenses.retain(|l| l.maker != "Otherco");
        let applied = lookup(&db, &file, 6000.0, 4000.0, Orientation::Normal);
        assert!(applied.is_some());
        assert_eq!(applied, lookup(&built_in_only, &file, 6000.0, 4000.0, Orientation::Normal), "the file gets the built-in lens");
        assert_eq!(profile_name(&db, "Testcam Compact C2", &name).as_deref(), Some("Testcam Compact C2 & compatibles"));
    }

    /// A Sony RX100 II ARW names no lens model; lensfun files its lens under the camera's own mount
    /// (`sonyRX100II`). The file's EXIF spells the maker `SONY`, and it may or may not record the lens's
    /// specification: either way the built-in lens is found.
    #[test]
    fn an_rx100_ii_raw_gets_its_built_in_lens() {
        const RX100: &str = r#"<lensdatabase>
          <camera><maker>Sony</maker><model>DSC-RX100M2</model><mount>sonyRX100II</mount><cropfactor>2.73</cropfactor></camera>
          <lens><maker>Sony</maker><model>DSC-RX100 II &amp; compatibles</model><mount>sonyRX100II</mount><cropfactor>2.73</cropfactor>
            <calibration>
              <distortion model="poly3" focal="10.4" k1="-0.02" />
              <distortion model="poly3" focal="37.1" k1="0.003" />
            </calibration>
          </lens></lensdatabase>"#;
        let db = LensDb::parse(RX100).unwrap();
        let no_lens = lightcraft_meta::Metadata {
            make: Some("SONY".into()),
            model: Some("DSC-RX100M2".into()),
            focal_length: Some(10.4),
            f_number: Some(1.8),
            ..Default::default()
        };
        let with_spec = lightcraft_meta::Metadata { lens_spec: Some([10.4, 37.1, 1.8, 4.9]), ..no_lens.clone() };
        for m in [&no_lens, &with_spec] {
            let lens = lookup(&db, m, 5472.0, 3648.0, Orientation::Normal).expect("the RX100 II's built-in lens");
            assert_eq!(lens.source, LensSource::Database);
            assert!(lens.warp.is_some());
        }
    }

    /// A full-frame body in APS-C / Super 35 mode (an ILCE-1M2 at 70 mm records 105 mm equivalent) frames only the
    /// middle of the image circle: the profile is applied at the frame's crop factor, not the body's, so the crop's
    /// corners don't get the full frame's corner correction.
    #[test]
    fn in_camera_crop_mode_uses_the_frames_crop_factor() {
        let db = LensDb::parse(
            r#"<lensdatabase>
              <camera><maker>Sony</maker><model>ILCE-1M2</model><mount>Sony E</mount><cropfactor>1</cropfactor></camera>
              <lens><maker>Sigma</maker><model>24-70mm F2.8 DG DN | Art 019</model><mount>Sony E</mount><cropfactor>1.0</cropfactor>
                <calibration>
                  <distortion model="ptlens" focal="70" a="0.0019947" b="0.0035263" c="0.0005016" />
                  <vignetting model="pa" focal="70" aperture="2.8" distance="1000" k1="-0.4" k2="0" k3="0" />
                </calibration>
              </lens></lensdatabase>"#,
        )
        .unwrap();
        let m = |f35: Option<f64>| lightcraft_meta::Metadata {
            make: Some("SONY".into()),
            model: Some("ILCE-1M2".into()),
            lens_model: Some("24-70mm F2.8 DG DN | Art 019".into()),
            focal_length: Some(70.0),
            focal_length_35mm: f35,
            f_number: Some(2.8),
            ..Default::default()
        };
        let at = |crop: f64, w: f64, h: f64| {
            let shot = Shot { focal: 70.0, aperture: Some(2.8), distance: None, crop_factor: Some(crop), width: w, height: h };
            EmbeddedLens { source: LensSource::Database, ..db.lenses[0].correction(&shot).unwrap() }
        };
        let aps_c = lookup(&db, &m(Some(105.0)), 5616.0, 3744.0, Orientation::Normal).unwrap();
        assert_eq!(aps_c, at(1.5, 5616.0, 3744.0));
        assert_ne!(aps_c, at(1.0, 5616.0, 3744.0), "the crop is not corrected as a full frame");
        // full frame, a 35 mm equivalent rounded off by a millimetre, or none at all: the body's crop factor
        for f35 in [Some(70.0), Some(71.0), None] {
            assert_eq!(lookup(&db, &m(f35), 8640.0, 5760.0, Orientation::Normal).unwrap(), at(1.0, 8640.0, 5760.0), "{f35:?}");
        }
        assert_eq!(frame_crop_factor(None, 70.0, Some(105.0), ""), Some(1.5), "no body in the database: the 35 mm equivalent's");
        assert_eq!(frame_crop_factor(Some(1.0), 0.0, Some(105.0), ""), Some(1.0), "a hostile focal length is ignored");
    }

    /// A full-frame Canon body crops for an EF-S or RF-S lens and records no 35 mm equivalent: the profile is applied
    /// at the crop's size, for the automatic lookup and a profile chosen by hand alike. A full-frame lens on the same
    /// body keeps the body's crop factor, also when its profile was measured on an APS-C body (issue #7048).
    #[test]
    fn a_canon_aps_c_lens_on_a_full_frame_body_uses_the_crops_factor() {
        let calibration = r#"<cropfactor>1.611</cropfactor><calibration>
            <vignetting model="pa" focal="135" aperture="7.1" distance="1000" k1="0.0778" k2="-0.3676" k3="-0.0283" />
          </calibration>"#;
        let db = LensDb::parse(&format!(
            r#"<lensdatabase>
              <mount><name>Canon RF</name><compat>Canon EF</compat><compat>Canon EF-S</compat></mount>
              <camera><maker>Canon</maker><model>Canon EOS RP</model><mount>Canon RF</mount><cropfactor>1</cropfactor></camera>
              <lens><maker>Canon</maker><model>Canon EF-S 55-250mm f/4-5.6 IS STM</model><mount>Canon EF-S</mount>{calibration}</lens>
              <lens><maker>Canon</maker><model>Canon EF 70-300mm f/4-5.6L IS USM</model><mount>Canon EF</mount>{calibration}</lens>
            </lensdatabase>"#
        ))
        .unwrap();
        let at = |lens: usize, crop: f64| {
            let shot = Shot { focal: 135.0, aperture: Some(7.1), distance: None, crop_factor: Some(crop), width: 3888.0, height: 2592.0 };
            db.lenses[lens].correction(&shot).and_then(|l| l.vignette).unwrap()
        };
        for (file_lens, profile, crop) in [("EF-S55-250mm f/4-5.6 IS STM", 0, CANON_APS_C_CROP), ("EF70-300mm f/4-5.6L IS USM", 1, 1.0)] {
            let m = lightcraft_meta::Metadata {
                make: Some("Canon".into()),
                model: Some("Canon EOS RP".into()),
                lens_model: Some(file_lens.into()),
                focal_length: Some(135.0),
                f_number: Some(7.1),
                ..Default::default()
            };
            let found = lookup(&db, &m, 3888.0, 2592.0, Orientation::Normal).unwrap_or_else(|| panic!("{file_lens} is in the database"));
            assert_eq!(found.vignette, Some(at(profile, crop)), "{file_lens}");
            let shot = ChosenFor {
                camera: ("Canon", "Canon EOS RP"),
                focal: Some(135.0),
                focal_35mm: None,
                lens: file_lens,
                aperture: Some(7.1),
                size: (3888.0, 2592.0),
                orientation: Orientation::Normal,
            };
            let picked = chosen(&db, &db.lenses[profile].models[0], &shot).unwrap();
            assert_eq!(picked.vignette, found.vignette, "{file_lens}, chosen by hand");
        }
        let crop = |camera: f64, f35: Option<f64>, lens: &str| frame_crop_factor(Some(camera), 18.0, f35, lens);
        assert_eq!(crop(1.0, None, "RF-S18-45mm F4.5-6.3 IS STM"), Some(CANON_APS_C_CROP));
        assert_eq!(crop(1.622, None, "RF-S18-45mm F4.5-6.3 IS STM"), Some(1.622), "an APS-C body keeps its own");
        assert_eq!(crop(1.0, Some(18.0), "EF-S18-55mm f/3.5-5.6"), Some(1.0), "a recorded 35 mm equivalent decides");
    }

    #[test]
    fn unknown_camera_crop_uses_exif_equivalent_without_full_frame_assumption() {
        for crop in [
            "",
            "<cropfactor/>",
            "<cropfactor>bad</cropfactor>",
            "<cropfactor>NaN</cropfactor>",
            "<cropfactor>inf</cropfactor>",
            "<cropfactor>0.049</cropfactor>",
            "<cropfactor>21</cropfactor>",
        ] {
            let xml = DB.replacen("<cropfactor>1.5</cropfactor>", crop, 1).replace("-0.03", "-0.003").replace("-0.4", "-0.04");
            let db = LensDb::parse(&xml).unwrap();
            // A below-1 crop exposes the old synthetic 1.0 body: the 10% crop-mode policy would keep it.
            let m = lightcraft_meta::Metadata { focal_length_35mm: Some(17.1), ..meta() };
            let expected = db.lenses[0]
                .correction(&Shot { focal: 18.0, aperture: Some(3.5), distance: None, crop_factor: Some(17.1 / 18.0), width: 6000.0, height: 4000.0 })
                .map(|lens| EmbeddedLens { source: LensSource::Database, ..lens })
                .unwrap();
            assert_eq!(lookup(&db, &m, 6000.0, 4000.0, Orientation::Normal).unwrap(), expected, "{crop}");
            let fallback = db.lenses[0]
                .correction(&Shot { focal: 18.0, aperture: Some(3.5), distance: None, crop_factor: None, width: 6000.0, height: 4000.0 })
                .map(|lens| EmbeddedLens { source: LensSource::Database, ..lens })
                .unwrap();
            assert_eq!(lookup(&db, &meta(), 6000.0, 4000.0, Orientation::Normal).unwrap(), fallback, "no equivalent: {crop}");
        }
    }

    /// The database that was found is reported: how many files it holds and how many profiles they carry, so a
    /// directory that was pointed at but holds nothing (or holds profiles that never match a photo) is visible in
    /// the log instead of passing unnoticed. The database is read from the environment and kept for the process,
    /// so the check runs in a child process of this test binary.
    #[test]
    fn lens_database_summary_reports_files_and_profiles() {
        let dir = std::env::temp_dir().join(format!("lc-lens-summary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.xml"), DB).unwrap();
        std::fs::write(dir.join("two.xml"), DB.replace("Testcam 18-55mm f/3.5-5.6", "Testcam 24-70mm f/2.8")).unwrap();
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args(["--exact", "lens_profiles::tests::lens_database_summary_child", "--ignored", "--test-threads=1", "--nocapture"])
            .env(ENV, &dir)
            .env("LIGHTCRAFT_LOG", "trace")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "the child process failed: {stderr}");
        let logged: Vec<&str> = stderr.lines().filter(|l| l.starts_with("lightcraft: ")).collect();
        assert!(!logged.is_empty(), "the database was read without a word in the log: {stderr}");
        let summary = logged.iter().find(|l| l.contains("lens database:")).expect("the lens database summary line was not logged");
        let mut counts = summary.split_whitespace().filter_map(|t| t.trim_end_matches(',').parse::<usize>().ok());
        assert_eq!(counts.next(), Some(2), "expected 2 files in the lens database summary: {summary}");
        assert_eq!(counts.next(), Some(2), "expected 2 profiles in the lens database summary: {summary}");
    }

    /// Run by [`lens_database_summary_reports_files_and_profiles`] in a child process: read the database the
    /// environment points at, so its summary reaches the log the parent reads.
    #[test]
    #[ignore = "helper process for lens_database_summary_reports_files_and_profiles"]
    fn lens_database_summary_child() {
        crate::logging::install("lightcraft");
        let _ = database();
    }

    /// A synthetic grid recorded through the profile's barrel distortion comes out of the pipeline's geometry
    /// stage with straight lines.
    #[test]
    fn pipeline_straightens_a_distorted_grid() {
        let db = LensDb::parse(DB).unwrap();
        let profile = &db.lenses[0];
        let (w, h) = (600usize, 400usize);
        let lens = lookup(&db, &meta(), w as f64, h as f64, Orientation::Normal).unwrap();
        // record the grid: each sensor pixel sees the scene point whose distorted position it is
        let n = h as f64 / 2.0;
        let undistort = |x: f64, y: f64| {
            let (dx, dy) = ((x - w as f64 / 2.0) / n, (y - h as f64 / 2.0) / n);
            let rd = dx.hypot(dy);
            let (mut lo, mut hi) = (0.0, 3.0);
            for _ in 0..60 {
                let mid = (lo + hi) / 2.0;
                if mid * profile.distortion_ratio(18.0, mid) < rd {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let s = if rd > 0.0 { lo / rd } else { 1.0 };
            (w as f64 / 2.0 + dx * s * n, h as f64 / 2.0 + dy * s * n)
        };
        // horizontal scene lines every 50 px (2 px wide, dark on light)
        let line = |v: f64| if v.rem_euclid(50.0) < 2.0 { 0.02f32 } else { 0.8 };
        let src = lightcraft_raster::Rgb32f::from_fn(w, h, |x, y| {
            let (_, sy) = undistort(x as f64 + 0.5, y as f64 + 0.5);
            [line(sy); 3]
        });
        // the dark row nearest y = 51 in each column, sub-pixel (centroid of darkness), as rendered
        let line_rows = |img: &lightcraft_raster::Rgba8| -> Vec<f64> {
            (20..w - 20)
                .step_by(10)
                .map(|x| {
                    let (mut sw, mut swy) = (0.0, 0.0);
                    for y in 35..70 {
                        let d = 255.0 - img.get(x, y)[1] as f64;
                        if d > 60.0 {
                            sw += d;
                            swy += d * (y as f64 + 0.5);
                        }
                    }
                    swy / sw.max(1e-9)
                })
                .collect()
        };
        let spread = |rows: &[f64]| rows.iter().cloned().fold(f64::MIN, f64::max) - rows.iter().cloned().fold(f64::MAX, f64::min);
        let req = lightcraft_pipeline::RenderRequest::fit(w, h);
        let mut s = lightcraft_develop::DevelopSettings::default();
        let info = lightcraft_pipeline::SourceInfo { lens: Some(lens), ..Default::default() };
        let before = spread(&line_rows(&lightcraft_pipeline::render(&src, &info, &s, &req).image));
        s.optics.lens_profile = true;
        let after = spread(&line_rows(&lightcraft_pipeline::render(&src, &info, &s, &req).image));
        assert!(before > 2.0, "the recorded line is curved: {before} px");
        // 8-bit output and a 2 px line: the centroid measurement itself is good to about a pixel
        assert!(after < 1.0 && after < before / 8.0, "corrected line bent by {after} px (uncorrected {before})");
    }
}
