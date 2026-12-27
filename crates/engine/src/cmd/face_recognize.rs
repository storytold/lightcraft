//! Recognition commands: `faces.index` (embed the faces in the library), `faces.suggest` (who might an unnamed
//! face be?), `faces.person` (one person's faces, and the unnamed faces that look like them), `faces.unnamed` (every
//! unnamed face, look-alikes together) and `faces.setName` / `faces.nameFaces` (name one face, or many at once, which is
//! what teaches the suggestions). `faces.renamePerson` renames every in-library face of one person, or merges two
//! people when asked.
//!
//! Everything here is a suggestion for the user to confirm; nothing is ever named automatically. All of it is
//! catalog-only (no sidecar is written) and naming is undoable.

use lightcraft_catalog::Op;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd};
use crate::{Result, Session};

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
    s.commit(if name.is_some() { "Name Faces" } else { "Clear Face Names" }, Op::Batch { ops })?;
    s.skip_auto_write = true;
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
    s.commit(if name.is_some() { "Name Face" } else { "Clear Face Name" }, Op::SetMeta { id, meta: Box::new(meta) })?;
    s.skip_auto_write = true;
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
            if r.kind != lightcraft_meta::RegionKind::Face {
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
    s.commit(if other { "Merge People" } else { "Rename Person" }, Op::Batch { ops })?;
    s.skip_auto_write = true;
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
    /// A name for some faces, when the faces already named say so with confidence: `(photo, index)` to `(name, score)`.
    suggestions: std::collections::HashMap<(u64, usize), (String, f32)>,
}

/// `faces.unnamed {limit?: 600}`: the faces nobody has named, to be named a group at a time. With recognition running,
/// faces that look alike are next to each other, and a face the named faces recognise carries the name they suggest.
fn unnamed(s: &mut Session, p: &Value) -> Result<Value> {
    let limit = p.get("limit").and_then(Value::as_u64).map_or(600, |n| usize::try_from(n).unwrap_or(600)).clamp(1, MAX_UNNAMED);
    let mut all: Vec<(u64, usize, lightcraft_geom::Rect)> = Vec::new();
    for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
        for (index, r) in ph.meta.regions.iter().enumerate() {
            if r.kind == lightcraft_meta::RegionKind::Face && r.name.is_none() {
                all.push((ph.id.0, index, r.rect));
            }
        }
    }
    all.sort_by_key(|(photo, index, _)| (*photo, *index));
    let total = all.len();
    let arranged = imp::arrange_unnamed(s, &mut all, limit);
    all.truncate(limit);
    let faces: Vec<Value> = all
        .iter()
        .map(|(photo, index, rect)| {
            let view = s.face_view(lightcraft_catalog::PhotoId(*photo), *rect);
            let suggestion = arranged.suggestions.get(&(*photo, *index)).map(|(name, score)| json!({"name": name, "score": score}));
            json!({"photo": photo, "index": index, "rect": rect_json(rect), "view": rect_json(&view), "suggestion": suggestion})
        })
        .collect();
    Ok(json!({"total": total, "faces": faces, "ordered": arranged.ordered, "ready": arranged.ready}))
}

/// What looking for faces that resemble a person found.
struct Similar {
    /// `{photo, index, rect, score}` of unnamed faces, the most alike first.
    items: Vec<serde_json::Value>,
    /// Recognition is on and a model is loaded, so an empty list means "none yet" rather than "not looking".
    ready: bool,
    /// Photos the background scan has still to do.
    pending: usize,
    complete: bool,
    matching: (usize, usize),
}

fn rect_json(r: &lightcraft_geom::Rect) -> Value {
    json!({"x0": r.x0, "y0": r.y0, "x1": r.x1, "y1": r.y1})
}

/// Most confirmed faces `faces.person` lists unless `confirmed` asks for another number.
const MAX_CONFIRMED: usize = 5000;

/// The confirmed faces of one person, see [`Session::person_faces`].
pub struct PersonFaces {
    /// The name as the first of the faces has it, or as it was asked for when there are none.
    pub name: String,
    /// Each face's photo, its number among the photo's regions, and its region's box.
    pub faces: Vec<(lightcraft_catalog::PhotoId, usize, lightcraft_geom::Rect)>,
}

