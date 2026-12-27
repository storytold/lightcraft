//! The lens profiles a person chose by hand for a lens their files don't name (issue #1049), kept so the next photo
//! of the same camera and lens gets the same profile without a choice.
//!
//! A Nikon DSLR records only the lens specification ("24-70mm f/2.8"), which fits several lenses, so the database
//! lookup can't pick one ([`crate::lens_profiles::lookup`]). After a hand choice for such a photo
//! ([`crate::cmd`]'s `photo.chooseLensProfile`), the camera, the specification and the profile's name are saved in
//! [`FILE`] in the settings folder; a later lookup of a photo with no lens name asks [`get`] before it gives up.
//! Nothing here touches the catalog, so it needs no format change.
//!
//! The key is [`LensKey`], an enum so a stronger key (a lens identifier from a file that has one) can be added in
//! front of the specification without changing the file's meaning: unknown keys in a file are skipped.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};

use serde::{Deserialize, Serialize};

/// The file in the settings folder.
pub const FILE: &str = "lens-choices.json";
/// The file the processes sharing [`FILE`] lock while they change it.
const LOCK_FILE: &str = "lens-choices.lock";

/// The largest file read, and the most choices kept: a person chooses for a handful of lenses.
const MAX_BYTES: u64 = 1 << 20;
const MAX_CHOICES: usize = 2000;
/// Why a choice past [`MAX_BYTES`] or [`MAX_CHOICES`] isn't remembered.
const FULL: &str = "no more lens choices can be remembered (Settings → General → Lens profiles forgets them)";

/// What a remembered choice is for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "camelCase")]
pub enum LensKey {
    /// A file that names no lens model, only the specification the library shows as its lens
    /// ("24.0-70.0 mm f/2.8"), taken with `camera` (the make and model as the library shows them, lower case).
    Spec { camera: String, lens: String },
}

impl LensKey {
    /// The key for a photo of `camera` whose lens field `lens` the library made from a specification; `None` for a
    /// photo whose file names its lens, which a hand choice is not remembered for.
    pub fn spec(camera: &str, lens: &str) -> Option<LensKey> {
        let lens = lens.trim();
        crate::lens_profiles::spec_of(lens)?;
        let camera = camera.trim().to_lowercase();
        (!camera.is_empty()).then(|| LensKey::Spec { camera, lens: lens.to_string() })
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    key: serde_json::Value,
    profile: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    choices: Vec<Entry>,
}

/// The choices, by key to the profile's name ([`crate::lens_profiles::choices`] lists the names).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    map: BTreeMap<LensKey, String>,
}

impl Memory {
    pub fn get(&self, key: &LensKey) -> Option<&str> {
        self.map.get(key).map(String::as_str)
    }

    /// Keeps `profile` for `key`; whether that changed anything. A new key past [`MAX_CHOICES`] is refused: `Err` says
    /// so, and nothing changes.
    pub fn insert(&mut self, key: LensKey, profile: &str) -> Result<bool, String> {
        let profile = profile.trim();
        if profile.is_empty() {
            return Ok(false);
        }
        if !self.map.contains_key(&key) && self.map.len() >= MAX_CHOICES {
            return Err(FULL.to_string());
        }
        Ok(self.map.insert(key, profile.to_string()).as_deref() != Some(profile))
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn clear(&mut self) -> usize {
        let n = self.map.len();
        self.map.clear();
        n
    }

    /// Identity of what is remembered, 0 for nothing: it enters the stamp of a lookup that found no profile
    /// ([`crate::lens_profiles::stamp`]), so such files are read again when a choice is added or forgotten.
    pub fn digest(&self) -> u64 {
        if self.map.is_empty() {
            return 0;
        }
        let mut h = lightcraft_preview::Hasher128::new();
        h.str("lens-memory-v1").u64(self.map.len() as u64);
        for (LensKey::Spec { camera, lens }, profile) in &self.map {
            h.str(camera).str(lens).str(profile);
        }
        (h.finish().0 as u64).max(1)
    }

    fn from_bytes(bytes: &[u8]) -> Result<Memory, serde_json::Error> {
        let saved: Saved = serde_json::from_slice(bytes)?;
        let mut memory = Memory::default();
        for e in saved.choices {
            // a key this version doesn't know (a newer one wrote it) is skipped, and kept out of what is saved next
            if let Ok(key) = serde_json::from_value::<LensKey>(e.key) {
                // (a file edited by hand may hold more than are kept: the rest is left out)
                let _ = memory.insert(key, &e.profile);
            }
        }
        Ok(memory)
    }

    fn to_bytes(&self) -> Vec<u8> {
        let choices = self.map.iter().filter_map(|(k, p)| Some(Entry { key: serde_json::to_value(k).ok()?, profile: p.clone() })).collect();
        serde_json::to_vec_pretty(&Saved { choices }).unwrap_or_default()
    }

    /// What `dir` holds; nothing when the file is missing, and an error saying why when it can't be read, is larger than
    /// [`MAX_BYTES`] or isn't what [`Memory::save`] writes.
    fn try_load(dir: &Path) -> Result<Memory, String> {
        let path = dir.join(FILE);
        let mut bytes = Vec::new();
        match std::fs::File::open(&path).and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes)) {
            Ok(_) if bytes.len() as u64 > MAX_BYTES => Err(format!("lens choices {}: larger than {MAX_BYTES} bytes", path.display())),
            Ok(_) => Memory::from_bytes(&bytes).map_err(|e| format!("lens choices {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Memory::default()),
            Err(e) => Err(format!("lens choices {}: {e}", path.display())),
        }
    }

    /// What `dir` holds, for a start: nothing when the file is missing, and nothing (with the reason logged) when it
    /// can't be read. A change to the choices doesn't use this ([`update`]): it must not replace a file it couldn't read.
    pub fn load(dir: &Path) -> Memory {
        Memory::try_load(dir).unwrap_or_else(|e| {
            log::warn!("{e}; ignored");
            Memory::default()
        })
    }

    /// Writes the choices to `dir`, replacing the file whole.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        lightcraft_catalog::safe_file::write_atomic(&dir.join(FILE), &self.to_bytes())
    }
}

