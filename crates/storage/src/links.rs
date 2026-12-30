use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::desktop::{file_name, has_unsent, sidecar_name};
use crate::{Error, Result};

const PREFIX: &str = ".storage-craft-";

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
    /// What a sidecar's latest edits were made for, until Storage Craft has recorded it.
    #[serde(default)]
    pub edits_for: Option<PhotoRef>,
    #[serde(default)]
    pub(crate) attempt: Option<Attempt>,
}

impl Link {
    /// The Storage Craft ID of the photo that this sidecar belongs to.
    pub fn photo_id(&self) -> Option<&str> {
        self.edits_for.as_ref().or(self.photo.as_ref()).map(|photo| photo.file.as_str())
    }

    /// Part of a save has not reached Storage Craft yet.
    pub fn is_unsent(&self) -> bool {
        self.waiting || self.edits_for.is_some()
    }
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

    /// Changes the link for `path` if it still leads to `file`. Another window may have unlinked it, and it stays so.
    pub(crate) fn update(&mut self, path: &Path, file: &str, edit: impl FnOnce(&mut Link)) -> Result<bool> {
        self.update_sent(path, file, None, edit)
    }

    /// [`Self::update`] after the upload `key`, which also finds the link when the file was moved while it was sent.
    pub(crate) fn update_sent(&mut self, path: &Path, file: &str, key: Option<&str>, edit: impl FnOnce(&mut Link)) -> Result<bool> {
        let sent = |link: &Link| key.is_some() && link.attempt.as_ref().map(|attempt| attempt.key.as_str()) == key;
        let mut found = false;
        self.change(|all| {
            if let Some(link) = all.iter_mut().find(|link| link.file == file && (sent(link) || same_file(&link.path, path))) {
                edit(link);
                found = true;
            }
        })?;
        Ok(found)
    }

    /// Removes a link, and those of a photo's sidecars.
    pub(crate) fn remove(&mut self, path: &Path) -> Result<()> {
        self.change(|all| {
            let Some(at) = all.iter().position(|link| same_file(&link.path, path)) else { return };
            let gone = all.remove(at);
            all.retain(|link| {
                gone.file.is_empty() || link.photo_id() != Some(&gone.file) || link.craft_id != gone.craft_id || link.origin != gone.origin
            });
        })
    }

    /// Follows files that the app moved, all at once so that two can trade names.
    pub(crate) fn follow(&mut self, moves: &[(PathBuf, PathBuf)]) -> Result<()> {
        self.change(|all| {
            for link in all {
                if let Some((_, to)) = moves.iter().find(|(from, _)| same_file(from, &link.path)) {
                    link.path.clone_from(to);
                }
            }
        })
    }

    /// See [`crate::Desktop::note_saved`].
    pub(crate) fn note(&mut self, path: &Path) -> Result<bool> {
        self.reload()?;
        let Some(link) = self.find(path) else { return Ok(false) };
        if !link.waiting && link.can_edit {
            let file = link.file.clone();
            self.update(path, &file, |link| link.waiting = true)?;
        }
        Ok(true)
    }

    /// See [`crate::Desktop::note_sidecar`].
    pub(crate) fn note_sidecar(&mut self, photo: &Path, sidecar: &Path, version: Option<String>) -> Result<bool> {
        self.reload()?;
        let Some(photo) = self.find(photo).filter(|photo| !photo.file.is_empty()).cloned() else { return Ok(false) };
        let edits = PhotoRef { file: photo.file, version: version.unwrap_or(photo.version) };
        match self.find(sidecar).cloned() {
            Some(link) if !link.can_edit => {}
            Some(link) => {
                // Unchanged edits still belong to the photo version they were made for.
                let changed = link.attempt.is_some() || has_unsent(&link)?;
                self.update(sidecar, &link.file, |link| {
                    link.waiting = true;
                    if changed {
                        link.edits_for = Some(edits);
                    }
                })?;
            }
            None => self.put(Link {
                path: sidecar.into(),
                origin: photo.origin,
                craft_id: photo.craft_id,
                file: String::new(),
                version: String::new(),
                // Another computer looks for it beside the stored photo's name.
                name: sidecar_name(&file_name(&photo.path)?, &file_name(sidecar)?, &photo.name),
                parent: photo.parent.filter(|_| !photo.granted),
                granted: false,
                can_edit: true,
                synced: String::new(),
                waiting: true,
                conflict: None,
                photo: None,
                edits_for: Some(edits),
                attempt: None,
            })?,
        }
        Ok(true)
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

type Write<'a> = &'a mut dyn std::io::Write;

/// The file `path` stands for, and its new contents in a temporary file beside it.
fn prepare(path: &Path, write: impl FnOnce(Write) -> Result<()>) -> Result<(PathBuf, NamedTempFile)> {
    let path = path.canonicalize().unwrap_or_else(|_| path.into());
    let folder = path.parent().ok_or_else(|| Error::Disk("the file has no folder".into()))?;
    std::fs::create_dir_all(folder)?;
    let mut temporary = tempfile::Builder::new().prefix(PREFIX).tempfile_in(folder)?;
    write(temporary.as_file_mut())?;
    if let Ok(old) = std::fs::metadata(&path) {
        copy_access(&old, temporary.path())?;
    }
    temporary.as_file().sync_all()?;
    Ok((path, temporary))
}

/// Gives `to` the permissions of the file it replaces, and its group: the group's permissions were meant for that one.
fn copy_access(from: &std::fs::Metadata, to: &Path) -> Result<()> {
    #[allow(unused_mut)]
    let mut permissions = from.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, chown};
        if std::fs::metadata(to)?.gid() != from.gid() && chown(to, None, Some(from.gid())).is_err() {
            permissions.set_mode(permissions.mode() & !0o070);
        }
    }
    Ok(std::fs::set_permissions(to, permissions)?)
}

