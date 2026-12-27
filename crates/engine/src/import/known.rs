//! The files an import knows so far, told apart by the file itself rather than by how its path is written.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{PhotoId, Source};

use crate::import_move::FileKeys;

/// What a file is on disk, whatever names it has: its device and inode on Unix, its volume and file id on Windows. Two
/// hard links of one file have the same identity and no path in common. Where the file system gives no identity (no
/// file id on some Windows volumes and shares, other platforms) it is the file's resolved path, which tells the
/// spellings of one name apart from another file but not a hard link from its target.
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub(crate) enum FileIdentity {
    #[cfg(unix)]
    Inode(u64, u64),
    #[cfg(windows)]
    FileId(u64, [u8; 16]),
    #[cfg(not(unix))]
    Resolved(String),
}

impl FileIdentity {
    /// The identity of the file at `path` (a link is followed), or `None` when it can't be reached.
    pub(crate) fn of(path: &str) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(path).ok()?;
            Some(Self::Inode(meta.dev(), meta.ino()))
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            if let Ok(file) = crate::read_file::open_for_read(path)
                && let Some((volume, id)) = lightcraft_catalog::safe_file::open_file_id(&file)
            {
                return Some(Self::FileId(volume, id));
            }
            Some(Self::Resolved(std::fs::canonicalize(path).ok()?.to_string_lossy().to_lowercase()))
        }
    }
}

/// Whether `a` and `b` are one file, told as [`KnownFiles`] tells them (the same resolved path, or for a file with more
/// than one link the same [`FileIdentity`]), each asked of the disk on its own: no folder is listed. `None` when either
/// can't be looked at.
pub(crate) fn one_file(a: &Path, b: &Path) -> Option<bool> {
    let (key_a, key_b) = (crate::import_move::file_key(a)?, crate::import_move::file_key(b)?);
    if key_a == key_b {
        return Some(true);
    }
    if !lightcraft_catalog::safe_file::has_multiple_links(a) {
        return Some(false);
    }
    Some(FileIdentity::of(&a.to_string_lossy())? == FileIdentity::of(&b.to_string_lossy())?)
}

/// A file [`KnownFiles`] holds: a library photo's (`record`) or one an import has met earlier (`record: None`), by its
/// path as written.
#[derive(Clone, Debug)]
pub(crate) struct KnownFile {
    pub(crate) path: String,
    pub(crate) record: Option<PhotoId>,
    /// The record is only browsed (Local).
    pub(crate) local: bool,
    /// The record is in Recently Deleted.
    pub(crate) deleted: bool,
}

/// The files known so far, by file: the library's records and the files of this import met so far, in the order met.
/// One file can be written many ways (`a/./b.jpg`, `..`, a link to it or to its folder, another letter case where the
/// volume ignores case, a hard link); [`KnownFiles::find`] tells them by [`crate::import_move::compare_key`] and, for a
/// file with more than one link, by its [`FileIdentity`] as well. The review and the import use the same one, so they
/// say the same of a file.
///
/// Noting a file asks the disk nothing, and the library's records are listed only at the first lookup. A lookup works
/// out the key of the file it is asked about and of the known files whose name could be that file's (its own name, or
/// the name it resolves to) through [`FileKeys`]: one look at each folder involved, never one per file of a folder.
/// A known file that is itself a link under another name than its target's is found only by a `thorough` lookup,
/// which works out every known file's key (one look at each of their folders): asked where a wrong answer would make a
/// second photo of a file or remove one a photo uses. A file asked about that has more than one link (one question to
/// the disk) may be a hard link of a known file under any name, so the identity of every known file is read, once per
/// job, at the first such file; a file with one link has no other name but its spellings, so it asks nothing more.
pub(crate) struct KnownFiles {
    /// The library, until the first lookup lists its records.
    library: Option<Arc<lightcraft_catalog::Catalog>>,
    files: Vec<KnownFile>,
    /// Whether each one's key was worked out.
    keyed: Vec<bool>,
    /// The ones keyed so far, by key (a file that can't be reached has none).
    by_key: HashMap<PathBuf, Vec<usize>>,
    /// Every file before this one is keyed (a thorough lookup keys the rest).
    swept: usize,
    /// Their indices by file name, in lower case (a superset: the key decides).
    by_name: HashMap<String, Vec<usize>>,
    keys: FileKeys,
    /// The known files whose identity was read, by identity (one that can't be reached has none).
    by_identity: HashMap<FileIdentity, Vec<usize>>,
    /// Every file before this one had its identity read.
    identified: usize,
    /// How a file's identity is read: [`FileIdentity::of`], or in tests a file system that gives none.
    identity: fn(&str) -> Option<FileIdentity>,
    /// How many identities were read so far.
    #[cfg(test)]
    identities_read: usize,
}

fn name_of(path: &Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase())
}

