//! Whether a library photo's file still holds the content the library stored for it (#5593).
//!
//! Import takes a file for a duplicate of a library photo by the content hash the library stored when it last read the
//! photo's file. An editor that saves over that file leaves the stored hash stale: a file with the old bytes is then no
//! copy of anything in the library. So a match by content counts only while the photo's file still holds that content
//! ([`holder`]): the one rule the import's preparation, its commit and its preview (`library.importPreview`) follow, for
//! photos in the library and for those in Recently Deleted an import leaves there (`onDeleted: skip`).
//!
//! A file is read only when nothing says it is unchanged: the session remembers what each library file held when an
//! import last read it (or added it), with its stamp (size, times, identity: [`RestoreStamp`]). A file whose stamp is
//! the remembered one is not read again, so importing a card imported before reads none of the library's files.
//! A file that can't be looked at (unreadable, or its folder gone with an offline volume) is no proof either way: the
//! match counts, as it always did, and nothing is added twice. A file that is gone from a folder that is there holds
//! nothing: the match doesn't count, so the incoming file, the only one left with those bytes, is imported (counting it
//! would let a card be emptied of the last copy of a photo). (A photo in Recently Deleted that Restore brings back is
//! not looked at here: Restore follows its content to the file that holds it now.)

use std::collections::HashMap;
use std::path::Path;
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
}

/// What [`ContentMemo::holds`] found of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holds {
    /// It holds the content.
    Yes,
    /// It was read and holds other bytes.
    No,
    /// It is gone from a folder that is there (not an offline volume), or something other than a file stands at its
    /// path: it holds nothing.
    Gone,
    /// It can't be looked at (unreadable, changed while it was read, or its folder is gone too: an offline volume).
    Unknown,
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

    fn remember(&self, path: &str, seen: Seen) {
        let mut memo = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if memo.seen.len() >= MAX_REMEMBERED && !memo.seen.contains_key(path) {
            memo.seen.clear();
        }
        memo.seen.insert(path.to_owned(), seen);
    }

    /// Does the file at `path` hold `content` now? Read only when its stamp is not the one remembered for it.
    pub(crate) fn holds(&self, path: &str, content: &str) -> Holds {
        // (the web's files are not std::fs files: what the library stored is all there is)
        if cfg!(target_arch = "wasm32") {
            return Holds::Unknown;
        }
        let Some(stamp) = restore_stamp(path) else {
            // (something else standing at its path, a folder say, holds no photo either)
            let file = Path::new(path);
            let folder_there = file.parent().filter(|d| !d.as_os_str().is_empty()).is_some_and(|d| d.is_dir());
            let gone = match std::fs::metadata(file) {
                Ok(m) => !m.is_file(),
                Err(e) => folder_there && e.kind() == std::io::ErrorKind::NotFound,
            };
            return if gone { Holds::Gone } else { Holds::Unknown };
        };
        let remembered = self.0.lock().unwrap_or_else(PoisonError::into_inner).seen.get(path).filter(|s| s.stamp == stamp).map(|s| s.content.clone());
        let actual = match remembered {
            Some(actual) => actual,
            None => {
                self.0.lock().unwrap_or_else(PoisonError::into_inner).reads += 1;
                let Some(actual) = crate::cmd::missing::file_hash(path) else { return Holds::Unknown };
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

/// Which library photo a file with content `hash` is a duplicate of, the index having named `first` ([`holder`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Holder {
    /// The photo whose file holds the content (or can't be looked at), if any.
    pub id: Option<PhotoId>,
    /// Photos that stored `hash` and whose files were found to hold other bytes (or to be gone): no copy of anything by
    /// that hash, and out of date in the library (an editor saved over the file).
    pub changed: Vec<PhotoId>,
}

/// The one rule for a match by content: of the photos in `library` that stored content `hash` (and that `counts`
/// lets in), starting with `first`, the one whose file still holds it, as [`ContentMemo::holds`] finds it. A photo
/// with no file of its own to look at (a generated demo, a converted DNG matched by its raw's hash) is taken at its
/// word, as before. The others are tried, newest first, only when `first` turned out changed.
pub(crate) fn holder<'a>(library: &'a Catalog, first: PhotoId, hash: &str, memo: &ContentMemo, counts: impl Fn(&Photo) -> bool) -> Holder {
    let mut out = Holder::default();
    let Some(p) = library.photo(first) else { return Holder { id: Some(first), changed: Vec::new() } };
    let mut gone: Vec<&'a str> = Vec::new();
    if holds_it(p, hash, memo, &mut gone) {
        out.id = Some(first);
        return out;
    }
    out.changed.push(first);
    let mut others: Vec<&'a Arc<Photo>> =
        library.photos().filter(|q| q.id != first && q.content_hash.as_deref() == Some(hash) && counts(q)).collect();
    others.sort_by_key(|q| std::cmp::Reverse(q.id.0));
    for q in others {
        if holds_it(q, hash, memo, &mut gone) {
            out.id = Some(q.id);
            return out;
        }
        out.changed.push(q.id);
    }
    out
}

/// [`holder`] for one photo: whether it counts as holding `hash`. `gone` gathers the files found not to hold it, so
/// the photos sharing one (its virtual copies) are said changed too without asking the disk again.
fn holds_it<'a>(p: &'a Photo, hash: &str, memo: &ContentMemo, gone: &mut Vec<&'a str>) -> bool {
    let Source::File { path } = &p.source else { return true };
    if crate::cmd::missing::stored_hash(p) != Some(hash) {
        return true;
    }
    if gone.contains(&path.as_str()) {
        return false;
    }
    let holds = match memo.holds(path, hash) {
        Holds::Yes | Holds::Unknown => true,
        Holds::No | Holds::Gone => false,
    };
    if !holds {
        gone.push(path);
    }
    holds
}