/// Writes beside the target, then renames over it, so a failure keeps the old
/// file. A symlink and the permissions stay.
fn write_atomically(path: &Path, write: impl FnOnce(Write) -> Result<()>) -> Result<()> {
    let (path, temporary) = prepare(path, write)?;
    temporary.persist(path).map_err(|error| Error::from(error.error))?;
    Ok(())
}

/// Like [`write_atomically`], for a file that the app may save at any moment. `changed` tells whether it has something
/// to lose. The old file is set aside rather than replaced, so a save that lands after that answer is found and kept.
pub(crate) fn replace_unchanged(path: &Path, write: impl FnOnce(Write) -> Result<()>, changed: impl FnOnce() -> Result<bool>) -> Result<()> {
    let (path, temporary) = prepare(path, write)?;
    let before = path.try_exists()?.then(|| stamp(&path)).transpose()?;
    if changed()? {
        return Err(Error::UnsavedChanges);
    }
    let Some(before) = before else { return place(temporary, &path) };
    let folder = path.parent().ok_or_else(|| Error::Disk("the file has no folder".into()))?;
    let aside = tempfile::Builder::new().prefix(PREFIX).tempfile_in(folder)?.into_temp_path();
    std::fs::rename(&path, &aside)?;
    let placed = match stamp(&aside) {
        Ok(after) if after == before => place(temporary, &path),
        Ok(_) => Err(Error::UnsavedChanges),
        Err(error) => Err(error.into()),
    };
    if placed.is_err()
        && let Err(error) = aside.persist_noclobber(&path)
        && !path.try_exists()?
    {
        // This disk cannot rename without replacing.
        error.path.persist(&path).map_err(|error| Error::from(error.error))?;
    }
    placed
}

/// Moves a new file to `path` unless one appeared there.
fn place(temporary: NamedTempFile, path: &Path) -> Result<()> {
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(_) if path.try_exists()? => Err(Error::UnsavedChanges),
        // This disk cannot rename without replacing.
        Err(error) => error.file.persist(path).map(|_| ()).map_err(|error| error.error.into()),
    }
}

/// Changes with every save of the file.
pub(crate) fn stamp(path: &Path) -> std::io::Result<(u64, std::time::SystemTime)> {
    let data = std::fs::metadata(path)?;
    Ok((data.len(), data.modified()?))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    #[test]
    fn replacing_a_file_keeps_its_symlink_and_permissions_and_any_save_that_lands_meanwhile() {
        let folder = tempfile::tempdir().unwrap();
        let (file, link) = (folder.path().join("a.psd"), folder.path().join("link.psd"));
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o664)).unwrap();
        symlink(&file, &link).unwrap();
        let replace = |changed: &dyn Fn() -> bool| replace_unchanged(&link, |out| Ok(out.write_all(b"new")?), || Ok(changed()));
        assert!(replace(&|| true).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        // The app saves just after the file was found unchanged.
        let late = replace(&|| {
            write_atomically(&file, |out| Ok(out.write_all(b"saved")?)).unwrap();
            false
        });
        assert_eq!(late, Err(Error::UnsavedChanges));
        assert_eq!(std::fs::read(&file).unwrap(), b"saved");
        replace(&|| false).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert!(link.is_symlink());
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o664);
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2, "nothing is left beside it");
    }
}