struct State {
    dir: Option<PathBuf>,
    memory: Memory,
}

static STATE: RwLock<State> = RwLock::new(State { dir: None, memory: Memory { map: BTreeMap::new() } });

/// Keep the choices in the settings folder `dir` and read what it holds; without one (tests, sessions with no file
/// system) they last for the process. Hosts with a file system call it where they select the lens database
/// ([`crate::config`]).
pub fn use_dir(dir: Option<PathBuf>) {
    let memory = dir.as_deref().map(Memory::load).unwrap_or_default();
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    *s = State { dir, memory };
    drop(s);
    crate::lens_profiles::note_choices_changed(false);
}

/// The profile remembered for `key`.
pub fn get(key: &LensKey) -> Option<String> {
    STATE.read().unwrap_or_else(PoisonError::into_inner).memory.get(key).map(str::to_string)
}

/// `change` applied to a copy of `latest`: the result, and whether it changed anything. What is saved must be read
/// back, so a change that would make the file larger than [`Memory::load`] reads is refused too: `latest` stays, and
/// the `Err` says why.
fn apply(latest: &Memory, change: impl FnOnce(&mut Memory) -> Result<bool, String>) -> (Memory, Result<bool, String>) {
    let mut next = latest.clone();
    match change(&mut next) {
        Ok(true) if next.to_bytes().len() as u64 > MAX_BYTES => (latest.clone(), Err(FULL.to_string())),
        Ok(true) => (next, Ok(true)),
        unchanged => (latest.clone(), unchanged),
    }
}

/// Applies `change` to the latest choices and keeps the result, in the settings folder too. The desktop app and
/// headless tools share the file, so the change is made to what the file holds now, not to what this process read at
/// its start, and under a lock that the other processes take too: two processes that remember different lenses both
/// keep theirs, and one that never saw a forgotten choice can't bring it back. The result is `Err` (and nothing
/// changes, in the file or here) when the folder can't be written, so the caller can say so and the person retry.
/// `change` says whether it changed anything, or why it was refused; what other processes changed is taken over then too.
fn update(change: impl FnOnce(&mut Memory) -> Result<bool, String>) -> Result<bool, String> {
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    let (next, changed) = match s.dir.clone() {
        Some(dir) => {
            std::fs::create_dir_all(&dir).map_err(|e| format!("lens choices {}: {e}", dir.display()))?;
            let lock = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(LOCK_FILE))
                .map_err(|e| format!("lens choices {}: {e}", dir.join(LOCK_FILE).display()))?;
            lock.lock().map_err(|e| format!("lens choices {}: {e}", dir.join(LOCK_FILE).display()))?;
            // a file that can't be read now (a permission, a damaged file) is left as it is, with its choices: a change
            // made to nothing would replace them all
            let latest = Memory::try_load(&dir)?;
            let (next, changed) = apply(&latest, change);
            if changed == Ok(true) {
                next.save(&dir).map_err(|e| format!("lens choices {}: {e}", dir.join(FILE).display()))?;
            }
            // (the lock is released when `lock` is dropped, after the file is written)
            (next, changed)
        }
        None => apply(&s.memory, change),
    };
    let different = s.memory != next;
    if different {
        s.memory = next;
    }
    changed.map(|changed| changed || different)
}

