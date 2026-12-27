//! The files an import knows so far, told apart by the file itself rather than by how its path is written.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{PhotoId, Source};

use crate::import_move::FileKeys;

/// Which file a path reaches, whatever names and mounts reach it: its device and inode on Unix, its volume and file id
/// on Windows. Two hard links of one file, or one file reached through two mounts of its volume (a bind mount, a share
/// by name and by address), have the same identity and no path in common. Where the file system gives no file id (some
/// Windows volumes and shares, other platforms) it is the file's resolved path, which tells the spellings of one name
/// apart from another file but not another name or mount of it ([`FileIdentity::names_only`]). (Not the private
/// `FileIdentity` of `crate::originals`, which records the state of one directory entry for writing over an original.)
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
    /// The identity of the file at `path` (a link is followed), or `None` when it can't be reached. (Asked of the disk:
    /// one stat on Unix; on Windows one open of the file, a round trip to the server on a share.)
    pub(crate) fn of(path: &str) -> Option<Self> {
        #[cfg(test)]
        if let Some(stand_in) = tests::stand_in(path) {
            return stand_in;
        }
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

    /// The volume gave no identity, only the resolved path: it can't tell another name or mount of a file from another
    /// file. (A volume that gives ids gives them for every file, so such a file is never one with an id.)
    fn names_only(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::Inode(..) => false,
            #[cfg(windows)]
            Self::FileId(..) => false,
            #[cfg(not(unix))]
            Self::Resolved(_) => true,
        }
    }
}

/// Whether the file is told apart from the files known: it can't be when its identity can't be read, or when it has
/// only its resolved path for one and so does a known file (see [`FileIdentity::names_only`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CantTell;

/// The one rule for "is the file at `path` one of the known files", wherever the answer "another file" would make a
/// second record of a file or remove a file a photo uses (Restore's relink, a file ticked to import anyway, a Move's
/// source before the library is saved and after): told by [`FileIdentity`], whatever the file's link count. A file
/// with one link still has other paths than its spellings, through another mount of its volume. `CantTell` when its
/// identity can't be read: the caller then does what keeps every file (Restore doesn't relink, a Move keeps the source,
/// a ticked file is not imported anyway).
pub(crate) fn identity(path: &str, read: fn(&str) -> Option<FileIdentity>) -> Result<FileIdentity, CantTell> {
    read(path).ok_or(CantTell)
}

/// [`identity`]'s answer for two identities: the same file, another file, or `CantTell` when both are names only and
/// differ (two names of one file on a volume without ids look like that too).
fn compare(a: &FileIdentity, b: &FileIdentity) -> Result<bool, CantTell> {
    if a == b {
        Ok(true)
    } else if a.names_only() && b.names_only() {
        Err(CantTell)
    } else {
        Ok(false)
    }
}

/// Whether `a` and `b` are one file, told by the rule of [`identity`] as a thorough [`KnownFiles::find`] tells it (the
/// same resolved path, else the same [`FileIdentity`]), each asked of the disk on its own: no folder is listed. `None`
/// when it can't be told ([`CantTell`], or a file that can't be looked at).
pub(crate) fn one_file(a: &Path, b: &Path) -> Option<bool> {
    let (key_a, key_b) = (crate::import_move::file_key(a)?, crate::import_move::file_key(b)?);
    if key_a == key_b {
        return Some(true);
    }
    let read = |p: &Path| identity(&p.to_string_lossy(), FileIdentity::of).ok();
    compare(&read(a)?, &read(b)?).ok()
}

