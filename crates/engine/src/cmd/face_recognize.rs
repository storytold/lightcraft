//! Recognition commands: `faces.index` (embed the faces in the library), `faces.suggest` (who might an unnamed
//! face be?), `faces.person` (one person's faces, and the unnamed faces that look like them), `faces.unnamed` (every
//! unnamed face, look-alikes together) and `faces.setName` / `faces.nameFaces` (name one face, or many at once, which is
//! what teaches the suggestions). `faces.renamePerson` renames every in-library face of one person, or merges two
//! people when asked.
//!
//! Everything here is a suggestion for the user to confirm; nothing is ever named automatically. All of it is
//! catalog-only (no sidecar is written) and naming is undoable.

use std::hash::{DefaultHasher, Hash, Hasher};

use lightcraft_catalog::{Op, Person};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd};
use crate::{FaceErrorCode, FaceErrorDetails, Result, Session};

/// Keep validation reasons/locations stable while the message remains free to change.
fn face_error(cmd: &'static str, code: FaceErrorCode, field: &'static str, target: Option<usize>, msg: &str) -> crate::EngineError {
    crate::EngineError::FaceRequest { cmd, details: FaceErrorDetails { code, field, target }, msg: msg.into() }
}

/// The `name` parameter of the naming commands: a name, or none (`null`, empty) to clear it.
fn name_param(p: &Value, c: &str) -> Result<Option<String>> {
    let name = match p.get("name") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| bad(c, "`name` must be text or null"))?.trim().to_string()).filter(|n| !n.is_empty()),
    };
    if let Some(n) = &name
        && (n.chars().count() > 200 || n.chars().any(char::is_control))
    {
        return Err(bad(c, "a name is at most 200 characters, without control characters"));
    }
    Ok(name)
}

/// Fingerprint the catalog record, including the fields that distinguish coincident boxes.
/// Keep it stable across CLI invocations, unrelated edits and the Face ↔ IgnoredFace
/// transition itself, so a client can safely retry a completed batch.
fn review_token(photo: &lightcraft_catalog::Photo, index: usize, region: &lightcraft_meta::Region) -> String {
    let mut key = lightcraft_preview::Hasher128::new();
    key.u64(photo.id.0).u64(index as u64);
    match &photo.source {
        lightcraft_catalog::Source::File { path } => key.str("file").str(path),
        lightcraft_catalog::Source::Demo { scene } => key.str("demo").u64((*scene).into()),
    };
    let r = region.rect;
    key.u64(r.x0.to_bits()).u64(r.y0.to_bits()).u64(r.x1.to_bits()).u64(r.y1.to_bits());
    for field in [&region.name, &region.description] {
        key.u64(u64::from(field.is_some()));
        if let Some(text) = field {
            key.str(text);
        }
    }
    key.finish().to_string()
}

fn reviewed_face(photo: &lightcraft_catalog::Photo, index: usize, region: &lightcraft_meta::Region, view: lightcraft_geom::Rect) -> Value {
    json!({"photo": photo.id.0, "index": index, "rect": region.rect, "reviewToken": review_token(photo, index, region), "view": view})
}

/// Validate the whole selection before changing its ignored state in one catalog-only undo step.
fn ignore_faces(s: &mut Session, p: &Value) -> Result<Value> {
    use lightcraft_meta::RegionKind;
    const C: &str = "faces.ignore";
    let invalid = |field, target, msg| face_error(C, FaceErrorCode::InvalidInput, field, target, msg);
    let ignored = match p.get("ignored") {
        None => true,
        Some(value) => value.as_bool().ok_or_else(|| invalid("ignored", None, "ignored must be true or false"))?,
    };
    let faces = p["faces"].as_array().ok_or_else(|| invalid("faces", None, "missing faces"))?;
    if faces.is_empty() || faces.len() > 100_000 {
        return Err(invalid("faces", None, "select between 1 and 100000 faces"));
    }
    let mut edits: std::collections::BTreeMap<lightcraft_catalog::PhotoId, lightcraft_catalog::Meta> = Default::default();
    let mut seen = std::collections::HashSet::new();
    for (target, face) in faces.iter().enumerate() {
        let target = Some(target);
        let id = lightcraft_catalog::PhotoId(face["photo"].as_u64().ok_or_else(|| invalid("photo", target, "missing photo"))?);
        let index = face["index"].as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| invalid("index", target, "invalid face index"))?;
        let rect = face.get("rect").ok_or_else(|| invalid("rect", target, "missing reviewed rectangle"))?;
        let rect: lightcraft_geom::Rect = serde_json::from_value(rect.clone()).map_err(|_| invalid("rect", target, "invalid reviewed rectangle"))?;
        let photo = s
            .catalog
            .photo(id)
            .filter(|p| p.in_library())
            .ok_or_else(|| face_error(C, FaceErrorCode::MissingPhoto, "photo", target, "photo is no longer in the library"))?;
        let region =
            photo.meta.regions.get(index).ok_or_else(|| face_error(C, FaceErrorCode::MissingFace, "index", target, "face no longer exists"))?;
        if rect != region.rect || !matches!(region.kind, RegionKind::Face | RegionKind::IgnoredFace) {
            return Err(face_error(C, FaceErrorCode::StaleSelection, "rect", target, "a selected face changed; reload the faces and try again"));
        }
        let token = face["reviewToken"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid("reviewToken", target, "missing or invalid review token"))?;
        if token != review_token(photo, index, region) {
            return Err(face_error(
                C,
                FaceErrorCode::StaleSelection,
                "reviewToken",
                target,
                "a selected face changed; reload the faces and try again",
            ));
        }
        let desired = if ignored { RegionKind::IgnoredFace } else { RegionKind::Face };
        // Validate even duplicate/no-op targets: retries must not bypass identity checks.
        if region.kind == desired || !seen.insert((id, index)) {
            continue;
        }
        let meta = edits.entry(id).or_insert_with(|| photo.meta.clone());
        if let Some(region) = meta.regions.get_mut(index) {
            region.kind = if ignored { RegionKind::IgnoredFace } else { RegionKind::Face };
        }
    }
    let count = seen.len();
    if count > 0 {
        s.commit_catalog_only(
            if ignored { "Ignore Faces" } else { "Restore Ignored Faces" },
            Op::Batch { ops: edits.into_iter().map(|(id, meta)| Op::SetMeta { id, meta: Box::new(meta) }).collect() },
        )?;
    }
    Ok(json!({"changed": count, "ignored": ignored}))
}

/// List one bounded page of retained ignored regions in catalog order, without a recognition model.
fn ignored_faces(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.ignored";
    let invalid = |field, msg| face_error(C, FaceErrorCode::InvalidInput, field, None, msg);
    let offset = match p.get("offset") {
        None => 0,
        Some(value) => value.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| invalid("offset", "offset must be a nonnegative index"))?,
    };
    let limit = match p.get("limit") {
        None => 1000,
        Some(value) => value.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| invalid("limit", "limit must be between 1 and 5000"))?,
    };
    if !(1..=5000).contains(&limit) {
        return Err(invalid("limit", "limit must be between 1 and 5000"));
    }
    let mut faces = Vec::new();
    let generation = s.library_generation();
    let (total, keys) = s.ignored_faces_index.page(&s.catalog, generation, offset, limit);
    for (id, index) in keys {
        if let Some(photo) = s.catalog.photo(id)
            && let Some(region) = photo.meta.regions.get(index)
        {
            let mut face = reviewed_face(photo, index, region, s.face_view(id, region.rect));
            face["name"] = json!(region.name);
            face["description"] = json!(region.description);
            faces.push(face);
        }
    }
    Ok(
        json!({"total": total, "offset": offset, "limit": limit, "hasNext": offset.saturating_add(faces.len()) < total, "revision": s.catalog.revision, "faces": faces}),
    )
}

/// Give a face region its name. Naming makes the face yours: a later "Detect Faces" run no longer replaces it.
fn apply_name(region: &mut lightcraft_meta::Region, name: &Option<String>) {
    region.name = name.clone();
    if name.is_some() && region.description.as_deref().is_some_and(|d| d.starts_with(super::face_detect::MARK)) {
        region.description = None;
    }
}

/// `faces.nameFaces {faces: [{photo, index}], name}`: name (or clear) many face regions at once, as one undo step: what
/// naming a group of look-alikes does.
fn name_faces(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.nameFaces";
    let name = name_param(p, C)?;
    let list = p.get("faces").and_then(Value::as_array).ok_or_else(|| bad(C, "missing `faces`"))?;
    if list.len() > 5000 {
        return Err(bad(C, "at most 5000 faces at a time"));
    }
    let mut by_photo: std::collections::BTreeMap<u64, Vec<usize>> = std::collections::BTreeMap::new();
    for f in list {
        let (Some(photo), Some(index)) =
            (f.get("photo").and_then(Value::as_u64), f.get("index").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()))
        else {
            return Err(bad(C, "each face needs a `photo` and an `index`"));
        };
        by_photo.entry(photo).or_default().push(index);
    }
    let (mut ops, mut named) = (Vec::new(), 0usize);
    for (photo, indexes) in by_photo {
        let id = lightcraft_catalog::PhotoId(photo);
        let Some(photo) = s.catalog.photo(id) else { continue };
        let mut meta = photo.meta.clone();
        let before = named;
        for i in indexes {
            if let Some(region) = meta.regions.get_mut(i).filter(|r| r.kind == lightcraft_meta::RegionKind::Face) {
                apply_name(region, &name);
                named += 1;
            }
        }
        if named > before {
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
    }
    if ops.is_empty() {
        return Err(bad(C, "none of those faces exist"));
    }
    let photos = ops.len();
    s.commit_catalog_only(if name.is_some() { "Name Faces" } else { "Clear Face Names" }, Op::Batch { ops })?;
    Ok(json!({"named": named, "photos": photos, "name": name}))
}

/// `faces.setName {id?, index, name}`: name (or, with `null` or an empty name, un-name) one face region. Naming
/// makes the face yours: a later "Detect Faces" run no longer replaces it.
fn set_name(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.setName";
    let id = super::photo_id(p, C)?.or_else(|| s.active()).ok_or_else(|| bad(C, "no photo"))?;
    let index = p.get("index").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(C, "missing or invalid `index`"))?;
    let name = name_param(p, C)?;
    let mut meta = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?.meta.clone();
    let region = meta.regions.get_mut(index).ok_or_else(|| bad(C, "no such region"))?;
    apply_name(region, &name);
    s.commit_catalog_only(if name.is_some() { "Name Face" } else { "Clear Face Name" }, Op::SetMeta { id, meta: Box::new(meta) })?;
    Ok(json!({"id": id.0, "index": index, "name": name}))
}