/// Remembers `profile` for `key`, in the settings folder too; whether that changed anything. `Err` when the folder
/// can't be written or no more choices fit: it isn't remembered then.
pub fn remember(key: LensKey, profile: &str) -> Result<bool, String> {
    let before = digest();
    let changed = update(|m| m.insert(key, profile));
    // (also when it was refused: the file may hold choices another process added)
    if digest() != before {
        crate::lens_profiles::note_choices_changed(true);
    }
    changed
}

/// Forgets every choice; how many there were. Photos that already took a profile from one keep it until they are read
/// again (Reload from Disk). `Err` when the folder can't be written: the choices stay, here and in the file.
pub fn forget_all() -> Result<usize, String> {
    let mut n = 0;
    let before = digest();
    update(|m| {
        n = m.clear();
        Ok(n > 0)
    })?;
    if digest() != before {
        // photos that have a profile keep it (until Reload from Disk): only those without one are read again
        crate::lens_profiles::note_choices_changed(false);
    }
    Ok(n)
}

/// How many choices are remembered.
pub fn len() -> usize {
    STATE.read().unwrap_or_else(PoisonError::into_inner).memory.len()
}

/// [`Memory::digest`] of what is remembered.
pub fn digest() -> u64 {
    STATE.read().unwrap_or_else(PoisonError::into_inner).memory.digest()
}

/// Serializes the tests that use the process-wide choices.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn key(camera: &str, lens: &str) -> LensKey {
        LensKey::spec(camera, lens).unwrap()
    }

    /// Only a lens the library made from a specification is remembered, and a camera is told apart by its name
    /// whatever its case.
    #[test]
    fn a_key_needs_a_specification_and_ignores_the_cameras_case() {
        assert!(LensKey::spec("NIKON D850", "24.0-70.0 mm f/2.8").is_some());
        assert!(LensKey::spec("NIKON D850", "Nikon AF-S Nikkor 24-70mm f/2.8E ED VR").is_none(), "a named lens needs no memory");
        assert!(LensKey::spec("", "24.0-70.0 mm f/2.8").is_none());
        assert_eq!(key("NIKON D850", "24.0-70.0 mm f/2.8"), key("nikon d850", "24.0-70.0 mm f/2.8"));
        assert_ne!(key("NIKON D850", "24.0-70.0 mm f/2.8"), key("NIKON D850", "70.0-200.0 mm f/2.8"));
    }

    /// What is saved is what is read back, an unknown key is skipped, and a damaged file reads as nothing.
    #[test]
    fn saved_choices_read_back_and_a_damaged_file_is_nothing() {
        let root = std::env::temp_dir().join(format!("lightcraft-lens-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut m = Memory::default();
        assert!(m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "Nikon AF-S Nikkor 24-70mm f/2.8E ED VR 170").unwrap());
        assert!(m.insert(key("nikon d850", "70.0-200.0 mm f/2.8"), "Nikon AF-S Nikkor 70-200mm f/2.8G ED VR II").unwrap());
        m.save(&root).unwrap();
        assert_eq!(Memory::load(&root), m);
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join(FILE)).unwrap()).unwrap();
        json["choices"].as_array_mut().unwrap().push(serde_json::json!({"key": {"by": "lensId", "id": 7}, "profile": "x"}));
        std::fs::write(root.join(FILE), serde_json::to_vec(&json).unwrap()).unwrap();
        assert_eq!(Memory::load(&root), m, "a key from a newer version is skipped, the rest is kept");
        std::fs::write(root.join(FILE), b"{not json").unwrap();
        assert!(Memory::load(&root).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// The digest tells a lookup stamp that something changed: nothing is 0, and adding, changing or forgetting a
    /// choice gives another.
    #[test]
    fn the_digest_changes_with_every_change_of_what_is_remembered() {
        let mut m = Memory::default();
        let empty = m.digest();
        assert_eq!(empty, 0);
        m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "A").unwrap();
        let one = m.digest();
        assert_ne!(one, empty);
        assert!(!m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "A").unwrap(), "the same choice again changes nothing");
        assert_eq!(m.digest(), one);
        m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "B").unwrap();
        assert_ne!(m.digest(), one);
        m.clear();
        assert_eq!(m.digest(), empty);
    }
}
