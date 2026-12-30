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
        write_atomically(&self.file, |out| Ok(out.write_all(&bytes)?))?;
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

/// Apps may hand back a path through a symlink such as macOS's `/tmp`.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || (a.file_name() == b.file_name()
            && matches!((a.parent().map(Path::canonicalize), b.parent().map(Path::canonicalize)), (Some(Ok(a)), Some(Ok(b))) if a == b))
}

/// Writes beside the target, then renames over it, so a failure keeps the old file.
pub(crate) fn write_atomically(path: &Path, write: impl FnOnce(&mut dyn std::io::Write) -> Result<()>) -> Result<()> {
    let folder = path.parent().ok_or_else(|| Error::Disk("the file has no folder".into()))?;
    std::fs::create_dir_all(folder)?;
    let mut temporary = tempfile::Builder::new().prefix(".storage-craft-").tempfile_in(folder)?;
    write(temporary.as_file_mut())?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| Error::from(error.error))?;
    Ok(())
}
