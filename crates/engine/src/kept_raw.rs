//! The raw that stands in for a JPEG which Delete JPEGs, Keep Raws removes.
//!
//! A JPEG goes only while the raw paired with it, the one reviewed, is still that raw: the same
//! photo of the library, its file holding the bytes the library recorded, and those bytes decoded
//! by this version. A JPEG that holds edits stays: its raw does not have them. [`KeptRaw`] is taken
//! from the library when the deletion is asked for, travels with it (the questions, the Trash job,
//! an erase retry, Redo), and is checked against the library and then against the file where the
//! JPEG goes.
//!
//! Reading a raw takes a while, so the app does it on a worker thread first ([`check_raws`]) and then runs the command
//! with what was read ([`Session::set_checked_raws`]): the command only looks whether each file was touched since.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use lightcraft_catalog::raw_jpeg::RawJpegPair;
use lightcraft_catalog::{Photo, PhotoId};
use serde_json::{Value, json};

use crate::Session;

/// A reviewed pair, and what the library recorded of the raw's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptRaw {
    pub jpeg: PhotoId,
    pub raw: PhotoId,
    path: String,
    size: u64,
    bytes: Bytes,
    seen: Seen,
}

/// What a reading ahead of the command ([`check_raws`]) found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seen {
    /// It was not read ahead.
    Unread,
    /// The file held what was recorded and developed: how it was then.
    Good(Stamp),
    /// The reading ended before it had an answer for this file.
    NotChecked,
}

/// What changes when a file is written to or another takes its name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Device, file, and change time (which no program can set back).
    #[cfg(unix)]
    entry: (u64, u64, i64, i64),
}

impl Stamp {
    fn of(path: &str) -> Option<Stamp> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
        Some(Stamp {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            entry: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })
    }
}

/// How the file is known to be the one recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Bytes {
    /// The content hash of the whole file.
    Hash(String),
    /// Added from its headers, so without a hash: the modification time seen then.
    Stamp(Duration),
}

impl KeptRaw {
    /// What the library records of `pair`'s raw. `None` when it cannot stand in for the JPEG: it
    /// only shows its embedded preview or was not checked by this version, the library has
    /// nothing to compare its file with, or the JPEG holds edits or versions somebody saved.
    fn recorded(s: &Session, pair: RawJpegPair) -> Option<KeptRaw> {
        let jpeg = s.catalog.photo(pair.jpeg)?;
        if jpeg.is_edited() || jpeg.versions.iter().any(|v| !v.auto) {
            return None;
        }
        let raw = s.catalog.photo(pair.raw)?;
        let path = raw.library_file()?;
        if raw.deleted || !raw.develops_raw() || raw.preview_only_stale() || raw.file_size == 0 {
            return None;
        }
        Some(KeptRaw {
            jpeg: pair.jpeg,
            raw: pair.raw,
            path: path.to_string(),
            size: raw.file_size,
            bytes: recorded_bytes(raw, path)?,
            seen: Seen::Unread,
        })
    }

