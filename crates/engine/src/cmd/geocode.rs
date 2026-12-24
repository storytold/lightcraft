//! Reverse geocoding (issue #582): fill City / State / Country from a photo's GPS position, offline, with the
//! GeoNames place names ([`lightcraft_geocode`]). The place names (CC-BY 4.0) are not shipped with the app: the user
//! downloads them once (`metadata.downloadPlaceNames`, ~3 MB from download.geonames.org) into the settings folder;
//! after that every lookup is local and no position ever leaves the machine.
//!
//! Sources: GeoNames dump readme (prose); own design.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::{Value, json};

use lightcraft_catalog::{Op, PhotoId};
pub use lightcraft_geocode::GEONAMES_ATTRIBUTION;
use lightcraft_geocode::{GEONAMES_FILES, GeoNames, LatLon};

use super::{CommandSpec, always, bad, bool_or, cmd, has_selection, str_param};
use crate::activity::Cancel;
use crate::{Result, Session};

/// Where the place names live: `dataset` (a folder) or `<settings>/geonames`.
fn dataset_dir(p: &Value) -> Option<PathBuf> {
    str_param(p, "dataset").map(PathBuf::from).or_else(|| crate::config::config_dir().map(|d| d.join("geonames")))
}

/// How a place-names download ended.
#[derive(Clone, Debug, PartialEq)]
pub enum DownloadOutcome {
    /// Done: this many places.
    Done(usize),
    /// Failed, in words the user can act on.
    Failed(String),
    Cancelled,
}

#[derive(Default)]
struct DownloadShared {
    running: bool,
    last: Option<DownloadOutcome>,
    /// The last outcome, until the UI has shown it ([`PlaceNames::take_outcome`]).
    unreported: Option<DownloadOutcome>,
}

/// The session's place names: the parsed gazetteer (kept while its file is unchanged) and the download state.
#[derive(Default)]
pub struct PlaceNames {
    shared: Arc<Mutex<DownloadShared>>,
    /// (cities file, its size, its modification time, the parsed names).
    cache: Option<(PathBuf, u64, Option<SystemTime>, Arc<GeoNames>)>,
    pub(crate) fill_job: Option<FillJob>,
    /// The number of the last Fill view started: each has its own, so a save names the one it is for.
    fill_seq: u64,
    /// How the last Fill view ended, for whoever started it ([`pump_fill`] answers it once no job runs).
    last_fill: Option<Value>,
    /// (folder, server) a download goes to instead of `<settings>/geonames` and GeoNames. Only
    /// tests set it: no command can, so a client never chooses where the files land (#2575).
    #[cfg(not(target_arch = "wasm32"))]
    download_to: Option<(PathBuf, String)>,
}

/// A snapshot of the visible photos; apply against fresh metadata only when the whole lookup finishes.
pub(crate) struct FillJob {
    id: u64,
    epoch: u64,
    /// The catalog revision up to which edits were seen ([`FillJob::observe`]).
    seen: u64,
    /// (photo, field) that was empty when the job started and has held a value since: the user typed it, so a
    /// later clear is theirs and stays.
    typed: std::collections::HashSet<(PhotoId, usize)>,
    todo: Vec<(PhotoId, LatLon)>,
    /// Each photo's City, State and Country when the job started: true where empty. Only those are filled, so a
    /// field the user clears while the lookup runs stays cleared (and one typed meanwhile stays as typed).
    empty: std::collections::HashMap<PhotoId, [bool; 4]>,
    cursor: usize,
    found: Vec<(PhotoId, LatLon, lightcraft_geocode::Place)>,
    names: Arc<GeoNames>,
    task: crate::activity::TaskGuard,
}

fn start_fill(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.fillLocations";
    // a cancelled (or outdated) job is over: drop it, so a new one can start without the pump having run
    if s.place_names.fill_job.as_ref().is_some_and(|j| j.epoch != s.library_generation() || j.task.is_cancelled()) {
        s.place_names.discard_fill(json!({"cancelled": true}));
    }
    if s.place_names.fill_job.is_some() {
        return Err(bad(C, "location filling is already running"));
    }
    // `id` or `ids` name the photos, as for metadata.reverseGeocode; otherwise the current view
    let mut ids = if crate::cmd::names_photos(C, p) { s.targets(p)? } else { s.visible_cloned() };
    ids.sort_unstable();
    ids.dedup();
    let todo: Vec<_> = ids
        .into_iter()
        .filter_map(|id| {
            let ph = s.catalog.photo(id)?;
            if ph.deleted
                || (!ph.meta.city.trim().is_empty()
                    && !ph.meta.state.trim().is_empty()
                    && !ph.meta.country.trim().is_empty()
                    && !ph.meta.country_code.trim().is_empty())
            {
                return None;
            }
            let (lat, lon) = ph.meta.gps?;
            let at = LatLon::new(lat, lon);
            at.is_valid().then_some((id, at))
        })
        .collect();
    if todo.is_empty() {
        return Ok(json!({"started":false,"total":0}));
    }
    let empty = todo
        .iter()
        .filter_map(|(id, _)| {
            let m = &s.catalog.photo(*id)?.meta;
            Some((*id, [m.city.trim().is_empty(), m.state.trim().is_empty(), m.country.trim().is_empty(), m.country_code.trim().is_empty()]))
        })
        .collect();
    let dir = dataset_dir(p).ok_or_else(|| bad(C, "no settings folder: give `dataset`"))?;
    let names = s.place_names.load(&dir).map_err(|e| bad(C, format!("{e}: download the place names first (Photo → Download Place Names)")))?;
    let total = todo.len();
    let task = s.activity.start("geocode", "Filling locations", Cancel::Yes);
    task.progress(0, total as u64);
    s.place_names.fill_seq = s.place_names.fill_seq.wrapping_add(1);
    let id = s.place_names.fill_seq;
    s.place_names.last_fill = None;
    let (epoch, seen) = (s.library_generation(), s.catalog.revision);
    s.place_names.fill_job = Some(FillJob { id, epoch, seen, typed: Default::default(), todo, empty, cursor: 0, found: Vec::new(), names, task });
    Ok(json!({"started":true,"total":total,"job":id}))
}

/// Run the next batch of lookups. Changes no photo: once every lookup is done the job waits, with its results,
/// for `metadata.applyLocations`, so polling stays out of the command journal and only the save is in it.
fn pump_fill(s: &mut Session, _: &Value) -> Result<Value> {
    let Some(mut job) = s.place_names.fill_job.take() else {
        // no job: how the last one ended, if it did so without its starter asking (cancelled, or saved elsewhere)
        // (a saved job says whether its save reached the library as of now: a write that failed after the
        // command answered, or a retry that worked since, shows here)
        let unsaved = s.unsaved().is_some();
        return Ok(match &s.place_names.last_fill {
            Some(last) if last.get("changed").is_some() => {
                let mut last = last.clone();
                last["saved"] = json!(!unsaved);
                json!({"active":false,"last":last})
            }
            Some(last) => json!({"active":false,"last":last}),
            None => json!({"active":false}),
        });
    };
    if job.epoch != s.library_generation() || job.task.is_cancelled() {
        s.place_names.last_fill = Some(json!({"job":job.id,"cancelled":true}));
        return Ok(json!({"active":false,"cancelled":true}));
    }
    let total = job.todo.len();
    job.observe(&s.catalog);
    job.look_up(256);
    let (done, id) = (job.cursor, job.id);
    s.place_names.fill_job = Some(job);
    Ok(json!({"active":true,"ready":done == total,"done":done,"total":total,"job":id}))
}

/// Save a Fill view's places as one undo step, finishing any lookups still to do first (so a replayed
/// `metadata.fillLocations` + `metadata.applyLocations` fills the same photos without the pump).
fn apply_fill(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.applyLocations";
    // `job` (from metadata.fillLocations) binds the save to that Fill view: another one started since is left alone
    let wanted = match p.get("job") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| bad(C, format!("`job` is a Fill view's number from metadata.fillLocations, not {v}")))?),
    };
    match (&s.place_names.fill_job, wanted) {
        (None, _) => {
            let ended = s.place_names.last_fill.as_ref().filter(|l| wanted.is_none_or(|w| l["job"] == w)).map(|l| format!(" (it ended: {l})"));
            return Err(bad(C, format!("no location filling is running: start one with metadata.fillLocations{}", ended.unwrap_or_default())));
        }
        (Some(j), Some(w)) if j.id != w => return Err(bad(C, format!("location filling {w} is over: another one is running"))),
        _ => {}
    }
    let Some(mut job) = s.place_names.fill_job.take() else {
        return Err(bad(C, "no location filling is running: start one with metadata.fillLocations"));
    };
    if job.epoch != s.library_generation() || job.task.is_cancelled() {
        s.place_names.last_fill = Some(json!({"job":job.id,"cancelled":true}));
        return Err(bad(C, "location filling was cancelled"));
    }
    let total = job.todo.len();
    job.observe(&s.catalog);
    job.look_up(usize::MAX);
    let mut ops = Vec::new();
    for (id, at, place) in job.found {
        let Some(ph) = s.catalog.photo(id) else { continue };
        if ph.deleted || ph.meta.gps != Some((at.lat, at.lon)) {
            continue;
        }
        let mut meta = ph.meta.clone();
        fill(&mut meta, &place, false);
        // a field that had a value when the job started is the user's: left as it is now, even if cleared since
        // (or one typed since and cleared again)
        let was_empty = job.empty.get(&id).copied().unwrap_or([true; 4]);
        for (i, (empty, (now, before))) in was_empty
            .into_iter()
            .zip([
                (&mut meta.city, &ph.meta.city),
                (&mut meta.state, &ph.meta.state),
                (&mut meta.country, &ph.meta.country),
                (&mut meta.country_code, &ph.meta.country_code),
            ])
            .enumerate()
        {
            if !empty || job.typed.contains(&(id, i)) {
                now.clone_from(before);
            }
        }
        if meta != ph.meta {
            // (a code alone makes no sidecar: Op::set_meta)
            ops.push(Op::set_meta(ph, meta));
        }
    }
    let changed = ops.len();
    let job_id = job.id;
    if changed > 0
        && let Err(e) = s.prepare_coded_additions(&ops).and_then(|()| s.commit("Fill locations in view", Op::Batch { ops }))
    {
        s.place_names.last_fill = Some(json!({"job":job_id,"saved":false,"error":e.to_string()}));
        return Err(e);
    }
    // (whether it reached the library is known only once the command's write is done: metadata.pumpLocations says)
    s.place_names.last_fill = Some(json!({"job":job_id,"changed":changed,"total":total}));
    Ok(json!({"complete":true,"changed":changed,"total":total,"job":job_id}))
}

