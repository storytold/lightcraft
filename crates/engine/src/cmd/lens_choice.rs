//! Choosing a photo's lens profile by hand (issue #1049): for a lens the file doesn't name, or names in a way the lens
//! database doesn't recognise, the user picks the profile from the database. The choice is kept as the photo's lens
//! correction ([`LensSource::Chosen`]): Reload from Disk and a database lookup leave it alone, and a render prefers it
//! to the file's own correction. The photo's Lens field takes the profile's name, so the Optics panel, the Lens column
//! and the Lens filter say which lens it is. One undo step.

use lightcraft_catalog::{Op, PhotoId, Source};
use lightcraft_develop::LensSource;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_active, has_selection};
use crate::{Result, Session};

/// The photo `id` asks about, else the active one.
fn photo_of(s: &Session, p: &Value, c: &str) -> Result<PhotoId> {
    match super::photo_id(p, c)? {
        Some(id) if s.catalog.photo(id).is_some() => Ok(id),
        Some(id) => Err(bad(c, format!("no such photo {}", id.0))),
        None => s.active().ok_or_else(|| bad(c, "no photo")),
    }
}

/// `lens.profiles`: the profiles the photo's camera can choose from, and the one it has.
fn profiles(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "lens.profiles";
    let id = photo_of(s, p, C)?;
    let ph = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?;
    let Some(db) = crate::lens_profiles::database() else {
        return Ok(json!({"profiles": [], "chosen": null, "database": false}));
    };
    let chosen = ph.embedded_lens.as_ref().is_some_and(|l| l.source == LensSource::Chosen).then(|| ph.meta.lens.clone());
    Ok(json!({"profiles": crate::lens_profiles::choices(&db, &ph.meta.make, &ph.meta.camera), "chosen": chosen, "database": true}))
}

/// The ops that give photo `id` (and its virtual copies) the profile `name` from `db`, for its file as `info` (a fresh
/// probe, which also gives the 35 mm equivalent focal length) reads it: the chosen correction, the Lens field naming
/// it, and Enable Lens Corrections on. `Err` says why the photo can't have it.
pub(crate) fn ops_for(
    s: &Session,
    id: PhotoId,
    db: &lightcraft_lensdb::LensDb,
    name: &str,
    info: &crate::media::ProbeInfo,
) -> std::result::Result<Vec<Op>, String> {
    let ph = s.catalog.photo(id).ok_or("no such photo")?;
    if !ph.develops_raw() {
        return Err("not a raw".into());
    }
    let o = info.orientation.unwrap_or_default();
    let (w, h) = if o.swaps_axes() { (info.height, info.width) } else { (info.width, info.height) };
    let focal = info.meta.focal_mm.or(ph.meta.focal_mm).map(f64::from);
    let aperture = info.meta.aperture.or(ph.meta.aperture).map(f64::from);
    let shot = crate::lens_profiles::ChosenFor {
        camera: (&ph.meta.make, &ph.meta.camera),
        focal,
        focal_35mm: info.focal_length_35mm.filter(|f| f.is_finite() && *f > 0.0),
        lens: &info.meta.lens,
        aperture,
        size: (f64::from(w.max(1)), f64::from(h.max(1))),
        orientation: o,
    };
    let lens = crate::lens_profiles::chosen(db, name, &shot)?;
    let mut ops = Vec::new();
    // the photo and its virtual copies share the file and the lens (a copy relinked to a file of its own doesn't)
    for f in std::iter::once(&**ph).chain(s.catalog.photos().filter(|c| c.copy_of == Some(id) && c.source == ph.source && !c.deleted).map(|c| &**c)) {
        ops.push(Op::SetEmbeddedLens { id: f.id, lens: Some(Box::new(lens)) });
        if f.meta.lens != name {
            let mut meta = f.meta.clone();
            meta.lens = name.to_string();
            ops.push(Op::SetMeta { id: f.id, meta: Box::new(meta) });
        }
        if !f.develop.optics.lens_profile {
            let mut d = (*f.develop).clone();
            d.optics.lens_profile = true;
            ops.push(Op::SetDevelop { id: f.id, settings: std::sync::Arc::new(d), label: "Lens Corrections".into(), edited: Some((s.clock)()) });
        }
    }
    Ok(ops)
}

/// `photo.chooseLensProfile`: every target raw gets the profile named `lens`, read for its own size, orientation and
/// focal length (its file's header is read, as Reload from Disk does).
fn choose(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.chooseLensProfile";
    let name = p
        .get("lens")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| bad(C, "`lens` names a profile from lens.profiles"))?;
    // the photos a call names are checked first: one that isn't in the library is an error, whatever else is missing
    let targets = s.targets(p)?;
    if let Some(gone) = targets.iter().find(|id| s.catalog.photo(**id).is_none()) {
        return Err(bad(C, format!("no such photo {}", gone.0)));
    }
    let db = crate::lens_profiles::database().ok_or_else(|| bad(C, "there is no lens database (Settings → General → Lens profiles)"))?;
    choose_from(s, &db, name, &targets)
}

