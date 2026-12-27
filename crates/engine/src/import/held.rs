//! Whether a library photo's file still holds the content the library stored for it (#5593).
//!
//! Import takes a file for a duplicate of a library photo by the content hash the library stored when it last read the
//! photo's file. An editor that saves over that file leaves the stored hash stale: a file with the old bytes is then no
//! copy of anything in the library. So a match by content counts only while the photo's file still holds that content
//! ([`holder`]): the one rule the import's preparation, its commit and its preview (`library.importPreview`) follow, for
//! photos in the library and for those in Recently Deleted an import leaves there (`onDeleted: skip`).
//!
//! A file is read only when nothing says it is unchanged. A file whose modification time is earlier than the moment the
//! library took the photo's content ([`Photo::imported`]: an import reads the file then) has not changed since, so it
//! holds what the library stored, and one stat tells: an import of a card imported before reads none of the library's
//! files, also after a restart. Only a file changed later is read, once per session: the session remembers what each
//! file held when it was read (or added by an import), with its stamp (size, times, identity: [`RestoreStamp`]).
//! A file that can't be looked at is no proof either way and the match counts, as it always did, so nothing is added
//! twice: a file that is gone (renamed, moved, deleted, its volume offline: Find Missing relinks it), unreadable,
//! something other than a file, online only in a cloud folder, or not read because the reading was stopped or may not
//! happen where the question is asked (the window's thread). Only a file that was read and holds other bytes stops a
//! match. (A photo in Recently Deleted that Restore brings back is not looked at here: Restore follows its content to
//! the file that holds it now.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};

use super::job::{RestoreStamp, restore_stamp};

/// What a library file held when it was last read (or added): the content hash of its bytes, and its stamp then.
#[derive(Clone, Debug)]
struct Seen {
    content: String,
    stamp: RestoreStamp,
}

/// Most files [`ContentMemo`] remembers; past it, it starts again (a file forgotten is read once more when asked).
const MAX_REMEMBERED: usize = 1 << 18;

/// The session's memory of what library files held, by path ([`Session::content_memo`](crate::Session)), shared with the
/// threads that prepare an import or its preview.
#[derive(Clone, Debug, Default)]
pub struct ContentMemo(Arc<Mutex<Memo>>);

#[derive(Debug, Default)]
struct Memo {
    seen: HashMap<String, Seen>,
    /// Files read to answer [`ContentMemo::holds`] (for tests and logs).
    reads: usize,
    /// Files whose stamp [`ContentMemo::holds`] looked at (for tests and logs).
    stats: usize,
}

/// What [`ContentMemo::holds`] found of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holds {
    /// It holds the content.
    Yes,
    /// It was read and holds other bytes.
    No,
    /// Not known: it can't be looked at (gone, unreadable, not a file, online only, changed while it was read), or it
    /// would have to be read and [`Reading`] doesn't allow it here.
    Unknown,
}

/// Unix seconds a file's modification time must be earlier than [`Photo::imported`] (whole seconds) to count as
/// unchanged since: two-second file times (FAT, exFAT) are rounded up.
const MARGIN_SECS: u64 = 2;

/// Whether [`ContentMemo::holds`] may read a file, where it is asked.
pub(crate) struct Reading<'a> {
    /// Stop reading once it is set (✕): a file not read counts as unknown.
    cancel: Option<&'a AtomicBool>,
    /// A file to read is counted here before it is read, and in `done` once it was, so the progress shows the reads.
    steps: Option<(&'a AtomicUsize, &'a AtomicUsize)>,
}

impl<'a> Reading<'a> {
    /// No file is read (on the window's thread): what the stamps and the memory tell is all.
    pub(crate) const NONE: Reading<'static> = Reading { cancel: None, steps: None };

    /// Read on a worker, until `cancel` is set, counting the reads in `total` and `done`.
    pub(crate) fn on_worker(cancel: &'a AtomicBool, total: &'a AtomicUsize, done: &'a AtomicUsize) -> Self {
        Reading { cancel: Some(cancel), steps: Some((total, done)) }
    }

    fn may_read(&self) -> bool {
        self.cancel.is_some_and(|c| !c.load(Ordering::Relaxed))
    }
}

impl ContentMemo {
    /// Remember that the file at `path` holds `content` (its bytes' hash, as an import that just added it read it).
    pub(crate) fn note(&self, path: &str, content: &str) {
        if cfg!(target_arch = "wasm32") {
            return;
        }
        if let Some(stamp) = restore_stamp(path) {
            self.remember(path, Seen { content: content.to_owned(), stamp });
        }
    }