impl PlaceNames {
    /// A change about to be committed: note each field the running Fill view found empty that it gives a value,
    /// so a clear after it stays cleared even when no pump looked in between (CodeRabbit on #3761).
    pub(crate) fn note_edit(&mut self, op: &Op) {
        if let Some(job) = self.fill_job.as_mut() {
            job.note(op);
        }
    }
}

impl FillJob {
    /// [`PlaceNames::note_edit`] for one op.
    fn note(&mut self, op: &Op) {
        match op {
            Op::SetMeta { id, meta } => {
                let Some(was) = self.empty.get(id) else { return };
                for (i, (empty, value)) in was.iter().zip([&meta.city, &meta.state, &meta.country, &meta.country_code]).enumerate() {
                    if *empty && !value.trim().is_empty() {
                        self.typed.insert((*id, i));
                    }
                }
            }
            Op::SetCountryCode { id, code } => {
                if self.empty.get(id).is_some_and(|was| was[3]) && !code.trim().is_empty() {
                    self.typed.insert((*id, 3));
                }
            }
            Op::Batch { ops } => {
                for op in ops {
                    self.note(op);
                }
            }
            _ => {}
        }
    }

    /// Note the fields that were empty when the job started and hold a value now (the user typed them), from the
    /// photos whose metadata changed since the last look ([`FillJob::note`] sees each edit as it is made).
    fn observe(&mut self, catalog: &lightcraft_catalog::Catalog) {
        let changed = catalog.photos_changed_since(self.seen, lightcraft_catalog::Aspects::META);
        self.seen = catalog.revision;
        let ids: Vec<PhotoId> = changed.unwrap_or_else(|| self.todo.iter().map(|(id, _)| *id).collect());
        for id in ids {
            let (Some(was), Some(ph)) = (self.empty.get(&id), catalog.photo(id)) else { continue };
            let now = [&ph.meta.city, &ph.meta.state, &ph.meta.country, &ph.meta.country_code];
            for (i, (empty, value)) in was.iter().zip(now).enumerate() {
                if *empty && !value.trim().is_empty() {
                    self.typed.insert((id, i));
                }
            }
        }
    }

    /// Look up at most `n` more photos.
    fn look_up(&mut self, n: usize) {
        let total = self.todo.len();
        let end = self.cursor.saturating_add(n).min(total);
        for &(id, at) in self.todo.get(self.cursor..end).unwrap_or_default() {
            if let Some(place) = self.names.reverse(at) {
                self.found.push((id, at, place));
            }
        }
        self.cursor = end;
        self.task.progress(end as u64, total as u64);
    }
}

impl PlaceNames {
    /// End the running Fill view without saving it, noting how for its starter.
    fn discard_fill(&mut self, how: Value) {
        if let Some(job) = self.fill_job.take() {
            let mut last = json!({"job": job.id});
            if let (Some(l), Some(h)) = (last.as_object_mut(), how.as_object()) {
                l.extend(h.clone());
            }
            self.last_fill = Some(last);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DownloadShared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A download that ended since the last call (the UI shows it once: an error stays readable as a toast).
    pub fn take_outcome(&self) -> Option<DownloadOutcome> {
        self.lock().unreported.take()
    }

    pub fn downloading(&self) -> bool {
        self.lock().running
    }

    /// Whether a place names download has been started in this session (running, or ended).
    #[cfg(test)]
    pub(crate) fn download_started(&self) -> bool {
        let sh = self.lock();
        sh.running || sh.last.is_some()
    }

    /// The gazetteer in `dir`, parsed once and re-read only when the cities file's size or time changes.
    fn load(&mut self, dir: &Path) -> std::result::Result<Arc<GeoNames>, lightcraft_geocode::GeocodeError> {
        let file = dir.join(GEONAMES_FILES[0]);
        let meta = std::fs::metadata(&file).ok();
        let (len, mtime) = (meta.as_ref().map_or(0, |m| m.len()), meta.as_ref().and_then(|m| m.modified().ok()));
        if let Some((f, l, t, g)) = &self.cache
            && meta.is_some()
            && *f == file
            && *l == len
            && *t == mtime
        {
            return Ok(g.clone());
        }
        let g = Arc::new(GeoNames::load(dir)?);
        self.cache = Some((file, len, mtime, g.clone()));
        Ok(g)
    }
}

fn status(s: &mut Session, p: &Value) -> Result<Value> {
    let dir = dataset_dir(p);
    let size = dir.as_ref().and_then(|d| std::fs::metadata(d.join(GEONAMES_FILES[0])).ok()).map(|m| m.len());
    let sh = s.place_names.lock();
    let (last, error) = match &sh.last {
        None => (Value::Null, Value::Null),
        Some(DownloadOutcome::Done(n)) => (json!({"places": n}), Value::Null),
        Some(DownloadOutcome::Failed(e)) => (json!("failed"), json!(e)),
        Some(DownloadOutcome::Cancelled) => (json!("cancelled"), Value::Null),
    };
    Ok(json!({
        "downloaded": size.is_some(), "bytes": size, "path": dir, "downloading": sh.running, "lastDownload": last, "lastError": error,
        "attribution": GEONAMES_ATTRIBUTION, "source": lightcraft_geocode::GEONAMES_BASE,
    }))
}

/// Which place fields to write: a field is filled when it is empty, or always with `overwrite`.
/// Whether any of `ids` has a GPS position Fill Location can look up: what `metadata.reverseGeocode`
/// works on, so the button is on exactly when the command has something to do.
pub fn has_usable_gps(s: &Session, ids: &[PhotoId]) -> bool {
    ids.iter().any(|id| s.catalog.photo(*id).and_then(|p| p.meta.gps).is_some_and(|(la, lo)| LatLon::new(la, lo).is_valid()))
}

fn fill(meta: &mut lightcraft_catalog::Meta, place: &lightcraft_geocode::Place, overwrite: bool) {
    // a Country kept that isn't the place's (or only spelled another way: it can't be told) gets no code beside it,
    // which could name another country
    let is = |name: &str| meta.country.trim().to_lowercase() == name.to_lowercase();
    let code_fits = overwrite || meta.country.trim().is_empty() || is(&place.country) || is(&place.iso);
    // (a supplied dataset may hold anything in its country column: only two letters are a code)
    let iso = lightcraft_catalog::Meta::country_code_of(&place.iso).unwrap_or_default();
    // and the other way round: a code kept that names another country leaves an empty Country empty
    let code = meta.country_code.trim();
    let country_fits = overwrite || code.is_empty() || iso.is_empty() || code.eq_ignore_ascii_case(&iso);
    let none = String::new();
    for (field, value) in [
        (&mut meta.location, &place.sublocation),
        (&mut meta.city, &place.city),
        (&mut meta.state, &place.state),
        (&mut meta.country, if country_fits { &place.country } else { &none }),
        (&mut meta.country_code, if code_fits { &iso } else { &none }),
    ] {
        if !value.is_empty() && (overwrite || field.trim().is_empty()) {
            *field = value.clone();
        }
    }
}

fn reverse(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.reverseGeocode";
    let overwrite = bool_or(p, "overwrite", false);
    // the place list holds towns of 15 000 people or more: a photo in a smaller one finds the nearest
    // larger town, which may be another municipality; past this many metres City is left empty (#2242)
    let max_distance = match p.get("maxDistance") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().filter(|m| m.is_finite() && *m > 0.0).ok_or_else(|| bad(C, "`maxDistance` must be a positive number of metres"))?),
    };
    let ids = s.targets(p)?;
    let todo: Vec<(PhotoId, LatLon)> = ids
        .iter()
        .filter_map(|id| {
            let (la, lo) = s.catalog.photo(*id)?.meta.gps?;
            let at = LatLon::new(la, lo);
            at.is_valid().then_some((*id, at))
        })
        .collect();
    if todo.is_empty() {
        return Err(bad(C, "none of these photos has a GPS position"));
    }
    let dir = dataset_dir(p).ok_or_else(|| bad(C, "no settings folder: give `dataset`"))?;
    let names =
        s.place_names.load(&dir).map_err(|e| bad(C, format!("{e}: download the place names first (Photo → Metadata → Download Place Names)")))?;
    // a large selection shows in the activity stack and can be stopped
    let task = (todo.len() > 1).then(|| s.activity.start("geocode", "Looking up places", Cancel::Yes));
    let mut ops = Vec::new();
    let mut found = Vec::new();
    for (n, (id, at)) in todo.iter().enumerate() {
        if let Some(t) = &task {
            if t.cancel_flag().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(bad(C, "cancelled"));
            }
            t.progress(n as u64, todo.len() as u64);
        }
        let Some(mut place) = names.reverse(*at) else { continue };
        // too far from the town found: State and Country still hold, City (and below) doesn't
        let too_far = max_distance.is_some_and(|m| place.distance > m);
        let nearest_city = too_far.then(|| std::mem::take(&mut place.city));
        if too_far {
            place.sublocation.clear();
        }
        let Some(ph) = s.catalog.photo(*id) else { continue };
        let mut meta = ph.meta.clone();
        fill(&mut meta, &place, overwrite);
        if meta != ph.meta {
            ops.push(Op::set_meta(ph, meta));
        }
        let mut entry = json!({"id": id.0, "place": place});
        if let Some(city) = nearest_city {
            entry["nearestCity"] = json!(city);
        }
        found.push(entry);
    }
    drop(task);
    let changed = ops.len();
    if !bool_or(p, "dryRun", false) && changed > 0 {
        s.prepare_coded_additions(&ops)?;
        s.commit("Reverse Geocode", Op::Batch { ops })?;
    }
    Ok(json!({"looked": todo.len(), "found": found.len(), "changed": changed, "photos": found, "attribution": GEONAMES_ATTRIBUTION}))
}

/// Longest `map.search` query (place names are short; coordinates fit easily).
const MAX_QUERY: usize = 200;

