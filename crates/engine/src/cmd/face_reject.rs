//! `faces.reject` and `faces.unreject`: say "this is not that person" for faces, and take it back. A face region keeps
//! the names rejected for it (`Region::rejected`), in the catalog only: suggestions skip them, a person's More leaves the
//! face out (and moves the faces more like it than like them down), and naming the face with one of them drops it.
//! One undo step for however many faces.

use std::collections::BTreeSet;

use lightcraft_catalog::{Op, PhotoId};
use lightcraft_geom::Rect;
use lightcraft_meta::{Region, RegionKind};
use serde_json::{Value, json};

use super::face_recognize::name_value;
use super::{CommandSpec, bad, cmd};
use crate::{Result, Session};

/// Most names one face keeps rejected.
const MAX_REJECTED: usize = 200;

/// Most faces one call rejects (as `faces.nameFaces` names).
const MAX_FACES: usize = 5000;

/// What rejecting a name did to one face.
#[derive(Default)]
struct Effect {
    /// The name was new to the face's list.
    listed: bool,
    /// The face's own name was cleared.
    cleared: bool,
    /// The face is called the name and `clear` was not asked for, so it was left alone.
    skipped: bool,
}

/// Reject `name` for `region`; with `clear`, a face called `name` loses its name too; without it such a face is left alone.
fn reject(region: &mut Region, name: &str, clear: bool) -> Result<Effect> {
    let mut effect = Effect::default();
    let called = region.name.as_deref().is_some_and(|n| n.trim().to_lowercase() == name.trim().to_lowercase());
    if called && !clear {
        // rejecting a face's own name would leave it carrying a name it rejects
        effect.skipped = true;
        return Ok(effect);
    }
    if !region.rejects(name) {
        if region.rejected.len() >= MAX_REJECTED {
            return Err(bad("faces.reject", format!("a face keeps at most {MAX_REJECTED} rejected names")));
        }
        region.rejected.push(name.to_string());
        effect.listed = true;
    }
    if called {
        region.name = None;
        effect.cleared = true;
    }
    Ok(effect)
}

/// `clearName`: a boolean, false when absent.
fn clear_flag(p: &Value) -> Result<bool> {
    match p.get("clearName") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(bad("faces.reject", "`clearName` must be true or false")),
    }
}

/// One face asked about: where it is, and the name to reject for it.
struct Target {
    photo: u64,
    index: usize,
    name: String,
    /// The box the caller knows the face by.
    rect: Option<Rect>,
}

/// An entry's optional `rect`, as the commands that list faces give it.
fn target_rect(f: &Value) -> Result<Option<Rect>> {
    let Some(r) = f.get("rect").filter(|r| !r.is_null()) else { return Ok(None) };
    let num = |k: &str| {
        let v = r.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
        v.ok_or_else(|| bad("faces.reject", format!("`rect.{k}` must be a finite number")))
    };
    Ok(Some(Rect { x0: num("x0")?, y0: num("y0")?, x1: num("x1")?, y1: num("y1")? }))
}

/// Whether two boxes are the same one, allowing for a caller that rounded it.
fn same_box(a: &Rect, b: &Rect) -> bool {
    [(a.x0, b.x0), (a.y0, b.y0), (a.x1, b.x1), (a.y1, b.y1)].iter().all(|(a, b)| (a - b).abs() < 1e-4)
}

/// The faces and names of a call, all checked before anything changes.
fn targets(p: &Value) -> Result<Vec<Target>> {
    const C: &str = "faces.reject";
    let default = name_value(p.get("name"), C)?;
    let list = p.get("faces").and_then(Value::as_array).ok_or_else(|| bad(C, "missing `faces`"))?;
    if list.is_empty() {
        return Err(bad(C, "`faces` is empty"));
    }
    if list.len() > MAX_FACES {
        return Err(bad(C, format!("at most {MAX_FACES} faces at a time")));
    }
    let mut out = Vec::with_capacity(list.len());
    for f in list {
        let (Some(photo), Some(index)) =
            (f.get("photo").and_then(Value::as_u64), f.get("index").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()))
        else {
            return Err(bad(C, "each face needs a `photo` and an `index`"));
        };
        let name = match f.get("name") {
            Some(own) => name_value(Some(own), C)?,
            None => default.clone(),
        };
        let Some(name) = name else { return Err(bad(C, "each face needs a name to reject (its own `name`, or `name` for all)")) };
        out.push(Target { photo, index, name, rect: target_rect(f)? });
    }
    Ok(out)
}

