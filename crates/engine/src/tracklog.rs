//! The GPS track log loaded into the Map view (Lightroom Classic's Map ▸ Tracklog): session state,
//! never saved in the catalog. `map.trackLog` loads a GPX file (or text), picks the active track
//! of a file that has several, sets the camera's time zone offset and clears it;
//! `photo.autoTagTracklog {loaded: true}` tags photos from the active track with that offset.
//!
//! `map.trackLog {folder}` loads the GPX files of a folder (the one the Library panel shows, when
//! the Map view opens) as one log: each file's tracks are listed, named after the file.
//!
//! A file is read whole, so it is bounded: [`MAX_GPX_BYTES`] on disk (or as text) and
//! [`MAX_TRACK_POINTS`] timed points; past either the load is refused with an error saying so, and
//! the track already loaded stays. Each track is projected and ranked for drawing once, here
//! ([`TrackShape`]), so the map only filters and clips per frame.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::map::TrackShape;
use lightcraft_meta::{DateTime, TrackPoint, Tracklog, parse_gpx};
use serde_json::{Value, json};

use crate::cmd::bad;
use crate::{Result, Session};

/// Largest GPX file loaded (bytes).
pub const MAX_GPX_BYTES: u64 = 50 * 1024 * 1024;
/// Most timed track points loaded.
pub const MAX_TRACK_POINTS: usize = 2_000_000;
/// Default `maxGap` of tagging (seconds): how far from a logged point a photo may be.
pub const DEFAULT_MAX_GAP: f64 = 600.0;
/// Most tracks in a log read from a folder (one file holds at most as many).
pub const MAX_TRACKS: usize = 10_000;
/// Most GPX files read from one folder (with its subfolders), in path order.
pub const MAX_FOLDER_FILES: usize = 100;
/// Most entries looked at in a folder with its subfolders, and the deepest subfolder level: a folder
/// at the top of a large archive on a network share is not walked without end.
const MAX_FOLDER_ENTRIES: usize = 200_000;
const MAX_FOLDER_DEPTH: usize = 16;

/// A GPX file found in a folder, with what tells a changed file apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpxFile {
    pub path: String,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// Where a log read from a folder came from.
#[derive(Clone, Debug, PartialEq)]
pub struct FolderLog {
    /// The folder, and whether its subfolders were looked in.
    pub dir: String,
    pub subfolders: bool,
    /// Every GPX file found there (those read and those skipped).
    pub found: Vec<GpxFile>,
    /// The files that were read into the log.
    pub files: Vec<String>,
    /// The files left out, and why (not GPX, no timed points, too large).
    pub skipped: Vec<(String, String)>,
}

impl FolderLog {
    /// The log already holds what `found` in `dir` would load.
    pub fn same(&self, dir: &str, subfolders: bool, found: &[GpxFile]) -> bool {
        self.dir == dir && self.subfolders == subfolders && self.found == found
    }
}

/// One `<trk>` of the loaded file.
#[derive(Clone, Debug)]
pub struct TrackSummary {
    /// Its `<name>` (empty when it has none).
    pub name: String,
    /// Timed points, and continuous logging spans with points.
    pub points: usize,
    pub segments: usize,
    /// First and last point times (seconds since the epoch, UTC); `None` for an empty track.
    pub span: Option<(f64, f64)>,
}

/// The loaded track log (see the module docs).
#[derive(Debug)]
pub struct LoadedTrack {
    /// The file it came from (`None`: loaded from text).
    pub path: Option<String>,
    /// Its file name (or "GPX").
    pub name: String,
    pub log: Arc<Tracklog>,
    pub tracks: Vec<TrackSummary>,
    /// Each track's lines, ready to draw (one per `<trk>`, in file order).
    pub shapes: Vec<Arc<TrackShape>>,
    /// The track tagging uses and the map highlights; `None`: all of them.
    pub active: Option<usize>,
    /// The points tagging uses (the active track's, or all).
    pub active_log: Arc<Tracklog>,
    /// The camera clock's offset from UTC in minutes (east positive) for photos whose capture time
    /// has no zone; `None`: read them as UTC.
    pub offset_minutes: Option<i64>,
    /// Time to parse, project and rank (ms).
    pub load_ms: f64,
    /// The folder it was read from (`map.trackLog {folder}`); `None`: one file or text.
    pub folder: Option<FolderLog>,
}