/// `map.search`: typed coordinates go straight back; anything else is looked up in the place names.
fn search(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "map.search";
    let query = str_param(p, "query").ok_or_else(|| bad(C, "`query` is the place name or coordinates to look for"))?;
    if query.chars().nth(MAX_QUERY).is_some() || query.chars().any(char::is_control) {
        return Err(bad(C, format!("`query` is at most {MAX_QUERY} characters, without control characters")));
    }
    let limit = match p.get("limit") {
        None | Some(Value::Null) => 10,
        Some(v) => v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| (1..=50).contains(n)).ok_or_else(|| bad(C, "`limit` is 1…50"))?,
    };
    if let Some((lat, lon)) = super::library::gps::parse_gps(query) {
        return Ok(json!({"coordinates": {"lat": lat, "lon": lon}, "places": []}));
    }
    let dir = dataset_dir(p).ok_or_else(|| bad(C, "no settings folder: give `dataset`"))?;
    let names =
        s.place_names.load(&dir).map_err(|e| bad(C, format!("{e}: download the place names first (Photo → Metadata → Download Place Names)")))?;
    let places: Vec<Value> = names
        .search(query, limit)
        .into_iter()
        .map(|f| {
            // a town names itself as its City and is an area, not a point (see `map.applyPlace`)
            let mut v = json!(f);
            v["city"] = json!(f.name);
            v["kind"] = json!("town");
            v["area"] = json!(true);
            v
        })
        .collect();
    Ok(json!({"places": places, "attribution": GEONAMES_ATTRIBUTION}))
}

/// Longest text kept for a place field.
const MAX_FIELD: usize = 300;

/// `map.applyPlace`: one place `map.search` found (its `location`, `city`, `state`, `country`,
/// `iso` or `countryCode`, and its position `lat`/`lon`) written to the photos' place fields and GPS as one undo
/// step. Empty fields are filled. `overwrite` is the user's yes to the question the UI asks first
/// (`dryRun` says whether it must): it is needed to replace text or another position a photo has, and
/// to give a photo without GPS the centre of an area (`area: true`: a town, not a sight).
fn apply_place(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "map.applyPlace";
    let Some(given) = p.get("place").filter(|v| v.is_object()) else {
        return Err(bad(C, "`place` is one of the places map.search found"));
    };
    // (control characters out, then trimmed, then capped: leading spaces do not use up the cap)
    let part = |k: &str| {
        let text = match given.get(k) {
            None | Some(Value::Null) => "",
            Some(Value::String(t)) => t.as_str(),
            // (read as empty, `overwrite` would clear the field the photo has)
            Some(_) => return Err(bad(C, format!("`{k}` is text"))),
        };
        let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
        Ok(cleaned.trim().chars().take(MAX_FIELD).collect::<String>().trim().to_string())
    };
    let place = lightcraft_geocode::Place {
        sublocation: part("location")?,
        city: part("city")?,
        state: part("state")?,
        country: part("country")?,
        // absent: no code; "" clears nothing here (a place without a code); anything but text is refused
        iso: match given.get("countryCode").or_else(|| given.get("iso")) {
            None => String::new(),
            Some(Value::String(t)) => {
                lightcraft_catalog::Meta::country_code_of(t).ok_or_else(|| bad(C, format!("countryCode `{t}`: two letters (ISO 3166-1)")))?
            }
            Some(_) => return Err(bad(C, "`countryCode` / `iso` are two letters (ISO 3166-1)")),
        },
        ..Default::default()
    };
    // the position: both or neither, in range (as photo.setMeta's `gps`)
    let gps = match (given.get("lat"), given.get("lon")) {
        (None | Some(Value::Null), None | Some(Value::Null)) => None,
        (Some(la), Some(lo)) => match (la.as_f64(), lo.as_f64()) {
            (Some(la), Some(lo)) if la.abs() <= 90.0 && lo.abs() <= 180.0 => Some((la, lo)),
            _ => return Err(bad(C, "`lat` / `lon` are degrees (−90…90, −180…180)")),
        },
        _ => return Err(bad(C, "`lat` and `lon` come together")),
    };
    let named = [&place.sublocation, &place.city, &place.state, &place.country, &place.iso].iter().any(|t| !t.is_empty());
    if gps.is_none() && !named {
        return Err(bad(C, "this place has no position, location, city, state or country to write"));
    }
    // a town is an area (its position is only its centre); a sight is a point
    let area = given.get("area").and_then(Value::as_bool).unwrap_or(false);
    let overwrite = bool_or(p, "overwrite", false);
    let (mut ops, mut unchanged) = (Vec::new(), Vec::new());
    let mut owned = Vec::new();
    // a named photo the library no longer has refuses the batch, as photo.setGps does: nothing is written
    let mut seen = std::collections::HashSet::new();
    let targets: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| seen.insert(*id)).collect();
    if let Some(gone) = targets.iter().find(|id| s.catalog.photo(**id).is_none()) {
        return Err(bad(C, format!("no such photo {}", gone.0)));
    }
    if targets.is_empty() {
        return Err(bad(C, "no photos: select some, or name them in `ids`"));
    }
    // what a dry run looked at: an apply that names it is refused once any of it is another
    let dry_run = bool_or(p, "dryRun", false);
    let wanted = match p.get("preview") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) => Some(t),
        Some(_) => return Err(bad(C, "`preview` is the text a dryRun returned")),
    };
    let preview = (dry_run || wanted.is_some()).then(|| preview_of(s, &targets, &json!([place, gps, area])));
    if !dry_run && wanted.is_some() && wanted != preview.as_ref() {
        return Err(bad(C, "the place, the photos or the library are not those of this `preview` any more: run dryRun again"));
    }
    let (mut replaces, mut area_gps, mut gps_owned) = (0, 0, 0);
    for id in targets {
        let Some(ph) = s.catalog.photo(id) else { continue };
        let (mut kept, mut meta) = (ph.meta.clone(), ph.meta.clone());
        fill(&mut kept, &place, false);
        fill(&mut meta, &place, true);
        let no_gps = kept.gps.is_none();
        if let Some(g) = gps {
            meta.gps = Some(g);
            // a position kept unless there is none (another one, even nearby, is a replacement)
            kept.gps = kept.gps.or(Some(g));
            // the address goes as a whole: a part this place doesn't have is the old place's, not this one's (a
            // Location inside the town applied stands, unless the photo was somewhere else)
            if named {
                let keep_location = area && kept == meta;
                for (field, value, keep) in [
                    (&mut meta.location, &place.sublocation, keep_location),
                    (&mut meta.city, &place.city, false),
                    (&mut meta.state, &place.state, false),
                    (&mut meta.country, &place.country, false),
                    (&mut meta.country_code, &place.iso, false),
                ] {
                    if value.is_empty() && !keep {
                        field.clear();
                    }
                }
            }
        }
        replaces += usize::from(kept != meta);
        // an area's centre isn't where the photo was taken: only with the user's yes
        if gps.is_some() && no_gps && area {
            area_gps += 1;
            if !overwrite {
                kept.gps = None;
            }
        }
        let meta = if overwrite { meta } else { kept };
        // the position applied is LightCraft's, changed or not (as photo.setMeta's `gps`)
        let applied = gps.is_some() && meta.gps == gps;
        if applied {
            owned.push(id);
            gps_owned += usize::from(!s.gps_edited.contains(&id));
        }
        if meta != ph.meta {
            // (a position applied is written to the sidecar even when the library already holds it)
            ops.push(if applied { Op::SetMeta { id, meta: Box::new(meta) } } else { Op::set_meta(ph, meta) });
        } else if applied && s.xmp.auto_write {
            // nothing to change in the library, but its sidecar may hold another position
            unchanged.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
    }
    let changed = ops.len();
    let mut out = json!({"changed": changed, "replaces": replaces, "areaGps": area_gps, "gpsOwned": gps_owned, "attribution": GEONAMES_ATTRIBUTION});
    if dry_run {
        out["dryRun"] = json!(true);
        out["preview"] = json!(preview);
        return Ok(out);
    }
    if area_gps > 0 && !overwrite {
        return Err(bad(C, format!("{area_gps} photo(s) would get the centre of this area as their GPS position: pass `overwrite: true` to set it")));
    }
    if replaces > 0 && !overwrite {
        return Err(bad(
            C,
            format!("{replaces} photo(s) already have other place text or another GPS position: pass `overwrite: true` to replace it"),
        ));
    }
    if changed > 0 {
        ops.extend(unchanged);
        s.prepare_coded_additions(&ops)?;
        s.commit("Apply Place", Op::Batch { ops })?;
    } else if !unchanged.is_empty() {
        // (logged for the automatic sidecar write, with no undo step that would undo nothing)
        s.apply_system(Op::Batch { ops: unchanged })?;
    }
    // the position applied is LightCraft's, written or already the same: its sidecar follows it (as
    // photo.setMeta's `gps`); marked once a commit, if any, landed
    s.own_gps(owned);
    Ok(out)
}

/// What `map.applyPlace` would work on, as one text: the open library, `place`, and each photo with its source and
/// metadata (photo ids are a library's own, so the ids alone could name other photos in another one).
fn preview_of(s: &Session, targets: &[PhotoId], place: &Value) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::hash::DefaultHasher::new();
    s.library.as_ref().map(|l| &l.dir).hash(&mut h);
    place.to_string().hash(&mut h);
    for ph in targets.iter().filter_map(|id| s.catalog.photo(*id)) {
        (ph.id, json!([ph.source, ph.meta]).to_string()).hash(&mut h);
    }
    format!("{:016x}", h.finish())
}

#[cfg(not(target_arch = "wasm32"))]
mod download {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use lightcraft_geocode::{GEONAMES_BASE, GEONAMES_ZIP};

    use super::{Cancel, DownloadOutcome, GEONAMES_ATTRIBUTION, GEONAMES_FILES, GeoNames, PoisonError, Result, Session, Value, bad, json};
    use crate::activity::Unit;

    const MAX_ZIP: u64 = 64 * 1024 * 1024;
    const MAX_TEXT: usize = 256 * 1024 * 1024;

    fn get(name: &str, base: &str, dir: &Path, cancel: &AtomicBool, task: &crate::activity::TaskHandle) -> std::result::Result<(), String> {
        let _ = std::fs::remove_file(dir.join(name));
        let file = lightcraft_fetch::FileSpec { name, size: None, sha256: None, max: MAX_ZIP };
        lightcraft_fetch::download_url(&file, &format!("{base}{name}"), dir, &lightcraft_fetch::Options::default(), cancel, &mut |pr| {
            task.progress(pr.done, pr.total.max(pr.done))
        })
        .map_err(|e| e.to_string())
    }

