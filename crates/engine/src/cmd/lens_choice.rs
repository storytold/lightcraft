//! Choosing a photo's lens profile by hand (issue #1049): for a lens the file doesn't name, or names in a way the lens
//! database doesn't recognise, the user picks the profile from the database. The choice is kept as the photo's lens
//! correction ([`LensSource::Chosen`]): Reload from Disk and a database lookup leave it alone, and a render prefers it
//! to the file's own correction. The photo's Lens field takes the profile's name, so the Optics panel, the Lens column
//! and the Lens filter say which lens it is. One undo step.

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_develop::{EmbeddedLens, LensSource};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_active, has_selection};
use crate::lens_profiles::LensOrder;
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
    let order = match p.get("order") {
        None | Some(Value::Null) => LensOrder::Name,
        Some(v) => v.as_str().and_then(LensOrder::parse).ok_or_else(|| bad(C, "`order` is \"name\" or \"maker\""))?,
    };
    let id = photo_of(s, p, C)?;
    let ph = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?;
    let Some(db) = crate::lens_profiles::database() else {
        return Ok(json!({"profiles": [], "chosen": null, "database": false}));
    };
    let chosen = ph.embedded_lens.as_ref().is_some_and(|l| l.source == LensSource::Chosen).then(|| ph.meta.lens.clone());
    Ok(json!({"profiles": crate::lens_profiles::choices(&db, &ph.meta.make, &ph.meta.camera, order), "chosen": chosen, "database": true}))
}

/// Photo `id` and its live virtual copies that share its file (a copy relinked to a file of its own doesn't).
fn family_of(s: &Session, id: PhotoId) -> impl Iterator<Item = &Photo> {
    s.catalog.photo(id).into_iter().flat_map(move |ph| {
        let copies = s.catalog.photos().filter(move |c| c.copy_of == Some(id) && c.source == ph.source && !c.deleted).map(|c| &**c);
        std::iter::once(&**ph).chain(copies)
    })
}

/// The chosen correction `name` from `db` for photo `id` as `info` reads its file; `Err` says why it can't have it.
pub(crate) fn lens_for(
    s: &Session,
    id: PhotoId,
    db: &lightcraft_lensdb::LensDb,
    name: &str,
    info: &crate::media::ProbeInfo,
) -> std::result::Result<EmbeddedLens, String> {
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
    crate::lens_profiles::chosen(db, name, &shot)
}

/// The ops that give photo `id` and its live virtual copies `lens` under `name`, with Enable Lens Corrections on.
pub(crate) fn ops_with_lens(s: &Session, id: PhotoId, name: &str, lens: EmbeddedLens) -> Vec<Op> {
    let mut ops = Vec::new();
    for f in family_of(s, id) {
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
    ops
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
    let mut ready: Vec<(PhotoId, EmbeddedLens)> = Vec::new();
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
            Some(Ok(info)) => lens_for(s, id, db, name, &info),
            Some(Err(e)) => Err(e),
            None => continue,
        };
        match got {
            Ok(lens) => ready.push((id, lens)),
            Err(why) => skipped.push(json!({"id": named.0, "why": why})),
        }
    }
    // settle an open drag only when this choice is about to edit that photo (or a virtual copy sharing its file)
    if let Some(dragged) = s.interaction.as_ref().map(|i| i.photo)
        && ready.iter().any(|(id, _)| family_of(s, *id).any(|f| f.id == dragged))
    {
        s.end_interaction_on(dragged)?;
    }
    let mut ops = Vec::new();
    let mut chosen = Vec::new();
    for (id, lens) in ready {
        let mine = ops_with_lens(s, id, name, lens);
        chosen.extend(mine.iter().filter_map(|op| match op {
            Op::SetEmbeddedLens { id, .. } => Some(id.0),
            _ => None,
        }));
        ops.extend(mine);
    }
    if !ops.is_empty() {
        s.commit("Choose Lens Profile", Op::Batch { ops })?;
        for id in &chosen {
            s.media.forget_pixels(PhotoId(*id));
        }
    }
    Ok(json!({"chosen": chosen, "skipped": skipped}))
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
                "{id?, order?: \"name\" (default) | \"maker\": by lens maker, then shortest focal length, then name} → {profiles: the lens database's profiles the photo's camera can be given by hand (photo.chooseLensProfile), for its mount when the database knows it; chosen: the profile chosen for the photo, or null; database: false without a lens database}",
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
                "{ids?, lens: a name from lens.profiles} — gives the photos (raws) that lens database profile, for a lens their files don't name or the database doesn't recognise (issue #1049): their Lens field takes its name, Enable Lens Corrections is switched on, and Reload from Disk or looking lens profiles up again keep it; each file's header is read for its size, orientation and focal length; one undo step → {chosen: [ids], skipped: [{id, why}]}",
                has_selection,
                choose
            )
        },
    ]
}