/// `faces.renamePerson {from, to, merge?}`: give every in-library face of `from` the exact name `to`, as one undo
/// step. Names match the People view (trimmed, case-insensitive). A `to` that is already someone else is refused
/// unless `merge` is set, and then the two people become one. The sidecar is not touched, and a refusal changes nothing.
fn rename_person(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.renamePerson";
    let from = match p.get("from") {
        Some(Value::String(v)) => {
            let t = v.trim();
            if t.is_empty() {
                return Err(bad(C, "missing `from`"));
            }
            t.to_string()
        }
        Some(_) => return Err(bad(C, "`from` must be text")),
        None => return Err(bad(C, "missing `from`")),
    };
    let to = match p.get("to") {
        Some(Value::String(v)) => {
            let t = v.trim();
            if t.is_empty() {
                return Err(bad(C, "`to` must be a name"));
            }
            if t.chars().count() > 200 || t.chars().any(char::is_control) {
                return Err(bad(C, "a name is at most 200 characters, without control characters"));
            }
            t.to_string()
        }
        Some(_) => return Err(bad(C, "`to` must be text")),
        None => return Err(bad(C, "missing `to`")),
    };
    let merge = super::bool_or(p, "merge", false);
    let from_key = from.to_lowercase();
    let to_key = to.to_lowercase();
    let mut matched = 0usize;
    let mut other = false;
    let mut faces = 0usize;
    let mut ops = Vec::new();
    let ids: Vec<_> = s.catalog.photos().filter(|ph| ph.in_library()).map(|ph| ph.id).collect();
    for id in ids {
        let Some(ph) = s.catalog.photo(id) else { continue };
        let mut indexes = Vec::new();
        for (i, r) in ph.meta.regions.iter().enumerate() {
            if !matches!(r.kind, lightcraft_meta::RegionKind::Face | lightcraft_meta::RegionKind::IgnoredFace) {
                continue;
            }
            let Some(n) = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { continue };
            let key = n.to_lowercase();
            if key == from_key {
                matched += 1;
                if r.name.as_deref() != Some(to.as_str()) {
                    indexes.push(i);
                }
            } else if key == to_key {
                other = true;
            }
        }
        if indexes.is_empty() {
            continue;
        }
        let mut meta = ph.meta.clone();
        for i in indexes {
            if let Some(region) = meta.regions.get_mut(i) {
                region.name = Some(to.clone());
                faces += 1;
            }
        }
        ops.push(Op::SetMeta { id, meta: Box::new(meta) });
    }
    if matched == 0 {
        return Err(bad(C, format!("no person named {from}")));
    }
    if faces == 0 {
        return Err(bad(C, format!("{to} is already their name")));
    }
    if other && !merge {
        return Err(bad(C, format!("{to} is already another person; pass merge: true to combine them")));
    }
    let photos = ops.len();
    s.commit_catalog_only(if other { "Merge People" } else { "Rename Person" }, Op::Batch { ops })?;
    if s.filter.person.as_deref().is_some_and(|n| n.trim().to_lowercase() == from_key) {
        s.filter.person = Some(to.clone());
    }
    if let Some(f) = s.shelved_filter.as_mut()
        && f.person.as_deref().is_some_and(|n| n.trim().to_lowercase() == from_key)
    {
        f.person = Some(to.clone());
    }
    Ok(json!({"faces": faces, "photos": photos, "from": from, "to": to, "merged": other}))
}

/// Most faces `faces.unnamed` lists.
const MAX_UNNAMED: usize = 3000;

/// How the unnamed faces were laid out.
struct Arranged {
    /// Faces that look alike are next to each other (only the ones already embedded can be).
    ordered: bool,
    /// Recognition is on and a model is loaded.
    ready: bool,
    /// The order is still being worked out: this is the last finished one.
    ordering: bool,
    /// A name for some faces, when the faces already named say so with confidence: `(photo, index)` to `(name, score)`.
    suggestions: std::collections::HashMap<(u64, usize), (String, f32)>,
}

/// `faces.unnamed {limit?: 600, scope?: "view", wait?: true}`: the faces nobody has named, to be named a group at a time.
/// With recognition running, faces that look alike are next to each other, and a face the named faces recognise carries
/// the name they suggest. `scope: "view"` keeps to the photos the view shows, as the People view does
/// ([`Session::people_filter`]: under All Photos, Missing Photos and Recently Deleted, the library by the filter bar).
/// With `wait: false` the answer is the last finished order, and `ordering` says when a newer one is on its way.
fn unnamed(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.unnamed";
    let limit = p.get("limit").and_then(Value::as_u64).map_or(600, |n| usize::try_from(n).unwrap_or(600)).clamp(1, MAX_UNNAMED);
    let shown: Option<std::collections::HashSet<lightcraft_catalog::PhotoId>> = match p.get("scope") {
        None | Some(Value::Null) => None,
        Some(v) if v.as_str() == Some("view") => {
            let f = s.people_filter();
            // "in the last…" rules count back from the session clock, as the view's do
            lightcraft_catalog::rules::set_now(Some((s.clock)()));
            // the default filter lets the whole library through, as no scope does
            (f != lightcraft_catalog::Filter::default()).then(|| s.catalog.query(&f, &lightcraft_catalog::Sort::default()).into_iter().collect())
        }
        Some(v) => return Err(bad(C, format!("unknown scope {v}: leave it out for the whole library, or \"view\""))),
    };
    let mut all: Vec<(u64, usize, lightcraft_geom::Rect)> = Vec::new();
    for ph in s.catalog.photos().filter(|ph| ph.in_library() && shown.as_ref().is_none_or(|v| v.contains(&ph.id))) {
        for (index, r) in ph.meta.regions.iter().enumerate() {
            if r.kind == lightcraft_meta::RegionKind::Face && r.name.is_none() {
                all.push((ph.id.0, index, r.rect));
            }
        }
    }
    all.sort_by_key(|(photo, index, _)| (*photo, *index));
    let total = all.len();
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
    let arranged = imp::arrange_unnamed(s, &mut all, limit, wait);
    all.truncate(limit);
    let faces: Vec<Value> = all
        .iter()
        .filter_map(|&(id, index, rect)| {
            let photo = s.catalog.photo(lightcraft_catalog::PhotoId(id))?;
            let mut face = reviewed_face(photo, index, photo.meta.regions.get(index)?, s.face_view(photo.id, rect));
            face["suggestion"] = arranged.suggestions.get(&(id, index)).map_or(Value::Null, |(name, score)| json!({"name": name, "score": score}));
            Some(face)
        })
        .collect();
    Ok(json!({"total": total, "faces": faces, "ordered": arranged.ordered, "ready": arranged.ready, "ordering": arranged.ordering}))
}

/// What looking for faces that resemble a person found.
struct Similar {
    /// Reviewed unnamed faces with scores, the most alike first.
    items: Vec<serde_json::Value>,
    /// Recognition is on and a model is loaded, so an empty list means "none yet" rather than "not looking".
    ready: bool,
    /// Photos the background scan has still to do.
    pending: usize,
    complete: bool,
    /// Completed and total candidate scores and rival checks in the current pass.
    matching: (usize, usize),
}

fn rect_json(r: &lightcraft_geom::Rect) -> Value {
    json!({"x0": r.x0, "y0": r.y0, "x1": r.x1, "y1": r.y1})
}

/// Budget for serialized cards and separators. Leave room under the live channel's 8 MiB line limit for
/// the page fields and the control envelope, including the request id.
const PEOPLE_PAGE_BYTES: usize = 6 * 1024 * 1024;
/// A UTF-8 byte in a name can take up to six bytes when escaped for JSON.
const PEOPLE_NAME_PART_BYTES: usize = PEOPLE_PAGE_BYTES / 6;

/// Fingerprint of the ordered result, including changes caused by relative-date filters. A disk library can be
/// opened by separate CLI invocations. In-memory libraries use the session's library generation instead.
fn people_stamp(s: &Session, by_name: bool, people: &[Person]) -> String {
    let mut hash = DefaultHasher::new();
    match &s.library {
        Some(library) if library.on_disk => library.dir.hash(&mut hash),
        _ => s.library_generation().hash(&mut hash),
    }
    by_name.hash(&mut hash);
    for card in people {
        let face = &card.face;
        (card.name.as_str(), card.count, card.photo, [face.x0, face.y0, face.x1, face.y1].map(f64::to_bits)).hash(&mut hash);
    }
    format!("{:016x}", hash.finish())
}

/// `faces.people`: a bounded page of Named People cards of the People view, with a continuation for the same order.
fn people(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.people";
    let by_name = match p.get("sort") {
        None | Some(Value::Null) => false,
        Some(v) if v == "photos" => false,
        Some(v) if v == "name" => true,
        Some(v) => return Err(bad(C, format!("`sort` must be \"photos\" or \"name\", not {v}"))),
    };
    let limit = match p.get("limit") {
        None | Some(Value::Null) => usize::MAX,
        Some(v) => {
            let n = v.as_u64().filter(|&n| n > 0).ok_or_else(|| bad(C, "`limit` must be a positive integer"))?;
            usize::try_from(n).unwrap_or(usize::MAX)
        }
    };
    let people = s.people_in_view_sorted(by_name);
    let stamp = people_stamp(s, by_name, &people);
    let start = match p.get("cursor") {
        None | Some(Value::Null) => 0,
        Some(v) => {
            let (index, previous) = v.as_str().and_then(|c| c.split_once(':')).ok_or_else(|| bad(C, "`cursor` must be a returned nextCursor"))?;
            let (previous, name_offset) = previous.split_once(':').map_or((previous, None), |(stamp, offset)| (stamp, Some(offset)));
            if previous != stamp {
                return Err(bad(C, "the People list or sort changed. Start again without a cursor"));
            }
            let index = index
                .parse::<usize>()
                .ok()
                .filter(|&i| i < people.len() && (i > 0 || name_offset.is_some()))
                .ok_or_else(|| bad(C, "`cursor` is out of range"))?;
            if let Some(offset) = name_offset {
                let name = &people[index].name;
                let start = offset
                    .parse::<usize>()
                    .ok()
                    .filter(|&start| start < name.len() && name.is_char_boundary(start))
                    .ok_or_else(|| bad(C, "`cursor` is out of range for the name"))?;
                let end = name.floor_char_boundary(start.saturating_add(PEOPLE_NAME_PART_BYTES));
                let next = (end < name.len()).then(|| format!("{index}:{stamp}:{end}"));
                return Ok(json!({"namePart": &name[start..end], "nextCursor": next}));
            }
            index
        }
    };
    let mut cards = Vec::new();
    let mut bytes = 0;
    for (index, c) in people.iter().enumerate().skip(start).take(limit) {
        let name = (c.name.len() <= PEOPLE_PAGE_BYTES).then_some(c.name.as_str());
        let mut card = json!({"name": name, "photos": c.count, "photo": c.photo.0, "face": rect_json(&c.face)});
        let mut size = card.to_string().len();
        if name.is_none() || size > PEOPLE_PAGE_BYTES {
            card["name"] = Value::Null;
            card["nameCursor"] = json!(format!("{index}:{stamp}:0"));
            size = card.to_string().len();
        }
        let size = size + usize::from(!cards.is_empty());
        if size > PEOPLE_PAGE_BYTES - bytes {
            break;
        }
        bytes += size;
        cards.push(card);
    }
    let end = start + cards.len();
    let next = (end < people.len()).then(|| format!("{end}:{stamp}"));
    Ok(json!({"people": cards, "total": people.len(), "nextCursor": next}))
}

/// Most confirmed faces `faces.person` lists.
const MAX_CONFIRMED: usize = 5000;