impl KnownFiles {
    /// Known files that start with the records of `library` (with a path on disk).
    pub(crate) fn new(library: Option<Arc<lightcraft_catalog::Catalog>>) -> Self {
        Self {
            library,
            files: Vec::new(),
            keyed: Vec::new(),
            by_key: HashMap::new(),
            swept: 0,
            by_name: HashMap::new(),
            keys: FileKeys::default(),
            by_identity: HashMap::new(),
            identified: 0,
            identity: FileIdentity::of,
            #[cfg(test)]
            identities_read: 0,
        }
    }

    fn read_identity(&mut self, path: &str) -> Option<FileIdentity> {
        #[cfg(test)]
        {
            self.identities_read += 1;
        }
        (self.identity)(path)
    }

    fn push(&mut self, file: KnownFile) {
        if let Some(name) = name_of(Path::new(&file.path)) {
            self.by_name.entry(name).or_default().push(self.files.len());
        }
        self.files.push(file);
        self.keyed.push(false);
    }

    /// Note `path`, a file of this import met now: a later spelling of it is that file.
    pub(crate) fn note(&mut self, path: &str) {
        self.push(KnownFile { path: path.to_owned(), record: None, local: false, deleted: false });
    }

    fn list_library(&mut self) {
        let Some(library) = self.library.take() else { return };
        let library = &*library;
        for p in library.photos() {
            if let Source::File { path } = &p.source {
                self.push(KnownFile { path: path.clone(), record: Some(p.id), local: p.local, deleted: p.deleted });
            }
        }
    }

    /// Work out the key of known file `i`, once.
    fn key_of(&mut self, i: usize) {
        let (Some(file), Some(done)) = (self.files.get(i), self.keyed.get_mut(i)) else { return };
        if *done {
            return;
        }
        *done = true;
        if let Some(key) = self.keys.key(Path::new(&file.path)) {
            self.by_key.entry(key).or_default().push(i);
        }
    }

    /// The known files that are `path`'s file, under any spelling of their paths (`path` itself included when it is
    /// known as written). Nothing when `path` can't be reached. `thorough`: see [`KnownFiles`].
    pub(crate) fn find(&mut self, path: &str, thorough: bool) -> Vec<KnownFile> {
        self.list_library();
        let Some(key) = self.keys.key(Path::new(path)) else { return Vec::new() };
        if thorough {
            for i in self.swept..self.files.len() {
                self.key_of(i);
            }
            self.swept = self.files.len();
        } else {
            let mut names: Vec<String> = name_of(Path::new(path)).into_iter().chain(name_of(&key)).collect();
            names.dedup();
            for i in names.iter().flat_map(|n| self.by_name.get(n).cloned().unwrap_or_default()).collect::<Vec<_>>() {
                self.key_of(i);
            }
        }
        let mut found: Vec<usize> = self.by_key.get(&key).cloned().unwrap_or_default();
        // A hard link is the file under a name no spelling of `path` resolves to: only a file with more than one link
        // has one, so only such a file asks for identities.
        if lightcraft_catalog::safe_file::has_multiple_links(Path::new(path))
            && let Some(identity) = self.read_identity(path)
        {
            for i in self.identified..self.files.len() {
                let Some(file) = self.files.get(i).map(|f| f.path.clone()) else { continue };
                if let Some(id) = self.read_identity(&file) {
                    self.by_identity.entry(id).or_default().push(i);
                }
            }
            self.identified = self.files.len();
            found.extend(self.by_identity.get(&identity).into_iter().flatten());
            // (in the order met: the first spelling stands for the file)
            found.sort_unstable();
            found.dedup();
        }
        found.iter().filter_map(|i| self.files.get(*i)).cloned().collect()
    }

    /// The file `path` is under another path (`a/./b.jpg`, `..`, a link to it or its folder, a hard link): a library
    /// photo's, else one met earlier (the first path stands for the file). Told by the file itself, not by content:
    /// the content a record names is what its file had when it was last read. A browsed (Local) photo isn't
    /// in the library; one in Recently Deleted counts unless `fresh` (Import as new replaces it). The one rule for the
    /// review and the import.
    pub(crate) fn same_file(&mut self, path: &str, fresh: bool, thorough: bool) -> Option<KnownFile> {
        let written = super::job::normalize_import_path(path);
        let found = self.find(path, thorough);
        let counts = |f: &&KnownFile| super::job::normalize_import_path(&f.path) != written && !f.local && !(f.deleted && fresh);
        found.iter().filter(counts).find(|f| f.record.is_some()).or_else(|| found.iter().find(counts)).cloned()
    }

    /// How many folders lookups looked at so far.
    #[cfg(test)]
    pub(crate) fn folders(&self) -> usize {
        self.keys.folders()
    }

    /// The same, on a file system that gives no identities (no file ids, as on some volumes and shares).
    #[cfg(test)]
    pub(crate) fn without_identities(mut self) -> Self {
        self.identity = |_| None;
        self
    }

    /// How many file identities lookups read so far.
    #[cfg(test)]
    pub(crate) fn identities_read(&self) -> usize {
        self.identities_read
    }
}

#[cfg(test)]
mod tests;