    /// Fetch and unpack the place names into `dir`; the new files replace the old ones only when complete.
    pub(super) fn run(base: &str, dir: &Path, cancel: &AtomicBool, task: &crate::activity::TaskHandle) -> std::result::Result<usize, String> {
        let staging = dir.join(".download");
        std::fs::create_dir_all(&staging).map_err(|e| format!("could not create {}: {e}", staging.display()))?;
        get(GEONAMES_ZIP, base, &staging, cancel, task)?;
        let zip = std::fs::read(staging.join(GEONAMES_ZIP)).map_err(|e| e.to_string())?;
        let cities = lightcraft_geocode::unzip::extract(&zip, GEONAMES_FILES[0], MAX_TEXT).map_err(|e| e.to_string())?;
        let places = GeoNames::parse(&String::from_utf8_lossy(&cities), None, None).len();
        if places == 0 {
            return Err("the downloaded place list is empty".into());
        }
        let _ = std::fs::remove_file(staging.join(GEONAMES_ZIP));
        // a temp file renamed over the old one: never half-written, and a link in its place is
        // replaced, not written through (#2575); not synced, as a download can always be repeated
        let write = |name: &str, data: &[u8]| {
            lightcraft_catalog::safe_file::write_atomic_nosync(&dir.join(name), data).map_err(|e| format!("could not save {name}: {e}"))
        };
        for name in &GEONAMES_FILES[1..] {
            // optional: without them states stay blank and countries are ISO codes
            match get(name, base, &staging, cancel, task).and_then(|()| std::fs::read(staging.join(name)).map_err(|e| e.to_string())) {
                Ok(b) => write(name, &b)?,
                Err(e) => log::warn!("place names: {name}: {e}"),
            }
            let _ = std::fs::remove_file(staging.join(name));
        }
        write(GEONAMES_FILES[0], &cities)?;
        let _ = std::fs::remove_dir(&staging);
        Ok(places)
    }

    /// A download base: https, or plain http to this machine's loopback address only (a test
    /// server), with nothing but a port or path after the host, so `http://127.0.0.1.example.com/`
    /// is refused.
    pub(super) fn base_allowed(base: &str) -> bool {
        base.starts_with("https://")
            || base.strip_prefix("http://127.0.0.1").is_some_and(|rest| rest.is_empty() || rest.starts_with(':') || rest.starts_with('/'))
    }

    /// `metadata.downloadPlaceNames`: starts a background download (shown in the activity stack, cancellable).
    /// The files always go to `<settings>/geonames`, from GeoNames: a control or MCP client naming a
    /// folder (`dataset`) or a server (`base`) could have written a server's bytes into any folder (#2575).
    pub(super) fn start(s: &mut Session, p: &Value) -> Result<Value> {
        const C: &str = "metadata.downloadPlaceNames";
        if p.get("dataset").is_some() || p.get("base").is_some() {
            return Err(bad(C, "the place names always download from GeoNames into the settings folder: `dataset` and `base` are not accepted"));
        }
        let target = s.place_names.download_to.clone();
        let (dir, base) = match target {
            Some(t) => t,
            None => (
                crate::config::config_dir().ok_or_else(|| bad(C, "no settings folder to save the place names in"))?.join("geonames"),
                GEONAMES_BASE.to_string(),
            ),
        };
        if !base_allowed(&base) {
            return Err(bad(C, "`base` must be an https:// address"));
        }
        let shared = s.place_names.shared.clone();
        {
            let mut sh = s.place_names.lock();
            if sh.running {
                return Err(bad(C, "the place names are already downloading"));
            }
            sh.running = true;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let task = s.activity.start("download", "Downloading place names", Cancel::Flag(cancel.clone()));
        task.set_unit(Unit::Bytes);
        task.detail("GeoNames");
        let handle = task.handle();
        let thread_dir = dir.clone();
        let thread_shared = shared.clone();
        let spawned = std::thread::Builder::new().name("place-names-download".into()).spawn(move || {
            // the activity row goes when the thread ends, however it ends
            let _task = task;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&base, &thread_dir, &cancel, &handle)));
            let outcome = match outcome {
                Ok(Ok(n)) => DownloadOutcome::Done(n),
                _ if cancel.load(std::sync::atomic::Ordering::Relaxed) => DownloadOutcome::Cancelled,
                Ok(Err(e)) => DownloadOutcome::Failed(format!("Could not download the place names: {e}. Check the connection and try again.")),
                Err(_) => DownloadOutcome::Failed("The place names download stopped unexpectedly. Try again.".into()),
            };
            if let DownloadOutcome::Failed(e) = &outcome {
                log::warn!("{e}");
            }
            let mut sh = thread_shared.lock().unwrap_or_else(PoisonError::into_inner);
            sh.running = false;
            sh.last = Some(outcome.clone());
            sh.unreported = Some(outcome);
        });
        if let Err(e) = spawned {
            shared.lock().unwrap_or_else(PoisonError::into_inner).running = false;
            return Err(bad(C, format!("could not start the download: {e}")));
        }
        Ok(json!({"started": true, "path": dir, "attribution": GEONAMES_ATTRIBUTION}))
    }
}