    /// Those of `reviewed` that are still a pair and whose raw in the library is still the one reviewed, by JPEG. Finding
    /// pairs looks at every photo of the library, so ask about all of them in one call.
    pub fn still_in_library<'a>(s: &Session, reviewed: impl IntoIterator<Item = &'a KeptRaw>) -> HashMap<PhotoId, &'a KeptRaw> {
        let reviewed: Vec<&KeptRaw> = reviewed.into_iter().collect();
        let jpegs: Vec<PhotoId> = reviewed.iter().map(|k| k.jpeg).collect();
        let now: HashMap<PhotoId, KeptRaw> = s.pairs_of(&jpegs).into_iter().filter_map(|pair| Self::recorded(s, pair)).map(|k| (k.jpeg, k)).collect();
        reviewed.into_iter().filter(|k| now.get(&k.jpeg).is_some_and(|now| now.same(k))).map(|k| (k.jpeg, k)).collect()
    }

    /// Whether all of `reviewed` are ([`KeptRaw::still_in_library`]).
    pub fn all_in_library(s: &Session, reviewed: &[KeptRaw]) -> bool {
        let still = Self::still_in_library(s, reviewed);
        reviewed.iter().all(|k| still.get(&k.jpeg).is_some_and(|now| now.same(k)))
    }

    /// Without what a reading found: for what is kept for later (history, an erase report), which reads again.
    pub(crate) fn unread(&self) -> KeptRaw {
        KeptRaw { seen: Seen::Unread, ..self.clone() }
    }

    /// The same pair and the same record of the raw, whether or not either has been read.
    pub(crate) fn same(&self, other: &KeptRaw) -> bool {
        (self.jpeg, self.raw, &self.path, self.size, &self.bytes) == (other.jpeg, other.raw, &other.path, other.size, &other.bytes)
    }

    /// Whether the reading ahead ended before it came to an answer for this raw: nothing is known against it.
    pub(crate) fn not_checked(&self) -> bool {
        self.seen == Seen::NotChecked
    }

    /// Whether the raw's file holds what the library recorded, and develops (any thread). `tick` is called as the file is
    /// read; `false` from it gives up, and the answer is then `false`. A raw [`check_raws`] read is not read
    /// again: its file must not have been touched since.
    pub(crate) fn file_is_still(&self, tick: &mut dyn FnMut() -> bool) -> bool {
        // (the browser cannot look)
        cfg!(target_arch = "wasm32")
            || match &self.seen {
                Seen::Good(seen) => Stamp::of(&self.path).as_ref() == Some(seen),
                Seen::Unread => self.read(tick),
                Seen::NotChecked => false,
            }
    }

    /// This raw with how its file was when it was read, held what was recorded and developed.
    fn read_now(&self, tick: &mut dyn FnMut() -> bool) -> Option<KeptRaw> {
        let before = Stamp::of(&self.path)?;
        (self.read(tick) && Stamp::of(&self.path).as_ref() == Some(&before)).then(|| KeptRaw { seen: Seen::Good(before), ..self.clone() })
    }

    /// Whether the file holds what was recorded, and those very bytes develop. A record says nothing of the second: files
    /// are added from their headers, and a hash only says that the bytes are the same.
    fn read(&self, tick: &mut dyn FnMut() -> bool) -> bool {
        // (only a regular file: reading something else could wait for ever)
        let Ok(mut file) = crate::read_file::open_regular(&self.path) else { return false };
        let Ok(meta) = file.metadata() else { return false };
        if meta.len() != self.size || self.size > crate::read_file::MAX_MEDIA_BYTES {
            return false;
        }
        if let Bytes::Stamp(stamp) = &self.bytes
            && meta.modified().ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()) != Some(*stamp)
        {
            return false;
        }
        let mut whole = Vec::new();
        if usize::try_from(self.size).ok().is_none_or(|n| whole.try_reserve_exact(n).is_err()) {
            return false;
        }
        let mut hasher = lightcraft_preview::Hasher128::new();
        let mut piece = vec![0u8; PIECE];
        let mut left = self.size;
        while left > 0 {
            if !tick() {
                return false;
            }
            let want = usize::try_from(left).unwrap_or(usize::MAX).min(piece.len());
            let Some(buf) = piece.get_mut(..want) else { return false };
            if file.read_exact(buf).is_err() {
                return false;
            }
            hasher.update(buf);
            whole.extend_from_slice(buf);
            left = left.saturating_sub(want as u64);
        }
        if let Bytes::Hash(hash) = &self.bytes
            && hasher.finish().to_string() != *hash
        {
            return false;
        }
        tick() && develops(whole)
    }
}

/// Whether a raw's `bytes` develop from the sensor data, as the app shows and exports them: not from an embedded preview.
fn develops(bytes: Vec<u8>) -> bool {
    const EDGE: usize = 256;
    crate::guard::catch("Checking a raw", || crate::files::load_vec(bytes, EDGE, crate::media::RawDecode::default()).is_ok_and(|(_, src)| src.raw))
        .unwrap_or(false)
}

fn recorded_bytes(raw: &Photo, path: &str) -> Option<Bytes> {
    if let Some(hash) = crate::cmd::missing::stored_hash(raw) {
        return Some(Bytes::Hash(hash.to_string()));
    }
    raw.header_probe_source.as_ref().filter(|seen| seen.path == path).map(|seen| Bytes::Stamp(seen.modified))
}