impl Session {
    /// Every face named `name` (case-insensitively) in the library, with up to `varied` that look least alike first, as
    /// `faces.person` lists them. For the person's page, which holds them all: as JSON, thousands of faces take longer
    /// than a frame.
    pub fn person_faces(&mut self, name: &str, varied: usize) -> PersonFaces {
        let name = name.trim();
        let key = name.to_lowercase();
        let (mut shown, mut faces) = (None, Vec::new());
        for ph in self.catalog.photos().filter(|ph| !key.is_empty() && ph.in_library()) {
            for (index, r) in ph.meta.regions.iter().enumerate() {
                let Some(n) = r.name.as_deref().filter(|n| r.kind == lightcraft_meta::RegionKind::Face && n.trim().to_lowercase() == key) else {
                    continue;
                };
                shown.get_or_insert_with(|| n.trim().to_string());
                faces.push((ph.id, index, r.rect));
            }
        }
        PersonFaces { name: shown.unwrap_or_else(|| name.to_string()), faces: imp::varied_first(self, faces, varied) }
    }
}

/// `faces.person {name, more?, varied?, confirmed?}`: the faces named `name` (case-insensitively) across the library, and, when
/// recognition is running, the unnamed faces that look most like them, to be confirmed one by one. With `varied`, that
/// many confirmed faces that look as different from each other as possible come first. `confirmed` is the most confirmed
/// faces listed; `total` counts them all.
fn person(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.person";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `name`"))?;
    let key = name.to_lowercase();
    let limit = p.get("more").and_then(Value::as_u64).map_or(120, |n| usize::try_from(n).unwrap_or(120)).min(1000);
    let budget = p.get("budgetMs").and_then(Value::as_u64).map(|ms| std::time::Duration::from_millis(ms.clamp(1, 20)));
    let varied = p.get("varied").and_then(Value::as_u64).map_or(0, |n| usize::try_from(n).unwrap_or(MAX_CONFIRMED)).min(MAX_CONFIRMED);
    let most = p.get("confirmed").and_then(Value::as_u64).map_or(MAX_CONFIRMED, |n| usize::try_from(n).unwrap_or(usize::MAX));
    // The UI already holds the confirmed list. Polling the matcher must not rebuild thousands
    // of JSON objects and parse them again on every animation frame.
    if p["moreOnly"] == true {
        let similar = imp::similar(s, &key, limit, budget);
        return Ok(
            json!({"more": similar.items, "ready": similar.ready, "pendingPhotos": similar.pending, "complete": similar.complete, "matching": {"done": similar.matching.0, "total": similar.matching.1}}),
        );
    }
    let PersonFaces { name: shown, faces } = s.person_faces(name, varied);
    let total = faces.len();
    let confirmed: Vec<Value> = faces
        .into_iter()
        .take(most)
        .map(|(photo, index, rect)| json!({"photo": photo.0, "index": index, "rect": rect_json(&rect), "view": rect_json(&s.face_view(photo, rect))}))
        .collect();
    let similar = if total > 0 {
        imp::similar(s, &key, limit, budget)
    } else {
        Similar { items: Vec::new(), ready: false, pending: 0, complete: true, matching: (0, 0) }
    };
    Ok(
        json!({"name": shown, "total": total, "confirmed": confirmed, "more": similar.items, "ready": similar.ready, "pendingPhotos": similar.pending, "complete": similar.complete, "matching": {"done": similar.matching.0, "total": similar.matching.1}}),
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
    use super::super::face_models::{finish_downloads, installed_models, read_settings};
    use super::Similar;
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
        let net = embedder.clone();
        super::super::face_detect::offer_gpu(s, "recognition", move |gpu| net.accelerate(gpu, true).map_err(|e| e.to_string()));
        let dim = match installed.manifest.output {
            lightcraft_faces::OutputSpec::Embedding { dim } => dim as usize,
            _ => return Err(bad(cmd, "the chosen model is not a recognition model")),
        };
        let cache = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(format!("face-embeddings-{id}.bin")));
        s.faces.index.reset(&tag, dim, cache);
        // an error from saving the previous model's index says nothing about this one
        s.faces.last_save_error = None;
        s.faces.queue.clear();
        s.faces.queue_stamp = None;
        s.faces.in_flight.clear();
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
            && !photo.meta.regions.iter().any(|r| r.kind == RegionKind::Face)
            && !s.faces.scanned.contains(photo.id.0)
            && !s.faces.scan_failed.contains(&photo.id.0)
    }

    /// The photo's faces that still need embedding (and, with `search`, the faces to find in it first), with the render job
    /// for its picture. `None` when there is nothing to do.
    fn prepare(s: &mut Session, id: PhotoId, search: bool) -> Option<Prepared> {
        let tag = s.faces.index.tag.clone();
        let photo = s.catalog.photo(id)?.clone();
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
        Some(Prepared { tag, epoch: s.faces.epoch, id, content: crate::media::content_key(&photo), job, preview, todo, detect, detector })
    }

    /// The faces the detector found in a photo that had none become its face regions: unnamed, marked as detected (so a
    /// manual Detect Faces replaces them), and not an undo step, since the user did not do this.
    fn add_found(s: &mut Session, id: PhotoId, found: &[Rect]) {
        if found.is_empty() {
            return;
        }
        let Some(photo) = s.catalog.photo(id) else { return };
        // the user (or an import) got there first: leave their faces alone
        if photo.meta.regions.iter().any(|r| r.kind == RegionKind::Face) {
            return;
        }
        let mut meta = photo.meta.clone();
        for rect in found {
            meta.regions.push(Region { rect: *rect, kind: RegionKind::Face, name: None, description: Some(format!("{MARK}{LABEL}")) });
        }
        let before = s.catalog.revision;
        if s.apply_system(Op::SetMeta { id, meta: Box::new(meta) }).is_ok() {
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
    /// a file the photo no longer has: issue #1524). Returns (embedded, failed).
    fn ingest(s: &mut Session, d: Done) -> (usize, usize) {
        s.faces.in_flight.remove(&d.id);
        if d.epoch != s.faces.epoch || d.tag != s.faces.index.tag {
            return (0, 0);
        }
        if s.catalog.photo(d.id).is_none_or(|p| crate::media::content_key(p) != d.content) {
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
        (embedded, failed)
    }

    /// Take in whatever the worker has finished.
    fn collect(s: &mut Session) -> (usize, usize) {
        let finished = s.faces.worker.as_ref().map(Worker::finished).unwrap_or_default();
        finished.into_iter().fold((0, 0), |(e, f), d| {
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
            let ranked = matching::rank(&q.emb, &refs);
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

    /// `faces.pump`: cheap to call every frame. Takes in what the background worker has finished and, when it is idle,
    /// hands it the next photo with faces to embed. Does nothing (and says so) until recognition is switched on in
    /// Settings with a model chosen.
    pub fn pump(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "faces.pump";
        // how hard the scan may work now, from what the user is doing (the app says); nothing new is started while paused,
        // and what is already running finishes
        let pace = Pace::parse(p.get("pace").and_then(Value::as_str));
        let target = target_workers(pace);
        // a model that has finished downloading is installed and switched on here, whether or not recognition was on
        finish_downloads(s);
        let enabled = s.face_models_dir.clone().is_some_and(|d| enabled_cached(s, &d));
        if !enabled {
            track(s, 0);
            return Ok(json!({"active": false, "saveError": s.faces.save_error()}));
        }
        if s.faces.retry_at.is_some_and(|t| Instant::now() < t) {
            track(s, 0);
            return Ok(json!({"active": false, "saveError": s.faces.save_error()}));
        }
        let Ok(embedder) = current_with(s, C, false) else {
            // the chosen model is gone or broken: look again in a few seconds, not every frame
            s.faces.retry_at = Some(Instant::now() + Duration::from_secs(3));
            track(s, 0);
            return Ok(json!({"active": false, "saveError": s.faces.save_error()}));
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
            s.faces.worker = Worker::start(max_workers());
        }
        // the workers are allowed `target` photos at once; a couple more wait behind them, so a worker that finishes has its
        // next photo at once instead of waiting for the next frame to hand it one
        if let Some(w) = &s.faces.worker {
            w.allow(target, pace);
        }
        // the GPU is held back the same way: a light pace leaves it mostly free for the window's own renders
        let (runs, share) = crate::faces_worker::gpu_pace(pace);
        lightcraft_gpu::faces::set_pace(runs, share);
        while target > 0 && s.faces.in_flight.len() < target + PREFETCH {
            let Some(id) = s.faces.queue.pop() else { break };
            let Some(job) = prepare(s, id, true) else { continue };
            if s.faces.worker.as_ref().is_some_and(|w| w.submit(embedder.clone(), job)) {
                s.faces.in_flight.insert(id);
            } else {
                break;
            }
        }
        let pending = s.faces.queue.len() + s.faces.in_flight.len();
        let peak = track(s, pending as u64);
        Ok(json!({
            "active": true,
            "inFlight": s.faces.in_flight.len(),
            "pendingPhotos": pending,
            "peak": peak,
            "indexedFaces": s.faces.index.len(),
            "searchedPhotos": s.faces.scanned.len(),
            "workers": target,
            "embedded": embedded,
            "saveError": s.faces.save_error(),
        }))
    }

    /// Most of a person's faces the varied ones are picked among (every pick is compared with each of them).
    const MAX_PICKED_AMONG: usize = 1000;

    /// `faces` (a person's confirmed faces, in the order the catalog lists them) with up to `count` faces that look as different
    /// from each other as possible first (the most typical one first, see [`crate::faces_varied`]), then all the others in the order
    /// they came. The picks are made among [`MAX_PICKED_AMONG`] of the embedded faces, and kept until one of those changes: the
    /// page asks again at every change of the catalog. With a `count` of 0, or no embeddings, the faces are as they were.
    pub fn varied_first(s: &mut Session, faces: Vec<(PhotoId, usize, Rect)>, count: usize) -> Vec<(PhotoId, usize, Rect)> {
        if count == 0 {
            return faces;
        }
        // in a scattered order that depends on each face alone: the ones taken come from all over the library, and stay the
        // same ones when a face is added
        let scatter =
            |i: &usize| faces.get(*i).map(|(photo, index, _)| (photo.0.rotate_left(16) ^ *index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut order: Vec<usize> = (0..faces.len()).collect();
        if faces.len() > MAX_PICKED_AMONG {
            order.sort_unstable_by_key(scatter);
        }
        let embedding = |i: usize| faces.get(i).and_then(|(photo, _, rect)| s.faces.index.get(photo.0, rect)).map(|e| (i, e.clone()));
        let mut among: Vec<(usize, Arc<[f32]>)> = order.into_iter().filter_map(embedding).take(MAX_PICKED_AMONG).collect();
        among.sort_unstable_by_key(|(i, _)| *i);
        // the same embeddings in the same order give the same picks (the kept ones are held, so an address is never used again)
        let same = |kept: &[Arc<[f32]>]| kept.len() == among.len() && kept.iter().zip(&among).all(|(a, (_, b))| Arc::ptr_eq(a, b));
        let kept = s.faces.varied.take().filter(|kept| kept.count == count && same(&kept.among)).unwrap_or_else(|| {
            let embeddings: Vec<Option<&[f32]>> = among.iter().map(|(_, e)| Some(&e[..])).collect();
            let picks = crate::faces_varied::pick(&embeddings, s.faces.index.dim, count);
            crate::faces_varied::Picks { among: among.iter().map(|(_, e)| e.clone()).collect(), count, picks }
        });
        let picks: Vec<usize> = kept.picks.iter().filter_map(|k| among.get(*k).map(|(i, _)| *i)).collect();
        s.faces.varied = Some(kept);
        let mut taken = vec![false; faces.len()];
        for i in &picks {
            if let Some(t) = taken.get_mut(*i) {
                *t = true;
            }
        }
        let mut out: Vec<(PhotoId, usize, Rect)> = picks.iter().filter_map(|i| faces.get(*i).copied()).collect();
        out.extend(faces.iter().zip(&taken).filter(|(_, t)| !**t).map(|(f, _)| *f));
        out
    }

    /// The unnamed faces that look most like the person whose lower-cased name is `key`, best first, at most `limit`: each
    /// is scored like a suggestion (the mean of its two closest faces of theirs) and kept above four fifths of the
    /// model's suggestion bar, since a person looks at these before anything is named. Only faces already embedded can be
    /// found; `ready` says whether recognition is running at all.
    pub fn similar(s: &mut Session, key: &str, limit: usize, budget: Option<Duration>) -> Similar {
        let none = Similar { items: Vec::new(), ready: false, pending: 0, complete: true, matching: (0, 0) };
        let Some(dir) = s.face_models_dir.clone() else { return none };
        if !enabled_cached(s, &dir) {
            return none;
        }
        let Ok(embedder) = current_with(s, "faces.person", false) else { return none };
        let pending = s.faces.queue.len() + s.faces.in_flight.len();
        let stamp = (s.catalog.revision, s.faces.index.generation);
        if s.faces.suggestions.as_ref().is_none_or(|job| job.name != key || job.tag != s.faces.index.tag) {
            s.faces.suggestions = Some(crate::person_suggestions::Suggestions::new(key.to_string(), s.faces.index.tag.clone()));
        }
        if s.faces
            .suggestions
            .as_mut()
            .is_some_and(|job| job.index_edits != s.faces.index.edit_generation || job.refresh_needed(stamp, budget.is_none()))
        {
            let (mut gallery, mut candidates) = (Vec::new(), Vec::new());
            for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
                for (index, r) in ph.meta.regions.iter().enumerate().filter(|(_, r)| r.kind == RegionKind::Face) {
                    let Some(e) = s.faces.index.get(ph.id.0, &r.rect) else { continue };
                    let is_person = r.name.as_deref().is_some_and(|n| n.trim().to_lowercase() == key);
                    if r.name.is_some() && !is_person {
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
            if let Some(job) = &mut s.faces.suggestions {
                job.index_edits = s.faces.index.edit_generation;
                if budget.is_some() {
                    job.refresh_incremental(gallery, candidates, stamp);
                } else {
                    job.refresh(gallery, candidates, stamp);
                }
            }
        }
        let Some(job) = &mut s.faces.suggestions else { return none };
        job.step(budget);
        let bar = embedder.manifest().thresholds.match_cosine.unwrap_or(DEFAULT_THRESHOLD) * 0.8;
        let items = job.results(bar, limit)
            .into_iter()
            .map(|(face, score)| {
                json!({"photo": face.key.0, "index": face.key.1, "rect": super::rect_json(&face.rect), "view": super::rect_json(&face.view), "score": score})
            })
            .collect();
        Similar { items, ready: true, pending, complete: job.current_complete(), matching: job.progress() }
    }

    /// Most faces put in order of likeness (the order is a pass over every pair of them).
    const MAX_ARRANGED: usize = 1500;

    /// Faces in an order that puts look-alikes together: start anywhere, then always go to the closest face not yet placed.
    fn nearest_chain(embeddings: &[&[f32]]) -> Vec<usize> {
        let n = embeddings.len();
        let (mut placed, mut order) = (vec![false; n], Vec::with_capacity(n));
        let mut current = 0;
        if n == 0 {
            return order;
        }
        placed[0] = true;
        order.push(0);
        for _ in 1..n {
            let mut best: Option<(usize, f32)> = None;
            for (j, e) in embeddings.iter().enumerate() {
                if placed[j] {
                    continue;
                }
                let c = matching::cosine(embeddings[current], e).unwrap_or(-1.0);
                if best.is_none_or(|(_, b)| c > b) {
                    best = Some((j, c));
                }
            }
            let Some((j, _)) = best else { break };
            placed[j] = true;
            order.push(j);
            current = j;
        }
        order
    }

    /// Put the unnamed faces `all` in order of likeness (the ones already embedded; the rest follow in photo order) and
    /// find a name for those the named faces recognise, for the first `limit` of them.
    pub fn arrange_unnamed(s: &mut Session, all: &mut Vec<(u64, usize, Rect)>, limit: usize) -> super::Arranged {
        let none = super::Arranged { ordered: false, ready: false, suggestions: Default::default() };
        let Some(dir) = s.face_models_dir.clone() else { return none };
        if !enabled_cached(s, &dir) {
            return none;
        }
        let Ok(embedder) = current_with(s, "faces.unnamed", false) else { return none };
        let (mut embedded, mut plain) = (Vec::new(), Vec::new());
        for f in all.drain(..) {
            match s.faces.index.get(f.0, &f.2) {
                Some(e) => embedded.push((f, e.clone())),
                None => plain.push(f),
            }
        }
        let beyond = embedded.split_off(embedded.len().min(MAX_ARRANGED));
        let order = nearest_chain(&embedded.iter().map(|(_, e)| &e[..]).collect::<Vec<_>>());
        let ordered: Vec<((u64, usize, Rect), Arc<[f32]>)> = order.into_iter().filter_map(|i| embedded.get(i).cloned()).collect();
        // names the faces already named suggest, as `faces.suggest` would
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
        let threshold = embedder.manifest().thresholds.match_cosine.unwrap_or(DEFAULT_THRESHOLD);
        let mut suggestions = std::collections::HashMap::new();
        if !refs.is_empty() {
            for ((photo, index, _), e) in ordered.iter().take(limit) {
                if let Some(x) = matching::suggest(&matching::rank(e, &refs), threshold, DEFAULT_MARGIN) {
                    suggestions.insert((*photo, *index), (x.name, x.score));
                }
            }
        }
        let grouped = !ordered.is_empty();
        all.extend(ordered.into_iter().map(|(f, _)| f));
        all.extend(beyond.into_iter().map(|(f, _)| f));
        all.extend(plain);
        super::Arranged { ordered: grouped, ready: true, suggestions }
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
                let ranked = matching::rank(q, &refs);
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
            json!({"model": s.faces.index.tag, "threshold": threshold, "margin": margin, "galleryFaces": gallery.len(), "pendingPhotos": pending_photos, "photos": photos}),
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
            let content = s.catalog.photo(id).map(|p| crate::media::content_key(p)).unwrap_or_default();
            Done { tag: s.faces.index.tag.clone(), epoch: s.faces.epoch, id, content, results, detect_wanted: true, found }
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
            assert!(similar(&mut s, "nobody", 10, None).items.is_empty());
            let _ = std::fs::remove_dir_all(&d);
        }

        /// Ann's confirmed faces as `faces.person` lists them, as (photo, region) pairs.
        fn confirmed(s: &mut Session, p: Value) -> Vec<(u64, u64)> {
            let r = s.execute("faces.person", &p).unwrap();
            r["confirmed"].as_array().unwrap().iter().map(|f| (f["photo"].as_u64().unwrap(), f["index"].as_u64().unwrap())).collect()
        }

        #[test]
        fn a_persons_confirmed_faces_start_with_the_varied_picks_then_the_rest_as_before() {
            let (mut s, d) = loaded("varied");
            let (a, _) = two_photos(&s);
            // eight faces of Ann in one photo, in three looks: regions 0 to 3 alike, 4 and 5 alike, 6 on its own, 7 not embedded
            let xs = [0.0, 0.05, 0.1, 0.15, 0.3, 0.35, 0.5, 0.7];
            set_regions(&mut s, a, xs.iter().map(|x| region(*x, Some("Ann"))).collect());
            let looks = [0, 0, 0, 0, 1, 1, 2];
            for (i, look) in looks.iter().enumerate() {
                s.faces.index.insert(a.0, &region(xs[i], None).rect, unit(&[(*look, 1.0), (7, 0.01 * i as f32)]));
            }
            let today: Vec<(u64, u64)> = (0..8).map(|i| (a.0, i)).collect();
            assert_eq!(confirmed(&mut s, json!({"name": "Ann"})), today, "without `varied` the list is as it was");
            let all = confirmed(&mut s, json!({"name": "Ann", "varied": 3}));
            let look_of = |(_, i): (u64, u64)| looks[i as usize];
            let mut firsts: Vec<usize> = all[..3].iter().map(|f| look_of(*f)).collect();
            assert_eq!(look_of(all[0]), 0, "the most typical face first: {all:?}");
            firsts.sort_unstable();
            assert_eq!(firsts, [0, 1, 2], "then the least alike: one of each look: {all:?}");
            assert_eq!(all.len(), 8, "every face is listed once");
            assert!(all[3..].windows(2).all(|w| w[0].1 < w[1].1), "the rest in today's order: {all:?}");
            let mut sorted = all.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, today);
            // more picks than faces with an embedding: the face without one comes last
            let many = confirmed(&mut s, json!({"name": "Ann", "varied": 500}));
            assert_eq!(many.last(), Some(&(a.0, 7)), "a face without an embedding after the embedded ones: {many:?}");
            assert_eq!(many.len(), 8);
            let _ = std::fs::remove_dir_all(&d);
        }

        /// The picks are kept between calls: they follow every change to the person's faces, also one that leaves as many
        /// faces as before.
        #[test]
        fn the_varied_picks_follow_a_face_confirmed_removed_renamed_or_embedded_again() {
            let (mut s, d) = loaded("varied-kept");
            let (a, _) = two_photos(&s);
            let x = |i: usize| 0.1 * i as f64;
            // faces 0, 1 and 3 alike, 2, 4 and 5 each on their own
            for (i, look) in [0, 0, 1, 0, 2, 3].into_iter().enumerate() {
                s.faces.index.insert(a.0, &region(x(i), None).rect, unit(&[(look, 1.0), (7, 0.01 * i as f32)]));
            }
            // the two picks after the most typical face, when these of the six are Ann's
            let picks = |s: &mut Session, ann: [bool; 6]| -> Vec<u64> {
                set_regions(s, a, ann.iter().enumerate().map(|(i, ann)| region(x(i), Some(if *ann { "Ann" } else { "Bob" }))).collect());
                let mut picks: Vec<u64> = confirmed(s, json!({"name": "Ann", "varied": 3}))[1..3].iter().map(|f| f.1).collect();
                picks.sort_unstable();
                picks
            };
            assert!(picks(&mut s, [true, true, true, true, false, false]).contains(&2));
            assert_eq!(picks(&mut s, [true, true, true, true, true, false]), [2, 4], "a face confirmed");
            assert_eq!(picks(&mut s, [true, true, false, true, true, true]), [4, 5], "one renamed to Bob and one of his to Ann");
            let without = picks(&mut s, [true, true, false, true, false, true]);
            assert!(without.contains(&5) && !without.contains(&4), "a face removed: {without:?}");
            // face 1 is embedded again (its photo was replaced) and looks like nobody else now
            s.faces.index.insert(a.0, &region(x(1), None).rect, unit(&[(5, 1.0)]));
            assert_eq!(picks(&mut s, [true, true, false, true, false, true]), [1, 5], "a face embedded again");
            let _ = std::fs::remove_dir_all(&d);
        }

        /// Only some of a person's many faces are compared, taken from all over the library, not its first photos.
        #[test]
        fn a_look_found_only_among_the_last_of_many_faces_is_picked() {
            let (mut s, d) = loaded("varied-many");
            let (a, _) = two_photos(&s);
            let n = 3 * MAX_PICKED_AMONG;
            let late = n - n / 5;
            let x = |i: usize| i as f64 * 0.0002;
            set_regions(&mut s, a, (0..n).map(|i| region(x(i), Some("Ann"))).collect());
            for i in 0..n {
                s.faces.index.insert(a.0, &region(x(i), None).rect, unit(&[(usize::from(i >= late), 1.0)]));
            }
            let faces = confirmed(&mut s, json!({"name": "Ann", "varied": 2}));
            assert_eq!(faces.len(), n, "every face is listed once");
            assert!((faces[0].1 as usize) < late && faces[1].1 as usize >= late, "one of each look: {:?}", &faces[..2]);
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

    pub fn varied_first(
        _: &mut Session,
        faces: Vec<(lightcraft_catalog::PhotoId, usize, lightcraft_geom::Rect)>,
        _: usize,
    ) -> Vec<(lightcraft_catalog::PhotoId, usize, lightcraft_geom::Rect)> {
        faces
    }

    pub fn similar(_: &mut Session, _: &str, _: usize, _: Option<std::time::Duration>) -> super::Similar {
        super::Similar { items: Vec::new(), ready: false, pending: 0, complete: true, matching: (0, 0) }
    }

    pub fn arrange_unnamed(_: &mut Session, _: &mut Vec<(u64, usize, lightcraft_geom::Rect)>, _: usize) -> super::Arranged {
        super::Arranged { ordered: false, ready: false, suggestions: Default::default() }
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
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
            "{ids?, threshold?, margin?, budgetMs?} → {photos: [{id, faces: [{index, suggestion: {name, score, runnerUp} | null, candidates: [{name, score}]}]}]} — who the unnamed faces in these photos might be, from the faces already named in the library. Only suggestions: nothing is named",
            super::always,
            imp::suggest
        ),
        cmd!(
            query "faces.pump",
            "Index Faces in the Background",
            [],
            None,
            "{pace?: pause | light | normal | full} → {active, inFlight, pendingPhotos, indexedFaces, searchedPhotos, workers, embedded, saveError} — cheap to call every frame: takes in what the background workers have finished and gives them the next photos, as many at once as the pace allows (none when paused, one when light, half the machine's threads when normal, four fifths when full); inactive (only `active` and `saveError`) until face recognition is on in Settings with a model chosen; `saveError` is why the embeddings could not be written to the cache file, or that the cache file could not be loaded (else null)",
            super::always,
            imp::pump
        ),
        cmd!(
            "faces.evaluate",
            "Evaluate Face Recognition",
            [],
            None,
            "{budgetMs?: 0, burstSecs?: 5, margin?, thresholds?: [..], scope?: \"visible\"} → {queries, top1, sweep: [{threshold, suggested, correct, precision, recall}]} — leave-one-out over your named faces: each is ranked against the others (ignoring shots within burstSecs of it) to show how well the chosen model recognises people in *your* photos and which threshold to trust. Faces not yet embedded are done within budgetMs (`faces.index` does them all); counts only",
            super::always,
            imp::evaluate
        ),
        cmd!(
            query "faces.unnamed",
            "Unnamed Faces",
            [],
            None,
            "{limit?: 600} → {total, faces: [{photo, index, rect, view, suggestion: {name, score} | null}], ordered, ready} — the faces nobody has named; with recognition running, look-alikes are next to each other and a face the named ones recognise carries the name they suggest. `view` is the box to show the face by. Name them with `faces.nameFaces`",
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
            query "faces.person",
            "Faces of a Person",
            [],
            None,
            "{name, more?: 120, varied?: 0, confirmed?: 5000, budgetMs?: 1..20, moreOnly?: false} → {name, total, confirmed: [{photo, index, rect, view}], more: [{photo, index, rect, view, score}], ready, pendingPhotos, complete, matching: {done, total}} — the faces named `name` across the library, and the unnamed faces that look most like them (best first, already embedded ones only, once recognition is on). With budgetMs, poll until complete; fully scored suggestions appear during matching, with checked-face progress. New scan arrivals wait for the active pass to finish. moreOnly omits name, total and confirmed for lightweight continuation queries. Without budgetMs, waits for all matches. With `varied`, that many of the confirmed faces that look least alike come first (the most typical one, then each time the one least like those before it), and the others follow in catalog order. `confirmed` is the most confirmed faces listed (`total` counts them all). Confirm with `faces.setName` or `faces.nameFaces`",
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