    /// How many files [`ContentMemo::holds`] has read.
    pub fn reads(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).reads
    }

    /// How many files' stamps [`ContentMemo::holds`] has looked at.
    pub fn stats(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).stats
    }

    fn remember(&self, path: &str, seen: Seen) {
        let mut memo = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if memo.seen.len() >= MAX_REMEMBERED && !memo.seen.contains_key(path) {
            memo.seen.clear();
        }
        memo.seen.insert(path.to_owned(), seen);
    }

    /// Does the file at `path` hold `content` now? `taken` is when the library took that content from it
    /// ([`Photo::imported`]): a file not modified since holds it. Otherwise the file is read when its stamp is not the
    /// one remembered for it, and `reading` allows it.
    pub(crate) fn holds(&self, path: &str, content: &str, taken: &str, reading: &Reading) -> Holds {
        // (the web's files are not std::fs files: what the library stored is all there is)
        if cfg!(target_arch = "wasm32") {
            return Holds::Unknown;
        }
        self.0.lock().unwrap_or_else(PoisonError::into_inner).stats += 1;
        // (a file that is gone or can't be looked at proves nothing; neither does a placeholder of a cloud folder, which
        // a read would download)
        let Some(meta) = std::fs::metadata(path).ok().filter(|m| m.is_file() && !crate::cloud_files::is_placeholder(m)) else {
            return Holds::Unknown;
        };
        let modified = meta.modified().ok();
        let Some(stamp) = RestoreStamp::from_metadata(meta) else { return Holds::Unknown };
        let remembered = self.0.lock().unwrap_or_else(PoisonError::into_inner).seen.get(path).filter(|s| s.stamp == stamp).map(|s| s.content.clone());
        let actual = match remembered {
            Some(actual) => actual,
            None if modified.is_some_and(|m| unchanged_since(m, taken)) => return Holds::Yes,
            None if !reading.may_read() => return Holds::Unknown,
            None => {
                if let Some((total, _)) = reading.steps {
                    total.fetch_add(1, Ordering::Relaxed);
                }
                self.0.lock().unwrap_or_else(PoisonError::into_inner).reads += 1;
                let read = crate::cmd::missing::file_hash(path);
                if let Some((_, done)) = reading.steps {
                    done.fetch_add(1, Ordering::Relaxed);
                }
                let Some(actual) = read else { return Holds::Unknown };
                // (a file written while it was read holds neither for sure)
                if restore_stamp(path) != Some(stamp) {
                    return Holds::Unknown;
                }
                self.remember(path, Seen { content: actual.clone(), stamp });
                actual
            }
        };
        if actual == content { Holds::Yes } else { Holds::No }
    }
}

/// Whether a file last modified at `modified` is unchanged since `taken` ([`Photo::imported`], the host's local time in
/// whole seconds), with [`MARGIN_SECS`] to spare. `false` when `taken` can't be read as a time.
fn unchanged_since(modified: std::time::SystemTime, taken: &str) -> bool {
    let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH) else { return false };
    let Some(taken) = super::local_instant(taken).and_then(|t| u64::try_from(t).ok()) else { return false };
    since_epoch.as_secs().saturating_add(MARGIN_SECS) < taken
}

/// Which library photo a file with content `hash` is a duplicate of, the index having named `first` ([`holder`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Holder {
    /// The photo whose file holds the content (or can't be looked at), if any.
    pub id: Option<PhotoId>,
    /// Photos that stored `hash` and whose files were read and hold other bytes: no copy of anything by that hash, and
    /// out of date in the library (an editor saved over the file).
    pub changed: Vec<PhotoId>,
}

/// The one rule for a match by content: of the photos in `library` that stored content `hash` (and that `counts`
/// lets in), starting with `first`, the one whose file still holds it, as [`ContentMemo::holds`] finds it. A photo
/// with no file of its own to look at (a generated demo, a converted DNG matched by its raw's hash) is taken at its
/// word, as before. The others are tried, newest first, only when `first` turned out changed.
pub(crate) fn holder<'a>(
    library: &'a Catalog,
    first: PhotoId,
    hash: &str,
    memo: &ContentMemo,
    reading: &Reading,
    counts: impl Fn(&Photo) -> bool,
) -> Holder {
    let mut out = Holder::default();
    let Some(p) = library.photo(first) else { return Holder { id: Some(first), changed: Vec::new() } };
    let mut differ: Vec<&'a str> = Vec::new();
    if holds_it(p, hash, memo, reading, &mut differ) {
        out.id = Some(first);
        return out;
    }
    out.changed.push(first);
    let mut others: Vec<&'a Arc<Photo>> =
        library.photos().filter(|q| q.id != first && q.content_hash.as_deref() == Some(hash) && counts(q)).collect();
    others.sort_by_key(|q| std::cmp::Reverse(q.id.0));
    for q in others {
        if holds_it(q, hash, memo, reading, &mut differ) {
            out.id = Some(q.id);
            return out;
        }
        out.changed.push(q.id);
    }
    out
}

/// [`holder`] for one photo: whether it counts as holding `hash`. `differ` gathers the files found not to hold it, so
/// the photos sharing one (its virtual copies) are said changed too without asking the disk again.
fn holds_it<'a>(p: &'a Photo, hash: &str, memo: &ContentMemo, reading: &Reading, differ: &mut Vec<&'a str>) -> bool {
    let Source::File { path } = &p.source else { return true };
    if crate::cmd::missing::stored_hash(p) != Some(hash) {
        return true;
    }
    if differ.contains(&path.as_str()) {
        return false;
    }
    let holds = memo.holds(path, hash, &p.imported, reading) != Holds::No;
    if !holds {
        differ.push(path);
    }
    holds
}