/// `faces.reject {faces: [{photo, index, name?, rect?}], name?, clearName?}`: record that the name is wrong for each face,
/// as one undo step. An entry's own `name` wins over the shared one (rejecting a selection rejects each face's own
/// suggestion). With `clearName`, a face whose name is the rejected one loses it. Faces that do not exist or are not
/// faces are skipped, and the call is refused when none exist; a name a face already rejected changes nothing. An index
/// can pass to another face when a photo's boxes change: an entry with a `rect` is for the face with that box, and when
/// another one is at its index, the whole call is refused.
fn reject_faces(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.reject";
    let clear = clear_flag(p)?;
    let mut by_photo: std::collections::BTreeMap<u64, Vec<Target>> = std::collections::BTreeMap::new();
    for t in targets(p)? {
        by_photo.entry(t.photo).or_default().push(t);
    }
    let (mut ops, mut found, mut names) = (Vec::new(), 0usize, 0usize);
    // (sets: a face may be listed several times, each time with another name)
    let (mut listed, mut cleared, mut skipped) = (BTreeSet::new(), 0usize, BTreeSet::new());
    for (photo, faces) in by_photo {
        let id = PhotoId(photo);
        let Some(ph) = s.catalog.photo(id) else { continue };
        let mut meta = ph.meta.clone();
        let mut changed = false;
        for t in faces {
            let Some(region) = meta.regions.get_mut(t.index).filter(|r| r.kind == RegionKind::Face) else { continue };
            if t.rect.is_some_and(|r| !same_box(&r, &region.rect)) {
                return Err(bad(C, format!("the faces of photo {photo} have changed: another one is at index {} now", t.index)));
            }
            found += 1;
            let e = reject(region, &t.name, clear)?;
            if e.listed {
                names += 1;
                listed.insert((photo, t.index));
            }
            cleared += usize::from(e.cleared);
            if e.skipped {
                skipped.insert((photo, t.index));
            }
            changed |= e.listed || e.cleared;
        }
        if changed {
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
    }
    if found == 0 {
        return Err(bad(C, "none of those faces exist"));
    }
    let photos = ops.len();
    if !ops.is_empty() {
        s.prepare_ops_save(&ops)?;
        s.commit(if names == 1 { "Reject Name" } else { "Reject Names" }, Op::Batch { ops })?;
        s.skip_auto_write = true;
    }
    Ok(json!({"rejected": listed.len(), "cleared": cleared, "skipped": skipped.len(), "photos": photos}))
}

/// `faces.unreject {name}`: every face in the library said not to be `name` may be suggested for them again, as one
/// undo step (what the person page's "Bring Back Rejected Faces" does). Names compare like people (trimmed, ignoring
/// capitalization); nothing to bring back changes nothing.
fn unreject(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.unreject";
    let name = name_value(p.get("name"), C)?.ok_or_else(|| bad(C, "missing `name`"))?;
    let key = name.to_lowercase();
    let (mut ops, mut faces) = (Vec::new(), 0usize);
    for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
        if !ph.meta.regions.iter().any(|r| r.kind == RegionKind::Face && r.rejects(&key)) {
            continue;
        }
        let mut meta = ph.meta.clone();
        for r in meta.regions.iter_mut().filter(|r| r.kind == RegionKind::Face && r.rejects(&key)) {
            r.rejected.retain(|n| n.trim().to_lowercase() != key);
            faces += 1;
        }
        ops.push(Op::SetMeta { id: ph.id, meta: Box::new(meta) });
    }
    let photos = ops.len();
    if !ops.is_empty() {
        s.commit("Bring Back Rejected Faces", Op::Batch { ops })?;
        s.skip_auto_write = true;
    }
    Ok(json!({"name": name, "restored": faces, "photos": photos}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "faces.reject",
            "Reject Name for Faces",
            [],
            None,
            "{faces: [{photo, index, name?, rect?: {x0, y0, x1, y1}}], name?, clearName?: false} → {rejected, cleared, skipped, photos} — say the name is not these faces' (up to 5000, across photos), as one undoable step: it is kept on each face in the catalog only (never in a sidecar or a file), suggestions skip it, the person's More leaves the face out and moves the faces more like it than like them down, and naming the face that name later drops it. An entry's own `name` wins over the shared one; its `rect`, as faces.unnamed and faces.person list it, makes sure of the face: when another box is at that index by now, the call is refused and nothing changes; `clearName` also clears the name of a face that is called the rejected name; without it such a face is left alone (a face would carry a name it rejects), counted in `skipped`. `rejected` counts faces whose list grew (a name already rejected, in any capitalization, changes nothing), `cleared` faces that lost their name; missing or non-face entries are skipped and the call is refused when none exists",
            super::always,
            reject_faces
        ),
        cmd!(
            "faces.unreject",
            "Bring Back Rejected Faces",
            [],
            None,
            "{name} → {name, restored, photos} — every face in the library said not to be `name` (faces.reject) can be suggested for them again, as one undoable step; `restored` counts the faces. Nothing to bring back changes nothing",
            super::always,
            unreject
        ),
    ]
}