impl LoadedTrack {
    /// The active track's (or all tracks') first and last point times, UTC.
    pub fn span(&self) -> Option<(f64, f64)> {
        self.active_log.span()
    }

    fn set_active(&mut self, active: Option<usize>) {
        self.active = active;
        self.active_log = match active.and_then(|i| self.log.only_track(i)) {
            Some(one) => Arc::new(one),
            None => self.log.clone(),
        };
    }
}

/// A capture time in UTC seconds: its recorded zone wins, else `offset` minutes east of UTC
/// (none: read as UTC).
pub(crate) fn capture_utc(dt: &DateTime, offset: Option<i64>) -> f64 {
    let secs = match dt.offset_minutes {
        Some(_) => dt.unix_seconds(),
        None => dt.unix_seconds().saturating_sub(offset.unwrap_or(0).saturating_mul(60)),
    };
    secs as f64 + f64::from(dt.millis) / 1000.0
}

/// A position as tagging stores it (7 decimals, about a centimetre).
pub(crate) fn rounded(g: &lightcraft_meta::Gps) -> (f64, f64) {
    ((g.latitude * 1e7).round() / 1e7, (g.longitude * 1e7).round() / 1e7)
}

/// Where `photo.autoTagTracklog {loaded: true, replace: true}` would put each of `ids` (those
/// with a capture time within the active track's reach): the same reading of capture times, the
/// track's offset and the default 10-minute gap. Nothing is written or journaled (the map's marks).
pub fn positions(s: &Session, ids: &[lightcraft_catalog::PhotoId]) -> Vec<(u64, f64, f64)> {
    let Some(t) = s.map.track.as_ref() else { return Vec::new() };
    ids.iter()
        .filter_map(|id| {
            let dt = s.catalog.photo(*id)?.captured.as_deref().and_then(DateTime::parse_iso)?;
            let (g, _) = t.active_log.locate(capture_utc(&dt, t.offset_minutes), DEFAULT_MAX_GAP)?;
            let (lat, lon) = rounded(&g);
            Some((id.0, lat, lon))
        })
        .collect()
}

/// Seconds as an ISO date-time (no zone) at `offset` minutes from UTC.
pub fn iso(t: f64, offset: i64) -> String {
    lightcraft_catalog::dates::civil((t.floor() as i64).saturating_add(offset.saturating_mul(60)))
}

/// `+02:00` for 120 minutes.
pub fn fmt_offset(minutes: i64) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let m = minutes.unsigned_abs();
    format!("{sign}{:02}:{:02}", m / 60, m % 60)
}

/// A camera time zone offset parameter: `+HH:MM` text or a number of hours (at most ±18).
/// `Ok(None)`: empty or null (zone-less capture times are read as UTC).
pub(crate) fn parse_offset(cmd: &str, v: &Value) -> Result<Option<i64>> {
    match v {
        Value::Null => Ok(None),
        Value::String(o) if o.trim().is_empty() => Ok(None),
        Value::Number(h) => {
            let h = h.as_f64().filter(|h| h.is_finite()).ok_or_else(|| bad(cmd, "offset is a number of hours"))?;
            if h.abs() > 18.0 {
                return Err(bad(cmd, "offset is at most ±18 hours"));
            }
            Ok(Some((h * 60.0).round() as i64))
        }
        Value::String(o) => {
            let m = DateTime::parse_offset(o).ok_or_else(|| bad(cmd, format!("can't read offset `{o}` (e.g. +02:00 or -5)")))?;
            if m.unsigned_abs() > 18 * 60 {
                return Err(bad(cmd, "offset is at most ±18 hours"));
            }
            Ok(Some(i64::from(m)))
        }
        _ => Err(bad(cmd, "offset is `+HH:MM` or a number of hours")),
    }
}

