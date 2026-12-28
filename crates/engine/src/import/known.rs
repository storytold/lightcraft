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
    /// A file of a host without a file system (the web build keeps originals in browser storage): its logical path,
    /// as [`super::job::normalize_import_path`] writes it. No other path reaches it.
    Logical(String),
}

/// Why a file's identity was not read ([`FileIdentity::read`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unread {
    /// Nothing is at that path (the file or a folder on the way is not there): it is no file at hand.
    Missing,
    /// The file may be there but can't be looked at (no permission on a folder on the way, a share that fails).
    Unreadable,
    /// The host has no file system: the path is a logical one ([`FileIdentity::Logical`]).
    #[cfg_attr(not(any(test, target_arch = "wasm32")), expect(dead_code, reason = "only the web build has no file system"))]
    NoFileSystem,
}

impl From<std::io::Error> for Unread {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Self::Missing,
            // (only the web build has no file system; elsewhere an unsupported call is a file that can't be looked at)
            #[cfg(target_arch = "wasm32")]
            std::io::ErrorKind::Unsupported => Self::NoFileSystem,
            _ => Self::Unreadable,
        }
    }
}

impl FileIdentity {
    /// The identity of the file at `path` by the rule of [`identity`], or `None` when it can't be told.
    pub(crate) fn of(path: &str) -> Option<Self> {
        identity(path, Self::read).ok()
    }

    /// The identity the disk gives the file at `path` (a link is followed), or why there is none. (Asked of the disk:
    /// one stat on Unix; on Windows one open of the file, a round trip to the server on a share.)
    pub(crate) fn read(path: &str) -> Result<Self, Unread> {
        #[cfg(test)]
        if let Some(stand_in) = tests::stand_in(path) {
            return stand_in;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(path)?;
            Ok(Self::Inode(meta.dev(), meta.ino()))
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            if let Ok(file) = crate::read_file::open_for_read(path)
                && let Some((volume, id)) = lightcraft_catalog::safe_file::open_file_id(&file)
            {
                return Ok(Self::FileId(volume, id));
            }
            Ok(Self::Resolved(std::fs::canonicalize(path)?.to_string_lossy().to_lowercase()))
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
            Self::Logical(_) => false,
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
/// with one link still has other paths than its spellings, through another mount of its volume. On a host without a
/// file system a path is a logical one and names one file: its identity is that path ([`FileIdentity::Logical`]).
/// `CantTell` when its identity can't be read: the caller then does what keeps every file (Restore doesn't relink, a
/// Move keeps the source, a ticked file is not imported anyway).
pub(crate) fn identity(path: &str, read: Reader) -> Result<FileIdentity, CantTell> {
    resolve(path, read).map_err(|_| CantTell)
}

/// How a file's identity is read: [`FileIdentity::read`], or in tests a file system that gives none.
pub(crate) type Reader = fn(&str) -> Result<FileIdentity, Unread>;

/// [`identity`], keeping why there is none: `Missing` (no file there) is told from a file that can't be looked at.
fn resolve(path: &str, read: Reader) -> Result<FileIdentity, Unread> {
    match read(path) {
        Err(Unread::NoFileSystem) => Ok(FileIdentity::Logical(super::job::normalize_import_path(path))),
        other => other,
    }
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
    let read = |p: &Path| FileIdentity::of(&p.to_string_lossy());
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
    /// The record's file size as the library has it (0: unknown, or not a record).
    size: u64,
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
    /// The library records (browsed ones included) whose file may be there but whose identity can't be read
    /// ([`Unread::Unreadable`]): an asked file may be one of them, unless both its size and its name differ.
    unreadable: Vec<usize>,
    /// How a file's identity is read: [`FileIdentity::read`], or in tests a file system that gives none.
    identity: Reader,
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
            unreadable: Vec::new(),
            identity: FileIdentity::read,
            #[cfg(test)]
            identities_read: 0,
        }
    }

    fn read_identity(&mut self, path: &str) -> Result<FileIdentity, Unread> {
        #[cfg(test)]
        {
            self.identities_read += 1;
        }
        resolve(path, self.identity)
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
        self.push(KnownFile { path: path.to_owned(), record: None, local: false, deleted: false, size: 0 });
    }

    fn list_library(&mut self) {
        let Some(library) = self.library.take() else { return };
        let library = &*library;
        for p in library.photos() {
            if let Source::File { path } = &p.source {
                self.push(KnownFile { path: path.clone(), record: Some(p.id), local: p.local, deleted: p.deleted, size: p.file_size });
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
        // (a path without a key may still have an identity, a logical path on a host without a file system: a thorough
        // lookup asks it below)
        let key = self.keys.key(Path::new(path));
        if thorough {
            for i in self.swept..self.files.len() {
                self.key_of(i);
            }
            self.swept = self.files.len();
        } else {
            let Some(key) = &key else { return Ok(Vec::new()) };
            let mut names: Vec<String> = name_of(Path::new(path)).into_iter().chain(name_of(key)).collect();
            names.dedup();
            for i in names.iter().flat_map(|n| self.by_name.get(n).cloned().unwrap_or_default()).collect::<Vec<_>>() {
                self.key_of(i);
            }
        }
        let mut found: Vec<usize> = key.and_then(|key| self.by_key.get(&key).cloned()).unwrap_or_default();
        // Another name or mount of the file: told by identity, always where a miss would make a second photo or remove
        // a photo's file; otherwise only for a file with more than one link, the one kind a label can miss cheaply.
        if thorough || lightcraft_catalog::safe_file::has_multiple_links(Path::new(path)) {
            #[cfg(test)]
            {
                self.identities_read += 1;
            }
            let asked = identity(path, self.identity);
            for i in self.identified..self.files.len() {
                let Some((file, record, local)) = self.files.get(i).map(|f| (f.path.clone(), f.record.is_some(), f.local)) else { continue };
                match self.read_identity(&file) {
                    Ok(id) => {
                        if record && !local && id.names_only() {
                            self.names_only.push(id.clone());
                        }
                        self.by_identity.entry(id).or_default().push(i);
                    }
                    // (a record's file that may be there, under a folder that can't be looked at: a Move source may be it)
                    Err(Unread::Unreadable) if record => self.unreadable.push(i),
                    // (nothing there: no file at hand is that one; a file of this import is none of the library's)
                    Err(_) => {}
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
                    // (a library photo's file on a volume without ids may be this one under another name, and so may a
                    // record's file whose identity can't be read)
                    if thorough
                        && !others(&self.files, &same)
                        && !others(&self.files, &found)
                        && (self.names_only.iter().any(|known| compare(&id, known).is_err()) || self.may_be_unreadable(path))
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

    /// Whether the file at `path` may be one of the records whose file can't be looked at: it is not when both the
    /// size the library has for it and its name differ. (Its file may have been rewritten since, metadata saved into
    /// it, so the size alone may miss it; a link of another name to it keeps its size.) One read of `path`'s size.
    fn may_be_unreadable(&self, path: &str) -> bool {
        if self.unreadable.is_empty() {
            return false;
        }
        let size = std::fs::metadata(path).map(|m| m.len()).ok();
        let name = name_of(Path::new(path));
        self.unreadable
            .iter()
            .filter_map(|i| self.files.get(*i))
            .any(|f| f.size == 0 || size.is_none_or(|s| s == f.size) || (name.is_some() && name == name_of(Path::new(&f.path))))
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
        self.identity = |_| Err(Unread::Unreadable);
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
