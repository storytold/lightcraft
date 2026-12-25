//! Whether two user-chosen folders are one folder, or one is inside the other, however each is
//! named (issue #903).
//!
//! A folder chosen in a dialog or passed by automation can name the folder already in use by
//! another path: a link or junction, another letter case on a drive that ignores it, a `..`
//! spelling or a bind mount. Comparing paths says "two folders", and a move from one to the other
//! then finds every file "already there" (it is the file itself) and deletes it. Ask these before
//! files are moved or deleted between two folders.
//!
//! Nothing is written to find out. So a second mount of the same network share at another path,
//! which has its own device number, is not known to be the same folder.

use std::path::{Path, PathBuf};

/// `p` with links, `..` and letter case resolved by the file system, also when its last part is not
/// there yet (its parent is resolved then). `None` when neither is there.
pub fn resolved(p: &Path) -> Option<PathBuf> {
    if let Ok(c) = std::fs::canonicalize(p) {
        return Some(c);
    }
    let (parent, name) = (p.parent()?, p.file_name()?);
    std::fs::canonicalize(parent).ok().map(|c| c.join(name))
}

/// Whether `a` and `b` name the same file or folder: on Unix the same device and inode (which also
/// sees through a bind mount and a letter case the drive ignores), elsewhere the same resolved path.
/// Two paths of which neither is there are the same only when their resolved paths are.
pub fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    matches!((resolved(a), resolved(b)), (Some(x), Some(y)) if x == y)
}

/// Whether folder `inner` is `outer` or inside it, however either is named: each folder from
/// `inner` up (links and `..` resolved) is compared with `outer` by [`same_file`], at most 256
/// levels.
pub fn within(inner: &Path, outer: &Path) -> bool {
    let start = resolved(inner).unwrap_or_else(|| inner.to_path_buf());
    start.ancestors().take(256).any(|a| same_file(a, outer))
}