/// The GPX text a command was given: `gpx` (the text) or `path` (a file), at most `max` bytes
/// ([`MAX_GPX_BYTES`] for the Map view's track log, which keeps the parsed file in memory; the older
/// `photo.autoTagTracklog` keeps its larger cap), and the path.
pub(crate) fn read_gpx(cmd: &str, p: &Value, max: u64) -> Result<Option<(String, Option<String>)>> {
    match (p.get("gpx"), p.get("path")) {
        (Some(Value::String(t)), _) => {
            if t.len() as u64 > max {
                return Err(bad(cmd, format!("the track log is larger than {} MB", max >> 20)));
            }
            Ok(Some((t.clone(), None)))
        }
        (None | Some(Value::Null), Some(Value::String(path))) => {
            // (a folder: Windows refuses to open it at all, so say what it is)
            if std::path::Path::new(path).is_dir() {
                return Err(bad(cmd, format!("{path} is not a file")));
            }
            // read through the opened regular file under the byte cap (as every user-named file, #3703)
            let bytes = crate::read_file::read_regular(path, max).map_err(|e| match e.kind() {
                // (read_regular's "more than the cap" and "not a regular file")
                std::io::ErrorKind::InvalidData => bad(cmd, format!("{path} is larger than {} MB: too big for a track log", max >> 20)),
                std::io::ErrorKind::InvalidInput => bad(cmd, format!("{path} is not a file")),
                _ => bad(cmd, format!("can't read {path}: {e}")),
            })?;
            // a stray byte that isn't UTF-8 (a Latin-1 track name) doesn't refuse the file: it reads as �,
            // as photo.autoTagTracklog always read it
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Ok(Some((text, Some(path.clone()))))
        }
        (None | Some(Value::Null), None | Some(Value::Null)) => Ok(None),
        _ => Err(bad(cmd, "`path` is a file path and `gpx` the file's text")),
    }
}

/// Parse and prepare a track log.
pub(crate) fn load(cmd: &str, text: &str, path: Option<String>, cancel: &AtomicBool) -> Result<LoadedTrack> {
    let t0 = web_time::Instant::now();
    let log = parse_checked(cmd, text, cancel)?;
    let name = path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "GPX".to_string());
    Ok(build(log, path, name, None, t0))
}

/// Parse a GPX text into a log within the caps, with at least one timed point.
fn parse_checked(cmd: &str, text: &str, cancel: &AtomicBool) -> Result<Tracklog> {
    if cancel.load(Ordering::Relaxed) {
        return Err(bad(cmd, "cancelled"));
    }
    let log = parse_gpx(text).map_err(|e| bad(cmd, e.to_string()))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(bad(cmd, "cancelled"));
    }
    if log.points.len() > MAX_TRACK_POINTS {
        return Err(bad(cmd, format!("the track log has {} timed points; at most {MAX_TRACK_POINTS} are loaded", log.points.len())));
    }
    if log.points.is_empty() {
        let why = if log.tracks == 0 {
            "the file has no tracks (<trk>)".to_string()
        } else if log.untimed > 0 {
            format!("the track log has no timed track points ({} without a time)", log.untimed)
        } else {
            "the track log has no track points".to_string()
        };
        return Err(bad(cmd, why));
    }
    Ok(log)
}

/// Project and rank each track of `log` for drawing, and sum it up.
fn build(log: Tracklog, path: Option<String>, name: String, folder: Option<FolderLog>, t0: web_time::Instant) -> LoadedTrack {
    // each track's lines: its segments, points in time order
    let mut lines: Vec<BTreeMap<u32, Vec<(f64, f64)>>> = vec![BTreeMap::new(); log.tracks];
    let mut tracks: Vec<TrackSummary> = log.names.iter().map(|n| TrackSummary { name: n.clone(), points: 0, segments: 0, span: None }).collect();
    for p in &log.points {
        let i = usize::try_from(p.track).unwrap_or(usize::MAX);
        if let Some(l) = lines.get_mut(i) {
            l.entry(p.segment).or_default().push((p.latitude, p.longitude));
        }
        if let Some(t) = tracks.get_mut(i) {
            t.points += 1;
            t.span = Some(match t.span {
                None => (p.time, p.time),
                Some((a, b)) => (a.min(p.time), b.max(p.time)),
            });
        }
    }
    for (t, l) in tracks.iter_mut().zip(&lines) {
        t.segments = l.len();
    }
    let shapes = lines.into_iter().map(|l| Arc::new(TrackShape::new(l.into_values()))).collect();
    let log = Arc::new(log);
    LoadedTrack {
        path,
        name,
        active_log: log.clone(),
        log,
        tracks,
        shapes,
        active: None,
        offset_minutes: None,
        load_ms: t0.elapsed().as_secs_f64() * 1000.0,
        folder,
    }
}