pub fn specs() -> Vec<CommandSpec> {
    #[allow(unused_mut)]
    let mut v = vec![
        cmd!(
            "metadata.fillLocations",
            "Fill Locations in Current View",
            ["Photo", "Metadata"],
            None,
            "{ids?, dataset?: folder} — fill missing City / State / Country and ISO country code (the code only beside an empty or the same Country) for a snapshot of the current view (folder, subfolders and filters included); lookup advances with metadata.pumpLocations and is saved by metadata.applyLocations, cancellable, one undo step; saves in catalog and follows existing XMP preferences",
            always,
            start_fill
        ),
        cmd!(query "metadata.pumpLocations", "Advance Location Filling", [], None,
            "{} → {active, ready?, done?, total?, job?, cancelled?, last?} — run the next bounded batch of offline lookups; changes no photo and is not journaled; `ready` when every lookup is done and metadata.applyLocations can save them; with no job, `last` says how the previous one ended", always, pump_fill),
        cmd!(
            "metadata.applyLocations",
            "Save Filled Locations",
            [],
            None,
            "{job?} → {complete, changed, total, job} — save a running Fill view's places (`job`: the number metadata.fillLocations returned; another Fill view is left alone) (finishing any lookups still to do) as one undo step; fields edited or GPS changed since the start are kept; an error when no filling is running or it was cancelled",
            always,
            apply_fill
        ),
        cmd!(
            "metadata.reverseGeocode",
            "Fill Location from GPS",
            ["Photo", "Metadata"],
            None,
            "{ids?, overwrite?: bool (also replace place fields that already have text; default false: only empty ones are filled), dryRun?, dataset?: folder, maxDistance?: metres (past this distance from the town found, City is left empty and the town is given as nearestCity)} → {looked, found, changed, photos: [{id, place: {sublocation, city, state, country, iso, distance}, nearestCity?}], attribution} — fills City / State / Country, the ISO country code (without overwrite only beside an empty or the same Country) and Sublocation when known from GPS with the offline GeoNames place names (download them first); one undo step. The place names list towns of 15 000 people or more (GeoNames cities15000): a photo taken in a smaller town gets the nearest larger one, up to 50 km away (`distance` says how far); `maxDistance` keeps such a town out of City",
            has_selection,
            reverse
        ),
        cmd!(
            read "map.search",
            "Search the Map",
            [],
            None,
            "{query: place name or coordinates (\"48.85, 2.29\", \"48°51'N 2°17'E\"), limit?: 1…50 (default 10), dataset?: folder} → {coordinates: {lat, lon}, places: []} for coordinates, else {places: [{name, label, location, city, state, country, iso, lat, lon, kind: \"town\", area: true, population?}], attribution} — places whose name starts with the query (ignoring case; the ASCII spelling also matches), then those with a later word starting with it, the most populous (or best known) first, from the offline GeoNames place names (download them first; towns of 15 000 people or more); nothing is sent anywhere. Centre the map on one with map.setView",
            always,
            search
        ),
        // `ids` work without a selection (the command checks them itself)
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "map.applyPlace",
                "Apply Place to Photos",
                [],
                None,
                "{ids?, place: one of map.search's places ({location?, city?, state?, country?, iso? or countryCode?, lat?, lon?, area?}), overwrite?: bool (the user's yes; default false: refused when a photo has other text in one of these fields, or text in one a place with a position doesn't have (it is cleared: the address is replaced as a whole), or another GPS position, or when a photo without GPS would get the centre of an area, `area: true`: a town), dryRun?: bool, preview?: the `preview` a dryRun returned (refused when the place, the photos, their metadata or the library changed since)} → {changed, replaces, areaGps, gpsOwned, preview? (dryRun), attribution} — writes the GeoNames place's Location (a point of interest's own name), City, State/Province, Country, ISO country code and position (GPS) to the photos (`ids`, else the selection) as one undo step; empty fields are filled, replacing text or a position needs overwrite (dryRun counts the photos it would replace in, `replaces`, and those that would get an area's centre, `areaGps`, and changes nothing). The position applied is LightCraft's from then on, also where the photo had it already: later sidecar writes replace the sidecar's GPS with it (`gpsOwned` counts the photos newly so). Only on an explicit request, one place at a time; show the attribution with the result",
                has_selection,
                apply_place
            )
        },
        cmd!(read "metadata.placeNamesStatus", "Place Names Status", [], None, "{dataset?: folder} → {downloaded, bytes, path, attribution, source}", always, status),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    v.push(cmd!(
        "metadata.downloadPlaceNames",
        "Download Place Names (GeoNames)",
        ["Photo", "Metadata"],
        None,
        "{} → {started, path, attribution} — downloads the GeoNames cities list (CC-BY 4.0, ~3 MB, from download.geonames.org) in the background for Fill Location from GPS, always into `geonames` in the settings folder (a folder or server named by the caller is refused); no photo data is sent",
        always,
        download::start
    ));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const CITIES: &str = "2988507\tParis\tParis\t\t48.85341\t2.3488\tP\tPPLC\tFR\t\t11\t75\t\t\t2138551\t\t42\tEurope/Paris\t2024-01-01\n\
                          2643743\tLondon\tLondon\t\t51.50853\t-0.12574\tP\tPPLC\tGB\t\tENG\t\t\t\t8961989\t\t25\tEurope/London\t2024-01-01\n";

    fn dataset(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lightcraft-geocode-cmd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[0]), CITIES).unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[1]), "FR.11\tÎle-de-France\nGB.ENG\tEngland\n").unwrap();
        std::fs::write(dir.join(GEONAMES_FILES[2]), "#c\nFR\tFRA\t250\tFR\tFrance\nGB\tGBR\t826\tUK\tUnited Kingdom\n").unwrap();
        dir
    }

    fn set_gps(s: &mut Session, id: PhotoId, gps: Option<(f64, f64)>, city: &str) {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.gps = gps;
        meta.city = city.into();
        meta.state.clear();
        meta.country.clear();
        meta.location.clear();
        s.commit("test", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }

    fn view_photo(s: &mut Session, id: u64, path: &str, gps: Option<(f64, f64)>) {
        let mut photo =
            lightcraft_catalog::Photo::new(PhotoId(id), lightcraft_catalog::Source::File { path: path.into() }, path, "JPEG", 10, 10, "2026-10-19");
        photo.local = true;
        photo.meta.gps = gps;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }

    /// Fill Location adds only the code to a photo whose text is complete: its sidecar is left alone, undone and redone
    /// too, also when the photo's position is LightCraft's.
    #[test]
    fn a_fill_of_the_code_alone_leaves_the_sidecar_through_undo_and_redo() {
        let dir = dataset("code-alone");
        let src = crate::tests_xmp::temp_dir("fill-code-alone");
        let file = src.join("a.jpg");
        std::fs::write(&file, b"x").unwrap();
        let mut s = Session::new().with_fs();
        view_photo(&mut s, 1, &file.to_string_lossy(), None);
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: src.to_string_lossy().to_string(), subfolders: true });
        s.execute("library.select", &json!({"ids": [1]})).unwrap();
        let text = json!({"ids": [1], "gps": [48.86, 2.34], "city": "Paris", "state": "Île-de-France", "country": "France"});
        s.execute("photo.setMeta", &text).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.execute("metadata.reverseGeocode", &json!({"ids": [1], "dataset": dir})).unwrap();
        let code = |s: &Session| s.catalog.photo(PhotoId(1)).unwrap().meta.country_code.clone();
        assert_eq!(code(&s), "FR");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(code(&s), "");
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(code(&s), "FR");
        assert!(!src.join("a.xmp").exists(), "no sidecar is written for a code it cannot carry");
        s.execute("photo.setMeta", &json!({"ids": [1], "title": "T"})).unwrap();
        assert!(src.join("a.xmp").exists(), "other text still writes it");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&src);
    }

    /// A country code typed during a Fill view and then cleared stays cleared; an untouched empty one is filled.
    #[test]
    fn a_country_code_cleared_during_a_fill_stays_cleared() {
        let dir = dataset("cc-cleared-fill");
        let mut s = Session::new();
        for id in 1..=300 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap();
        for code in ["XX", ""] {
            let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
            meta.country_code = code.into();
            s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
        }
        while s.execute("metadata.pumpLocations", &json!({})).unwrap()["ready"] != true {}
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert!(s.catalog.photo(PhotoId(1)).unwrap().meta.country_code.is_empty(), "the cleared code stays cleared");
        assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().meta.country_code, "FR", "an untouched empty code is filled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CodeRabbit on #3761: a field that was empty, typed during the job and then cleared stays cleared.
    #[test]
    fn a_field_typed_then_cleared_during_a_fill_stays_cleared() {
        let dir = dataset("typed-cleared-fill");
        let mut s = Session::new();
        for id in 1..=300 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap();
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["done"], 256);
        for city in ["Custom", ""] {
            let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
            meta.city = city.into();
            s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
            s.execute("metadata.pumpLocations", &json!({})).unwrap();
        }
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        let m = &s.catalog.photo(PhotoId(1)).unwrap().meta;
        assert_eq!((m.city.as_str(), m.country.as_str()), ("", "France"), "the cleared city stays cleared; the untouched country is filled");
    }

    /// CodeRabbit on #3761: the same with no pump between the typing and the clear.
    #[test]
    fn a_field_typed_then_cleared_between_two_pumps_stays_cleared() {
        let dir = dataset("typed-cleared-unpumped-fill");
        let mut s = Session::new();
        for id in 1..=3 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap();
        for city in ["Custom", ""] {
            let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
            meta.city = city.into();
            s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
        }
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        let m = &s.catalog.photo(PhotoId(1)).unwrap().meta;
        assert_eq!((m.city.as_str(), m.country.as_str()), ("", "France"), "the cleared city stays cleared; the untouched country is filled");
        assert!(!s.catalog.photo(PhotoId(2)).unwrap().meta.city.is_empty(), "an untouched photo is filled");
    }

    /// CodeRabbit on #3761: a `job` that is not a Fill view's number is refused, not read as "any".
    #[test]
    fn a_malformed_job_is_refused() {
        let dir = dataset("malformed-job-fill");
        let mut s = Session::new();
        view_photo(&mut s, 1, "/photos/1.jpg", Some((48.86, 2.34)));
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap();
        for job in [json!("1"), json!(-1), json!(1.5)] {
            assert!(s.execute("metadata.applyLocations", &json!({"job": job})).is_err(), "{job}");
        }
        assert!(s.catalog.photo(PhotoId(1)).unwrap().meta.city.is_empty(), "nothing saved");
    }

    /// CodeRabbit on #3761: a cancelled job does not block the next start, and a save names the job it is for.
    #[test]
    fn a_cancelled_fill_does_not_block_a_start_and_a_save_is_bound_to_its_job() {
        let dir = dataset("bound-fill");
        let mut s = Session::new();
        for id in 1..=3 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        let a = s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap()["job"].as_u64().unwrap();
        let task = s.activity.list()[0].id;
        s.activity.cancel(task).unwrap();
        let b = s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap()["job"].as_u64().unwrap();
        assert_ne!(a, b);
        assert!(s.execute("metadata.applyLocations", &json!({"job": a})).is_err(), "A's save must not take B");
        assert!(s.catalog.photos().all(|p| p.meta.city.is_empty()));
        assert_eq!(s.execute("metadata.applyLocations", &json!({"job": b})).unwrap()["changed"], 3);
        let r = s.execute("metadata.pumpLocations", &json!({})).unwrap();
        assert_eq!((r["active"].clone(), r["last"]["job"].clone(), r["last"]["saved"].clone()), (json!(false), json!(b), json!(true)));
    }

    #[test]
    fn view_fill_respects_local_folder_filters_and_saves_on_reopen() {
        let dir = dataset("view-fill");
        let library = dir.join("library");
        let mut s = Session::new();
        s.open_library(&library, false).unwrap();
        for (id, path, gps) in [
            (1, "/photos/a.jpg", Some((48.86, 2.34))),
            (2, "/photos/child/b.jpg", Some((51.5, -0.1))),
            (3, "/outside/c.jpg", Some((48.86, 2.34))),
            (4, "/photos/no-gps.jpg", None),
        ] {
            let mut photo = lightcraft_catalog::Photo::new(
                PhotoId(id),
                lightcraft_catalog::Source::File { path: path.into() },
                path,
                "JPEG",
                10,
                10,
                "2026-10-19",
            );
            photo.local = true;
            photo.meta.gps = gps;
            s.commit("fixture", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: false });
        assert_eq!(s.execute("metadata.fillLocations", &json!({"dataset":dir})).unwrap()["total"], 1);
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["ready"], true);
        let done = s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert_eq!(done["changed"], 1);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().meta.city, "Paris");
        assert!(s.catalog.photo(PhotoId(2)).unwrap().meta.city.is_empty());
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(PhotoId(1)).unwrap().meta.city.is_empty());
        s.browse.as_mut().unwrap().subfolders = true;
        s.filter.text = "b.jpg".into();
        assert_eq!(s.execute("metadata.fillLocations", &json!({"dataset":dir})).unwrap()["total"], 1);
        s.execute("metadata.pumpLocations", &json!({})).unwrap();
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().meta.city, "London");
        assert!(s.catalog.photo(PhotoId(3)).unwrap().meta.city.is_empty());
        s.close_library().unwrap();
        drop(s);
        let mut reopened = Session::new();
        reopened.open_library(&library, false).unwrap();
        assert_eq!(reopened.catalog.photo(PhotoId(2)).unwrap().meta.city, "London");
        assert_eq!(reopened.catalog.photo(PhotoId(2)).unwrap().meta.country, "United Kingdom");
    }

    #[test]
    fn cancelling_view_fill_is_atomic_and_late_edits_are_kept() {
        let dir = dataset("cancel-view-fill");
        let mut s = Session::new();
        for id in 1..=300 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("metadata.fillLocations", &json!({"dataset":dir})).unwrap();
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["done"], 256);
        assert!(s.catalog.photo(PhotoId(1)).unwrap().meta.city.is_empty());
        let id = s.activity.list()[0].id;
        s.activity.cancel(id).unwrap();
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["cancelled"], true);
        assert!(s.catalog.photos().all(|p| p.meta.city.is_empty()));
        s.execute("metadata.fillLocations", &json!({"dataset":dir})).unwrap();
        s.execute("metadata.pumpLocations", &json!({})).unwrap();
        set_gps(&mut s, PhotoId(1), Some((48.86, 2.34)), "My city");
        set_gps(&mut s, PhotoId(2), Some((51.5, -0.1)), "");
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["ready"], true);
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().meta.city, "My city");
        assert!(s.catalog.photo(PhotoId(2)).unwrap().meta.city.is_empty(), "Changed GPS must not receive a stale lookup");
        assert_eq!(s.catalog.photo(PhotoId(3)).unwrap().meta.city, "Paris");
        assert!(s.activity.list().is_empty());
    }

    /// CodeRabbit on #3761: a place field that had a value when Fill view started, and that the user clears while
    /// the lookup runs, stays cleared; the fields that were empty are filled.
    #[test]
    fn a_field_cleared_during_a_fill_stays_cleared() {
        let dir = dataset("cleared-during-fill");
        let mut s = Session::new();
        for id in 1..=300 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
        meta.country = "Somewhere".into();
        s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap();
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["done"], 256);
        // cleared by the user while the job runs
        let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
        meta.country.clear();
        s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["ready"], true);
        assert_eq!(s.execute("metadata.applyLocations", &json!({})).unwrap()["complete"], true);
        let m = &s.catalog.photo(PhotoId(1)).unwrap().meta;
        assert_eq!((m.city.as_str(), m.country.as_str()), ("Paris", ""), "the cleared country stays cleared");
        assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().meta.country, "France");
    }

    /// FredApps on #3761: polling a Fill view (progress, or no job at all) is not journaled and changes nothing;
    /// the save is its own journaled command and one undo step for every photo.
    #[test]
    fn only_saving_a_view_fill_is_journaled_and_one_undo_step() {
        let dir = dataset("journal-view-fill");
        let mut s = Session::new();
        for id in 1..=300 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        let state = |s: &Session| (s.journal.len(), s.commits());
        let before = state(&s);
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["active"], false);
        assert_eq!(state(&s), before, "an idle pump is neither journaled nor an undo step");
        s.execute("metadata.fillLocations", &json!({"dataset": dir})).unwrap();
        let started = state(&s);
        let mut polls = 0;
        loop {
            let r = s.execute("metadata.pumpLocations", &json!({})).unwrap();
            if r["ready"] == true || r["active"] != true {
                break;
            }
            polls += 1;
        }
        assert!(polls > 0, "the lookup takes more than one batch");
        assert_eq!(s.execute("metadata.pumpLocations", &json!({})).unwrap()["ready"], true, "a finished job waits for the save");
        assert_eq!(state(&s), started, "progress calls are neither journaled nor undo steps");
        assert!(s.catalog.photos().all(|p| p.meta.city.is_empty()), "nothing is saved before metadata.applyLocations");
        assert!(s.execute("metadata.fillLocations", &json!({"dataset": dir})).is_err(), "the job still runs until saved");
        let r = s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert!(r["changed"].as_u64().unwrap() > 256, "{r}");
        assert_eq!(s.journal.len(), started.0 + 1);
        assert_eq!(s.journal.last().map(|(id, _)| id.as_str()), Some("metadata.applyLocations"));
        assert_eq!(s.commits(), started.1 + 1, "one undo step");
        assert!(s.catalog.photos().all(|p| p.meta.city == "Paris"));
        assert!(s.activity.list().is_empty());
        let saved = state(&s);
        assert!(s.execute("metadata.applyLocations", &json!({})).is_err(), "nothing left to save");
        assert_eq!(state(&s), saved, "a refused save is not journaled");
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photos().all(|p| p.meta.city.is_empty()), "one undo restores every photo");
    }

    /// `metadata.fillLocations {id}` fills that photo, as `ids` and `metadata.reverseGeocode` do, not the view.
    #[test]
    fn a_single_id_fills_that_photo() {
        let dir = dataset("single-id");
        let mut s = Session::new();
        for id in 1..=3 {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        let r = s.execute("metadata.fillLocations", &json!({"id": 2, "dataset": dir})).unwrap();
        assert_eq!(r["total"], 1, "{r}");
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        let cities: Vec<String> = (1..=3).map(|i| s.catalog.photo(PhotoId(i)).unwrap().meta.city.clone()).collect();
        assert_eq!(cities, ["", "Paris", ""]);
    }

    /// A photo with City, State and Country but no country code is still filled (its code), not skipped as complete.
    #[test]
    fn fill_location_adds_the_country_code_to_a_photo_that_has_the_text() {
        let dir = dataset("code-missing");
        let mut s = Session::new();
        view_photo(&mut s, 1, "/photos/1.jpg", Some((48.86, 2.34)));
        let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
        (meta.city, meta.state, meta.country) = ("Paris".into(), "Île-de-France".into(), "France".into());
        s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
        let r = s.execute("metadata.fillLocations", &json!({"id": 1, "dataset": dir})).unwrap();
        assert_eq!(r["total"], 1, "the missing code makes it a candidate: {r}");
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().meta.country_code, "FR");
    }

    /// An ISO code is filled beside the Country it belongs to, never beside another one the photo keeps.
    #[test]
    fn fill_location_adds_no_country_code_that_contradicts_the_country() {
        let dir = dataset("code-contradicts");
        let mut s = Session::new();
        for (id, country) in [(1, "Spain"), (2, "france"), (3, "")] {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
            let mut meta = s.catalog.photo(PhotoId(id)).unwrap().meta.clone();
            meta.country = country.into();
            s.commit("test", Op::SetMeta { id: PhotoId(id), meta: Box::new(meta) }).unwrap();
        }
        // (metadata.reverseGeocode wants a selection, also with `ids`)
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("library.select", &json!({"ids": [1]})).unwrap();
        let codes = |s: &Session| [1, 2, 3].map(|id| s.catalog.photo(PhotoId(id)).unwrap().meta.country_code.clone());
        s.execute("metadata.reverseGeocode", &json!({"ids": [1, 2, 3], "dataset": dir})).unwrap();
        assert_eq!(codes(&s), ["", "FR", "FR"]);
        s.undo_step().unwrap();
        s.execute("metadata.fillLocations", &json!({"ids": [1, 2, 3], "dataset": dir})).unwrap();
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert_eq!(codes(&s), ["", "FR", "FR"], "Fill view follows the same rule");
        s.execute("metadata.reverseGeocode", &json!({"ids": [1], "dataset": dir, "overwrite": true})).unwrap();
        let m = &s.catalog.photo(PhotoId(1)).unwrap().meta;
        assert_eq!((m.country.as_str(), m.country_code.as_str()), ("France", "FR"), "both are replaced on request");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The other way round: a code the photo keeps is never left beside another country's name.
    #[test]
    fn fill_location_adds_no_country_that_contradicts_the_code() {
        let dir = dataset("country-contradicts");
        let mut s = Session::new();
        for (id, code) in [(1, "DE"), (2, "FR"), (3, "")] {
            view_photo(&mut s, id, &format!("/photos/{id}.jpg"), Some((48.86, 2.34)));
            s.commit("test", Op::SetCountryCode { id: PhotoId(id), code: code.into() }).unwrap();
        }
        s.source = crate::LibrarySource::Folder;
        s.browse = Some(crate::Browse { path: "/photos".into(), subfolders: true });
        s.execute("library.select", &json!({"ids": [1]})).unwrap();
        let places = |s: &Session| {
            [1, 2, 3].map(|id| {
                let m = &s.catalog.photo(PhotoId(id)).unwrap().meta;
                format!("{}/{}/{}", m.city, m.country, m.country_code)
            })
        };
        let filled = ["Paris//DE", "Paris/France/FR", "Paris/France/FR"];
        s.execute("metadata.reverseGeocode", &json!({"ids": [1, 2, 3], "dataset": dir})).unwrap();
        assert_eq!(places(&s), filled);
        s.undo_step().unwrap();
        s.execute("metadata.fillLocations", &json!({"ids": [1, 2, 3], "dataset": dir})).unwrap();
        s.execute("metadata.applyLocations", &json!({})).unwrap();
        assert_eq!(places(&s), filled, "Fill view follows the same rule");
        s.execute("metadata.reverseGeocode", &json!({"ids": [1], "dataset": dir, "overwrite": true})).unwrap();
        assert_eq!(places(&s)[0], "Paris/France/FR", "both are replaced on request");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The yes to a replacement replaces the whole address: a City the place found doesn't have is not left beside its
    /// position, and it is asked about first. A town leaves a Location inside it.
    #[test]
    fn a_place_field_that_is_not_text_or_a_code_that_is_not_two_letters_is_not_written() {
        let mut meta = lightcraft_catalog::Meta::default();
        let place = lightcraft_geocode::Place { city: "Lyon".into(), iso: "FRA".into(), ..Default::default() };
        super::fill(&mut meta, &place, true);
        assert_eq!((meta.city.as_str(), meta.country_code.as_str()), ("Lyon", ""));
        let mut s = Session::with_demo();
        let place = json!({"city": 5, "country": "France"});
        let err = s.execute("map.applyPlace", &json!({"ids": [1], "place": place, "overwrite": true})).unwrap_err();
        assert!(err.to_string().contains("`city` is text"), "{err}");
    }

    #[test]
    fn apply_place_leaves_no_part_of_another_address() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let meta = |s: &Session| s.catalog.photo(id).unwrap().meta.clone();
        set_gps(&mut s, id, None, "Lyon");
        let sight = json!({"location": "Cabane", "city": "", "country": "France", "iso": "FR", "lat": 46.0, "lon": 7.0, "area": false});
        assert!(s.execute("map.applyPlace", &json!({"ids": [id.0], "place": sight})).is_err(), "the old City would go: asked first");
        s.execute("map.applyPlace", &json!({"ids": [id.0], "place": sight, "overwrite": true})).unwrap();
        assert_eq!((meta(&s).location.as_str(), meta(&s).city.as_str(), meta(&s).country_code.as_str()), ("Cabane", "", "FR"));
        // a town: the photo's Location stands when nothing else says it was elsewhere, and goes with another City
        let town = json!({"city": "Paris", "country": "France", "iso": "FR", "lat": 48.85, "lon": 2.35, "area": true});
        for (city, left) in [("", "Chez nous"), ("Lyon", "")] {
            set_gps(&mut s, id, None, city);
            s.execute("photo.setMeta", &json!({"ids": [id.0], "location": "Chez nous", "countryCode": ""})).unwrap();
            let dry = s.execute("map.applyPlace", &json!({"ids": [id.0], "place": town, "dryRun": true})).unwrap();
            assert_eq!(dry["replaces"] == 0, city.is_empty(), "{dry}");
            s.execute("map.applyPlace", &json!({"ids": [id.0], "place": town, "overwrite": true})).unwrap();
            assert_eq!((meta(&s).location.as_str(), meta(&s).city.as_str()), (left, "Paris"));
        }
    }

    /// An apply that names its dry run is refused once a photo, or the place, is not what was previewed.
    #[test]
    fn apply_place_can_be_bound_to_its_preview() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        set_gps(&mut s, id, None, "");
        let place = json!({"city": "Paris", "country": "France", "lat": 48.86, "lon": 2.34});
        let preview =
            |s: &mut Session| s.execute("map.applyPlace", &json!({"ids": [id.0], "place": place, "dryRun": true})).unwrap()["preview"].clone();
        let old = preview(&mut s);
        s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Edited since"})).unwrap();
        assert!(s.execute("map.applyPlace", &json!({"ids": [id.0], "place": place, "preview": old})).is_err());
        assert!(s.catalog.photo(id).unwrap().meta.city.is_empty(), "nothing written");
        let now = preview(&mut s);
        let other = json!({"city": "Lyon", "lat": 45.76, "lon": 4.84});
        assert!(s.execute("map.applyPlace", &json!({"ids": [id.0], "place": other, "preview": now})).is_err(), "another place");
        s.execute("map.applyPlace", &json!({"ids": [id.0], "place": place, "preview": now})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.city, "Paris");
    }

    /// A place with a country code that is not text, or a photo that is gone, refuses the whole apply: nothing is written.
    #[test]
    fn apply_place_refuses_a_code_that_is_not_text_and_a_named_photo_that_is_gone() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        set_gps(&mut s, id, None, "");
        let before = s.catalog.photo(id).unwrap().meta.clone();
        for bad_code in [json!(12), json!(null)] {
            let place = json!({"city": "Paris", "lat": 48.86, "lon": 2.34, "countryCode": bad_code});
            assert!(s.execute("map.applyPlace", &json!({"ids": [id.0], "place": place, "overwrite": true})).is_err());
        }
        let place = json!({"city": "Paris", "lat": 48.86, "lon": 2.34, "countryCode": "fr"});
        assert!(s.execute("map.applyPlace", &json!({"ids": [id.0, 9_999_999], "place": place, "overwrite": true})).is_err());
        assert_eq!(s.catalog.photo(id).unwrap().meta, before, "a refusal writes nothing");
    }

    /// Control characters are dropped before the text is trimmed, and a photo named twice is written once.
    #[test]
    fn apply_place_trims_after_dropping_control_characters_and_counts_a_repeated_photo_once() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        set_gps(&mut s, id, None, "");
        let blank = json!({"city": "\u{0} \u{0}", "lat": 48.86, "lon": 2.34, "countryCode": ""});
        let r = s.execute("map.applyPlace", &json!({"ids": [id.0], "place": blank, "overwrite": true})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.city.trim(), s.catalog.photo(id).unwrap().meta.city, "{r}");
        let place = json!({"city": "\u{0} Paris \u{0}", "lat": 48.86, "lon": 2.34});
        let r = s.execute("map.applyPlace", &json!({"ids": [id.0, id.0], "place": place, "overwrite": true})).unwrap();
        assert_eq!(r["changed"], 1, "{r}");
        assert_eq!(s.catalog.photo(id).unwrap().meta.city, "Paris");
        // leading spaces do not use up the length cap
        let padded = json!({"city": format!("{}Lyon", " ".repeat(MAX_FIELD)), "lat": 45.76, "lon": 4.84});
        s.execute("map.applyPlace", &json!({"ids": [id.0], "place": padded, "overwrite": true})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.city, "Lyon");
    }

    /// All Metadata shows what the catalog saved (GPS and copyright status too) when the original can't be read.
    #[test]
    fn all_metadata_shows_the_catalog_when_the_file_is_gone() {
        let mut s = Session::new();
        view_photo(&mut s, 1, "/nowhere/gone.jpg", Some((48.86, 2.34)));
        let mut meta = s.catalog.photo(PhotoId(1)).unwrap().meta.clone();
        meta.city = "Paris".into();
        meta.copyright_status = lightcraft_catalog::CopyrightStatus::Copyrighted;
        s.commit("test", Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
        let r = s.execute("photo.allMetadata", &json!({"id": 1})).unwrap();
        let rows = r["catalog"].as_array().unwrap();
        let has = |name: &str, value: &str| rows.iter().any(|r| r["name"] == name && r["value"] == value);
        assert!(has("City", "Paris") && has("GPS", "48.860000, 2.340000") && has("Copyright Status", "Copyrighted"), "{r}");
        assert!(r["note"].as_str().unwrap().contains("can't be read"), "{r}");
    }

    #[test]
    fn manual_fill_persists_and_all_metadata_shows_saved_catalog_values() {
        let dir = dataset("saved-values");
        let library = dir.join("library");
        let mut s = Session::new();
        s.open_library(&library, false).unwrap();
        crate::demo::load(&mut s);
        let id = s.visible_cloned()[0];
        set_gps(&mut s, id, Some((48.86, 2.34)), "");
        s.execute("metadata.reverseGeocode", &json!({"ids":[id.0],"dataset":dir})).unwrap();
        s.close_library().unwrap();
        drop(s);
        let mut s = Session::new();
        s.open_library(&library, false).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.city, "Paris");
        let rows = s.execute("photo.allMetadata", &json!({"id":id.0})).unwrap();
        assert!(rows["catalog"].as_array().unwrap().iter().any(|r| r["name"] == "City" && r["value"] == "Paris"));
    }

    #[test]
    fn fills_empty_fields_keeps_typed_ones_and_undoes() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        let dir = dataset("fill");
        set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
        set_gps(&mut s, ids[1], Some((51.5, -0.1)), "Westminster");
        set_gps(&mut s, ids[2], Some((f64::NAN, 0.0)), "");
        set_gps(&mut s, ids[3], Some((0.0, 0.0)), "");
        let r = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0, ids[2].0, ids[3].0], "dataset": dir})).unwrap();
        assert_eq!((r["looked"].as_u64(), r["found"].as_u64(), r["changed"].as_u64()), (Some(3), Some(2), Some(2)), "{r}");
        let m0 = s.catalog.photo(ids[0]).unwrap().meta.clone();
        assert_eq!((m0.city.as_str(), m0.state.as_str(), m0.country.as_str()), ("Paris", "Île-de-France", "France"));
        let m1 = s.catalog.photo(ids[1]).unwrap().meta.clone();
        assert_eq!((m1.city.as_str(), m1.state.as_str(), m1.country.as_str()), ("Westminster", "England", "United Kingdom"));
        assert!(s.activity.list().is_empty(), "the activity row ends with the command");
        // one undo step
        s.undo_step().unwrap();
        assert!(s.catalog.photo(ids[0]).unwrap().meta.city.is_empty());
        assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "Westminster");
        // overwrite replaces typed text
        s.execute("metadata.reverseGeocode", &json!({"ids": [ids[1].0], "dataset": dir, "overwrite": true})).unwrap();
        assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "London");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #2242: the place names hold only towns of 15 000 people or more, so a photo in a
    /// village finds the nearest larger town. `maxDistance` leaves City empty past that distance
    /// (State and Country still fill) and says which town it was.
    #[test]
    fn max_distance_leaves_a_far_town_out_of_city() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        let dir = dataset("maxdist");
        // about 5 km north of Paris (like Portofino and Rapallo in the issue), and right in Paris
        set_gps(&mut s, ids[0], Some((48.90, 2.35)), "");
        set_gps(&mut s, ids[1], Some((48.855, 2.35)), "");
        let r = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0, ids[1].0], "dataset": dir, "maxDistance": 2000})).unwrap();
        let m0 = s.catalog.photo(ids[0]).unwrap().meta.clone();
        assert_eq!((m0.city.as_str(), m0.state.as_str(), m0.country.as_str()), ("", "Île-de-France", "France"));
        assert_eq!(s.catalog.photo(ids[1]).unwrap().meta.city, "Paris", "close enough");
        let far = r["photos"].as_array().unwrap().iter().find(|p| p["id"] == json!(ids[0].0)).unwrap();
        assert_eq!((far["place"]["city"].as_str(), far["nearestCity"].as_str()), (Some(""), Some("Paris")), "{far}");
        assert!(far["place"]["distance"].as_f64().unwrap() > 2000.0);
        // without it, the nearest town fills City as before
        s.undo_step().unwrap();
        s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir})).unwrap();
        assert_eq!(s.catalog.photo(ids[0]).unwrap().meta.city, "Paris");
        // hostile values are refused, not taken as "no limit"
        for bad in [json!(-1), json!(0), json!("far"), json!(true)] {
            let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir, "maxDistance": bad})).unwrap_err();
            assert!(e.to_string().contains("maxDistance"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explains_missing_data_and_gps() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        set_gps(&mut s, ids[0], None, "");
        let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0]})).unwrap_err();
        assert!(e.to_string().contains("GPS"), "{e}");
        set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
        let missing = std::env::temp_dir().join(format!("lightcraft-geocode-none-{}", std::process::id()));
        let e = s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": missing})).unwrap_err();
        assert!(e.to_string().contains("download"), "{e}");
        let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": missing})).unwrap();
        assert_eq!(st["downloaded"], false);
    }

    #[test]
    fn map_search_finds_places_and_reads_coordinates() {
        let mut s = Session::with_demo();
        let dir = dataset("search");
        let r = s.execute("map.search", &json!({"query": "lon", "dataset": dir})).unwrap();
        assert_eq!(r["places"][0]["name"], "London");
        assert_eq!(r["places"][0]["country"], "United Kingdom");
        // coordinates need no place names
        let missing = std::env::temp_dir().join(format!("lightcraft-geocode-search-none-{}", std::process::id()));
        let c = s.execute("map.search", &json!({"query": "48°51'N 2°17'E", "dataset": missing})).unwrap();
        assert!((c["coordinates"]["lat"].as_f64().unwrap() - 48.85).abs() < 0.01 && c["coordinates"]["lon"].as_f64().unwrap() > 2.0);
        assert!(s.execute("map.search", &json!({"query": "paris", "dataset": missing})).unwrap_err().to_string().contains("download"));
        for bad in [json!({}), json!({"query": "a\u{0}b"}), json!({"query": "x".repeat(201)}), json!({"query": "par", "limit": 0})] {
            assert!(s.execute("map.search", &bad).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_meta_takes_a_two_letter_country_code() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        s.execute("photo.setMeta", &json!({"ids": [id.0], "countryCode": "de"})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().meta.country_code, "DE");
        for bad in ["DEU", "D1", "é"] {
            assert!(s.execute("photo.setMeta", &json!({"ids": [id.0], "countryCode": bad})).is_err(), "{bad}");
        }
        assert_eq!(s.catalog.photo(id).unwrap().meta.country_code, "DE", "a refused code changes nothing");
        s.execute("photo.setMeta", &json!({"ids": [id.0], "countryCode": ""})).unwrap();
        assert!(s.catalog.photo(id).unwrap().meta.country_code.is_empty(), "blank clears it");
    }

    /// `map.applyPlace` fills empty place fields, replaces typed text only with `overwrite` (`dryRun`
    /// says it would), needs photos, and is one undo step.
    #[test]
    fn apply_place_fills_empty_fields_and_asks_before_replacing() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        set_gps(&mut s, ids[0], None, "");
        set_gps(&mut s, ids[1], None, "Lyon");
        set_gps(&mut s, ids[2], Some((45.76, 4.84)), "");
        let place = json!({"location": "Musée du Louvre", "city": "Paris", "state": "Île-de-France", "country": "France", "kind": "museum",
            "lat": 48.8611, "lon": 2.3380, "countryCode": "fr"});
        let both = json!([ids[0].0, ids[1].0]);
        let meta = |s: &Session, i: usize| s.catalog.photo(ids[i]).unwrap().meta.clone();
        let before = meta(&s, 1);
        // Lyon would be replaced: refused, nothing written
        let e = s.execute("map.applyPlace", &json!({"ids": both, "place": place})).unwrap_err();
        assert!(e.to_string().contains("overwrite"), "{e}");
        assert!(meta(&s, 0).city.is_empty() && meta(&s, 1) == before, "a refusal writes nothing");
        let dry = s.execute("map.applyPlace", &json!({"ids": both, "place": place, "dryRun": true})).unwrap();
        assert!(dry["replaces"].as_u64() > Some(0) && meta(&s, 0).city.is_empty(), "{dry}");
        assert!(dry["attribution"].as_str().is_some_and(|a| a.contains("GeoNames")), "a dry run carries the credit too: {dry}");
        // an empty photo alone is filled
        s.execute("map.applyPlace", &json!({"ids": [ids[0].0], "place": place})).unwrap();
        let m0 = meta(&s, 0);
        assert_eq!([&m0.location, &m0.city, &m0.state, &m0.country].map(String::as_str), ["Musée du Louvre", "Paris", "Île-de-France", "France"]);
        assert!(m0.gps.is_some_and(|(la, lo)| (la - 48.8611).abs() < 1e-6 && (lo - 2.3380).abs() < 1e-6), "a point's position too");
        assert_eq!(m0.country_code, "FR", "and its country code, upper case");
        // another position alone is a replacement: refused without overwrite, replaced with it
        let lyon = meta(&s, 2).gps;
        assert!(s.execute("map.applyPlace", &json!({"ids": [ids[2].0], "place": place})).is_err());
        assert_eq!(meta(&s, 2).gps, lyon, "the position is kept");
        s.execute("map.applyPlace", &json!({"ids": [ids[2].0], "place": place, "overwrite": true})).unwrap();
        assert!(meta(&s, 2).gps.is_some_and(|(la, _)| la > 48.0), "the position is replaced");
        // with overwrite, typed text is replaced; one undo brings it back
        s.execute("map.applyPlace", &json!({"ids": both, "place": place, "overwrite": true})).unwrap();
        assert_eq!(meta(&s, 1).city, "Paris");
        s.undo_step().unwrap();
        assert_eq!(meta(&s, 1), before, "undo restores the typed place");
        // no photos, or nothing to write: refused
        s.selection = crate::Selection::default();
        assert!(s.execute("map.applyPlace", &json!({"place": place})).is_err(), "no selection");
        assert!(s.execute("map.applyPlace", &json!({"ids": [], "place": place})).is_err(), "no photos named");
        assert!(s.execute("map.applyPlace", &json!({"ids": [u64::MAX], "place": place})).is_err(), "no such photo");
        // named photos need no selection; a position applied unchanged is still LightCraft's
        let gps = meta(&s, 0).gps;
        s.gps_edited.clear();
        s.execute("map.applyPlace", &json!({"ids": [ids[0].0], "place": place, "overwrite": true})).unwrap();
        assert_eq!(meta(&s, 0).gps, gps, "the same position");
        assert!(s.gps_edited.contains(&ids[0]), "owned once applied");
        for bad in [
            json!({"ids": both}),
            json!({"ids": both, "place": {"kind": "museum"}}),
            json!({"ids": both, "place": "Paris"}),
            json!({"ids": both, "place": {"city": "Paris", "lat": 95.0, "lon": 2.0}}),
            json!({"ids": both, "place": {"city": "Paris", "lat": 48.0}}),
            json!({"ids": both, "place": {"city": "Paris", "countryCode": "FRA"}}),
        ] {
            assert!(s.execute("map.applyPlace", &bad).is_err(), "{bad}");
        }
    }

    /// A whole area's centre (a city) isn't given to a photo without GPS unless the user said yes
    /// (`overwrite`); `dryRun` says it would.
    #[test]
    fn apply_place_sets_an_areas_centre_only_with_a_yes() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        set_gps(&mut s, id, None, "");
        let city = json!({"city": "Paris", "country": "France", "lat": 48.8535, "lon": 2.3484, "area": true});
        let dry = s.execute("map.applyPlace", &json!({"ids": [id.0], "place": city, "dryRun": true})).unwrap();
        assert!(dry["areaGps"].as_u64() > Some(0), "{dry}");
        let e = s.execute("map.applyPlace", &json!({"ids": [id.0], "place": city})).unwrap_err();
        assert!(e.to_string().contains("centre"), "{e}");
        assert!(s.catalog.photo(id).unwrap().meta.gps.is_none() && s.catalog.photo(id).unwrap().meta.city.is_empty(), "a refusal writes nothing");
        s.execute("map.applyPlace", &json!({"ids": [id.0], "place": city, "overwrite": true})).unwrap();
        assert!(s.catalog.photo(id).unwrap().meta.gps.is_some(), "set once the user said yes");
    }

    #[test]
    fn the_gazetteer_is_cached_until_its_file_changes() {
        let dir = dataset("cache");
        let mut names = PlaceNames::default();
        let a = names.load(&dir).unwrap();
        assert!(Arc::ptr_eq(&a, &names.load(&dir).unwrap()), "unchanged file: no re-read");
        // a different size invalidates it (a new download)
        std::fs::write(dir.join(GEONAMES_FILES[0]), "1\tRome\tRome\t\t41.9\t12.5\tP\tP\tIT\t\t07\n").unwrap();
        let b = names.load(&dir).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(b.reverse(LatLon::new(41.9, 12.5)).unwrap().city, "Rome");
        std::fs::remove_file(dir.join(GEONAMES_FILES[0])).unwrap();
        assert!(names.load(&dir).is_err(), "a deleted file is not served from the cache");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A local HTTP server; the first path segment picks the behaviour: `good` (the synthetic dump), `garbage` (a zip
    /// that isn't one), `short` (the body ends before its Content-Length), anything else 404.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve() -> String {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let zip = lightcraft_geocode::unzip::make(GEONAMES_FILES[0], CITIES.as_bytes());
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut line = String::new();
                let _ = r.read_line(&mut line);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                let (status, body, len): (&str, Vec<u8>, Option<usize>) = match (path.split('/').nth(1).unwrap_or(""), path.ends_with(".zip")) {
                    ("good", true) => ("200 OK", zip.clone(), None),
                    ("good", false) if path.contains("countryInfo") => ("200 OK", b"FR\tFRA\t250\tFR\tFrance\n".to_vec(), None),
                    ("garbage", true) => ("200 OK", b"<html>not a zip</html>".to_vec(), None),
                    ("short", true) => ("200 OK", zip[..zip.len() / 2].to_vec(), Some(zip.len())),
                    _ => ("404 Not Found", b"nope".to_vec(), None),
                };
                let n = len.unwrap_or(body.len());
                let _ = c.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n").as_bytes());
                let _ = c.write_all(&body);
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn download(s: &mut Session, base: &str, dir: &Path) -> DownloadOutcome {
        s.place_names.download_to = Some((dir.to_path_buf(), base.to_string()));
        s.execute("metadata.downloadPlaceNames", &json!({})).unwrap();
        assert!(s.place_names.downloading() || s.place_names.lock().unreported.is_some());
        let started = std::time::Instant::now();
        loop {
            if let Some(o) = s.place_names.take_outcome() {
                // the activity row ends with the thread
                while !s.activity.list().is_empty() && started.elapsed().as_secs() < 30 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(s.activity.list().is_empty());
                return o;
            }
            assert!(started.elapsed().as_secs() < 60, "the download never ended");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn download_end_to_end_and_its_failures() {
        let mut s = Session::with_demo();
        let ids = s.visible_cloned();
        let base = serve();
        let dir = std::env::temp_dir().join(format!("lightcraft-geocode-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        s.place_names.download_to = Some((dir.clone(), "http://example.com/".into()));
        assert!(s.execute("metadata.downloadPlaceNames", &json!({})).is_err(), "plain http to another machine");

        for bad in ["missing", "garbage", "short"] {
            let o = download(&mut s, &format!("{base}/{bad}/"), &dir);
            let DownloadOutcome::Failed(e) = o else { panic!("{bad}: {o:?}") };
            assert!(e.contains("try again"), "{bad}: {e}");
            let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
            assert_eq!((st["downloaded"].as_bool(), st["lastDownload"].as_str()), (Some(false), Some("failed")), "{bad}: {st}");
            assert_eq!(st["lastError"].as_str(), Some(e.as_str()));
            assert!(s.place_names.take_outcome().is_none(), "reported once");
        }

        assert_eq!(download(&mut s, &format!("{base}/good/"), &dir), DownloadOutcome::Done(2));
        let st = s.execute("metadata.placeNamesStatus", &json!({"dataset": dir})).unwrap();
        assert_eq!((st["downloaded"].as_bool(), st["lastError"].is_null(), st["lastDownload"]["places"].as_u64()), (Some(true), true, Some(2)));
        set_gps(&mut s, ids[0], Some((48.86, 2.34)), "");
        s.execute("metadata.reverseGeocode", &json!({"ids": [ids[0].0], "dataset": dir})).unwrap();
        let m = s.catalog.photo(ids[0]).unwrap().meta.clone();
        // admin1 was a 404 (optional): the state stays blank, the rest is filled
        assert_eq!((m.city.as_str(), m.state.as_str(), m.country.as_str()), ("Paris", "", "France"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #2575: a control or MCP client named the folder (`dataset`) and the server (`base`),
    /// so it could have a server's bytes written as `cities15000.txt`, `admin1CodesASCII.txt` and
    /// `countryInfo.txt` into any folder. Both are refused now, before anything starts.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_client_cannot_choose_where_the_place_names_download_to() {
        let mut s = Session::with_demo();
        let dir = std::env::temp_dir().join(format!("lightcraft-geocode-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for p in [json!({"dataset": dir}), json!({"base": "https://example.com/"}), json!({"dataset": dir, "base": "https://example.com/"})] {
            let e = s.execute("metadata.downloadPlaceNames", &p).unwrap_err().to_string();
            assert!(e.contains("not accepted"), "{p}: {e}");
        }
        assert!(!s.place_names.downloading() && s.activity.list().is_empty(), "nothing started");
        assert!(!dir.exists(), "nothing written");
    }

    /// The downloaded files replace what is there by renaming a complete temp file over it, so a
    /// link planted under one of their names is replaced, not followed to the file it points at.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_download_replaces_a_planted_link_instead_of_writing_through_it() {
        let mut s = Session::with_demo();
        let base = serve();
        let root = std::env::temp_dir().join(format!("lightcraft-geocode-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("geonames");
        std::fs::create_dir_all(&dir).unwrap();
        let victim = root.join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        let link = dir.join("countryInfo.txt");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&victim, &link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&victim, &link);
        if let Err(e) = linked {
            lightcraft_testkit::skip!(System, "can't create a symbolic link here: {e}");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        assert_eq!(download(&mut s, &format!("{base}/good/"), &dir), DownloadOutcome::Done(2));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me", "the link's target is untouched");
        assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is now the downloaded file");
        assert!(std::fs::read_to_string(&link).unwrap().contains("France"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn download_base_is_https_or_loopback_only() {
        assert!(download::base_allowed("https://download.geonames.org/export/dump/"));
        assert!(download::base_allowed("http://127.0.0.1:8080"));
        assert!(download::base_allowed("http://127.0.0.1/dump"));
        assert!(!download::base_allowed("http://127.0.0.1.example.com/"));
        assert!(!download::base_allowed("http://127.0.0.1@example.com/"));
        assert!(!download::base_allowed("http://download.geonames.org/"));
    }
}
