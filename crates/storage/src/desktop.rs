use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ureq::http::Method;

use crate::connect::{AnswerPage, Connect, Intent, hash};
use crate::http::Http;
use crate::links::{Attempt, Links, replace_unchanged, stamp};
use crate::{Conflict, Error, Link, PhotoRef, Result};

/// How an app is registered with Storage Craft, and where its copies live.
#[derive(Clone, Debug)]
pub struct Options {
    pub origin: String,
    /// The app's native registration in `STORAGE_APPS`.
    pub app: String,
    pub callback: String,
    /// Holds `links.json` and the downloaded files.
    pub folder: PathBuf,
    pub page: AnswerPage,
}

/// A file this app can open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteFile {
    pub id: String,
    pub name: String,
    pub version: String,
    pub size: u64,
    pub parent: Option<String>,
    pub can_edit: bool,
    /// In another app's workspace, and opened to this app by the person.
    pub granted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Opened {
    pub path: PathBuf,
    /// `path` has new contents. Reload it if it is already open.
    pub replaced: bool,
    /// The XMP sidecar stored beside a photo, downloaded beside `path`.
    pub sidecar: Option<PathBuf>,
    /// `sidecar` has new contents.
    pub sidecar_replaced: bool,
    /// The sidecar's edits were made for an earlier version of the photo.
    pub sidecar_outdated: bool,
    /// Storage Craft has a newer version, but this copy has unsent changes.
    pub newer: bool,
    /// The person still has to choose between this copy's save and a newer version.
    pub conflict: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Saved {
    /// Storage Craft already has these bytes.
    Unchanged,
    /// This save is now the current version.
    Current,
    /// The save is stored, and someone else's version is still current.
    Conflict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SidecarSaved {
    pub saved: Saved,
    /// Storage Craft records which photo version the edits belong to. False
    /// when the photo is in another app's workspace.
    pub linked: bool,
}

/// What to do with a conflicting save.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution {
    /// Make this computer's version current. The other one stays in history.
    UseMine,
    /// Keep the current version and download it here. Mine stays in history.
    UseTheirs,
    /// Keep both as separate files. This copy continues as the new file.
    KeepBoth,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resolved {
    pub path: PathBuf,
    /// The local file now has different contents, so reload it.
    pub replaced: bool,
    /// Both files are kept, but Storage Craft still asks about the original.
    pub undecided: bool,
}

/// What [`Desktop::pull`] did.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Pulled {
    /// The local file has the current version's contents now.
    Replaced,
    /// The copy already came from the current version.
    Current,
    /// There is a newer version, and the copy has changes of its own.
    Behind,
}

/// One app's connection to Storage Craft and its linked copies.
pub struct Desktop {
    options: Options,
    http: Http,
    links: Links,
    craft_id: Option<String>,
    versioning: bool,
    more: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    name: String,
    #[serde(default)]
    version_id: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    capabilities: Capabilities,
    #[serde(default)]
    open_conflicts: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Capabilities {
    can_edit: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    items: Vec<Item>,
    #[serde(default)]
    next_offset: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Upload {
    id: String,
    status: String,
    part_size: u64,
    #[serde(default)]
    part_digests: std::collections::BTreeMap<u32, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    id: String,
    version_id: String,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    current_version_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Decision {
    current_version_id: String,
    #[serde(default)]
    copy_id: Option<String>,
    #[serde(default)]
    copy_version_id: Option<String>,
}

/// The digests of a local file, taken before anything is sent.
struct Source {
    file: std::fs::File,
    size: u64,
    sha256: String,
}

impl Source {
    fn open(path: &Path) -> Result<Self> {
        let mut file = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let size = std::io::copy(&mut file, &mut hasher)?;
        Ok(Self { file, size, sha256: URL_SAFE_NO_PAD.encode(hasher.finalize()) })
    }

    fn part(&mut self, index: u64, part_size: u64) -> Result<Vec<u8>> {
        let start = index * part_size;
        self.file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        (&mut self.file).take(part_size.min(self.size - start)).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

impl Desktop {
    pub fn new(options: Options) -> Result<Self> {
        let http = Http::new(&options.origin)?;
        let links = Links::open(&options.folder)?;
        Ok(Self { options, http, links, craft_id: None, versioning: false, more: false })
    }

    /// The connected Craft ID.
    pub fn craft_id(&self) -> Option<&str> {
        self.craft_id.as_deref()
    }

    /// The server keeps conflicting saves and lets people open other files to
    /// this app. Known once connected.
    pub fn versioning(&self) -> bool {
        self.versioning
    }

    /// The links as they are on disk now, or as last read if that fails.
    pub(crate) fn current_links(&mut self) -> Vec<Link> {
        let _ = self.links.reload();
        self.links.all.clone()
    }

    pub fn links(&self) -> &[Link] {
        &self.links.all
    }

    pub fn link(&self, path: &Path) -> Option<&Link> {
        self.links.find(path)
    }

    /// Forgets the link, and a photo's sidecar with it. The local files and Storage Craft keep their contents.
    pub fn unlink(&mut self, path: &Path) -> Result<()> {
        self.links.remove(path)
    }

    /// The app moved or renamed these files, each given as from and to. They keep their history.
    pub fn moved(&mut self, moves: &[(PathBuf, PathBuf)]) -> Result<()> {
        self.links.follow(moves)
    }

    pub fn disconnect(&mut self) {
        self.http.token = None;
        self.craft_id = None;
        self.versioning = false;
    }

    /// Open the returned `url` in the system browser, then call [`Self::finish_connect`].
    pub fn begin_connect(&self, intent: Intent) -> Result<Connect> {
        Connect::begin(&self.http.origin, &self.options.app, &self.options.callback, self.options.page.clone(), intent)
    }

    /// Waits for the browser. The access lasts up to an hour and is only kept
    /// in memory.
    pub fn finish_connect(&mut self, connect: Connect, stop: &AtomicBool) -> Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Grant {
            access_token: String,
            craft_user_id: String,
        }
        #[derive(Deserialize)]
        struct Me {
            #[serde(default)]
            versioning: bool,
        }
        let approved = connect.wait(stop)?;
        let body = json!({ "app": self.options.app, "redirect": approved.redirect, "code": approved.code, "verifier": approved.verifier });
        let grant: Grant = self.http.json_with(Method::POST, "/v1/app/token", &[], Some(&body), &[], false)?;
        self.http.token = Some(grant.access_token);
        // A token without its account would send files to the wrong place.
        let me: Me = self.call(Method::GET, "/v1/me", &[], None).inspect_err(|_| self.disconnect())?;
        self.versioning = me.versioning;
        self.craft_id = Some(grant.craft_user_id);
        Ok(())
    }

    /// The last [`Self::files`] left some out.
    pub fn more(&self) -> bool {
        self.more
    }

    /// Up to 100 recent files, or those matching `query`, after any files the
    /// person opened to this app.
    pub fn files(&mut self, query: &str) -> Result<Vec<RemoteFile>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Granted {
            id: String,
            name: String,
            version_id: String,
            size: u64,
            access: String,
        }
        #[derive(Deserialize)]
        struct GrantedPage {
            items: Vec<Granted>,
        }
        let mut files = Vec::new();
        let mut more = false;
        if self.versioning {
            let page: GrantedPage = self.call(Method::GET, "/v1/app-files", &[], None)?;
            // The server lists the newest 200 and has no further pages.
            more = page.items.len() >= 200;
            let wanted = query.trim().to_lowercase();
            files.extend(page.items.into_iter().filter(|file| file.name.to_lowercase().contains(&wanted)).map(|file| RemoteFile {
                id: file.id,
                name: file.name,
                version: file.version_id,
                size: file.size,
                parent: None,
                can_edit: file.access == "write",
                granted: true,
            }));
        }
        let mut params = vec![("view", "recent"), ("limit", "100")];
        if !query.trim().is_empty() {
            params.push(("q", query));
        }
        let page: Page = self.call(Method::GET, "/v1/items", &params, None)?;
        self.more = more || page.next_offset.is_some();
        // The person may also choose a file that is in this app's own folder.
        files.retain(|file: &RemoteFile| !page.items.iter().any(|item| item.id == file.id));
        files.extend(page.items.into_iter().filter_map(|item| {
            Some(RemoteFile {
                version: item.version_id?,
                id: item.id,
                name: item.name,
                size: item.size?,
                parent: item.parent_id,
                can_edit: item.capabilities.can_edit,
                granted: false,
            })
        }));
        Ok(files)
    }

    /// Downloads a file, or brings an existing copy up to date. A copy with
    /// unsent changes is left alone. `sidecar` also fetches a photo's XMP file.
    pub fn open(&mut self, file: &RemoteFile, sidecar: bool) -> Result<Opened> {
        let account = self.account()?;
        let origin = self.http.origin.to_string();
        self.links.reload()?;
        let known = self
            .links
            .all
            .iter()
            .find(|link| link.file == file.id && link.craft_id == account && link.origin == origin && link.path.exists())
            .cloned();
        let link = match known {
            Some(link) => link,
            None => {
                let folder = self.options.folder.join("files").join(&hash(format!("{origin}{account}/{}", file.id).as_bytes())[..16]);
                self.new_link(self.free_path(&folder, &local_name(&file.name), &file.id), file)?
            }
        };
        let path = link.path.clone();
        let pulled = self.pull(link)?;
        let conflict = self.link(&path).is_some_and(|link| link.conflict.is_some());
        let mut opened = Opened {
            path,
            replaced: pulled == Pulled::Replaced,
            sidecar: None,
            sidecar_replaced: false,
            sidecar_outdated: false,
            newer: pulled == Pulled::Behind && !conflict,
            conflict,
        };
        if sidecar
            && !file.granted
            && let Some(found) = self.find_sidecar(&file.name, file.parent.as_deref())?
        {
            // The copy may have another name here than the photo has in Storage Craft.
            let named = opened.path.with_file_name(local_name(&sidecar_name(&file.name, &found.name, &file_name(&opened.path)?)));
            let known = self.links.all.iter().find(|link| {
                link.file == found.id
                    && link.craft_id == account
                    && link.origin == origin
                    && link.path.parent() == opened.path.parent()
                    && link.path.exists()
            });
            let link = match known {
                Some(link) => link.clone(),
                // Edits made here that were never sent.
                None if named.exists() => {
                    opened.newer = true;
                    return Ok(opened);
                }
                None => self.new_link(named, &found)?,
            };
            let path = link.path.clone();
            let pulled = self.pull(link)?;
            let conflict = self.link(&path).is_some_and(|link| link.conflict.is_some());
            opened.sidecar_replaced = pulled == Pulled::Replaced;
            opened.newer |= pulled == Pulled::Behind && !conflict;
            opened.conflict |= conflict;
            if let Some((photo, outdated)) = self.photo_link(&found.id)? {
                // Edits still on their way say it better than what Storage Craft recorded before them.
                let edits = self.link(&path).and_then(|link| link.edits_for.as_ref());
                opened.sidecar_outdated = match (edits, self.link(&opened.path)) {
                    (Some(edits), Some(photo)) => edits.version != photo.version,
                    _ => outdated,
                };
                self.links.update(&path, &found.id, |link| link.photo = Some(photo))?;
            }
            opened.sidecar = Some(path);
        }
        Ok(opened)
    }

    /// Records that the app saved this copy, so the save is sent later even if
    /// the app closes before [`Self::save`] finishes. False when it is not linked.
    pub fn note_saved(&mut self, path: &Path) -> Result<bool> {
        self.links.note(path)
    }

    /// Records that the app saved a photo's sidecar, and which photo version the edits were made for (`None`: the one
    /// here now). Works signed out, and lasts until the edits are sent. False when the photo is not linked.
    pub fn note_sidecar(&mut self, photo: &Path, sidecar: &Path, version: Option<String>) -> Result<bool> {
        self.links.note_sidecar(photo, sidecar, version)
    }

    /// Sends the local file as a new version based on the one it came from.
    pub fn save(&mut self, path: &Path, autosave: bool) -> Result<Saved> {
        let link = self.owned_link(path)?;
        if link.edits_for.is_some() {
            return Ok(self.send_sidecar(path)?.saved);
        }
        if link.file.is_empty() {
            return self.save_new(path, &link.name);
        }
        if !link.can_edit {
            return Err(Error::ViewOnly);
        }
        self.upload(link, autosave)
    }

    /// Adds a local file to this app's Storage Craft folder and links it.
    pub fn save_new(&mut self, path: &Path, name: &str) -> Result<Saved> {
        self.links.reload()?;
        let Some(link) = self.link(path).cloned() else { return self.add(path, name, None, None) };
        if !link.file.is_empty() {
            return self.save(path, false);
        }
        // An earlier try did not finish.
        if self.check_account(&link).is_err() {
            return self.add(path, name, None, None);
        }
        match self.upload(link, false) {
            Err(Error::Refused { status: 409, code, .. }) if !is_limit(&code) => self.add(path, name, None, None),
            result => result,
        }
    }

    /// Adds this copy as a separate file and links it to that one instead.
    pub fn save_separately(&mut self, path: &Path) -> Result<Saved> {
        let link = self.owned_link(path)?;
        self.fork(link)
    }

    /// Sends a photo's XMP sidecar and records the photo version it is for.
    pub fn save_sidecar(&mut self, photo: &Path, sidecar: &Path) -> Result<SidecarSaved> {
        self.links.reload()?;
        if self.link(sidecar).is_none_or(|link| link.edits_for.is_none()) && !self.note_sidecar(photo, sidecar, None)? {
            return Err(Error::NotLinked);
        }
        self.send_sidecar(sidecar)
    }

    /// Sends what [`Self::note_sidecar`] recorded. A step that fails stays recorded for the next try.
    fn send_sidecar(&mut self, path: &Path) -> Result<SidecarSaved> {
        let mut link = self.owned_link(path)?;
        if !link.can_edit {
            return Err(Error::ViewOnly);
        }
        let photo = self
            .links
            .all
            .iter()
            .find(|photo| link.photo_id() == Some(&photo.file) && photo.craft_id == link.craft_id && photo.origin == link.origin)
            .cloned();
        let shared = self.versioning && photo.as_ref().is_some_and(|photo| !photo.granted);
        let edits = link.edits_for.clone();
        let saved = if link.file.is_empty() && link.attempt.is_none() {
            let photo = photo.as_ref().ok_or(Error::NotLinked)?;
            if !photo.granted {
                link.parent.clone_from(&photo.parent);
                // Someone else added edits for this photo since it was opened.
                if self.find_sidecar(&photo.name, photo.parent.as_deref())?.is_some() {
                    return Err(Error::WouldOverwrite);
                }
            }
            link.name = self.untaken(&link.name, link.parent.as_deref())?;
            self.upload(link, false)?
        } else if link.waiting {
            let first = link.file.is_empty();
            match self.upload(link, false) {
                // Someone else's file took the name since. The next try looks at it.
                Err(Error::Refused { status: 409, code, message }) if first && !is_limit(&code) => {
                    self.links.update(path, "", |link| link.attempt = None)?;
                    return Err(Error::Refused { status: 409, code, message });
                }
                result => result?,
            }
        } else {
            Saved::Unchanged
        };
        let Some(noted) = edits else { return Ok(SidecarSaved { saved, linked: shared }) };
        // Another window may have unlinked it while it was sent.
        let Some(file) = self.link(path).map(|link| link.file.clone()).filter(|file| !file.is_empty()) else {
            return Ok(SidecarSaved { saved, linked: false });
        };
        let mut reference = noted.clone();
        if reference.version.is_empty() {
            reference.version = photo.map(|photo| photo.version).unwrap_or_default();
        }
        let linked = shared && self.link_photo(&file, &reference)?;
        if shared && !linked {
            reference.version.clear();
        }
        self.links.update(path, &file, |link| {
            link.photo = Some(reference);
            // A save made meanwhile in another window has its own.
            if link.edits_for.as_ref() == Some(&noted) {
                link.edits_for = None;
            }
        })?;
        Ok(SidecarSaved { saved, linked })
    }

    /// Downloads a newer version if this copy has no unsent changes. Returns
    /// whether the local file changed.
    pub fn refresh(&mut self, path: &Path) -> Result<Resolved> {
        let link = self.owned_link(path)?;
        let pulled = self.pull(link)?;
        if pulled == Pulled::Behind || has_unsent(&self.owned_link(path)?)? {
            return Err(Error::UnsavedChanges);
        }
        Ok(Resolved { path: path.into(), replaced: pulled == Pulled::Replaced, undecided: false })
    }

    pub fn resolve(&mut self, path: &Path, action: Resolution) -> Result<Resolved> {
        let mut link = self.owned_link(path)?;
        let file = link.file.clone();
        let Some(conflict) = link.conflict.clone() else { return Err(Error::Protocol("there is no conflict to resolve")) };
        // Otherwise the next save would carry unsent edits over the version just chosen.
        if action == Resolution::UseTheirs && has_unsent(&link)? {
            return Err(Error::UnsavedChanges);
        }
        let name = match action {
            Resolution::UseMine => "make_current",
            Resolution::UseTheirs => "keep_current",
            Resolution::KeepBoth => "save_as_copy",
        };
        match self.decide(&link, &conflict, name) {
            Ok(decision) => {
                link.conflict = None;
                match action {
                    Resolution::UseMine => {
                        link.version = decision.current_version_id;
                        self.keep(&file, &link)?;
                    }
                    Resolution::UseTheirs => {
                        self.keep(&file, &link)?;
                        return match self.pull(link)? {
                            Pulled::Behind => Err(Error::UnsavedChanges),
                            pulled => Ok(Resolved { path: path.into(), replaced: pulled == Pulled::Replaced, undecided: false }),
                        };
                    }
                    Resolution::KeepBoth => {
                        link.file = decision.copy_id.ok_or(Error::Protocol("the copy has no ID"))?;
                        // Not whatever is current by the time of the next save: that may be someone else's.
                        link.version = decision.copy_version_id.ok_or(Error::Protocol("the copy has no version"))?;
                        (link.granted, link.attempt) = (false, None);
                        self.keep(&file, &link)?;
                        // The copy exists either way, so a failure here only leaves the old name.
                        if let Ok(item) = self.item(&link.file) {
                            (link.name, link.parent) = (item.name, item.parent_id);
                            self.keep(&link.file, &link)?;
                        }
                    }
                }
                Ok(Resolved { path: path.into(), replaced: false, undecided: false })
            }
            // Apps cannot add files to a workspace that only opened one file to
            // them, so the copy goes to this app's own folder.
            Err(Error::Refused { status: 403, .. }) if action == Resolution::KeepBoth => {
                self.fork(link.clone())?;
                let undecided = self.decide(&link, &conflict, "keep_current").is_err();
                Ok(Resolved { path: path.into(), replaced: false, undecided })
            }
            Err(Error::Refused { status: 409, code, message }) => {
                let item = self.item(&link.file)?;
                let current = item.version_id.ok_or(Error::Protocol("the file has no version"))?;
                link.conflict =
                    (code != "conflict_resolved" && current != conflict.version).then_some(Conflict { version: conflict.version, current });
                self.keep(&file, &link)?;
                Err(Error::Refused { status: 409, code, message })
            }
            Err(error) => Err(error),
        }
    }

    /// Paths with a save of the person's that has not reached Storage Craft,
    /// for the connected account.
    pub fn unsent(&self) -> Vec<PathBuf> {
        let Some(account) = self.craft_id() else { return Vec::new() };
        let origin = self.http.origin.as_str();
        self.links
            .all
            .iter()
            .filter(|link| link.craft_id == account && link.origin == origin)
            .filter(|link| link.is_unsent() && link.can_edit && link.path.exists())
            .map(|link| link.path.clone())
            .collect()
    }

    fn call<T: serde::de::DeserializeOwned>(&mut self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<T> {
        let result = self.http.json(method, path, query, body);
        self.watch(result)
    }

    /// Drops an expired or revoked sign-in.
    fn watch<T>(&mut self, result: Result<T>) -> Result<T> {
        if matches!(result, Err(Error::SignIn)) {
            self.disconnect();
        }
        result
    }

    fn account(&self) -> Result<String> {
        self.craft_id.clone().ok_or(Error::SignIn)
    }

    fn check_account(&self, link: &Link) -> Result<()> {
        if link.craft_id != self.account()? || link.origin != self.http.origin.as_str() {
            return Err(Error::OtherAccount);
        }
        Ok(())
    }

    fn owned_link(&mut self, path: &Path) -> Result<Link> {
        self.links.reload()?;
        let link = self.link(path).cloned().ok_or(Error::NotLinked)?;
        self.check_account(&link)?;
        Ok(link)
    }

    fn new_link(&self, path: PathBuf, file: &RemoteFile) -> Result<Link> {
        Ok(Link {
            path,
            origin: self.http.origin.to_string(),
            craft_id: self.account()?,
            file: file.id.clone(),
            version: String::new(),
            name: file.name.clone(),
            parent: file.parent.clone(),
            granted: file.granted,
            can_edit: file.can_edit,
            synced: String::new(),
            waiting: false,
            conflict: None,
            photo: None,
            edits_for: None,
            attempt: None,
        })
    }

    /// Stores what a transfer changed in the link that led to `file`, unless it was unlinked meanwhile.
    fn keep(&mut self, file: &str, link: &Link) -> Result<()> {
        self.keep_sent(file, link, None)
    }

    /// [`Self::keep`] after the upload `key`.
    fn keep_sent(&mut self, file: &str, link: &Link, key: Option<&str>) -> Result<()> {
        self.links.update_sent(&link.path, file, key, |old| {
            *old = Link { path: old.path.clone(), photo: old.photo.take(), edits_for: old.edits_for.take(), ..link.clone() };
        })?;
        Ok(())
    }

    fn item(&mut self, id: &str) -> Result<Item> {
        self.call(Method::GET, &format!("/v1/items/{id}"), &[], None)
    }

    /// A name in `folder` that no other local copy uses.
    fn free_path(&self, folder: &Path, name: &str, file: &str) -> PathBuf {
        let (stem, extension) = split(name);
        std::iter::once(name.to_owned())
            .chain((2..).map(|count| format!("{stem} ({count}){extension}")))
            .map(|name| folder.join(name))
            .find(|path| !path.exists() && self.link(path).is_none_or(|link| link.file == file))
            .unwrap_or_default()
    }

    /// Downloads the current version unless the copy already has it. A copy
    /// with unsent changes is left alone.
    fn pull(&mut self, mut link: Link) -> Result<Pulled> {
        let new = self.link(&link.path).is_none_or(|known| known.file != link.file);
        let item = self.item(&link.file)?;
        let current = item.version_id.clone().ok_or(Error::Protocol("the file has no version"))?;
        link.name = item.name;
        link.parent = item.parent_id;
        link.can_edit = item.capabilities.can_edit;
        // Someone may have settled the conflict in Storage Craft.
        let settled = link.conflict.is_some() && (item.open_conflicts == Some(0) || current == link.version);
        if settled {
            link.conflict = None;
        }
        // Only what was asked for here: another window may have saved the copy meanwhile.
        self.links.update(&link.path, &link.file, |old| {
            (old.name, old.parent, old.can_edit) = (link.name.clone(), link.parent.clone(), link.can_edit);
            if settled {
                old.conflict = None;
            }
        })?;
        if current == link.version && link.path.exists() {
            return Ok(Pulled::Current);
        }
        if link.conflict.is_some() || has_unsent(&link)? {
            return Ok(Pulled::Behind);
        }
        let result = self.http.download(&format!("/v1/items/{}/content", link.file), item.size.unwrap_or_default());
        let (version, mut body) = self.watch(result)?;
        let version = version.ok_or(Error::Protocol("the download has no version"))?;
        let mut hasher = Sha256::new();
        let mut size = 0;
        let receive = |out: &mut dyn std::io::Write| {
            let mut buffer = vec![0u8; 256 * 1024];
            loop {
                let count = body.read(&mut buffer).map_err(|error| Error::Offline(error.to_string()))?;
                if count == 0 {
                    break;
                }
                hasher.update(&buffer[..count]);
                out.write_all(&buffer[..count])?;
                size += count as u64;
            }
            // A dropped connection must not replace the file with part of it.
            if version == current && item.size.is_some_and(|expected| expected != size) {
                return Err(Error::Offline("the download stopped early".into()));
            }
            Ok(())
        };
        // The app may have saved this copy while the download ran.
        let links = &mut self.links;
        replace_unchanged(&link.path, receive, || {
            links.reload()?;
            if !new && links.find(&link.path).is_none_or(|known| known.file != link.file) {
                return Err(Error::Disk("it was moved or unlinked while the new version was downloaded".into()));
            }
            has_unsent(&link)
        })?;
        link.version = version;
        link.synced = URL_SAFE_NO_PAD.encode(hasher.finalize());
        (link.waiting, link.conflict, link.attempt) = (false, None, None);
        if new {
            self.links.put(link)?;
        } else {
            self.keep(&link.file, &link)?;
            // Edits that came from Storage Craft have their photo version there.
            self.links.update(&link.path, &link.file, |link| link.edits_for = None)?;
        }
        Ok(Pulled::Replaced)
    }

    fn siblings(&mut self, parent: Option<&str>) -> Result<Vec<Item>> {
        let mut found = Vec::new();
        let mut offset = String::from("0");
        loop {
            let mut params = vec![("view", "files"), ("limit", "100"), ("offset", offset.as_str())];
            params.extend(parent.map(|parent| ("parent", parent)));
            let page: Page = self.call(Method::GET, "/v1/items", &params, None)?;
            found.extend(page.items);
            match page.next_offset {
                Some(next) => offset = next.to_string(),
                None => return Ok(found),
            }
        }
    }

    /// `photo.xmp` or `photo.arw.xmp` beside `photo.arw`.
    fn find_sidecar(&mut self, photo: &str, parent: Option<&str>) -> Result<Option<RemoteFile>> {
        let full = format!("{photo}.xmp").to_lowercase();
        let stem = format!("{}.xmp", Path::new(photo).file_stem().unwrap_or_default().to_string_lossy()).to_lowercase();
        let mut found = self
            .siblings(parent)?
            .into_iter()
            .filter(|item| item.version_id.is_some())
            .filter(|item| [&full, &stem].contains(&&item.name.to_lowercase()))
            .collect::<Vec<_>>();
        found.sort_by_key(|item| item.name.to_lowercase() != full);
        Ok(found.into_iter().next().map(|item| RemoteFile {
            version: item.version_id.unwrap_or_default(),
            id: item.id,
            name: item.name,
            size: item.size.unwrap_or_default(),
            parent: item.parent_id,
            can_edit: item.capabilities.can_edit,
            granted: false,
        }))
    }

    /// The photo version recorded for a sidecar, and whether the photo has a newer one.
    fn photo_link(&mut self, sidecar: &str) -> Result<Option<(PhotoRef, bool)>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PhotoLink {
            photo_id: String,
            photo_version_id: String,
            matches_current_photo: bool,
        }
        match self.call::<PhotoLink>(Method::GET, &format!("/v1/items/{sidecar}/photo-link"), &[], None) {
            Ok(link) => Ok(Some((PhotoRef { file: link.photo_id, version: link.photo_version_id }, !link.matches_current_photo))),
            Err(Error::Refused { status: 404, .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn link_photo(&mut self, sidecar: &str, photo: &PhotoRef) -> Result<bool> {
        let body = json!({ "photoId": photo.file, "photoVersionId": photo.version });
        match self.call::<Value>(Method::PUT, &format!("/v1/items/{sidecar}/photo-link"), &[], Some(&body)) {
            Ok(_) => Ok(true),
            Err(Error::Refused { status: 400 | 403 | 404 | 409, .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn decide(&mut self, link: &Link, conflict: &Conflict, action: &str) -> Result<Decision> {
        let path = format!("/v1/items/{}/versions/{}/resolve", link.file, conflict.version);
        self.call(Method::POST, &path, &[], Some(&json!({ "action": action, "currentVersion": conflict.current })))
    }

    fn add(&mut self, path: &Path, name: &str, parent: Option<String>, attempt: Option<Attempt>) -> Result<Saved> {
        let name = match &attempt {
            Some(attempt) => attempt.name.clone(),
            None => self.untaken(name, parent.as_deref())?,
        };
        std::fs::File::open(path)?;
        let link = Link {
            path: path.into(),
            origin: self.http.origin.to_string(),
            craft_id: self.account()?,
            file: String::new(),
            version: String::new(),
            name,
            parent,
            granted: false,
            can_edit: true,
            synced: String::new(),
            waiting: true,
            conflict: None,
            photo: None,
            edits_for: None,
            attempt,
        };
        self.links.put(link.clone())?;
        self.upload(link, false)
    }

    /// `name`, or a numbered one if the folder has it already.
    fn untaken(&mut self, name: &str, parent: Option<&str>) -> Result<String> {
        let taken = self.siblings(parent)?.into_iter().map(|item| item.name.to_lowercase()).collect::<Vec<_>>();
        Ok(free_name(name, &taken))
    }

    /// Continues this copy as a new file in this app's folder. The link stays
    /// as it was if that fails, and remembers the attempt.
    fn fork(&mut self, original: Link) -> Result<Saved> {
        let path = original.path.clone();
        let attempt = original.attempt.clone().filter(|attempt| attempt.name != original.name);
        let result = self.add(&path, &copy_name(&original.name), None, attempt);
        if result.is_err() {
            let attempt = self.link(&path).and_then(|link| link.attempt.clone());
            self.keep("", &Link { attempt, ..original })?;
        }
        result
    }

    /// The answer to an earlier upload may have been lost. If it finished, the
    /// next save continues from it; otherwise its reserved space is returned. The attempt stays when its fate is unknown.
    fn settle(&mut self, link: &mut Link) -> Result<()> {
        let Some(attempt) = link.attempt.clone() else { return Ok(()) };
        let upload = match self.begin(link, &attempt) {
            Ok(upload) => upload,
            Err(Error::Refused { .. }) => return Ok(()),
            Err(error) => return Err(error),
        };
        if upload.status == "open" {
            let _ = self.http.json::<Value>(Method::DELETE, &format!("/v1/uploads/{}", upload.id), &[], None);
            link.attempt = None;
            return Ok(());
        }
        let receipt: Receipt = self.call(Method::POST, &format!("/v1/uploads/{}/complete", upload.id), &[], None)?;
        accept(link, receipt, attempt.sha256);
        Ok(())
    }

    /// Creates the file, or adds a version based on `link.version`.
    fn upload(&mut self, mut link: Link, autosave: bool) -> Result<Saved> {
        let mut source = Source::open(&link.path)?;
        // The file that the stored link leads to, which the first upload of a new one changes.
        let mut file = link.file.clone();
        if source.sha256 == link.synced && link.attempt.is_none() {
            link.waiting = false;
            self.keep(&file, &link)?;
            return Ok(Saved::Unchanged);
        }
        link.waiting = true;
        self.keep(&file, &link)?;
        let new_attempt = |link: &Link| Attempt {
            key: uuid::Uuid::new_v4().to_string(),
            sha256: source.sha256.clone(),
            name: link.name.clone(),
            size: source.size,
            autosave,
        };
        let retry = link.attempt.as_ref().is_some_and(|attempt| attempt.sha256 == source.sha256 && attempt.name == link.name);
        if !retry {
            self.settle(&mut link)?;
            // Contents that were put back count as unchanged only once no other upload can have replaced them.
            if source.sha256 == link.synced && link.attempt.is_none() {
                link.waiting = false;
                self.keep(&file, &link)?;
                return Ok(if link.conflict.is_some() { Saved::Conflict } else { Saved::Unchanged });
            }
            link.waiting = true;
            link.attempt = Some(new_attempt(&link));
        }
        self.keep(&file, &link)?;
        file.clone_from(&link.file);
        let mut begun = self.begin_current(&link);
        if retry && matches!(&begun, Err(Error::Refused { status: 404 | 409 | 410, code, .. }) if !is_limit(code)) {
            // The earlier attempt expired, or was sent with different details.
            link.attempt = Some(new_attempt(&link));
            self.keep(&file, &link)?;
            begun = self.begin_current(&link);
        }
        let upload = begun?;
        if upload.part_size == 0 {
            return Err(Error::Protocol("the upload has no part size"));
        }
        let open = upload.status == "open";
        if open {
            self.refuse_overwrite(&mut link, &upload)?;
        }
        let parts = source.size.div_ceil(upload.part_size);
        let mut digests = String::new();
        let mut hasher = Sha256::new();
        for index in 0..parts {
            let bytes = source.part(index, upload.part_size)?;
            let digest = hash(&bytes);
            hasher.update(&bytes);
            let number = u32::try_from(index + 1).map_err(|_| Error::Protocol("too many parts"))?;
            if open && upload.part_digests.get(&number) != Some(&digest) {
                let sent = self.http.put(&format!("/v1/uploads/{}/parts/{number}", upload.id), &bytes);
                self.watch(sent)?;
            }
            digests.push_str(&digest);
        }
        // The app saved again while this was being sent. Its next save sends the newer bytes.
        if URL_SAFE_NO_PAD.encode(hasher.finalize()) != source.sha256 {
            return Err(Error::Disk("it changed while it was being sent".into()));
        }
        let receipt: Receipt = if self.versioning {
            let digest = hash(format!("storage-craft:upload-source:v1:{digests}").as_bytes());
            let path = format!("/v1/uploads/{}/complete-verified", upload.id);
            let result = self.http.json_with(Method::POST, &path, &[], None, &[("x-storage-upload-source-digest", &digest)], true);
            self.watch(result)?
        } else {
            if open {
                self.refuse_overwrite(&mut link, &upload)?;
            }
            self.call(Method::POST, &format!("/v1/uploads/{}/complete", upload.id), &[], None)?
        };
        let key = link.attempt.as_ref().map(|attempt| attempt.key.clone());
        accept(&mut link, receipt, source.sha256);
        let saved = if link.conflict.is_some() { Saved::Conflict } else { Saved::Current };
        self.keep_sent(&file, &link, key.as_deref())?;
        Ok(saved)
    }

    fn begin_current(&mut self, link: &Link) -> Result<Upload> {
        let attempt = link.attempt.as_ref().ok_or(Error::Protocol("there is no upload to begin"))?;
        self.begin(link, attempt)
    }

    fn begin(&mut self, link: &Link, attempt: &Attempt) -> Result<Upload> {
        let mut body = json!({ "requestKey": attempt.key, "name": attempt.name, "size": attempt.size, "mime": mime(&attempt.name) });
        if link.file.is_empty() {
            body["parentId"] = json!(link.parent);
        } else {
            body["fileId"] = json!(link.file);
            if self.versioning {
                body["baseVersionId"] = json!(link.version);
                body["reason"] = json!(if attempt.autosave { "autosave" } else { "manual" });
            }
        }
        self.call(Method::POST, "/v1/uploads", &[], Some(&body))
    }

    /// A server without versioning would replace the current version whatever
    /// this save is based on, so check before sending and before finishing.
    fn refuse_overwrite(&mut self, link: &mut Link, upload: &Upload) -> Result<()> {
        if self.versioning || link.file.is_empty() || self.item(&link.file)?.version_id.as_deref() == Some(&link.version) {
            return Ok(());
        }
        // The reservation would hold the owner's space for a day.
        let _ = self.http.json::<Value>(Method::DELETE, &format!("/v1/uploads/{}", upload.id), &[], None);
        link.attempt = None;
        self.keep(&link.file, link)?;
        Err(Error::WouldOverwrite)
    }
}

/// Later saves continue from this one, so they replace its conflict.
fn accept(link: &mut Link, receipt: Receipt, sha256: String) {
    link.conflict = (receipt.outcome.as_deref() == Some("conflict"))
        .then(|| Conflict { version: receipt.version_id.clone(), current: receipt.current_version_id.unwrap_or_default() });
    (link.file, link.version, link.synced) = (receipt.id, receipt.version_id, sha256);
    (link.waiting, link.attempt) = (false, None);
}

/// Whether the local file differs from the version it came from. A missing file
/// has nothing to lose. One written while it was read counts as changed.
pub(crate) fn has_unsent(link: &Link) -> Result<bool> {
    if !link.path.try_exists()? {
        return Ok(false);
    }
    let before = stamp(&link.path)?;
    Ok(Source::open(&link.path)?.sha256 != link.synced || stamp(&link.path)? != before)
}

/// The refusals that a new request key cannot change.
fn is_limit(code: &str) -> bool {
    matches!(code, "version_limit" | "quota_exceeded")
}

pub(crate) fn file_name(path: &Path) -> Result<String> {
    Ok(path.file_name().ok_or_else(|| Error::Disk("the file has no name".into()))?.to_string_lossy().into_owned())
}

/// The name `sidecar` gets when its photo `from` is called `to`: `a.xmp` becomes `b.xmp`, and `a.arw.xmp` `b.arw.xmp`.
pub fn sidecar_name(from: &str, sidecar: &str, to: &str) -> String {
    let (stem, extension) = split(sidecar);
    let to = if stem.to_lowercase() == from.to_lowercase() { to } else { split(to).0 };
    format!("{to}{extension}")
}

fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        // Anything longer is part of the name, not a file type.
        Some(dot) if dot > 0 && name.len() - dot <= 32 => name.split_at(dot),
        _ => (name, ""),
    }
}

fn copy_name(name: &str) -> String {
    let (stem, extension) = split(name);
    format!("{stem} (my version){extension}")
}

fn free_name(name: &str, taken: &[String]) -> String {
    let (stem, extension) = split(name);
    std::iter::once(name.to_owned())
        .chain((2..).map(|count| format!("{stem} ({count}){extension}")))
        .find(|name| !taken.contains(&name.to_lowercase()))
        .unwrap_or_default()
}

/// The stored name made safe as a file name on every desktop system.
fn local_name(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).trim_start();
    let (stem, extension) = split(cleaned);
    let device = stem.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.len() == 4 && (device.starts_with("COM") || device.starts_with("LPT")) && device.ends_with(|c: char| c.is_ascii_digit()));
    let mut end = stem.len().min(180);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let short = &stem[..end];
    match (reserved, short.is_empty() || short.starts_with('.')) {
        (true, _) | (_, true) => format!("_{short}{extension}"),
        _ => format!("{short}{extension}"),
    }
}

fn mime(name: &str) -> &'static str {
    match split(name).1.to_ascii_lowercase().as_str() {
        ".psd" | ".psb" => "image/vnd.adobe.photoshop",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".png" => "image/png",
        ".tif" | ".tiff" => "image/tiff",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".xmp" => "application/rdf+xml",
        ".pdf" => "application/pdf",
        ".svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names_stay_inside_their_folder_on_every_system() {
        for name in ["../../etc/passwd", "a/b\\c.psd", "..", "", "CON.psd", "nul", "x:y.jpg", ".hidden", "trailing. "] {
            let local = local_name(name);
            assert_eq!(Path::new(&local).components().count(), 1, "{name} became {local}");
            assert!(!local.starts_with('.') && !local.contains(['/', '\\', ':']), "{name} became {local}");
            assert!(!["con.psd", "nul"].contains(&local.to_lowercase().as_str()));
        }
        assert_eq!(local_name("Été 1.psd"), "Été 1.psd");
        assert!(local_name(&"é".repeat(400)).len() < 200);
        assert!(local_name(&format!("a.{}", "b".repeat(300))).len() < 200);
    }
}