/// `map.trackLog`'s answer: what is loaded.
pub fn report(t: Option<&LoadedTrack>, generation: u64) -> Value {
    let Some(t) = t else { return json!({"loaded": false, "generation": generation}) };
    let off = t.offset_minutes.unwrap_or(0);
    let tracks: Vec<Value> = t
        .tracks
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "index": i,
                "name": s.name,
                "points": s.points,
                "segments": s.segments,
                "start": s.span.map(|(a, _)| iso(a, 0) + "Z"),
                "end": s.span.map(|(_, b)| iso(b, 0) + "Z"),
                "duration": s.span.map(|(a, b)| b - a),
            })
        })
        .collect();
    let span = t.span();
    json!({
        "loaded": true,
        "path": t.path,
        "name": t.name,
        "points": t.log.points.len(),
        "untimed": t.log.untimed,
        "tracks": tracks,
        "active": t.active,
        "activePoints": t.active_log.points.len(),
        "start": span.map(|(a, _)| iso(a, 0) + "Z"),
        "end": span.map(|(_, b)| iso(b, 0) + "Z"),
        "duration": span.map(|(a, b)| b - a),
        "offset": t.offset_minutes.map(fmt_offset),
        "startLocal": span.map(|(a, _)| iso(a, off)),
        "endLocal": span.map(|(_, b)| iso(b, off)),
        "loadMs": t.load_ms,
        "generation": generation,
        "folder": t.folder.as_ref().map(|f| f.dir.clone()),
        "files": t.folder.as_ref().map(|f| f.files.clone()),
        "skipped": t.folder.as_ref().map(|f| f.skipped.iter().map(|(p, e)| json!({"path": p, "error": e})).collect::<Vec<_>>()),
    })
}

/// `map.trackLog`: see its command spec.
/// Read and prepare the track log at `path` without the session (the Map view does it on a worker
/// thread, then [`install`]s it): the checks and caps of `map.trackLog {path}`. Once `cancel` is
/// set (another load replaced this one) it stops at the next step and returns an error.
pub fn prepare_file(path: &str, cancel: &AtomicBool) -> std::result::Result<LoadedTrack, String> {
    const C: &str = "map.trackLog";
    if cancel.load(Ordering::Relaxed) {
        return Err(format!("{C}: cancelled"));
    }
    let (text, path) = read_gpx(C, &json!({"path": path}), MAX_GPX_BYTES).map_err(|e| e.to_string())?.ok_or_else(|| format!("{C}: no file"))?;
    load(C, &text, path, cancel).map_err(|e| e.to_string())
}

/// The folder the Library panel shows, and whether its subfolders are shown with it: a folder on
/// disk (`library.browse`) or one the library's photos were imported from (always with the folders
/// inside it). `None` for any other source.
pub fn shown_folder(s: &Session) -> Option<(String, bool)> {
    match s.source {
        crate::LibrarySource::Folder => s.browse.as_ref().map(|b| (b.path.clone(), b.subfolders)),
        crate::LibrarySource::LibraryFolder => s.library_folder.clone().map(|d| (d, true)),
        _ => None,
    }
}

/// The GPX files (`.gpx`, any case) in `dir`, and in its subfolders when `subfolders`, in path order
/// (at most [`MAX_FOLDER_FILES`]). Hidden files and folders (a leading dot) and linked folders are
/// passed over; a subfolder that can't be read is too. An error only when `dir` itself can't be.
pub fn gpx_files_in(dir: &str, subfolders: bool) -> std::io::Result<Vec<GpxFile>> {
    let mut found = Vec::new();
    let mut todo = vec![(std::path::PathBuf::from(dir), 0usize)];
    let mut seen = 0usize;
    let mut first = true;
    'walk: while let Some((d, depth)) = todo.pop() {
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(e) if first => return Err(e),
            Err(_) => continue,
        };
        first = false;
        for e in entries.flatten() {
            seen += 1;
            if seen > MAX_FOLDER_ENTRIES {
                break 'walk;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                if subfolders && depth < MAX_FOLDER_DEPTH {
                    todo.push((e.path(), depth + 1));
                }
                continue;
            }
            let gpx = std::path::Path::new(&*name).extension().is_some_and(|x| x.eq_ignore_ascii_case("gpx"));
            if !gpx {
                continue;
            }
            // (a link to a file counts as the file)
            let Ok(meta) = std::fs::metadata(e.path()) else { continue };
            if meta.is_file() {
                found.push(GpxFile { path: e.path().to_string_lossy().into_owned(), len: meta.len(), modified: meta.modified().ok() });
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.truncate(MAX_FOLDER_FILES);
    Ok(found)
}