/// `faces.person {name, more?}`: active faces named `name` (case-insensitively) across the library, a count of ignored faces
/// with that name, and, when recognition is running, the unnamed faces that look most like the active faces.
fn person(s: &mut Session, p: &Value) -> Result<Value> {
    use lightcraft_meta::RegionKind;
    const C: &str = "faces.person";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `name`"))?;
    let key = name.to_lowercase();
    let limit = p.get("more").and_then(Value::as_u64).map_or(120, |n| usize::try_from(n).unwrap_or(120)).min(1000);
    let budget = p.get("budgetMs").and_then(Value::as_u64).map(|ms| std::time::Duration::from_millis(ms.clamp(1, 20)));
    // The UI already holds the confirmed list. Polling the matcher must not rebuild thousands
    // of JSON objects and parse them again on every animation frame.
    if p["moreOnly"] == true {
        let similar = imp::similar(s, &key, limit, budget);
        return Ok(
            json!({"more": similar.items, "ready": similar.ready, "pendingPhotos": similar.pending, "complete": similar.complete, "matching": {"done": similar.matching.0, "total": similar.matching.1}}),
        );
    }
    let (mut shown, mut total, mut ignored_total, mut confirmed) = (name.to_string(), 0usize, 0usize, Vec::new());
    for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
        for (index, r) in ph.meta.regions.iter().enumerate() {
            let Some(n) = r.name.as_deref().map(str::trim).filter(|n| n.to_lowercase() == key) else { continue };
            match r.kind {
                RegionKind::Face => {}
                RegionKind::IgnoredFace => {
                    if total == 0 && ignored_total == 0 {
                        shown = n.to_string();
                    }
                    ignored_total += 1;
                    continue;
                }
                _ => continue,
            }
            if total == 0 {
                shown = n.to_string();
            }
            total += 1;
            if confirmed.len() < MAX_CONFIRMED {
                confirmed.push(reviewed_face(ph, index, r, s.face_view(ph.id, r.rect)));
            }
        }
    }
    let similar = if total > 0 {
        imp::similar(s, &key, limit, budget)
    } else {
        Similar { items: Vec::new(), ready: false, pending: 0, complete: true, matching: (0, 0) }
    };
    Ok(
        json!({"name": shown, "total": total, "ignoredTotal": ignored_total, "confirmed": confirmed, "more": similar.items, "ready": similar.ready, "pendingPhotos": similar.pending, "complete": similar.complete, "matching": {"done": similar.matching.0, "total": similar.matching.1}}),
    )
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use lightcraft_catalog::{Op, Photo, PhotoId};
    use lightcraft_develop::DevelopSettings;
    use lightcraft_faces::matching;
    use lightcraft_faces::runtime::Embedder;
    use lightcraft_geom::Rect;
    use lightcraft_meta::{Region, RegionKind};
    use serde_json::{Value, json};

    use super::super::bad;
    use super::super::face_detect::{LABEL, MARK};
    use super::super::face_models::{finish_downloads, installed_models, read_settings, top_faces_value};
    use super::Similar;
    use crate::faces_arrange::{Embedding, Input, MAX_ARRANGED, Person};
    // Keep every face `faces.unnamed` can list inside the ordered, suggested group.
    const _: () = assert!(MAX_ARRANGED == super::MAX_UNNAMED);
    use crate::faces_worker::{Done, EDGE, PREFETCH, Pace, Prepared, Worker, max_workers, process, target_workers};
    use crate::{Result, Session};

    /// Defaults for suggestions, until a model's own threshold is known.
    const DEFAULT_THRESHOLD: f32 = 0.45;
    const DEFAULT_MARGIN: f32 = 0.06;
    /// How long a look at the models folder is trusted by the per-frame `faces.pump`.
    const RECHECK: Duration = Duration::from_secs(1);
    /// How often the background pump writes new embeddings to the cache file (appending is cheap; this keeps it to a few
    /// writes a minute, and a session that ends writes the rest).
    const SAVE_EVERY: Duration = Duration::from_secs(3);

    /// The chosen recognition model, loaded, with the index reset to it when it changed. `fresh` looks at the models
    /// folder again; otherwise a look made in the last second is trusted (the UI asks every frame).
    fn current_with(s: &mut Session, cmd: &str, fresh: bool) -> Result<Arc<Embedder>> {
        if !fresh
            && let Some((_, e)) = &s.faces.embedder
            && s.faces.checked.is_some_and(|t| t.elapsed() < RECHECK)
        {
            return Ok(e.clone());
        }
        let dir = s.face_models_dir.clone().ok_or_else(|| bad(cmd, "this build has nowhere to keep face models"))?;
        let id = read_settings(&dir).embedder.ok_or_else(|| bad(cmd, "no recognition model is chosen: add one in Settings > Faces and press Use"))?;
        let installed = installed_models(&dir)
            .into_iter()
            .find(|i| i.manifest.id == id)
            .ok_or_else(|| bad(cmd, "the chosen recognition model is not installed"))?;
        let tag = format!("{id}@{}", installed.manifest.sha256.as_deref().unwrap_or("unknown"));
        s.faces.checked = Some(Instant::now());
        // which photos the detector has searched is kept beside the library (or in memory when it is not on disk)
        let scan_path = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("face-scanned.bin"));
        if s.faces.scanned.path() != scan_path.as_deref() {
            s.faces.scanned.reset(scan_path);
        }
        if let Some((have, e)) = &s.faces.embedder
            && *have == tag
        {
            return Ok(e.clone());
        }
        let embedder = Arc::new(Embedder::load(&dir.join(&id).join("model.onnx"), &installed.manifest).map_err(|e| bad(cmd, e.to_string()))?);
        super::super::face_detect::offer_gpu(s, "recognition", embedder.clone());
        let dim = match installed.manifest.output {
            lightcraft_faces::OutputSpec::Embedding { dim } => dim as usize,
            _ => return Err(bad(cmd, "the chosen model is not a recognition model")),
        };
        // Clearing the choice unloads the model. Choosing it again can reuse its index,
        // including a session's in-memory entries that have no file to reload them from.
        if s.faces.index.tag != tag || s.faces.index.dim != dim {
            let cache = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(format!("face-embeddings-{id}.bin")));
            s.faces.index.reset(&tag, dim, cache);
            // an error from saving the previous model's index says nothing about this one
            s.faces.last_save_error = None;
        }
        s.faces.reset_scan();
        s.faces.embedder = Some((tag, embedder.clone()));
        Ok(embedder)
    }

    fn current(s: &mut Session, cmd: &str) -> Result<Arc<Embedder>> {
        current_with(s, cmd, true)
    }

    /// Whether the background scan should look for faces in this photo: it is in the library, is not a video (the image
    /// decoders can't read one, [`Photo::is_video`]), has no face regions at all (nothing from XMP, nothing drawn or
    /// named, no earlier detection) and has not been searched yet.
    fn needs_search(s: &Session, photo: &Photo) -> bool {
        photo.in_library()
            && !photo.is_video()
            && !photo.meta.regions.iter().any(|r| matches!(r.kind, RegionKind::Face | RegionKind::IgnoredFace))
            && !s.faces.scanned.contains(photo.id.0)
            && !s.faces.scan_failed.contains(&photo.id.0)
    }

    /// The photo's faces that still need embedding (and, with `search`, the faces to find in it first), with the render job
    /// for its picture. `None` when there is nothing to do.
    fn prepare(s: &mut Session, id: PhotoId, search: bool) -> Option<Prepared> {
        let tag = s.faces.index.tag.clone();
        let photo = s.catalog.photo(id)?.clone();
        if search && !photo.in_library() {
            return None;
        }
        let todo: Vec<Rect> =
            photo.meta.regions.iter().filter(|r| r.kind == RegionKind::Face && s.faces.index.needs(id.0, &r.rect)).map(|r| r.rect).collect();
        // finding faces needs the detector the user may not have downloaded: such a photo is left unsearched, not marked as searched
        let detector = crate::cmd::face_detect::detector(s).ok();
        let detect = search && detector.is_some() && needs_search(s, &photo);
        if todo.is_empty() && !detect {
            return None;
        }
        let job = s.preview_job(id, EDGE, EDGE, false, &DevelopSettings::default())?;
        let preview = s.scan_preview_of(&photo);
        let (content, turn) = (crate::media::content_key(&photo), photo.develop.orientation);
        Some(Prepared { tag, epoch: s.faces.epoch, id, content, job, preview, todo, detect, detector, turn })
    }

    /// The faces the detector found in a photo that had none become its face regions: unnamed, marked as detected (so a
    /// manual Detect Faces replaces them), and not an undo step, since the user did not do this.
    fn add_found(s: &mut Session, id: PhotoId, found: &[Rect]) {
        if found.is_empty() {
            return;
        }
        let Some(photo) = s.catalog.photo(id) else { return };
        // the user (or an import) got there first: leave their faces alone
        if photo.meta.regions.iter().any(|r| matches!(r.kind, RegionKind::Face | RegionKind::IgnoredFace)) {
            return;
        }
        let mut meta = photo.meta.clone();
        for rect in found {
            meta.regions.push(Region { rect: *rect, kind: RegionKind::Face, name: None, description: Some(format!("{MARK}{LABEL}")) });
        }
        let before = s.catalog.revision;
        if s.apply_system(Op::SetMeta { id, meta: Box::new(meta) }).is_ok() {
            s.faces.scan_revisions = s.faces.scan_revisions.wrapping_add(s.catalog.revision.wrapping_sub(before));
            // Only unnamed regions were appended. Preserve any intervening user edit as a stale stamp.
            if let Some((revision, _)) = s.faces.suggestions.as_mut().and_then(|job| job.stamp.as_mut())
                && *revision == before
            {
                *revision = s.catalog.revision;
            }
            // regions are not written to XMP, so no sidecar may be rewritten for this
            s.skip_auto_write = true;
        }
    }

    /// Take a finished photo into the index (ignored when it was made for another model or another library, or from
    /// a file the photo no longer has: issue #1524, or at a turn it no longer has: the photo is put on the queue again,
    /// as the rotation could not do it while the photo was with the worker). The photo is queued too when a face of it is
    /// still unread after this: a turn and back (Rotate, then Undo) while it was with the worker drops the faces read
    /// before, and the result holds only those the worker was given. Returns (embedded, failed).
    fn ingest(s: &mut Session, d: Done) -> (usize, usize) {
        if d.epoch != s.faces.epoch || d.tag != s.faces.index.tag {
            return (0, 0);
        }
        let Some(p) = s.catalog.photo(d.id).filter(|p| p.in_library()) else { return (0, 0) };
        if crate::media::content_key(p) != d.content {
            return (0, 0);
        }
        if p.develop.orientation != d.turn {
            // `prepare` takes the photo up again with the turn it has now (and passes it by when there is nothing to do)
            queue_next(s, d.id);
            return (0, 0);
        }
        if d.detect_wanted {
            match &d.found {
                Some(found) => {
                    s.faces.scanned.insert(d.id.0);
                    add_found(s, d.id, found);
                }
                None => {
                    s.faces.scan_failed.insert(d.id.0);
                }
            }
        }
        let (mut embedded, mut failed) = (0, 0);
        for (rect, v, view) in d.results {
            match v {
                Some(v) if v.len() == s.faces.index.dim => {
                    s.faces.index.insert_with_view(d.id.0, &rect, v, &view);
                    embedded += 1;
                }
                _ => {
                    s.faces.index.skip(d.id.0, &rect);
                    failed += 1;
                }
            }
        }
        let unread = |r: &Region| r.kind == RegionKind::Face && s.faces.index.needs(d.id.0, &r.rect);
        if s.catalog.photo(d.id).is_some_and(|p| p.meta.regions.iter().any(unread)) {
            queue_next(s, d.id);
        }
        (embedded, failed)
    }

    /// Put `id` at the end of the queue, which is taken first, unless it is waiting there already.
    fn queue_next(s: &mut Session, id: PhotoId) {
        if !s.faces.queue.contains(&id) {
            s.faces.queue.push(id);
        }
    }

    /// Take in whatever the worker has finished.
    fn collect(s: &mut Session) -> (usize, usize) {
        let finished = s.faces.worker.as_ref().map(Worker::finished).unwrap_or_default();
        finished.into_iter().fold((0, 0), |(e, f), d| {
            // A synchronous faces.index may have worked on this photo too. Only the
            // worker that took a slot in this reserve can give it back.
            if d.epoch == s.faces.epoch {
                s.faces.in_flight.remove(&d.id);
            }
            let (de, df) = ingest(s, d);
            (e + de, f + df)
        })
    }

    /// Embed every face region of `id` the index does not have yet, here and now. Returns (embedded, failed).
    fn embed_photo(s: &mut Session, id: PhotoId, e: &Embedder) -> Result<(usize, usize)> {
        let Some(job) = prepare(s, id, false) else { return Ok((0, 0)) };
        Ok(ingest(s, process(job, e)))
    }

    /// Photos with a face that needs embedding (and, with `search`, photos to look for faces in): those the caller asked
    /// for first, then those with named faces (they are the gallery everything else is compared with), then the rest, and
    /// last the photos that only need searching.
    fn pending(s: &Session, first: &[PhotoId], search: bool) -> Vec<PhotoId> {
        let mut out: Vec<(u8, PhotoId)> = Vec::new();
        for p in s.catalog.photos().filter(|p| p.in_library()) {
            let faces: Vec<_> = p.meta.regions.iter().filter(|r| r.kind == RegionKind::Face).collect();
            let embed = faces.iter().any(|r| s.faces.index.needs(p.id.0, &r.rect));
            if embed || (search && needs_search(s, p)) {
                let rank = if first.contains(&p.id) {
                    0
                } else if faces.iter().any(|r| r.name.is_some()) {
                    1
                } else if embed {
                    2
                } else {
                    3
                };
                out.push((rank, p.id));
            }
        }
        out.sort_by_key(|(rank, id)| (*rank, id.0));
        out.into_iter().map(|(_, id)| id).collect()
    }

    pub fn index(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "faces.index";
        let embedder = current(s, C)?;
        collect(s);
        let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(200).min(600_000));
        let first: Vec<PhotoId> = super::super::photo_ids(p, C)?.unwrap_or_default();
        let todo = pending(s, &first, false);
        let started = Instant::now();
        let (mut embedded, mut failed, mut done) = (0, 0, 0);
        for id in &todo {
            // at least one photo per call, so a slow model still makes progress; none when only the status is asked for
            if budget.is_zero() || (done > 0 && started.elapsed() >= budget) {
                break;
            }
            let (e, f) = embed_photo(s, *id, &embedder)?;
            (embedded, failed, done) = (embedded + e, failed + f, done + 1);
        }
        match s.faces.index.save() {
            Ok(()) => s.faces.last_save_error = None,
            Err(e) => {
                let msg = e.to_string();
                log::warn!("could not save the face embeddings: {msg}");
                s.faces.last_save_error = Some(msg);
            }
        }
        Ok(json!({
            "model": s.faces.index.tag,
            "embedded": embedded,
            "failed": failed,
            "photosDone": done,
            "pendingPhotos": todo.len().saturating_sub(done),
            "indexedFaces": s.faces.index.len(),
            "ms": started.elapsed().as_secs_f64() * 1000.0,
            "saveError": s.faces.save_error(),
        }))
    }

    fn str_scope(p: &Value) -> Option<&str> {
        p.get("scope").and_then(Value::as_str)
    }

    /// Seconds since 1970 of an ISO capture time (`2024-09-20T10:48:45…`, any zone suffix ignored): only for telling
    /// shots taken close together, so the zone does not matter.
    fn capture_secs(iso: &str) -> Option<i64> {
        let n = |a: usize, b: usize| iso.get(a..b)?.parse::<i64>().ok();
        let (y, m, d, hh, mm, ss) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        // Days since 1970-01-01 (proleptic Gregorian); a day past the month's length rolls over as
        // the old Hinnant arithmetic did.
        let first = chrono::NaiveDate::from_ymd_opt(i32::try_from(y).ok()?, u32::try_from(m).ok()?, 1)?;
        let date = first.checked_add_days(chrono::Days::new(u64::try_from(d - 1).ok()?))?;
        let days = (date - chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?).num_days();
        Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
    }

    /// `faces.evaluate`: leave-one-out over the library's named faces, to see how well recognition works on *your*
    /// photos and which threshold to trust. Each named face in turn is treated as unknown and ranked against the
    /// other named faces, ignoring those from shots taken within `burstSecs` of it (near-duplicates would make
    /// everything look easy). Reports counts only.
    pub fn evaluate(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "faces.evaluate";
        let embedder = current(s, C)?;
        collect(s);
        let burst = p.get("burstSecs").and_then(Value::as_i64).unwrap_or(5).clamp(0, 86_400 * 7);
        let margin = p.get("margin").and_then(Value::as_f64).filter(|v| v.is_finite()).map_or(DEFAULT_MARGIN, |v| v as f32);
        let thresholds: Vec<f32> = p
            .get("thresholds")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).filter(|v| v.is_finite()).map(|v| v as f32).take(64).collect())
            .filter(|v: &Vec<f32>| !v.is_empty())
            .unwrap_or_else(|| (4..=16).map(|i| i as f32 * 0.05).collect());
        let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(0).min(3_600_000));
        let top = top_faces_param(s, C, p)?;
        let started = Instant::now();
        // `scope: "visible"` looks only at the photos the current filter shows (say one year, or one album)
        let scope: Option<std::collections::HashSet<PhotoId>> = (str_scope(p) == Some("visible")).then(|| s.visible_cloned().into_iter().collect());
        let in_scope = |id: PhotoId| scope.as_ref().is_none_or(|v| v.contains(&id));
        let todo: Vec<PhotoId> = pending(s, &[], false).into_iter().filter(|id| in_scope(*id)).collect();
        let mut done = 0;
        for id in &todo {
            if started.elapsed() >= budget {
                break;
            }
            embed_photo(s, *id, &embedder)?;
            done += 1;
        }
        // every named face with its embedding, the photo it is in, and when that was taken
        struct Named {
            name: String,
            emb: Arc<[f32]>,
            photo: PhotoId,
            when: Option<i64>,
        }
        let named: Vec<Named> = s
            .catalog
            .photos()
            .filter(|ph| ph.in_library() && in_scope(ph.id))
            .flat_map(|ph| {
                let when = ph.captured.as_deref().and_then(capture_secs);
                ph.meta
                    .regions
                    .iter()
                    .filter(|r| r.kind == RegionKind::Face)
                    .filter_map(|r| Some(Named { name: r.name.clone()?, emb: s.faces.index.get(ph.id.0, &r.rect)?.clone(), photo: ph.id, when }))
                    .collect::<Vec<_>>()
            })
            .collect();
        let near = |a: &Named, b: &Named| a.photo == b.photo || matches!((a.when, b.when), (Some(x), Some(y)) if (x - y).abs() <= burst);
        let mut sweep: Vec<(f32, usize, usize)> = thresholds.iter().map(|t| (*t, 0, 0)).collect();
        let (mut queries, mut top1, mut unmatchable) = (0usize, 0usize, 0usize);
        for q in &named {
            let others: Vec<&Named> = named.iter().filter(|g| !near(q, g)).collect();
            if !others.iter().any(|g| g.name.eq_ignore_ascii_case(&q.name)) {
                unmatchable += 1;
                continue;
            }
            let refs: Vec<(&str, &[f32])> = others.iter().map(|g| (g.name.as_str(), &g.emb[..])).collect();
            let ranked = matching::rank_top(&q.emb, &refs, top);
            queries += 1;
            if ranked.first().is_some_and(|r| r.name.eq_ignore_ascii_case(&q.name)) {
                top1 += 1;
            }
            for (t, suggested, correct) in sweep.iter_mut() {
                if let Some(sg) = matching::suggest(&ranked, *t, margin) {
                    *suggested += 1;
                    if sg.name.eq_ignore_ascii_case(&q.name) {
                        *correct += 1;
                    }
                }
            }
        }
        let pct = |n: usize, d: usize| if d == 0 { Value::Null } else { json!((n as f64 / d as f64 * 1000.0).round() / 1000.0) };
        Ok(json!({
            "model": s.faces.index.tag,
            "namedFaces": named.len(),
            "queries": queries,
            "unmatchable": unmatchable,
            "pendingPhotos": todo.len().saturating_sub(done),
            "top1": pct(top1, queries),
            "margin": margin,
            "topFaces": top,
            "burstSecs": burst,
            "sweep": sweep.iter().map(|(t, sg, ok)| json!({"threshold": t, "suggested": sg, "correct": ok, "precision": pct(*ok, *sg), "recall": pct(*ok, queries)})).collect::<Vec<_>>(),
        }))
    }

    /// The scan's row in the activity stack: there while `pending` photos are left, its whole the most that were left at
    /// once since the scan last finished (which it returns; 0 when none are left). It can't be stopped from there: the
    /// scan is switched off in Settings.
    fn track(s: &mut Session, pending: u64) -> u64 {
        if pending == 0 {
            s.faces.task = None;
            s.faces.peak = 0;
            return 0;
        }
        s.faces.peak = s.faces.peak.max(pending);
        let task = s.faces.task.get_or_insert_with(|| s.activity.start("faces", "Finding faces", crate::activity::Cancel::No));
        task.progress(s.faces.peak.saturating_sub(pending), s.faces.peak);
        s.faces.peak
    }

    /// What `faces.pump` answers while the scan is not running. An order of the unnamed faces that was started before
    /// that still finishes, so the answer goes on saying how many have.
    fn inactive(s: &Session) -> Value {
        json!({"active": false, "ordersDone": s.faces.arrange.ended, "ordering": s.faces.arrange.is_running(), "saveError": s.faces.save_error()})
    }

    /// `faces.pump`: cheap to call every frame. Takes in what the background worker has finished and, when it is idle,
    /// hands it the next photo with faces to embed. Does nothing (and says so) until recognition is switched on in
    /// Settings with a model chosen.
    pub fn pump(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "faces.pump";
        // how hard the scan may work now, from what the user is doing (the app says); nothing new is started while paused,
        // and what is already running finishes
        let pace = Pace::parse(p.get("pace").and_then(Value::as_str));
        let target = target_workers(pace);
        // A host that wakes less often needs more work in reserve between refills. Keep the
        // old 50 ms default for other callers, and bound even an untrusted interval.
        let refill = match p.get("refillMs") {
            None | Some(Value::Null) => 50,
            Some(ms) => ms.as_u64().ok_or_else(|| bad(C, "refillMs must be a non-negative integer"))?.clamp(50, 250),
        };
        let reserve = (target + PREFETCH) * refill.div_ceil(50) as usize;
        // a model that has finished downloading is installed and switched on here, whether or not recognition was on
        finish_downloads(s);
        s.faces.arrange.take_in(false);
        let enabled = s.face_models_dir.clone().is_some_and(|d| enabled_cached(s, &d));
        if !enabled {
            if s.faces.task.is_some() {
                s.faces.reset_scan();
            }
            return Ok(inactive(s));
        }
        if s.faces.retry_at.is_some_and(|t| Instant::now() < t) {
            track(s, 0);
            return Ok(inactive(s));
        }
        let Ok(embedder) = current_with(s, C, false) else {
            // the chosen model is gone or broken: look again in a few seconds, not every frame
            if s.faces.embedder.is_some() || s.faces.task.is_some() {
                s.faces.model_changed();
            }
            s.faces.retry_at = Some(Instant::now() + Duration::from_secs(3));
            return Ok(inactive(s));
        };
        s.faces.retry_at = None;
        let (embedded, _) = collect(s);
        if (s.faces.index.has_unsaved() || s.faces.scanned.has_unsaved()) && s.faces.saved_at.is_none_or(|t| t.elapsed() >= SAVE_EVERY) {
            match s.faces.index.save() {
                Ok(()) => s.faces.last_save_error = None,
                Err(e) => {
                    let msg = e.to_string();
                    log::warn!("could not save the face embeddings: {msg}");
                    s.faces.last_save_error = Some(msg);
                }
            }
            if let Err(e) = s.faces.scanned.save() {
                log::warn!("could not save the list of searched photos: {e}");
            }
            s.faces.saved_at = Some(Instant::now());
        }
        if s.faces.in_flight.is_empty() && s.faces.queue.is_empty() && s.faces.queue_stamp != Some(s.catalog.revision) {
            // the queue is taken from the end, so it is made last first
            let mut queue = pending(s, &[], true);
            queue.reverse();
            s.faces.queue = queue;
            s.faces.queue_stamp = Some(s.catalog.revision);
        }
        if target > 0 && s.faces.worker.is_none() && !s.faces.queue.is_empty() {
            s.faces.worker = Worker::start(max_workers(), s.faces.epoch);
        }
        // A prepared job can share the preview already in memory. The same worker and
        // memory limits govern new decodes, even with a longer refill interval.
        if let Some(w) = &s.faces.worker {
            w.allow(target, pace);
        }
        // the GPU is held back the same way: a light pace leaves it mostly free for the window's own renders
        let (runs, share) = crate::faces_worker::gpu_pace(pace);
        lightcraft_gpu::faces::set_pace(runs, share);
        // File checks for these jobs can wait for the next progress wake. A visible
        // request for the same path will still wake the window as soon as it is ready.
        let prefetch = s.media.availability.for_prefetch();
        let visible = std::mem::replace(&mut s.media.availability, prefetch);
        while target > 0 && s.faces.in_flight.len() < reserve {
            let Some(id) = s.faces.queue.pop() else { break };
            let Some(job) = prepare(s, id, true) else { continue };
            if s.faces.worker.as_ref().is_some_and(|w| w.submit(embedder.clone(), job)) {
                s.faces.in_flight.insert(id);
            } else {
                break;
            }
        }
        s.media.availability = visible;
        let pending = s.faces.queue.len() + s.faces.in_flight.len();
        let peak = track(s, pending as u64);
        if pending > 0
            && s.faces.queue.is_empty()
            && let Some(worker) = &s.faces.worker
        {
            worker.wake_when_done(&s.activity);
        }
        Ok(json!({
            "active": true,
            "inFlight": s.faces.in_flight.len(),
            "pendingPhotos": pending,
            "peak": peak,
            "indexedFaces": s.faces.index.len(),
            "searchedPhotos": s.faces.scanned.len(),
            "workers": target,
            "embedded": embedded,
            "scanRevisions": s.faces.scan_revisions,
            "ordersDone": s.faces.arrange.ended,
            "ordering": s.faces.arrange.is_running(),
            "saveError": s.faces.save_error(),
        }))
    }

    /// The unnamed faces that look most like the person whose lower-cased name is `key`, best first, at most `limit`: each
    /// is scored like a suggestion (the mean of their closest faces, using the configured count) and kept above four fifths of the
    /// model's suggestion bar, since a person looks at these before anything is named; a face that does not look clearly
    /// more like them than like anyone else already named (by [`DEFAULT_MARGIN`]) is left out. Only faces already embedded can be
    /// found, and only named faces already embedded count as someone else: while the scan runs, a face can be offered until
    /// the faces of the person it looks more like are embedded and checked. Both kinds of comparisons share the slice.
    /// Rival checks can run a small batch past the deadline while primary scoring is still in progress.
    /// `ready` says whether recognition is running at all.
    pub fn similar(s: &mut Session, key: &str, limit: usize, budget: Option<Duration>) -> Similar {
        let none = Similar { items: Vec::new(), ready: false, pending: 0, complete: true, matching: (0, 0) };
        let Some(dir) = s.face_models_dir.clone() else { return none };
        if !enabled_cached(s, &dir) {
            return none;
        }
        let Ok(embedder) = current_with(s, "faces.person", false) else { return none };
        let pending = s.faces.queue.len() + s.faces.in_flight.len();
        let (top, skip_odd) = s.face_matching_basis();
        let stamp = (s.catalog.revision, s.faces.index.generation);
        if s.faces
            .suggestions
            .as_ref()
            .is_none_or(|job| job.name != key || job.tag != s.faces.index.tag || (job.top, job.skip_odd) != (top, skip_odd))
        {
            let job = crate::person_suggestions::Suggestions::new(key.to_string(), s.faces.index.tag.clone());
            s.faces.suggestions = Some(job.with_top(top).with_skip_odd(skip_odd));
        }
        if s.faces
            .suggestions
            .as_mut()
            .is_some_and(|job| job.index_edits != s.faces.index.edit_generation || job.refresh_needed(stamp, budget.is_none()))
        {
            let (mut gallery, mut candidates) = (Vec::new(), Vec::new());
            // everyone else's named faces, by person (in a fixed order, so an unchanged library is seen as unchanged)
            let mut others: std::collections::BTreeMap<String, Vec<Arc<[f32]>>> = std::collections::BTreeMap::new();
            for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
                for (index, r) in ph.meta.regions.iter().enumerate().filter(|(_, r)| r.kind == RegionKind::Face) {
                    let Some(e) = s.faces.index.get(ph.id.0, &r.rect) else { continue };
                    let named = r.name.as_deref().map(|n| n.trim().to_lowercase());
                    let is_person = named.as_deref() == Some(key);
                    if let Some(n) = named.filter(|_| !is_person) {
                        if !n.is_empty() {
                            others.entry(n).or_default().push(e.clone());
                        }
                        continue;
                    }
                    let face = crate::person_suggestions::Face {
                        key: (ph.id.0, index),
                        rect: r.rect,
                        view: s.faces.index.view(ph.id.0, &r.rect).unwrap_or(r.rect),
                        embedding: e.clone(),
                    };
                    if is_person {
                        gallery.push(face);
                    } else {
                        candidates.push(face);
                    }
                }
            }
            // with Settings ▸ Faces ▸ Ignore a person's odd faces, only their typical faces: a face from behind named after
            // them would bring every other back of a head along
            if skip_odd {
                let typical = typical_faces(gallery.iter().map(|f| &f.embedding));
                gallery.retain(|f| typical.contains(&f.embedding.as_ptr().addr()));
                for faces in others.values_mut() {
                    let typical = typical_faces(faces.iter());
                    faces.retain(|e| typical.contains(&e.as_ptr().addr()));
                }
            }
            if let Some(job) = &mut s.faces.suggestions {
                job.index_edits = s.faces.index.edit_generation;
                job.set_others(others.into_values().collect());
                if budget.is_some() {
                    job.refresh_incremental(gallery, candidates, stamp);
                } else {
                    job.refresh(gallery, candidates, stamp);
                }
            }
        }
        let Some(job) = &mut s.faces.suggestions else { return none };
        let deadline = budget.map(|duration| Instant::now() + duration);
        let worked = job.step(deadline);
        let bar = embedder.manifest().thresholds.match_cosine.unwrap_or(DEFAULT_THRESHOLD) * 0.8;
        let (whole, progress) = (job.current_complete(), job.progress());
        // a face is offered only when it looks clearly more like this person than like anyone else already named, by the
        // margin name suggestions ask for: one that looks more like someone else is theirs (two people who look alike),
        // and one that looks about as much like everybody is a poor face (tiny, blurred, from behind) that would fill
        // the page
        let (found, (checked, to_check)) = job.screened(bar, DEFAULT_MARGIN, limit, deadline, worked);
        let items = found
            .into_iter()
            .filter_map(|(face, score)| {
                let photo = s.catalog.photo(PhotoId(face.key.0))?;
                let region = photo.meta.regions.get(face.key.1)?;
                if region.kind != RegionKind::Face || region.name.is_some() || region.rect != face.rect {
                    return None;
                }
                let mut row = super::reviewed_face(photo, face.key.1, region, face.view);
                row["score"] = json!(score);
                Some(row)
            })
            .collect();
        let complete = whole && checked == to_check;
        let done = progress.0 + checked;
        let total = (progress.1 + to_check).max(done + usize::from(!complete));
        Similar { items, ready: true, pending, complete, matching: (done, total) }
    }

    /// The faces of a person that stand for them ([`matching::typical`]), told by where their embedding is.
    fn typical_faces<'a>(faces: impl Iterator<Item = &'a Arc<[f32]>>) -> std::collections::HashSet<usize> {
        let all: Vec<&[f32]> = faces.map(|e| &e[..]).collect();
        matching::typical(&all).into_iter().map(|f| f.as_ptr().addr()).collect()
    }

    /// Everyone named in the library with the embeddings of their faces.
    fn named_people(s: &Session) -> Vec<Person> {
        let mut people: Vec<Person> = Vec::new();
        let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
            for r in ph.meta.regions.iter().filter(|r| r.kind == RegionKind::Face) {
                let Some(name) = r.name.as_deref() else { continue };
                let Some(e) = s.faces.index.get(ph.id.0, &r.rect) else { continue };
                let key = name.to_lowercase();
                match at.get(&key).and_then(|i| people.get_mut(*i)) {
                    Some(p) => p.faces.push(e.clone()),
                    None => {
                        at.insert(key.clone(), people.len());
                        people.push(Person { key, shown: name.to_string(), faces: vec![e.clone()] });
                    }
                }
            }
        }
        people
    }

    /// Put the unnamed faces `all` in order of likeness (the ones already embedded; the rest follow in photo order) and
    /// find a name for those the named faces recognise, for the first `limit` of them.
    ///
    /// That is worked out on a thread of its own ([`crate::faces_arrange`]). With `wait` this waits for it; without, the
    /// faces are put as the last finished run had them, those it did not know after them, and `ordering` says that a run
    /// is at work (`faces.pump` takes its result in).
    pub fn arrange_unnamed(s: &mut Session, all: &mut Vec<(u64, usize, Rect)>, limit: usize, wait: bool) -> super::Arranged {
        let none = super::Arranged { ordered: false, ready: false, ordering: false, suggestions: Default::default() };
        let Some(dir) = s.face_models_dir.clone() else { return none };
        if !enabled_cached(s, &dir) {
            return none;
        }
        let Ok(embedder) = current_with(s, "faces.unnamed", false) else { return none };
        let embedded: Vec<Option<Embedding>> = all.iter().map(|(photo, _, rect)| s.faces.index.get(*photo, rect).cloned()).collect();
        // (the faces asked for may be those of the photos the view shows, which can change with nothing else changing)
        let listed = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            all.iter().zip(&embedded).filter(|(_, e)| e.is_some()).for_each(|((photo, index, _), _)| (photo, index).hash(&mut h));
            h.finish()
        };
        let top = s.face_matching_basis().0;
        let stamp = (s.catalog.revision, s.faces.index.generation, listed, top);
        let mut ordering = false;
        if embedded.iter().any(Option::is_some) {
            s.faces.arrange.take_in(false);
            while !s.faces.arrange.is_settled(stamp) {
                if !s.faces.arrange.is_running() {
                    let input = Input {
                        people: named_people(s),
                        faces: embedded.iter().flatten().take(MAX_ARRANGED).cloned().collect(),
                        threshold: embedder.manifest().thresholds.match_cosine.unwrap_or(DEFAULT_THRESHOLD),
                        margin: DEFAULT_MARGIN,
                        top,
                    };
                    s.faces.arrange.start(stamp, input);
                }
                if !wait {
                    ordering = true;
                    break;
                }
                s.faces.arrange.take_in(true);
            }
        }
        let last = s.faces.arrange.last();
        // where each face goes: by its place in the order, then the other embedded ones, then the rest
        let mut placed: Vec<((u8, usize), (u64, usize, Rect))> = all
            .drain(..)
            .zip(&embedded)
            .map(|(face, e)| match e {
                Some(e) => (last.place(e).map_or((1, 0), |place| (0, place)), face),
                None => ((2, 0), face),
            })
            .collect();
        placed.sort_by_key(|(at, _)| *at);
        // Keep the last order while the worker is busy or failed, but suppress scores that
        // still depend on a removed exemplar, even when the person has other active faces.
        let suggestions = if (ordering || s.faces.arrange.is_outdated()) && !last.keeps_exemplars(&named_people(s)) {
            Default::default()
        } else {
            placed
                .iter()
                .take(limit)
                .filter(|((group, _), _)| *group == 0)
                .filter_map(|((_, place), (photo, index, _))| Some(((*photo, *index), last.suggestion(*place)?.clone())))
                .collect()
        };
        let ordered = placed.first().is_some_and(|((group, _), _)| *group == 0);
        all.extend(placed.into_iter().map(|(_, face)| face));
        super::Arranged { ordered, ready: true, ordering, suggestions }
    }

    /// `topFaces` asked for in a command (1 to 8, refused otherwise, as `faces.matching` refuses it), else the setting.
    fn top_faces_param(s: &mut Session, cmd: &str, p: &Value) -> Result<usize> {
        let asked = match p.get("topFaces") {
            Some(v) => top_faces_value(cmd, v, "the count chosen in Settings")?,
            None => None,
        };
        Ok(asked.unwrap_or_else(|| s.face_matching_basis().0))
    }

    /// Whether face recognition is switched on, looked up at most once a second.
    fn enabled_cached(s: &mut Session, dir: &std::path::Path) -> bool {
        if let Some((t, on)) = s.faces.enabled_seen
            && t.elapsed() < RECHECK
        {
            return on;
        }
        let on = read_settings(dir).enabled;
        s.faces.enabled_seen = Some((Instant::now(), on));
        on
    }

    pub fn suggest(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "faces.suggest";
        let embedder = current(s, C)?;
        collect(s);
        let targets = s.targets(p)?;
        let model_threshold = embedder.manifest().thresholds.match_cosine;
        let num = |k: &str| p.get(k).and_then(Value::as_f64).filter(|v| v.is_finite()).map(|v| v as f32);
        let threshold = num("threshold").or(model_threshold).unwrap_or(DEFAULT_THRESHOLD);
        let margin = num("margin").unwrap_or(DEFAULT_MARGIN);
        let top = top_faces_param(s, C, p)?;
        // the photos asked about are embedded first, then the named faces they are compared with, within the budget
        let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(1500).min(600_000));
        let started = Instant::now();
        let todo = pending(s, &targets, false);
        let mut done = 0;
        for id in &todo {
            // a budget of zero only looks at what is already embedded
            if budget.is_zero() || (done > 0 && started.elapsed() >= budget) {
                break;
            }
            embed_photo(s, *id, &embedder)?;
            done += 1;
        }
        let pending_photos: Vec<u64> = todo.iter().skip(done).map(|id| id.0).collect();
        let gallery: Vec<(String, Arc<[f32]>)> = s
            .catalog
            .photos()
            .filter(|ph| ph.in_library())
            .flat_map(|ph| {
                ph.meta
                    .regions
                    .iter()
                    .filter(|r| r.kind == RegionKind::Face)
                    .filter_map(|r| Some((r.name.clone()?, s.faces.index.get(ph.id.0, &r.rect)?.clone())))
                    .collect::<Vec<_>>()
            })
            .collect();
        let refs: Vec<(&str, &[f32])> = gallery.iter().map(|(n, e)| (n.as_str(), &e[..])).collect();
        let mut photos = Vec::new();
        for id in &targets {
            let Some(photo) = s.catalog.photo(*id) else { continue };
            let mut faces = Vec::new();
            for (index, r) in photo.meta.regions.iter().enumerate().filter(|(_, r)| r.kind == RegionKind::Face && r.name.is_none()) {
                let Some(q) = s.faces.index.get(id.0, &r.rect) else {
                    faces.push(json!({"index": index, "pending": true}));
                    continue;
                };
                let ranked = matching::rank_top(q, &refs, top);
                let suggestion = matching::suggest(&ranked, threshold, margin);
                faces.push(json!({
                    "index": index,
                    "suggestion": suggestion.as_ref().map(|x| json!({"name": x.name, "score": x.score, "runnerUp": x.runner_up.as_ref().map(|(n, sc)| json!({"name": n, "score": sc}))})),
                    "candidates": ranked.iter().take(3).map(|c| json!({"name": c.name, "score": c.score, "faces": c.faces})).collect::<Vec<_>>(),
                }));
            }
            photos.push(json!({"id": id.0, "faces": faces}));
        }
        Ok(
            json!({"model": s.faces.index.tag, "threshold": threshold, "margin": margin, "topFaces": top, "galleryFaces": gallery.len(), "pendingPhotos": pending_photos, "photos": photos}),
        )
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::tests_face_recognize::{install_yunet, region, set_regions, setup, temp, two_photos};

        fn unit(parts: &[(usize, f32)]) -> Vec<f32> {
            let mut v = vec![0.0; 64];
            for (i, x) in parts {
                v[*i] = *x;
            }
            let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            v.iter().map(|x| x / n).collect()
        }

        /// A session with a tiny model loaded (so the index has its model's tag).
        fn loaded(name: &str) -> (Session, std::path::PathBuf) {
            let d = temp(name);
            let (mut s, _) = setup(&d, 64);
            s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
            (s, d)
        }

        fn finished(s: &Session, id: PhotoId, found: Option<Vec<Rect>>, results: Vec<(Rect, Option<Vec<f32>>, Rect)>) -> Done {
            let (content, turn) = s.catalog.photo(id).map(|p| (crate::media::content_key(p), p.develop.orientation)).unwrap_or_default();
            Done { tag: s.faces.index.tag.clone(), epoch: s.faces.epoch, id, content, results, detect_wanted: true, found, turn }
        }

        #[test]
        fn faces_found_by_the_scan_become_unnamed_regions_without_an_undo_step() {
            let (mut s, d) = loaded("found");
            let (a, b) = two_photos(&s);
            set_regions(&mut s, b, vec![region(0.1, Some("Ann"))]);
            let (undo, redo) = (s.undo.len(), s.redo.len());
            let found = region(0.3, None).rect;
            let done = finished(&s, a, Some(vec![found]), vec![(found, Some(unit(&[(0, 1.0)])), found)]);
            assert_eq!(ingest(&mut s, done), (1, 0));
            let regions = &s.catalog.photo(a).unwrap().meta.regions;
            assert_eq!(regions.len(), 1);
            assert!(regions[0].kind == RegionKind::Face && regions[0].name.is_none() && regions[0].rect == found);
            assert!(regions[0].description.as_deref().unwrap().starts_with(MARK), "marked as detected");
            // not something the user did, and its embedding is already there
            assert_eq!((s.undo.len(), s.redo.len()), (undo, redo));
            assert!(s.skip_auto_write, "no sidecar is rewritten for it");
            assert!(s.faces.scanned.contains(a.0) && s.faces.index.contains(a.0, &found));
            // a photo that has faces by now (the user, an import) keeps exactly those
            let other = region(0.6, None).rect;
            let done = finished(&s, b, Some(vec![other]), vec![(other, None, other)]);
            ingest(&mut s, done);
            assert_eq!(s.catalog.photo(b).unwrap().meta.regions.len(), 1);
            assert!(s.faces.scanned.contains(b.0));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_result_made_for_an_old_turn_is_dropped_and_its_photo_queued_again() {
            use lightcraft_geom::Orientation;
            let (mut s, d) = loaded("oldturn");
            let (a, b) = two_photos(&s);
            let face = region(0.3, None).rect;
            let stale = finished(&s, a, None, vec![(face, Some(unit(&[(0, 1.0)])), face)]);
            // Rotate Right while the photo was with the worker, and a backlog is left
            s.faces.queue = vec![b];
            let mut settings = (*s.catalog.photo(a).unwrap().develop).clone();
            settings.orientation = Orientation::Rotate90;
            // (applied to the catalog alone: the session's rotation commands would queue the photo themselves)
            s.catalog.apply(Op::SetDevelop { id: a, settings: Arc::new(settings), label: "Rotate Right".into(), edited: None }).unwrap();
            assert_eq!(ingest(&mut s, stale), (0, 0));
            assert!(!s.faces.index.contains(a.0, &face));
            assert_eq!(s.faces.queue, vec![b, a], "taken first, before the backlog");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_photo_turned_and_back_while_with_the_worker_has_its_other_faces_read_next() {
            let (mut s, d) = loaded("turnback");
            let (a, b) = two_photos(&s);
            let (read, drawn) = (region(0.1, Some("Ann")), region(0.5, None));
            let (first, second) = (read.rect, drawn.rect);
            set_regions(&mut s, a, vec![read, drawn]);
            s.faces.index.insert(a.0, &first, unit(&[(0, 1.0)]));
            // the worker has the second face, and a backlog is left
            let done = finished(&s, a, None, vec![(second, Some(unit(&[(1, 1.0)])), second)]);
            s.faces.in_flight.insert(a);
            s.faces.queue = vec![b];
            s.execute("photo.rotateRight", &json!({"ids": [a.0]})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
            assert!(s.faces.index.get(a.0, &first).is_none());
            assert_eq!(ingest(&mut s, done), (1, 0));
            assert_eq!(s.faces.queue, vec![b, a], "the face read before the turn is read again before the backlog");
            // once no face is left to read, the photo is not queued again
            s.faces.queue = vec![b];
            let done = finished(&s, a, None, vec![(first, Some(unit(&[(0, 1.0)])), first)]);
            assert_eq!(ingest(&mut s, done), (1, 0));
            assert_eq!(s.faces.queue, vec![b]);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_photo_that_could_not_be_searched_is_left_alone_for_the_session() {
            let (mut s, d) = loaded("scanfail");
            let (a, _) = two_photos(&s);
            assert!(needs_search(&s, s.catalog.photo(a).unwrap()));
            let done = finished(&s, a, None, vec![]);
            ingest(&mut s, done);
            assert!(!s.faces.scanned.contains(a.0), "not remembered as searched: the file may come back");
            assert!(!needs_search(&s, s.catalog.photo(a).unwrap()), "but not retried on every pass");
            assert!(!pending(&s, &[], true).contains(&a));
            let _ = std::fs::remove_dir_all(&d);
        }

        /// A video went to the image decoders to be searched for faces and failed, once each launch: it is skipped, as the
        /// grid's thumbnails skip it (issue #2682 is about those).
        #[test]
        fn a_video_is_not_searched_for_faces() {
            let (mut s, d) = loaded("video");
            let (a, _) = two_photos(&s);
            let id = s.catalog.alloc_photo_id();
            let path = d.join("clip.mp4").to_string_lossy().into_owned();
            let clip = Photo::new(id, lightcraft_catalog::Source::File { path }, "clip.mp4", "VIDEO", 1920, 1080, "2026-10-24T00:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(clip) }).unwrap();
            assert!(needs_search(&s, s.catalog.photo(a).unwrap()), "a photo is searched");
            assert!(!needs_search(&s, s.catalog.photo(id).unwrap()));
            assert!(!pending(&s, &[], true).contains(&id));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn only_the_background_scan_looks_for_faces_and_only_in_photos_without_any() {
            let (mut s, d) = loaded("search");
            // finding faces needs the detector, which is not bundled; without it the scan only embeds
            let detector = install_yunet(&mut s);
            let (a, b) = two_photos(&s);
            set_regions(&mut s, b, vec![region(0.1, Some("Ann")), region(0.5, None)]);
            // `faces.index` embeds what is boxed; only the scan (search = true) also searches the rest, last
            assert_eq!(pending(&s, &[], false), vec![b]);
            let scan = pending(&s, &[], true);
            assert_eq!(scan.first(), Some(&b), "named faces first");
            assert!(scan.contains(&a) && scan.len() > 2, "the unsearched photos follow");
            assert!(prepare(&mut s, a, false).is_none(), "nothing to embed in a photo without boxes");
            if detector {
                assert!(prepare(&mut s, a, true).is_some_and(|p| p.detect && p.todo.is_empty()));
            } else {
                assert!(prepare(&mut s, a, true).is_none(), "no detector: nothing to do, and not marked as searched");
            }
            assert!(prepare(&mut s, b, true).is_some_and(|p| !p.detect && p.todo.len() == 2), "a photo with boxes is not searched");
            // once searched, a photo is not searched again
            s.faces.scanned.insert(a.0);
            assert!(!pending(&s, &[], true).contains(&a));
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn opening_another_library_forgets_the_old_ones_faces() {
            let (mut s, d) = loaded("newlib");
            let (a, _) = two_photos(&s);
            let rect = region(0.2, None).rect;
            s.faces.index.insert(a.0, &rect, unit(&[(0, 1.0)]));
            s.faces.scanned.insert(a.0);
            let epoch = s.faces.epoch;
            let old = finished(&s, a, Some(vec![rect]), vec![(rect, Some(unit(&[(1, 1.0)])), rect)]);
            s.open_library(d.join("second"), true).unwrap();
            assert_eq!((s.faces.index.len(), s.faces.scanned.len(), s.faces.queue.len(), s.faces.in_flight.len()), (0, 0, 0, 0));
            assert!(s.faces.epoch != epoch && s.faces.embedder.is_none());
            // a worker that was still busy with the old library cannot put its faces into the new one
            assert_eq!(ingest(&mut s, old), (0, 0));
            assert!(s.faces.index.len() == 0 && !s.faces.scanned.contains(a.0));
            let _ = std::fs::remove_dir_all(&d);
        }

        /// Issue #5392: a content update that keeps the photo's content hash (Convert to DNG records the DNG's size) is no
        /// new file: the faces embedded from it and the record that it was searched stay, so faces the user deleted
        /// don't come back.
        #[test]
        fn a_content_update_with_the_same_hash_keeps_the_faces() {
            let (mut s, d) = loaded("same-content");
            let (a, _) = two_photos(&s);
            // the photo's content hash on record, as an import from a file gives it
            let p = s.catalog.photo(a).unwrap().clone();
            let hashed = Op::SetContent {
                id: a,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: Some("raw".into()),
                preview_only: p.preview_only.clone(),
                preview_checked: p.preview_checked.clone(),
            };
            s.catalog.apply(hashed).unwrap();
            let rect = region(0.2, None).rect;
            s.faces.index.insert(a.0, &rect, unit(&[(0, 1.0)]));
            s.faces.scanned.insert(a.0);
            let p = s.catalog.photo(a).unwrap().clone();
            let resized = Op::SetContent {
                id: a,
                width: p.width,
                height: p.height,
                file_size: p.file_size + 1000,
                content_hash: p.content_hash.clone(),
                preview_only: p.preview_only.clone(),
                preview_checked: p.preview_checked.clone(),
            };
            s.commit("Convert 1 Photo to DNG", resized).unwrap();
            assert!(s.faces.index.get(a.0, &rect).is_some() && s.faces.scanned.contains(a.0), "the faces stay");
            assert!(!needs_search(&s, s.catalog.photo(a).unwrap()), "the photo isn't searched again");
            let _ = std::fs::remove_dir_all(&d);
        }

        /// A Reload that finds the file replaced (an outside edit) gives the photo other pixels: what a worker made from
        /// the old file is dropped when it comes back, the faces already embedded from it are forgotten and the photo is
        /// searched again (issue #1524).
        #[test]
        fn faces_made_from_a_replaced_file_are_dropped() {
            let (mut s, d) = loaded("replaced");
            let (a, b) = two_photos(&s);
            let rect = region(0.2, None).rect;
            s.faces.index.insert(a.0, &rect, unit(&[(0, 1.0)]));
            s.faces.scanned.insert(a.0);
            s.faces.index.insert(b.0, &rect, unit(&[(1, 1.0)]));
            s.faces.scanned.insert(b.0);
            let old = finished(&s, a, Some(vec![rect]), vec![(rect, Some(unit(&[(2, 1.0)])), rect)]);
            let (width, height) = s.catalog.photo(a).map(|p| (p.width, p.height)).unwrap();
            let replace = Op::SetContent {
                id: a,
                width,
                height,
                file_size: 1234,
                content_hash: Some("edited".into()),
                preview_only: None,
                preview_checked: String::new(),
            };
            s.commit("Reload Changed Files", replace).unwrap();
            assert!(s.faces.index.get(a.0, &rect).is_none() && !s.faces.scanned.contains(a.0), "the old file's faces are forgotten");
            assert!(needs_search(&s, s.catalog.photo(a).unwrap()), "and the photo is searched again");
            assert!(s.faces.index.get(b.0, &rect).is_some() && s.faces.scanned.contains(b.0), "other photos keep theirs");
            assert_eq!(ingest(&mut s, old), (0, 0), "a result made from the old file is dropped");
            assert!(s.catalog.photo(a).unwrap().meta.regions.is_empty() && !s.faces.scanned.contains(a.0));
            // what is made from the new file is taken in
            let new = finished(&s, a, Some(vec![rect]), vec![(rect, Some(unit(&[(3, 1.0)])), rect)]);
            assert_eq!(ingest(&mut s, new), (1, 0));
            assert!(s.faces.scanned.contains(a.0) && s.faces.index.get(a.0, &rect).is_some());
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn the_unnamed_faces_that_look_like_a_person_come_best_first() {
            let (mut s, d) = loaded("similar");
            let (a, b) = two_photos(&s);
            let c = s.catalog.photos().map(|p| p.id).find(|id| *id != a && *id != b).unwrap();
            set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, Some("Bob"))]);
            set_regions(&mut s, b, vec![region(0.1, None), region(0.5, None)]);
            set_regions(&mut s, c, vec![region(0.3, None)]);
            let put = |s: &mut Session, id: PhotoId, x: f64, v: Vec<f32>| s.faces.index.insert(id.0, &region(x, None).rect, v);
            put(&mut s, a, 0.1, unit(&[(0, 1.0)])); // Ann
            put(&mut s, a, 0.5, unit(&[(1, 1.0)])); // Bob
            put(&mut s, b, 0.1, unit(&[(0, 0.95), (1, 0.05)])); // looks just like Ann
            put(&mut s, b, 0.5, unit(&[(1, 1.0)])); // looks like Bob, not Ann
            put(&mut s, c, 0.3, unit(&[(0, 0.8), (1, 0.6)])); // somewhat like Ann
            let r = similar(&mut s, "ann", 10, None);
            assert!(r.ready);
            let found: Vec<(u64, u64)> = r.items.iter().map(|i| (i["photo"].as_u64().unwrap(), i["index"].as_u64().unwrap())).collect();
            assert_eq!(found, vec![(b.0, 0), (c.0, 0)], "best first; the face that looks like Bob is left out");
            assert!(r.items[0]["score"].as_f64().unwrap() > r.items[1]["score"].as_f64().unwrap());
            assert_eq!(similar(&mut s, "ann", 1, None).items.len(), 1, "capped");
            // The positive control above produces both candidates. Ignoring a candidate excludes
            // that exact pair; ignoring Ann's only exemplar must exclude the remaining candidate.
            s.execute("faces.ignore", &json!({"faces": [r.items[0]]})).unwrap();
            let pairs = |r: Similar| r.items.iter().map(|i| (i["photo"].as_u64().unwrap(), i["index"].as_u64().unwrap())).collect::<Vec<_>>();
            assert_eq!(pairs(similar(&mut s, "ann", 10, Some(Duration::ZERO))), vec![(c.0, 0)], "the next poll drops the ignored candidate");
            let ann = s.execute("faces.person", &json!({"name": "Ann"})).unwrap();
            s.execute("faces.ignore", &json!({"faces": ann["confirmed"]})).unwrap();
            assert!(pairs(similar(&mut s, "ann", 10, Some(Duration::ZERO))).is_empty(), "the next poll drops scores based on the ignored exemplar");
            let restore = json!({"faces": ann["confirmed"], "ignored": false});
            s.execute("faces.ignore", &restore).unwrap();
            assert_eq!(pairs(similar(&mut s, "ann", 10, None)), vec![(c.0, 0)], "restoring the exemplar restores its suggestion");
            assert!(similar(&mut s, "nobody", 10, None).items.is_empty());
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_budgeted_person_query_reports_rival_checks_after_primary_matching() {
            let (mut s, d) = loaded("similar-progress");
            let (a, b) = two_photos(&s);
            let rival_faces: Vec<_> = (0..96).map(|i| region(0.2 + i as f64 * 0.005, Some("Bob"))).collect();
            set_regions(&mut s, a, std::iter::once(region(0.1, Some("Ann"))).chain(rival_faces.clone()).collect());
            set_regions(&mut s, b, vec![region(0.1, None)]);
            let ann = unit(&[(0, 1.0)]);
            s.faces.index.insert(a.0, &region(0.1, None).rect, ann.clone());
            s.faces.index.insert(b.0, &region(0.1, None).rect, ann);
            for rival in rival_faces {
                s.faces.index.insert(a.0, &rival.rect, unit(&[(1, 1.0)]));
            }
            assert!(similar(&mut s, "ann", 0, None).complete, "score the candidates without screening any");
            let first = similar(&mut s, "ann", 1, Some(Duration::ZERO));
            assert!(!first.complete && first.items.is_empty(), "a slice can yield inside one rival's gallery");
            assert!(first.matching.0 > 0 && first.matching.0 < first.matching.1, "primary matching is done: {:?}", first.matching);
            let done = (0..96)
                .find_map(|_| {
                    let next = similar(&mut s, "ann", 1, Some(Duration::ZERO));
                    next.complete.then_some(next)
                })
                .expect("screening resumes and finishes");
            assert_eq!(done.items.len(), 1);
            assert_eq!(done.matching.0, done.matching.1);
            assert!(done.matching.0 > first.matching.0);
            assert_eq!(similar(&mut s, "ann", 1, None).items, done.items);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn a_page_whose_first_faces_all_look_more_like_someone_else_checks_further() {
            let (mut s, d) = loaded("similar-further");
            let (a, b) = two_photos(&s);
            let c = s.catalog.photos().map(|p| p.id).find(|id| *id != a && *id != b).unwrap();
            set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, Some("Bob"))]);
            // a full first window of faces like Ann but more like Bob, then ten a little less like her and nothing like him
            let (limit, window) = (64, 64 * crate::person_suggestions::RIVAL_CHECKS);
            set_regions(&mut s, b, (0..window).map(|i| region(i as f64 * 0.001, None)).collect());
            set_regions(&mut s, c, (0..10).map(|i| region(i as f64 * 0.01, None)).collect());
            let put = |s: &mut Session, id: PhotoId, x: f64, v: Vec<f32>| s.faces.index.insert(id.0, &region(x, None).rect, v);
            put(&mut s, a, 0.1, unit(&[(0, 1.0)])); // Ann
            put(&mut s, a, 0.5, unit(&[(0, 0.6), (1, 0.8)])); // Bob
            for i in 0..window {
                put(&mut s, b, i as f64 * 0.001, unit(&[(0, 0.75), (1, 0.66)]));
            }
            for i in 0..10 {
                put(&mut s, c, i as f64 * 0.01, unit(&[(0, 0.7), (2, 0.714)]));
            }
            let r = similar(&mut s, "ann", limit, None);
            let photos: Vec<u64> = r.items.iter().map(|i| i["photo"].as_u64().unwrap()).collect();
            assert_eq!(photos, vec![c.0; 10], "the faces past the first window are found, the ones like Bob are not");
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use serde_json::Value;

    use super::super::bad;
    use crate::{Result, Session};

    pub fn index(_: &mut Session, _: &Value) -> Result<Value> {
        Err(bad("faces.index", "this build cannot run face recognition"))
    }

    pub fn suggest(_: &mut Session, _: &Value) -> Result<Value> {
        Err(bad("faces.suggest", "this build cannot run face recognition"))
    }

    pub fn evaluate(_: &mut Session, _: &Value) -> Result<Value> {
        Err(bad("faces.evaluate", "this build cannot run face recognition"))
    }

    pub fn pump(_: &mut Session, _: &Value) -> Result<Value> {
        Ok(serde_json::json!({"active": false}))
    }

    pub fn similar(_: &mut Session, _: &str, _: usize, _: Option<std::time::Duration>) -> super::Similar {
        super::Similar { items: Vec::new(), ready: false, pending: 0, complete: true, matching: (0, 0) }
    }

    pub fn arrange_unnamed(_: &mut Session, _: &mut Vec<(u64, usize, lightcraft_geom::Rect)>, _: usize, _: bool) -> super::Arranged {
        super::Arranged { ordered: false, ready: false, ordering: false, suggestions: Default::default() }
    }
}

/// Register face review queries and explicit catalog-only identity mutations.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "faces.ignore",
            "Ignore Faces",
            [],
            None,
            "{faces: [{photo, index, rect, reviewToken}], ignored?: boolean (default true)} → {changed, ignored} — ignore or restore 1..100000 reviewed faces atomically. Pass rows from faces.unnamed, faces.person or faces.ignored with their opaque reviewToken and catalog rect, not the display crop. Duplicate identities count once; already-desired states succeed without an undo step. Stale or invalid targets reject the whole batch, even when two records share a box. After a sidecar refresh, reload the face list before submitting or retrying selections; region indices may have changed. Changes are one catalog-only undo step; originals and sidecars stay untouched. Requires catalog format 47; older libraries upgrade on open. Restore large libraries in page-sized batches from faces.ignored",
            super::always,
            ignore_faces
        ),
        cmd!(query "faces.ignored", "Ignored Faces", [], None,
            "{offset?: 0, limit?: 1000} → {total, offset, limit, hasNext, revision, faces: [{photo, index, rect, reviewToken, view, name, description}]} — review ignored faces in catalog order without a model; limit is 1..5000. Offsets describe the current catalog revision, not a snapshot across edits; after a mutation refresh the page and clamp its offset to the last valid page. Restore pages with faces.ignore using ignored:false and the returned rows", super::always, ignored_faces),
        cmd!(
            "faces.index",
            "Index Faces",
            [],
            None,
            "{budgetMs?: 200, ids?: [photo ids to do first]} → {embedded, photosDone, pendingPhotos, indexedFaces, ms, saveError} — embed the faces in the library with the chosen recognition model, as many photos as fit in the time (at least one); call again until `pendingPhotos` is 0. `saveError` is why the embeddings could not be written to the cache file, or that the cache file could not be loaded (else null). `budgetMs: 0` only reports",
            super::always,
            imp::index
        ),
        cmd!(
            "faces.suggest",
            "Suggest Names for Faces",
            [],
            None,
            "{ids?, threshold?, margin?, topFaces?: 1..8 | null, budgetMs?} → {topFaces, photos: [{id, faces: [{index, suggestion: {name, score, runnerUp} | null, candidates: [{name, score}]}]}]} — who the unnamed faces in these photos might be, from the faces already named in the library. Only suggestions: nothing is named",
            super::always,
            imp::suggest
        ),
        cmd!(
            query "faces.pump",
            "Index Faces in the Background",
            [],
            None,
            "{pace?: pause | light | normal | full, refillMs?: 50} → {active, inFlight, pendingPhotos, indexedFaces, searchedPhotos, workers, embedded, scanRevisions, ordersDone, ordering, saveError} — collects finished photos and queues work until the next call (refillMs defaults to 50 and is limited to 50–250 ms). Pace limits simultaneous decodes (none when paused, one when light, half the machine's threads when normal, four fifths when full). It also takes in the order of the unnamed faces (`ordersDone` counts the finished ones, so ask `faces.unnamed` again when it changes; `ordering` says one is being worked out); `scanRevisions` is how many of the catalog's revisions were the scan adding faces. Inactive (only `active`, `ordersDone`, `ordering` and `saveError`) until face recognition is on in Settings with a model chosen; `saveError` is why the embeddings could not be written to the cache file, or that the cache file could not be loaded (else null)",
            super::always,
            imp::pump
        ),
        cmd!(
            "faces.evaluate",
            "Evaluate Face Recognition",
            [],
            None,
            "{budgetMs?: 0, burstSecs?: 5, margin?, thresholds?: [..], topFaces?: 1..8 | null, scope?: \"visible\"} → {queries, top1, topFaces, sweep: [{threshold, suggested, correct, precision, recall}]} — leave-one-out over your named faces: each is ranked against the others (ignoring shots within burstSecs of it) to show how well the chosen model recognises people in *your* photos and which threshold to trust. Faces not yet embedded are done within budgetMs (`faces.index` does them all); counts only",
            super::always,
            imp::evaluate
        ),
        cmd!(
            query "faces.unnamed",
            "Unnamed Faces",
            [],
            None,
            "{limit?: 600, scope?: \"view\", wait?: true} → {total, faces: [{photo, index, rect, reviewToken, view, suggestion: {name, score} | null}], ordered, ready, ordering} — the faces nobody has named, in the library or, with `scope: \"view\"`, in the photos the view shows (its source and filter bar, the person filter aside: what the People view lists; under All Photos, Missing Photos and Recently Deleted the library, by the filter bar); with recognition running, look-alikes are next to each other and a face the named ones recognise carries the name they suggest. The order is worked out on a background thread. With `wait: false` the answer comes at once, in the last finished order (faces it did not know come after it), and `ordering: true` says a newer one is being worked out: `faces.pump` takes it in, then ask again. `view` is the box to show the face by. Name them with `faces.nameFaces`",
            super::always,
            unnamed
        ),
        cmd!(
            "faces.nameFaces",
            "Name Faces",
            [],
            None,
            "{faces: [{photo, index}], name} → {named, photos} — name (or, with a null or empty name, clear) many face regions as one undoable step; the sidecar is not touched",
            super::always,
            name_faces
        ),
        cmd!(
            query "faces.people",
            "Named People",
            [],
            None,
            "{sort?: \"photos\" | \"name\", limit?: positive integer, cursor?: string} → {people: [{name: string | null, nameCursor?, photos, photo, face: {x0, y0, x1, y1}}], total, nextCursor: string | null} or {namePart, nextCursor} — a page of the Named People cards for the view's source and filter bar, the person filter aside. All Photos, Missing Photos and Recently Deleted use the library and filter bar. `photos` is how many photos each person is in, `photo` and `face` their largest face there. Most photos first, then by name, or `sort: \"name\"` for A to Z, ignoring capitals. Each page fits a 6 MiB serialized card budget and the optional card limit. Pass `nextCursor` as `cursor` with the same sort until it is null. If a card's name would exceed the budget, `name` is null. Pass its `nameCursor` as `cursor` with the same sort and join the `namePart` strings, following their own `nextCursor` until null. The card page's `nextCursor` continues the list. If the list changes, restart without a cursor",
            super::always,
            people
        ),
        cmd!(
            query "faces.person",
            "Faces of a Person",
            [],
            None,
            "{name, more?: 120, budgetMs?: 1..20, moreOnly?: false} → {name, total, ignoredTotal, confirmed: [{photo, index, rect, reviewToken, view}], more: [{photo, index, rect, reviewToken, view, score}], ready, pendingPhotos, complete, matching: {done, total}} — the active faces named `name` across the library, the count of ignored faces with that name, and the unnamed faces that look most like the active faces (best first, already embedded ones only, once recognition is on). With budgetMs, poll until complete. Suggestions appear as they are scored and checked against other named people. Rival checks can run one small batch past the shared deadline while primary scoring is still in progress. Matching counts cover both stages. New scan arrivals wait for the active pass to finish; earlier suggestions stay visible until rechecked. moreOnly omits name, total, ignoredTotal and confirmed for lightweight continuation queries. Without budgetMs, waits for all matches. Confirm with `faces.setName` or `faces.nameFaces`",
            super::always,
            person
        ),
        cmd!(
            "faces.setName",
            "Name Face",
            [],
            None,
            "{id?, index, name} — name a face region (null or empty clears it); undoable; the sidecar is not touched",
            super::always,
            set_name
        ),
        cmd!(
            "faces.renamePerson",
            "Rename Person",
            [],
            None,
            "{from, to, merge?: bool} → {faces, photos, from, to, merged} — give every in-library face of `from` the name `to` (trimmed, any capitalization), one undo step; refused when `to` is already someone else unless `merge` is true, which combines the two; the sidecar is not touched",
            super::always,
            rename_person
        ),
    ]
}