/// A file [`KnownFiles`] holds: a library photo's (`record`) or one an import has met earlier (`record: None`), by its
/// path as written.
#[derive(Clone, Debug, PartialEq)]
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
/// `thorough` lookup or a file with more than one link, by its [`FileIdentity`] as well. The review and the import use
/// the same one.
///
/// Noting a file asks the disk nothing, and the library's records are listed only at the first lookup. A lookup works
/// out the key of the file it is asked about and of the known files whose name could be that file's (its own name, or
/// the name it resolves to) through [`FileKeys`]: one look at each folder involved, never one per file of a folder.
/// A `thorough` lookup is asked where a wrong "another file" would make a second photo of a file or remove one a photo
/// uses (a file ticked to import anyway, a Move's source), and follows the rule of [`identity`]: it works out every
/// known file's key (one look at each of their folders, for a known file that is a link under another name than its
/// target's) and compares identities whatever the link count (a file reached through another mount has one link), so
/// the identity of every known file is read once per job, at the first such lookup, and the asked file's each time.
/// Other lookups only label (the review, a file whose content is known): there a miss shows "content" for "path", and
/// the file is still not imported, as a content duplicate or, ticked, refused by the thorough lookup of the import.
/// They read identities only for an asked file with more than one link (one question to the disk); a file with one
/// link asks nothing more.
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
    /// The library photos' files that have only their resolved path for an identity ([`FileIdentity::names_only`]).
    names_only: Vec<FileIdentity>,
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
            names_only: Vec::new(),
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
    /// known as written). Nothing when `path` can't be reached, unless `thorough` (see [`KnownFiles`]): then
    /// `CantTell` when it can't be told by the rule of [`identity`].
    pub(crate) fn find(&mut self, path: &str, thorough: bool) -> Result<Vec<KnownFile>, CantTell> {
        self.list_library();
        let Some(key) = self.keys.key(Path::new(path)) else { return if thorough { Err(CantTell) } else { Ok(Vec::new()) } };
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
        // Another name or mount of the file: told by identity, always where a miss would make a second photo or remove
        // a photo's file; otherwise only for a file with more than one link, the one kind a label can miss cheaply.
        if thorough || lightcraft_catalog::safe_file::has_multiple_links(Path::new(path)) {
            #[cfg(test)]
            {
                self.identities_read += 1;
            }
            let asked = identity(path, self.identity);
            for i in self.identified..self.files.len() {
                let Some((file, photo)) = self.files.get(i).map(|f| (f.path.clone(), f.record.is_some() && !f.local)) else { continue };
                if let Some(id) = self.read_identity(&file) {
                    if photo && id.names_only() {
                        self.names_only.push(id.clone());
                    }
                    self.by_identity.entry(id).or_default().push(i);
                }
            }
            self.identified = self.files.len();
            // (whether any of `of` is a known file other than `path` as written: the asked file itself may be noted)
            let written = super::job::normalize_import_path(path);
            let others = |files: &[KnownFile], of: &[usize]| {
                of.iter().filter_map(|i| files.get(*i)).any(|f| super::job::normalize_import_path(&f.path) != written)
            };
            match asked {
                Ok(id) => {
                    let same = self.by_identity.get(&id).cloned().unwrap_or_default();
                    // (a library photo's file on a volume without ids may be this one under another name)
                    if thorough
                        && !others(&self.files, &same)
                        && !others(&self.files, &found)
                        && self.names_only.iter().any(|known| compare(&id, known).is_err())
                    {
                        return Err(CantTell);
                    }
                    found.extend(same);
                }
                // (unless another known path is this one by its key: then it is that file)
                Err(CantTell) if thorough && !others(&self.files, &found) => return Err(CantTell),
                Err(CantTell) => {}
            }
            // (in the order met: the first spelling stands for the file)
            found.sort_unstable();
            found.dedup();
        }
        Ok(found.iter().filter_map(|i| self.files.get(*i)).cloned().collect())
    }

    /// The file `path` is under another path (`a/./b.jpg`, `..`, a link to it or its folder, a hard link): a library
    /// photo's, else one met earlier (the first path stands for the file). Told by the file itself, not by content:
    /// the content a record names is what its file had when it was last read. A browsed (Local) photo isn't
    /// in the library; one in Recently Deleted counts unless `fresh` (Import as new replaces it). The one rule for the
    /// review and the import.
    pub(crate) fn same_file(&mut self, path: &str, fresh: bool, thorough: bool) -> Result<Option<KnownFile>, CantTell> {
        let written = super::job::normalize_import_path(path);
        let found = self.find(path, thorough)?;
        let counts = |f: &&KnownFile| super::job::normalize_import_path(&f.path) != written && !f.local && !(f.deleted && fresh);
        Ok(found.iter().filter(counts).find(|f| f.record.is_some()).or_else(|| found.iter().find(counts)).cloned())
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