/// [`choose`] with the lens database `db`: gives each of `targets` (photos the library has) the profile `name`.
pub(crate) fn choose_from(s: &mut Session, db: &lightcraft_lensdb::LensDb, name: &str, targets: &[PhotoId]) -> Result<Value> {
    const C: &str = "photo.chooseLensProfile";
    let probe = s.media.file_probe.clone().ok_or_else(|| bad(C, "this session can't read files"))?;
    s.end_interaction()?;
    // a virtual copy is chosen for through its original, which shares its file: the original and all its copies get
    // the profile, each once (a copy relinked to a file of its own stands alone); a photo that can't have it is
    // reported by the id the call named. A deleted copy gets nothing and stands for nobody.
    let mut skipped = Vec::new();
    let mut originals: Vec<(PhotoId, PhotoId)> = Vec::new();
    for &id in targets {
        let Some(ph) = s.catalog.photo(id) else { continue };
        if ph.deleted && ph.copy_of.is_some() {
            skipped.push(json!({"id": id.0, "why": "it is in Recently Deleted"}));
            continue;
        }
        let original = match ph.copy_of.and_then(|o| s.catalog.photo(o)) {
            Some(o) if o.source == ph.source => o.id,
            _ => id,
        };
        if !originals.iter().any(|(o, _)| *o == original) {
            originals.push((original, id));
        }
    }
    let mut ops = Vec::new();
    let mut chosen = Vec::new();
    // what is remembered for the next photo of the camera and lens a file only names by specification
    let mut keys = Vec::new();
    for (id, named) in originals {
        // a Local photo (browsed, not in the library) is edited in place too, so its file counts; a deleted one doesn't
        let path = match s.catalog.photo(id).map(|p| match &p.source {
            Source::File { path } if !p.deleted => Some(path),
            _ => None,
        }) {
            Some(Some(path)) => path.to_string(),
            Some(None) => {
                skipped.push(json!({"id": named.0, "why": "its file isn't available"}));
                continue;
            }
            None => continue,
        };
        let got = match crate::import::probe_with(&probe, std::slice::from_ref(&path)).pop() {
            Some(Ok(info)) => {
                let got = ops_for(s, id, db, name, &info);
                // only a file that names no lens model: a model that merely looks like a specification is a name
                if got.is_ok() && info.lens_by_spec {
                    keys.extend(crate::lens_memory::LensKey::spec(&info.meta.camera, &info.meta.lens));
                }
                got
            }
            Some(Err(e)) => Err(e),
            None => continue,
        };
        match got {
            Ok(mine) => {
                chosen.extend(mine.iter().filter_map(|op| match op {
                    Op::SetEmbeddedLens { id, .. } => Some(id.0),
                    _ => None,
                }));
                ops.extend(mine);
            }
            Err(why) => skipped.push(json!({"id": named.0, "why": why})),
        }
    }
    let mut remembered = 0;
    let mut not_remembered: Option<String> = None;
    if !ops.is_empty() {
        s.commit("Choose Lens Profile", Op::Batch { ops })?;
        for id in &chosen {
            s.media.forget(PhotoId(*id));
        }
        keys.sort();
        keys.dedup();
        for key in keys {
            match crate::lens_memory::remember(key, name) {
                Ok(true) => remembered += 1,
                Ok(false) => {}
                // the photos have the profile; only the memory for the next ones failed, and the person is told
                // (the others are still tried: when no more fit, one that is kept already can be changed)
                Err(e) => not_remembered = Some(e),
            }
        }
    }
    let mut reply = json!({"chosen": chosen, "skipped": skipped, "remembered": remembered});
    if let Some(why) = not_remembered {
        reply["notRemembered"] = json!(why);
    }
    Ok(reply)
}

/// `lens.forgetChoices`: forgets the profiles remembered from hand choices ([`crate::lens_memory`]).
fn forget(_s: &mut Session, _p: &Value) -> Result<Value> {
    const C: &str = "lens.forgetChoices";
    let forgotten = crate::lens_memory::forget_all().map_err(|e| bad(C, &e))?;
    Ok(json!({"forgotten": forgotten}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        // a call that names its photo (`id` / `ids`) isn't held back by an empty selection: the command checks the photo
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                query "lens.profiles",
                "Lens Profiles",
                [],
                None,
                "{id?} → {profiles: the lens database's profiles the photo's camera can be given by hand (photo.chooseLensProfile), for its mount when the database knows it; chosen: the profile chosen for the photo, or null; database: false without a lens database}",
                has_active,
                profiles
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.chooseLensProfile",
                "Choose Lens Profile",
                [],
                None,
                "{ids?, lens: a name from lens.profiles} — gives the photos (raws) that lens database profile, for a lens their files don't name or the database doesn't recognise (issue #1049): their Lens field takes its name, Enable Lens Corrections is switched on, and Reload from Disk or looking lens profiles up again keep it; each file's header is read for its size, orientation and focal length; one undo step. For a file that names no lens, only its specification (a Nikon DSLR's), the choice is also remembered for that camera and specification, so the next photo of them gets the profile (see lens.forgetChoices) → {chosen: [ids], skipped: [{id, why}], remembered: how many camera and lens pairs were newly remembered, notRemembered?: why a choice that was applied could not be remembered}",
                has_selection,
                choose
            )
        },
        cmd!(
            "lens.forgetChoices",
            "Forget Remembered Lens Profiles",
            [],
            None,
            "{} — forgets the profiles remembered from photo.chooseLensProfile for lenses a file names only by specification. Later lookups of those photos (Reload from Disk) no longer find them; photos that already took a profile keep it → {forgotten: how many camera and lens pairs were remembered}",
            always,
            forget
        ),
    ]
}
