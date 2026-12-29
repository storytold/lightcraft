//! How the import review reads the files it lists (issue #3786). A raw's headers say all the review shows; the rest
//! of the file, nearly all of its bytes, only tells whether another file has the same content. So the review reads
//! the headers, and a whole file only where its content can match another's: files of different sizes never do.
//! (Reading in full by size was nledford's idea, in #3945.)

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use super::files::probe_all;
use super::scan::ScanProgress;
use super::{Photo, ProbeInfo};
use crate::media::FileProbe;

/// The review's two ways to read a file, and what decides between them.
pub(super) struct HeaderReads {
    header: FileProbe,
    whole: FileProbe,
    in_full: Arc<InFull>,
}

/// What makes the review read a file in full.
struct InFull {
    /// Deleted photos' files: only their content tells whether the photo can be restored from them.
    paths: HashSet<String>,
    /// The file sizes of the photos a file can be a copy of.
    sizes: HashSet<u64>,
    /// The capture times ([`second`]) of the ones that can be a copy of a file whose size isn't recorded: a photo
    /// from before sizes were kept, and a DNG converted from a raw (its record has the DNG's size).
    times: HashSet<String>,
}

impl InFull {
    /// `known`: the photos the scan compares contents with. One without a content hash can't be told by reading more.
    fn new<'a>(paths: HashSet<String>, known: impl Iterator<Item = &'a Arc<Photo>>) -> Self {
        let (mut sizes, mut times) = (HashSet::new(), HashSet::new());
        for p in known.filter(|p| p.content_hash.is_some()) {
            if p.file_size > 0 {
                sizes.insert(p.file_size);
            }
            if p.file_size == 0 || p.imported_raw_hash().is_some() {
                times.insert(second(p.captured.as_deref().unwrap_or_default()).to_owned());
            }
        }
        InFull { paths, sizes, times }
    }

    /// Whether the headers of the file at `path` (`info`) leave open what the review says about it.
    fn needs(&self, path: &str, info: &ProbeInfo) -> bool {
        // (a photo of a file without a capture time has another date: the sidecar's, or the file's own)
        let same_time = || info.captured.as_deref().map_or(!self.times.is_empty(), |t| self.times.contains(second(t)));
        info.sparse_header && (self.paths.contains(path) || self.sizes.contains(&info.file_size) || same_time())
    }
}

/// A capture time to the second: an older record can lack the fraction or the time zone its file states.
fn second(captured: &str) -> &str {
    captured.get(..19).unwrap_or(captured)
}

impl HeaderReads {
    /// `paths`: the files to read in full whatever they are; `known`: the photos the scan compares contents with.
    pub(super) fn new<'a>(header: FileProbe, whole: FileProbe, paths: HashSet<String>, known: impl Iterator<Item = &'a Arc<Photo>>) -> Self {
        HeaderReads { header, whole, in_full: Arc::new(InFull::new(paths, known)) }
    }

    /// Whether `info`, kept from an earlier scan, still says enough about the file at `path`.
    pub(super) fn is_enough(&self, path: &str, info: &ProbeInfo) -> bool {
        !self.in_full.needs(path, info)
    }

    /// The probe of a new file: its headers, then all of it where they are not enough or can't be read.
    pub(super) fn probe(&self) -> FileProbe {
        let (header, whole, in_full) = (self.header.clone(), self.whole.clone(), self.in_full.clone());
        Arc::new(move |path: &str| {
            if in_full.paths.contains(path) {
                return whole(path);
            }
            match header(path) {
                Ok(info) if !in_full.needs(path, &info) => Ok(info),
                _ => whole(path),
            }
        })
    }

    /// Read in full the files of `probed` (of `files`, in their order) that another of them may be a copy of: the same
    /// file states the same size and capture time. They count as not done meanwhile, and ✕ leaves the ones not reached
    /// "not probed", like any file.
    pub(super) fn tell_twins_apart(&self, files: &[String], probed: &mut [Result<ProbeInfo, String>], progress: &ScanProgress) {
        let twins = twins(probed);
        let paths: Vec<String> = twins.iter().filter_map(|i| files.get(*i).cloned()).collect();
        progress.done.fetch_sub(paths.len(), Relaxed);
        let read = probe_all(Some(&self.whole), &paths, &progress.done, &progress.cancel);
        for (i, info) in twins.into_iter().zip(read) {
            if let Some(slot) = probed.get_mut(i) {
                *slot = info;
            }
        }
    }
}

/// The places in `probed` of the files known by their headers alone that have the size and capture time of another.
fn twins(probed: &[Result<ProbeInfo, String>]) -> Vec<usize> {
    let mut alike: HashMap<(u64, Option<&str>), usize> = HashMap::new();
    for info in probed.iter().flatten() {
        *alike.entry((info.file_size, info.captured.as_deref())).or_default() += 1;
    }
    let has_twin = |info: &ProbeInfo| alike.get(&(info.file_size, info.captured.as_deref())).is_some_and(|n| *n > 1);
    let by_headers = probed.iter().enumerate().filter(|(_, r)| r.as_ref().is_ok_and(|info| info.sparse_header && has_twin(info)));
    by_headers.map(|(i, _)| i).collect()
}
