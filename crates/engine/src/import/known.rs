//! The files an import knows so far, told apart by the file itself rather than by how its path is written.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lightcraft_catalog::{PhotoId, Source};

use crate::import_move::FileKeys;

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
/// volume ignores case); [`KnownFiles::find`] tells them by [`crate::import_move::compare_key`]. The review and the
/// import use the same one, so they say the same of a file.
///
/// Noting a file asks the disk nothing, and the library's records are listed only at the first lookup. A lookup works
/// out the key of the file it is asked about and of the known files whose name could be that file's (its own name, or
/// the name it resolves to) through [`FileKeys`]: one look at each folder involved, never one per file of a folder.
/// A known file that is itself a link under another name than its target's is found only by a `thorough` lookup,
/// which works out every known file's key (one look at each of their folders): asked where a wrong answer would make a
/// second photo of a file or remove one a photo uses.
pub(crate) struct KnownFiles {
    /// The library, until the first lookup lists its records.
    library: Option<lightcraft_catalog::Catalog>,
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
}

fn name_of(path: &Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase())
}

impl KnownFiles {
    /// Known files that start with the records of `library` (with a path on disk).
    pub(crate) fn new(library: Option<lightcraft_catalog::Catalog>) -> Self {
        Self { library, files: Vec::new(), keyed: Vec::new(), by_key: HashMap::new(), swept: 0, by_name: HashMap::new(), keys: FileKeys::default() }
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
        self.by_key.get(&key).into_iter().flatten().filter_map(|i| self.files.get(*i)).cloned().collect()
    }

    /// The file `path` is under another spelling of its path (`a/./b.jpg`, `..`, a link to it or its folder): a library
    /// photo's, else one met earlier (the first spelling stands for the file). Told by the file itself, not by
    /// content: the content a record names is what its file had when it was last read. A browsed (Local) photo isn't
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
}
