use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// A save that is stored in Storage Craft beside someone else's newer version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    /// The version holding this computer's changes.
    pub version: String,
    /// The version that is current in Storage Craft.
    pub current: String,
}

/// The photo and version a sidecar's edits were made for.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoRef {
    pub file: String,
    pub version: String,
}

/// An upload that may already have reached the server. Retrying with the same
/// key cannot create a second version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Attempt {
    pub(crate) key: String,
    pub(crate) sha256: String,
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) autosave: bool,
}

/// A local copy and the Storage Craft version it came from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub path: PathBuf,
    pub origin: String,
    pub craft_id: String,
    /// Empty until a new file's first upload finishes.
    pub file: String,
    /// The version the next save starts from.
    pub version: String,
    pub name: String,
    #[serde(default)]
    pub parent: Option<String>,
    /// The file is in another app's workspace and was opened to this app.
    #[serde(default)]
    pub granted: bool,
    pub can_edit: bool,
    /// Digest of the local bytes when they last matched `version`.
    pub synced: String,
    /// A local save has not reached Storage Craft yet.
    #[serde(default)]
    pub waiting: bool,
    #[serde(default)]
    pub conflict: Option<Conflict>,
    #[serde(default)]
    pub photo: Option<PhotoRef>,
    #[serde(default)]
    pub(crate) attempt: Option<Attempt>,
}

/// The links of one app, in `links.json` in its Storage Craft folder.
pub(crate) struct Links {
    file: PathBuf,
    pub(crate) all: Vec<Link>,
}

impl Links {
    /// A damaged file is an error. Forgetting the links would lose track of
    /// conflicts and unsent saves.
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let file = root.join("links.json");
        let all = read(&file)?;
        Ok(Self { file, all })
    }

    /// Another window of the app may have changed the file since.
    pub(crate) fn reload(&mut self) -> Result<()> {
        self.all = read(&self.file)?;
        Ok(())
    }

    pub(crate) fn find(&self, path: &Path) -> Option<&Link> {
        self.all.iter().find(|link| same_file(&link.path, path))
    }

    /// Adds or replaces the link for its path.
    pub(crate) fn put(&mut self, link: Link) -> Result<()> {
        self.change(|all| match all.iter_mut().find(|old| same_file(&old.path, &link.path)) {
            Some(old) => *old = link,
            None => all.push(link),
        })
    }

    pub(crate) fn remove(&mut self, path: &Path) -> Result<()> {
        self.change(|all| all.retain(|link| !same_file(&link.path, path)))
    }

    /// Another window of the app may have changed the file, so read it again
    /// under a lock. The lock ends when `lock` closes.
    fn change(&mut self, edit: impl FnOnce(&mut Vec<Link>)) -> Result<()> {
        if let Some(folder) = self.file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.file.with_extension("lock"))?;
        lock.lock()?;
        let mut next = read(&self.file)?;
        edit(&mut next);
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| Error::Protocol("unwritable links"))?;
        write_atomically(&self.file, |out| Ok(out.write_all(&bytes)?), || Ok(()))?;
        self.all = next;
        Ok(())
    }
}

fn read(file: &Path) -> Result<Vec<Link>> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| Error::Disk(format!("{}: {error}", file.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// Apps may hand back a path through a symlink such as macOS's `/tmp`, or in
/// another letter case where the disk ignores it.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let name = |path: &Path| path.file_name().map(|name| name.to_string_lossy().to_lowercase());
    let same = |a: Option<std::io::Result<PathBuf>>, b: Option<std::io::Result<PathBuf>>| matches!((a, b), (Some(Ok(a)), Some(Ok(b))) if a == b);
    a == b
        || (name(a) == name(b)
            && (same(Some(a.canonicalize()), Some(b.canonicalize()))
                || (a.file_name() == b.file_name() && same(a.parent().map(Path::canonicalize), b.parent().map(Path::canonicalize)))))
}

/// Writes beside the target, then renames over it, so a failure keeps the old
/// file. `check` runs last and can still refuse. A symlink and the permissions stay.
pub(crate) fn write_atomically(
    path: &Path,
    write: impl FnOnce(&mut dyn std::io::Write) -> Result<()>,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let target = path.canonicalize();
    let path = target.as_deref().unwrap_or(path);
    let folder = path.parent().ok_or_else(|| Error::Disk("the file has no folder".into()))?;
    std::fs::create_dir_all(folder)?;
    let mut temporary = tempfile::Builder::new().prefix(".storage-craft-").tempfile_in(folder)?;
    write(temporary.as_file_mut())?;
    if let Ok(old) = std::fs::metadata(path) {
        temporary.as_file().set_permissions(old.permissions())?;
    }
    temporary.as_file().sync_all()?;
    check()?;
    temporary.persist(path).map_err(|error| Error::from(error.error))?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    #[test]
    fn replacing_a_file_keeps_its_symlink_and_permissions_and_can_still_be_refused() {
        let folder = tempfile::tempdir().unwrap();
        let (file, link) = (folder.path().join("a.psd"), folder.path().join("link.psd"));
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o664)).unwrap();
        symlink(&file, &link).unwrap();
        assert!(write_atomically(&link, |out| Ok(out.write_all(b"new")?), || Err(Error::UnsavedChanges)).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        write_atomically(&link, |out| Ok(out.write_all(b"new")?), || Ok(())).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert!(link.is_symlink());
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o664);
    }
}