/// Read the GPX files `found` in `dir` into one log without the session (the Map view does it on a
/// worker thread, then [`install`]s it). Each file is read with the checks and caps of
/// `map.trackLog {path}`; one that fails them is skipped and listed with why, as is one that would
/// take the log past [`MAX_TRACK_POINTS`] or [`MAX_TRACKS`]. With several files each track is named
/// after its file. An error when no file could be read, or once `cancel` is set.
pub fn prepare_folder(dir: &str, subfolders: bool, found: Vec<GpxFile>, cancel: &AtomicBool) -> std::result::Result<LoadedTrack, String> {
    const C: &str = "map.trackLog";
    let t0 = web_time::Instant::now();
    let many = found.len() > 1;
    let mut log = Tracklog::default();
    let mut segments = 0u32;
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    for f in &found {
        if cancel.load(Ordering::Relaxed) {
            return Err(format!("{C}: cancelled"));
        }
        let file_name = std::path::Path::new(&f.path).file_name().map_or_else(|| f.path.clone(), |n| n.to_string_lossy().into_owned());
        let one = read_gpx(C, &json!({"path": f.path}), MAX_GPX_BYTES)
            .and_then(|r| r.ok_or_else(|| bad(C, "no file")))
            .and_then(|(text, _)| parse_checked(C, &text, cancel));
        let one = match one {
            Ok(one) if log.points.len() + one.points.len() > MAX_TRACK_POINTS => {
                skipped.push((f.path.clone(), format!("{C}: the folder's track logs have more than {MAX_TRACK_POINTS} timed points")));
                continue;
            }
            Ok(one) if log.tracks + one.tracks > MAX_TRACKS => {
                skipped.push((f.path.clone(), format!("{C}: the folder's track logs have more than {MAX_TRACKS} tracks")));
                continue;
            }
            Ok(one) => one,
            // a cancelled read is no file to skip: the whole load stops, never a part of it
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(format!("{C}: cancelled")),
            Err(e) => {
                skipped.push((f.path.clone(), e.to_string()));
                continue;
            }
        };
        // (both below MAX_TRACKS: the casts can't fail)
        let track_base = u32::try_from(log.tracks).unwrap_or(u32::MAX);
        // segments go on from the last file's, so no line or interpolation joins two files
        let last_segment = one.points.iter().map(|p| p.segment).max().unwrap_or(0);
        log.points.extend(one.points.iter().map(|p| TrackPoint {
            track: p.track.saturating_add(track_base),
            segment: p.segment.saturating_add(segments),
            ..*p
        }));
        segments = segments.saturating_add(last_segment).saturating_add(1);
        log.names.extend(one.names.iter().map(|n| match (many, n.is_empty()) {
            (false, _) => n.clone(),
            (true, true) => file_name.clone(),
            (true, false) => format!("{file_name}: {n}"),
        }));
        log.tracks += one.tracks;
        log.untimed += one.untimed;
        files.push(f.path.clone());
    }
    if files.is_empty() {
        return Err(match skipped.first() {
            Some((p, e)) if skipped.len() == 1 => format!("{p}: {e}"),
            Some((p, e)) => format!("none of the {} GPX files could be read ({p}: {e})", skipped.len()),
            None => format!("{C}: no GPX file in {dir}"),
        });
    }
    // one log in time order, as a single file's (stable: a file's own order is kept at equal times)
    log.points.sort_by(|a, b| a.time.total_cmp(&b.time));
    let (path, name) = match files.as_slice() {
        [one] => (Some(one.clone()), std::path::Path::new(one).file_name().map_or_else(|| one.clone(), |n| n.to_string_lossy().into_owned())),
        _ => (None, std::path::Path::new(dir).file_name().map_or_else(|| dir.to_string(), |n| n.to_string_lossy().into_owned())),
    };
    let folder = FolderLog { dir: dir.to_string(), subfolders, found, files, skipped };
    Ok(build(log, path, name, Some(folder), t0))
}

