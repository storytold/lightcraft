//! The raw that stands in for a JPEG which Delete JPEGs, Keep Raws removes.
//!
//! A JPEG goes only while the raw paired with it, the one reviewed, is still that raw: the same
//! photo of the library, its file holding the bytes the library recorded, and of a kind this
//! version develops. [`KeptRaw`] is taken from the library when the deletion is asked for, travels
//! with it (the questions, the Trash job, an erase retry, Redo), and is checked against the
//! library and then against the file where the JPEG goes.

use std::io::Read;
use std::time::Duration;

use lightcraft_catalog::raw_jpeg::RawJpegPair;
use lightcraft_catalog::{Photo, PhotoId};

use crate::Session;

/// A reviewed pair, and what the library recorded of the raw's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptRaw {
    pub jpeg: PhotoId,
    pub raw: PhotoId,
    path: String,
    size: u64,
    bytes: Bytes,
}

/// How the file is known to be the one recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Bytes {
    /// The content hash of the whole file.
    Hash(String),
    /// Added from its headers, so without a hash: the modification time seen then. The raw data
    /// was not read at that time either, so it is decoded now.
    Stamp(Duration),
}

impl KeptRaw {
    /// What the library records of `pair`'s raw. `None` when it cannot stand in for the JPEG: it
    /// only shows its embedded preview or was not checked by this version, or the library has
    /// nothing to compare its file with.
    fn recorded(s: &Session, pair: RawJpegPair) -> Option<KeptRaw> {
        let raw = s.catalog.photo(pair.raw)?;
        let path = raw.library_file()?;
        if raw.deleted || !raw.develops_raw() || raw.preview_only_stale() || raw.file_size == 0 {
            return None;
        }
        Some(KeptRaw { jpeg: pair.jpeg, raw: pair.raw, path: path.to_string(), size: raw.file_size, bytes: recorded_bytes(raw, path)? })
    }

    /// Whether the two are still a pair and the library's raw is still the one reviewed.
    pub fn in_library(&self, s: &Session) -> bool {
        let pair = RawJpegPair { raw: self.raw, jpeg: self.jpeg };
        s.catalog.raw_jpeg_pairs_stacked_or_not(&[self.jpeg]).contains(&pair) && Self::recorded(s, pair).as_ref() == Some(self)
    }

    /// Whether the raw's file holds what the library recorded (any thread). `tick` is called as the
    /// file is read; `false` from it gives up, and the answer is then `false`.
    pub(crate) fn file_is_still(&self, tick: &mut dyn FnMut() -> bool) -> bool {
        // (the browser cannot look)
        cfg!(target_arch = "wasm32") || self.read(tick)
    }

    fn read(&self, tick: &mut dyn FnMut() -> bool) -> bool {
        // (only a regular file: reading something else could wait for ever)
        let Ok(mut file) = crate::read_file::open_regular(&self.path) else { return false };
        let Ok(meta) = file.metadata() else { return false };
        if meta.len() != self.size {
            return false;
        }
        let mut piece = vec![0u8; 1 << 20];
        let mut hasher = lightcraft_preview::Hasher128::new();
        let mut whole = Vec::new();
        match &self.bytes {
            Bytes::Hash(_) => {}
            Bytes::Stamp(stamp) => {
                let same = meta.modified().ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()) == Some(*stamp);
                if !same || usize::try_from(self.size).ok().is_none_or(|n| whole.try_reserve_exact(n).is_err()) {
                    return false;
                }
            }
        }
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
            match &self.bytes {
                Bytes::Hash(_) => {
                    hasher.update(buf);
                }
                Bytes::Stamp(_) => whole.extend_from_slice(buf),
            }
            left = left.saturating_sub(want as u64);
        }
        match &self.bytes {
            Bytes::Hash(hash) => hasher.finish().to_string() == *hash,
            Bytes::Stamp(_) => crate::guard::catch("Checking a raw", || lightcraft_raw::decode(&whole).is_ok()).unwrap_or(false),
        }
    }
}

fn recorded_bytes(raw: &Photo, path: &str) -> Option<Bytes> {
    if let Some(hash) = crate::cmd::missing::stored_hash(raw) {
        return Some(Bytes::Hash(hash.to_string()));
    }
    raw.header_probe_source.as_ref().filter(|seen| seen.path == path).map(|seen| Bytes::Stamp(seen.modified))
}

/// How long a command waits for a disk that gives nothing, and how long for all its raws; those not
/// read by then keep their JPEGs.
const STALL_WAIT: Duration = Duration::from_secs(5);
const TOTAL_WAIT: Duration = Duration::from_secs(60);

impl Session {
    /// Of the RAW+JPEG pairs with a photo in `ids`: those the library says may lose the JPEG, and
    /// how many may not. No file is read.
    pub(crate) fn kept_raw_candidates(&self, ids: &[PhotoId]) -> (Vec<KeptRaw>, usize) {
        let pairs = self.catalog.raw_jpeg_pairs_stacked_or_not(ids);
        let n = pairs.len();
        // (only what is already known: a session without background checks would look at the file here, with no time limit)
        let missing = |k: &KeptRaw| self.media.availability.known(&k.path) == Some(false);
        let can: Vec<KeptRaw> = pairs.into_iter().filter_map(|pair| KeptRaw::recorded(self, pair)).filter(|k| !missing(k)).collect();
        let kept = n - can.len();
        (can, kept)
    }

    /// Those of `candidates` whose raw's file is, now, the one recorded. Read on another thread.
    pub(crate) fn verify_kept_raws(candidates: Vec<KeptRaw>) -> Vec<KeptRaw> {
        let answers = checked_in_time(candidates.clone(), STALL_WAIT, TOTAL_WAIT, |k: &KeptRaw, tick| k.file_is_still(tick));
        candidates.into_iter().zip(answers).filter_map(|(k, ok)| ok.then_some(k)).collect()
    }
}

/// `check` of each item, on another thread, so that a disk that does not answer holds the caller up
/// for `stall` and no longer, and all of them together for `total`. An item not answered by then
/// counts as `false`, and its reading is given up.
fn checked_in_time<T: Send + 'static>(
    items: Vec<T>,
    stall: Duration,
    total: Duration,
    check: impl Fn(&T, &mut dyn FnMut() -> bool) -> bool + Send + 'static,
) -> Vec<bool> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (stall, total);
        items.iter().map(|item| check(item, &mut || true)).collect()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut answers = vec![false; items.len()];
        let (tx, rx) = std::sync::mpsc::channel::<Option<bool>>();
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
            let mut slots = answers.iter_mut();
            let mut slot = slots.next();
            while let Some(answer) = slot.take() {
                let left = total.saturating_sub(start.elapsed());
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(stall.min(left)) {
                    Ok(Some(ok)) => {
                        *answer = ok;
                        slot = slots.next();
                    }
                    Ok(None) => slot = Some(answer),
                    Err(_) => break,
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
        let answers = checked_in_time(vec![0; 8], Duration::from_secs(5), Duration::from_millis(200), check);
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
        let answers = checked_in_time(vec!["quick", "hung", "after"], Duration::from_millis(200), Duration::from_secs(5), check);
        assert_eq!(answers, [true, false, false]);
        drop(release);
    }
}