#[cfg(test)]
thread_local! {
    /// How often this thread looked through a library for pairs ([`Session::pairs_of`]).
    pub(crate) static PAIR_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How much of a raw is read at a time.
const PIECE: usize = 1 << 20;

/// How long a command waits for a disk that gives nothing, and how long for all its raws; those not
/// read by then keep their JPEGs, and are counted apart from those that cannot stand in.
const STALL_WAIT: Duration = Duration::from_secs(5);
const TOTAL_WAIT: Duration = Duration::from_secs(60);

#[cfg(test)]
thread_local! {
    /// Another [`TOTAL_WAIT`] for the commands this thread runs.
    pub(crate) static TEST_TOTAL_WAIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

fn total_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = TEST_TOTAL_WAIT.get() {
        return wait;
    }
    TOTAL_WAIT
}

impl Session {
    /// The RAW+JPEG pairs with a photo in `ids`, stacked or not: one pass over the library.
    fn pairs_of(&self, ids: &[PhotoId]) -> Vec<RawJpegPair> {
        #[cfg(test)]
        PAIR_SCANS.with(|n| n.set(n.get() + 1));
        self.catalog.raw_jpeg_pairs_stacked_or_not(ids)
    }

    /// Of the RAW+JPEG pairs with a photo in `ids`: those the library says may lose the JPEG, and
    /// how many may not. No file is read.
    pub(crate) fn kept_raw_candidates(&self, ids: &[PhotoId]) -> (Vec<KeptRaw>, usize) {
        let pairs = self.pairs_of(ids);
        let n = pairs.len();
        // (only what is already known: a session without background checks would look at the file here, with no time limit)
        let missing = |k: &KeptRaw| self.media.availability.known(&k.path) == Some(false);
        let can: Vec<KeptRaw> = pairs.into_iter().filter_map(|pair| KeptRaw::recorded(self, pair)).filter(|k| !missing(k)).collect();
        let kept = n - can.len();
        (can, kept)
    }

    /// Those of `candidates` whose raw's file is, now, the one recorded, and how many were not checked before the time
    /// ran out. Read on another thread, unless they were read before the command ran ([`Session::set_checked_raws`]).
    pub(crate) fn verify_kept_raws(&self, candidates: Vec<KeptRaw>) -> (Vec<KeptRaw>, usize) {
        if let Some(checked) = &self.checked_raws {
            let checked: HashMap<PhotoId, &KeptRaw> = checked.iter().map(|k| (k.jpeg, k)).collect();
            let of = |k: &KeptRaw| checked.get(&k.jpeg).filter(|c| c.same(k));
            let not_checked = candidates.iter().filter(|k| of(k).is_some_and(|c| c.not_checked())).count();
            return (candidates.into_iter().filter(|k| of(k).is_some_and(|c| c.file_is_still(&mut || true))).collect(), not_checked);
        }
        let check = |k: &KeptRaw, tick: &mut dyn FnMut() -> bool| Some(k.file_is_still(tick));
        let answers = checked_in_time(candidates.clone(), STALL_WAIT, total_wait(), &mut |_, _| true, check);
        let not_checked = answers.iter().filter(|a| a.is_none()).count();
        (candidates.into_iter().zip(answers).filter_map(|(k, ok)| (ok == Some(true)).then_some(k)).collect(), not_checked)
    }

    /// The raws the command `id` with `params` would read before letting their JPEGs go, and the params to run it with
    /// once they are read: the photos and pairs of now, not of then. `None` when it reads none.
    pub fn raws_to_read(&self, id: &str, params: &Value) -> Option<(Vec<KeptRaw>, Value)> {
        // (they are read: this is the command they were read for)
        if self.checked_raws.is_some() {
            return None;
        }
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        let (raws, params) = match id {
            "photo.deletePairJpegs" => {
                let reviewed: Option<HashSet<(PhotoId, PhotoId)>> = match params.get("reviewed").filter(|v| !v.is_null()) {
                    Some(v) => Some(serde_json::from_value(v.clone()).ok()?),
                    None => None,
                };
                let targets = self.targets(params).ok()?;
                let mut raws = self.kept_raw_candidates(&targets).0;
                if let Some(reviewed) = reviewed {
                    raws.retain(|k| reviewed.contains(&(k.jpeg, k.raw)));
                }
                let pairs: Vec<_> = raws.iter().map(|k| (k.jpeg, k.raw)).collect();
                (raws, json!({"ids": targets, "reviewed": pairs}))
            }
            "edit.redo" => (self.redo_kept_raws()?, params.clone()),
            "photo.trashFiles" | "library.emptyRecentlyDeleted" if text("noTrash") == Some("delete") => {
                let report = text("retryOf")?;
                let mut params = params.clone();
                let mut ids = None;
                if id == "photo.trashFiles" {
                    let targets = self.targets(&params).ok()?;
                    params.as_object_mut()?.insert("ids".into(), json!(targets));
                    ids = Some(targets.into_iter().collect::<HashSet<_>>());
                }
                let reports = crate::trash_job::TrashRetryReports::for_library(self)?;
                let asked = reports.kept_raws(report).filter(|k| ids.as_ref().is_none_or(|ids| ids.contains(&k.jpeg)));
                (KeptRaw::still_in_library(self, asked).into_values().cloned().collect(), params)
            }
            _ => return None,
        };
        (!raws.is_empty()).then_some((raws, params))
    }

    /// The raws the next Redo needs, when it is a Delete JPEGs, Keep Raws step whose raws the library still has.
    pub fn redo_kept_raws(&self) -> Option<Vec<KeptRaw>> {
        let step = self.redo.last().filter(|e| e.label == crate::KEEP_RAWS_LABEL)?;
        KeptRaw::all_in_library(self, &step.kept_raws).then(|| step.kept_raws.clone())
    }

    /// What [`check_raws`] read, for the command about to run, and `None` again after it: meanwhile commands read no raw
    /// of their own, and a JPEG goes only if its raw is among these and its file was not touched since.
    pub fn set_checked_raws(&mut self, checked: Option<Vec<KeptRaw>>) {
        self.checked_raws = checked;
    }
}

/// Read each of `raws` (any thread): those whose file holds what the library recorded and develops. `progress` gets the
/// bytes read, the bytes there are, and the file in hand. A raw that gives nothing for a minute ends the reading, as does
/// `cancel`: it and the rest are returned as not checked, and their JPEGs stay.
pub fn check_raws(raws: Vec<KeptRaw>, cancel: &AtomicBool, progress: &dyn Fn(u64, u64, &str)) -> Vec<KeptRaw> {
    let files: Vec<(u64, String)> = raws.iter().map(|k| (k.size, k.path.rsplit(['/', '\\']).next().unwrap_or_default().to_string())).collect();
    let total = files.iter().fold(0u64, |all, (size, _)| all.saturating_add(*size));
    let mut watch = |at: usize, pieces: u64| {
        let read = files.iter().take(at).fold(0u64, |all, (size, _)| all.saturating_add(*size));
        if let Some((size, name)) = files.get(at) {
            progress(read.saturating_add(pieces.saturating_mul(PIECE as u64).min(*size)), total, name);
        }
        !cancel.load(Ordering::Relaxed)
    };
    let read = |k: &KeptRaw, tick: &mut dyn FnMut() -> bool| Some(k.read_now(tick));
    let answers = checked_in_time(raws.clone(), TOTAL_WAIT, Duration::MAX, &mut watch, read);
    raws.into_iter().zip(answers).filter_map(|(k, read)| read.unwrap_or(Some(KeptRaw { seen: Seen::NotChecked, ..k }))).collect()
}

/// `check` of each item, on another thread, so that a disk that does not answer holds the caller up
/// for `stall` and no longer, and all of them together for `total`. An item not answered by then
/// gets the default answer, and its reading is given up. `watch` is told how many are done
/// and how far into the next one `check` is, a few times a second; `false` from it gives up too.
fn checked_in_time<T: Send + 'static, R: Default + Clone + Send + 'static>(
    items: Vec<T>,
    stall: Duration,
    total: Duration,
    watch: &mut dyn FnMut(usize, u64) -> bool,
    check: impl Fn(&T, &mut dyn FnMut() -> bool) -> R + Send + 'static,
) -> Vec<R> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (stall, total, watch);
        items.iter().map(|item| check(item, &mut || true)).collect()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut answers = vec![R::default(); items.len()];
        let (tx, rx) = std::sync::mpsc::channel::<Option<R>>();
        let job = move || {
            for item in &items {
                // (no one is waiting once the send fails)
                let answer = check(item, &mut || tx.send(None).is_ok());
                if tx.send(Some(answer)).is_err() {
                    break;
                }
            }
        };
        if !answers.is_empty() && std::thread::Builder::new().name("lc-raw-check".into()).spawn(job).is_ok() {
            let start = web_time::Instant::now();
            let (mut heard, mut at, mut pieces) = (start, 0, 0u64);
            while at < answers.len() && watch(at, pieces) {
                let left = total.saturating_sub(start.elapsed()).min(stall.saturating_sub(heard.elapsed()));
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(left.min(Duration::from_millis(100))) {
                    Ok(answer) => {
                        heard = web_time::Instant::now();
                        match (answer, answers.get_mut(at)) {
                            (Some(answer), Some(slot)) => (*slot, at, pieces) = (answer, at + 1, 0),
                            _ => pieces += 1,
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        answers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Items that each make progress do not add up to more than the total wait.
    #[test]
    fn slow_checks_share_one_wait() {
        let check = |_: &u8, tick: &mut dyn FnMut() -> bool| {
            std::thread::sleep(Duration::from_millis(60));
            tick()
        };
        let answers = checked_in_time(vec![0; 8], Duration::from_secs(5), Duration::from_millis(200), &mut |_, _| true, check);
        assert_eq!(answers.last(), Some(&false), "{answers:?}");
    }

    /// A disk that does not answer counts as a raw that is not there, and does not hold the caller.
    #[test]
    fn a_check_that_does_not_come_back_counts_as_not_there() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let check = move |p: &&str, _: &mut dyn FnMut() -> bool| {
            if *p == "hung" {
                let _ = held.lock().map(|held| held.recv());
            }
            true
        };
        let answers = checked_in_time(vec!["quick", "hung", "after"], Duration::from_millis(200), Duration::from_secs(5), &mut |_, _| true, check);
        assert_eq!(answers, [true, false, false]);
        drop(release);
    }
}