/// `map.trackLog {folder, subfolders?}`: the folder's GPX files as the log, unless it already holds
/// them unchanged. `Ok(None)` when nothing changed (no GPX file there, or the same files loaded).
fn folder_log(s: &Session, dir: &str, subfolders: bool) -> Result<Option<LoadedTrack>> {
    const C: &str = "map.trackLog";
    let found = gpx_files_in(dir, subfolders).map_err(|e| bad(C, format!("can't read the folder {dir}: {e}")))?;
    if found.is_empty() || s.map.track.as_ref().and_then(|t| t.folder.as_ref()).is_some_and(|f| f.same(dir, subfolders, &found)) {
        return Ok(None);
    }
    prepare_folder(dir, subfolders, found, &AtomicBool::new(false)).map(Some).map_err(|e| bad(C, e))
}

/// Make `t` the loaded track log, as `map.trackLog {path}` does (it keeps the last log's offset),
/// and report it.
pub fn install(s: &mut Session, mut t: LoadedTrack) -> Value {
    t.offset_minutes = s.map.track.as_ref().and_then(|o| o.offset_minutes);
    s.map.track = Some(t);
    s.map.track_generation += 1;
    report(s.map.track.as_ref(), s.map.track_generation)
}

pub(crate) fn track_log(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "map.trackLog";
    if !p.is_object() && !p.is_null() {
        return Err(bad(C, "params are an object"));
    }
    let clear = match p.get("clear") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| bad(C, "`clear` is true or false"))?,
    };
    let folder = match p.get("folder") {
        None | Some(Value::Null) => None,
        Some(Value::String(f)) => Some(f.clone()),
        Some(_) => return Err(bad(C, "`folder` is a folder path")),
    };
    let subfolders = match p.get("subfolders") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| bad(C, "`subfolders` is true or false"))?,
    };
    if folder.is_some() && (p.get("path").is_some_and(|v| !v.is_null()) || p.get("gpx").is_some_and(|v| !v.is_null())) {
        return Err(bad(C, "give `folder`, `path` or `gpx`, not more than one"));
    }
    // everything is checked before anything changes
    let mut unchanged = false;
    let loaded = match (&folder, read_gpx(C, p, MAX_GPX_BYTES)?) {
        (Some(dir), _) => {
            let l = folder_log(s, dir, subfolders)?;
            unchanged = l.is_none();
            l
        }
        (None, Some((text, path))) => Some(load(C, &text, path, &AtomicBool::new(false))?),
        (None, None) => None,
    };
    let offset = match p.get("offset") {
        None => None,
        Some(v) => Some(parse_offset(C, v)?),
    };
    let active = match p.get("active") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(a)) if a.eq_ignore_ascii_case("all") => Some(None),
        Some(v) => Some(Some(v.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(C, "`active` is a track's index or \"all\""))?)),
    };
    if clear && (loaded.is_some() || folder.is_some() || offset.is_some() || active.is_some()) {
        return Err(bad(C, "`clear` goes alone"));
    }
    let tracks_after = loaded.as_ref().or(s.map.track.as_ref()).map(|t| t.tracks.len());
    if let Some(Some(i)) = active {
        match tracks_after {
            None => return Err(bad(C, "no track log is loaded")),
            Some(n) if i >= n => return Err(bad(C, format!("no track {i}: the log has {n} (0…{})", n.saturating_sub(1)))),
            _ => {}
        }
    }
    if (offset.is_some() || active.is_some()) && tracks_after.is_none() {
        return Err(bad(C, "no track log is loaded (give `path`)"));
    }
    let before = s.map.track_generation;
    if clear && s.map.track.take().is_some() {
        s.map.track_generation += 1;
    }
    if let Some(mut t) = loaded {
        // a new file keeps the offset chosen for the last one (the same camera, most likely)
        t.offset_minutes = s.map.track.as_ref().and_then(|o| o.offset_minutes);
        s.map.track = Some(t);
    }
    if let Some(t) = s.map.track.as_mut() {
        if let Some(a) = active {
            t.set_active(a);
        }
        if let Some(o) = offset {
            t.offset_minutes = o;
        }
    }
    let changed = (folder.is_some() && !unchanged)
        || p.get("path").is_some_and(|v| !v.is_null())
        || p.get("gpx").is_some_and(|v| !v.is_null())
        || offset.is_some()
        || active.is_some();
    if s.map.track_generation == before && changed {
        s.map.track_generation += 1;
    }
    let mut r = report(s.map.track.as_ref(), s.map.track_generation);
    if folder.is_some() {
        // nothing loaded: no GPX file in the folder, or the same files are loaded already
        r["unchanged"] = json!(unchanged);
    }
    Ok(r)
}
