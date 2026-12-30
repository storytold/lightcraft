use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ureq::http::Method;

use crate::connect::{Connect, Intent, hash};
use crate::http::Http;
use crate::links::{Attempt, Links, write_atomically};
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
}

/// One app's connection to Storage Craft and its linked copies.
pub struct Desktop {
    options: Options,
    http: Http,
    links: Links,
    craft_id: Option<String>,
    versioning: bool,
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
        Ok(Self { options, http, links, craft_id: None, versioning: false })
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

    pub fn links(&self) -> &[Link] {
        &self.links.all
    }

    pub fn link(&self, path: &Path) -> Option<&Link> {
        self.links.find(path)
    }

    /// Forgets the link. The local file and Storage Craft keep their contents.
    pub fn unlink(&mut self, path: &Path) -> Result<()> {
        self.links.remove(path)
    }

    pub fn disconnect(&mut self) {
        self.http.token = None;
        self.craft_id = None;
        self.versioning = false;
    }

    /// Open the returned `url` in the system browser, then call [`Self::finish_connect`].
    pub fn begin_connect(&self, intent: Intent) -> Result<Connect> {
        Connect::begin(&self.http.origin, &self.options.app, &self.options.callback, intent)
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
        let me: Me = self.call(Method::GET, "/v1/me", &[], None)?;
        self.versioning = me.versioning;
        self.craft_id = Some(grant.craft_user_id);
        Ok(())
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
        if self.versioning {
            let page: GrantedPage = self.call(Method::GET, "/v1/app-files", &[], None)?;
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
        let known = self
            .links
            .all
            .iter()
            .find(|link| link.file == file.id && link.craft_id == account && link.origin == origin && link.path.exists())
            .cloned();
        let (path, replaced, newer) = match known {
            Some(link) => {
                let (replaced, current) = self.pull(link.clone(), true)?;
                (link.path, replaced, !current)
            }
            None => {
                let folder = self.options.folder.join("files").join(&hash(format!("{account}/{}", file.id).as_bytes())[..16]);
                let path = folder.join(local_name(&file.name));
                self.pull(self.new_link(path.clone(), file)?, false)?;
                (path, true, false)
            }
        };
        let mut opened = Opened { path, replaced, sidecar: None, sidecar_replaced: false, sidecar_outdated: false, newer };
        if sidecar
            && !file.granted
            && let Some(found) = self.find_sidecar(&file.name, file.parent.as_deref())?
        {
            let path = opened.path.with_file_name(local_name(&found.name));
            let link = match self.link(&path) {
                Some(link) if link.file == found.id && path.exists() => link.clone(),
                _ if path.exists() => return Err(Error::UnsavedChanges),
                _ => self.new_link(path.clone(), &found)?,
            };
            let (replaced, current) = self.pull(link, true)?;
            opened.sidecar_replaced = replaced;
            opened.newer |= !current;
            if let Some((photo, outdated)) = self.photo_link(&found.id)? {
                opened.sidecar_outdated = outdated;
                if let Some(link) = self.link(&path).cloned() {
                    self.links.put(Link { photo: Some(photo), ..link })?;
                }
            }
            opened.sidecar = Some(path);
        }
        Ok(opened)
    }

    /// Records that the app saved this copy, so the save is sent later even if
    /// the app closes before [`Self::save`] finishes.
    pub fn note_saved(&mut self, path: &Path) -> Result<bool> {
        let Some(link) = self.link(path) else { return Ok(false) };
        if !link.waiting {
            let link = Link { waiting: true, ..link.clone() };
            self.links.put(link)?;
        }
        Ok(true)
    }

    /// Sends the local file as a new version based on the one it came from.
    pub fn save(&mut self, path: &Path, autosave: bool) -> Result<Saved> {
        let link = self.owned_link(path)?;
        self.upload(link, autosave)
    }

    /// Adds a local file to this app's Storage Craft folder and links it.
    pub fn save_new(&mut self, path: &Path, name: &str) -> Result<()> {
        if self.link(path).is_some_and(|link| !link.file.is_empty()) {
            return self.save(path, false).map(drop);
        }
        self.add(path, name, None).map(drop)
    }

    /// Sends a photo's XMP sidecar and records the photo version it is for.
    pub fn save_sidecar(&mut self, photo: &Path, sidecar: &Path) -> Result<SidecarSaved> {
        let photo = self.owned_link(photo)?;
        let saved = match self.link(sidecar).cloned() {
            Some(link) => {
                self.check_account(&link)?;
                self.upload(link, false)?
            }
            None => {
                let name = file_name(sidecar)?;
                let parent = photo.parent.clone().filter(|_| !photo.granted);
                // Someone else added edits for this photo since it was opened.
                if !photo.granted && self.find_sidecar(&photo.name, parent.as_deref())?.is_some() {
                    return Err(Error::WouldOverwrite);
                }
                self.add(sidecar, &name, parent)?
            }
        };
        let mut link = self.owned_link(sidecar)?;
        // Unchanged edits still belong to the photo version they were made for.
        if saved != Saved::Unchanged || link.photo.is_none() {
            let reference = PhotoRef { file: photo.file, version: photo.version };
            if !photo.granted && self.versioning && !self.link_photo(&link.file, &reference)? {
                return Ok(SidecarSaved { saved, linked: false });
            }
            link.photo = Some(reference);
            self.links.put(link)?;
        }
        Ok(SidecarSaved { saved, linked: !photo.granted && self.versioning })
    }

    /// Downloads a newer version if this copy has no unsent changes. Returns
    /// whether the local file changed.
    pub fn refresh(&mut self, path: &Path) -> Result<Resolved> {
        let link = self.owned_link(path)?;
        let (replaced, current) = self.pull(link, true)?;
        if !current {
            return Err(Error::UnsavedChanges);
        }
        Ok(Resolved { path: path.to_path_buf(), replaced })
    }

    pub fn resolve(&mut self, path: &Path, action: Resolution) -> Result<Resolved> {
        let mut link = self.owned_link(path)?;
        let Some(conflict) = link.conflict.clone() else { return Err(Error::Protocol("there is no conflict to resolve")) };
        // Otherwise the next save would carry unsent edits over the version just chosen.
        if action == Resolution::UseTheirs && Source::open(path)?.sha256 != link.synced {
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
                        self.links.put(link)?;
                    }
                    Resolution::UseTheirs => {
                        self.links.put(link.clone())?;
                        let (replaced, _) = self.pull(link, true)?;
                        return Ok(Resolved { path: path.into(), replaced });
                    }
                    Resolution::KeepBoth => {
                        let copy: Item = self.item(&decision.copy_id.ok_or(Error::Protocol("the copy has no ID"))?)?;
                        link.version = copy.version_id.ok_or(Error::Protocol("the copy has no version"))?;
                        (link.file, link.name, link.parent, link.granted) = (copy.id, copy.name, copy.parent_id, false);
                        self.links.put(link)?;
                    }
                }
                Ok(Resolved { path: path.into(), replaced: false })
            }
            // Apps cannot add files to a workspace that only opened one file to
            // them, so the copy goes to this app's own folder.
            Err(Error::Refused { status: 403, .. }) if action == Resolution::KeepBoth => {
                let original = link.clone();
                let name = copy_name(&link.name);
                self.links.remove(path)?;
                if let Err(error) = self.add(path, &name, None) {
                    self.links.put(original)?;
                    return Err(error);
                }
                self.decide(&original, &conflict, "keep_current")?;
                Ok(Resolved { path: path.into(), replaced: false })
            }
            Err(Error::Refused { status: 409, code, message }) => {
                let item = self.item(&link.file)?;
                let current = item.version_id.ok_or(Error::Protocol("the file has no version"))?;
                link.conflict =
                    (code != "conflict_resolved" && current != conflict.version).then_some(Conflict { version: conflict.version, current });
                self.links.put(link)?;
                Err(Error::Refused { status: 409, code, message })
            }
            Err(error) => Err(error),
        }
    }

    /// Paths whose local contents have not reached Storage Craft, for the
    /// connected account.
    pub fn unsent(&self) -> Vec<PathBuf> {
        let Some(account) = self.craft_id() else { return Vec::new() };
        let origin = self.http.origin.as_str();
        self.links
            .all
            .iter()
            .filter(|link| link.craft_id == account && link.origin == origin && link.can_edit)
            .filter(|link| Source::open(&link.path).is_ok_and(|source| link.waiting || source.sha256 != link.synced))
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

    fn owned_link(&self, path: &Path) -> Result<Link> {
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
            attempt: None,
        })
    }

    fn item(&mut self, id: &str) -> Result<Item> {
        self.call(Method::GET, &format!("/v1/items/{id}"), &[], None)
    }

    /// Downloads the current version unless the copy already has it. Returns
    /// whether the local file changed and whether it now matches the current
    /// version. With `guard`, a copy with unsent changes is left alone.
    fn pull(&mut self, mut link: Link, guard: bool) -> Result<(bool, bool)> {
        let item = self.item(&link.file)?;
        let current = item.version_id.clone().ok_or(Error::Protocol("the file has no version"))?;
        link.name = item.name;
        link.parent = item.parent_id;
        link.can_edit = item.capabilities.can_edit;
        // Someone may have settled the conflict in Storage Craft.
        if link.conflict.is_some() && (item.open_conflicts == Some(0) || current == link.version) {
            link.conflict = None;
        }
        if current == link.version {
            self.links.put(link)?;
            return Ok((false, true));
        }
        if guard && !link.version.is_empty() && (link.conflict.is_some() || Source::open(&link.path)?.sha256 != link.synced) {
            self.links.put(link)?;
            return Ok((false, false));
        }
        let result = self.http.download(&format!("/v1/items/{}/content", link.file));
        let (version, mut body) = self.watch(result)?;
        let version = version.ok_or(Error::Protocol("the download has no version"))?;
        let mut hasher = Sha256::new();
        let mut size = 0;
        write_atomically(&link.path, |out| {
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
            // The app may have saved this copy while the download ran.
            if guard && !link.version.is_empty() && Source::open(&link.path)?.sha256 != link.synced {
                return Err(Error::UnsavedChanges);
            }
            Ok(())
        })?;
        link.version = version;
        link.synced = URL_SAFE_NO_PAD.encode(hasher.finalize());
        (link.waiting, link.conflict, link.attempt) = (false, None, None);
        self.links.put(link)?;
        Ok((true, true))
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

    fn add(&mut self, path: &Path, name: &str, parent: Option<String>) -> Result<Saved> {
        let taken = self.siblings(parent.as_deref())?.into_iter().map(|item| item.name.to_lowercase()).collect::<Vec<_>>();
        let link = Link {
            path: path.into(),
            origin: self.http.origin.to_string(),
            craft_id: self.account()?,
            file: String::new(),
            version: String::new(),
            name: free_name(name, &taken),
            parent,
            granted: false,
            can_edit: true,
            synced: String::new(),
            waiting: true,
            conflict: None,
            photo: None,
            attempt: None,
        };
        self.upload(link, false)
    }

    /// Creates the file, or adds a version based on `link.version`.
    fn upload(&mut self, mut link: Link, autosave: bool) -> Result<Saved> {
        let mut source = Source::open(&link.path)?;
        if source.sha256 == link.synced {
            link.waiting = false;
            self.links.put(link)?;
            return Ok(Saved::Unchanged);
        }
        link.waiting = true;
        let retry = link.attempt.as_ref().is_some_and(|attempt| attempt.sha256 == source.sha256 && attempt.name == link.name);
        if !retry {
            link.attempt = Some(Attempt { key: uuid::Uuid::new_v4().to_string(), sha256: source.sha256.clone(), name: link.name.clone() });
        }
        self.links.put(link.clone())?;
        let mut begun = self.begin(&link, &source, autosave);
        if retry && matches!(&begun, Err(Error::Refused { status: 404 | 409 | 410, code, .. }) if code != "version_limit" && code != "quota_exceeded")
        {
            // The earlier attempt expired, or was sent with different details.
            link.attempt = Some(Attempt { key: uuid::Uuid::new_v4().to_string(), sha256: source.sha256.clone(), name: link.name.clone() });
            self.links.put(link.clone())?;
            begun = self.begin(&link, &source, autosave);
        }
        let upload = begun?;
        let open = upload.status == "open";
        if open {
            self.refuse_overwrite(&mut link, &upload)?;
        }
        let parts = source.size.div_ceil(upload.part_size.max(1));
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
        let conflicted = receipt.outcome.as_deref() == Some("conflict");
        link.conflict = conflicted.then(|| Conflict { version: receipt.version_id.clone(), current: receipt.current_version_id.unwrap_or_default() });
        // Later saves continue from this one, so they replace its conflict.
        (link.file, link.version, link.synced) = (receipt.id, receipt.version_id, source.sha256);
        (link.waiting, link.attempt) = (false, None);
        self.links.put(link)?;
        Ok(if conflicted { Saved::Conflict } else { Saved::Current })
    }

    fn begin(&mut self, link: &Link, source: &Source, autosave: bool) -> Result<Upload> {
        let key = link.attempt.as_ref().map(|attempt| attempt.key.as_str());
        let mut body = json!({ "requestKey": key, "name": link.name, "size": source.size, "mime": mime(&link.name) });
        if link.file.is_empty() {
            body["parentId"] = json!(link.parent);
        } else {
            body["fileId"] = json!(link.file);
            if self.versioning {
                body["baseVersionId"] = json!(link.version);
                body["reason"] = json!(if autosave { "autosave" } else { "manual" });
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
        self.links.put(link.clone())?;
        Err(Error::WouldOverwrite)
    }
}

fn file_name(path: &Path) -> Result<String> {
    Ok(path.file_name().ok_or_else(|| Error::Disk("the file has no name".into()))?.to_string_lossy().into_owned())
}

fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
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
    }
}
