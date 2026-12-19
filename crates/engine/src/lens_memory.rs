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

/// The largest file read, and the most choices kept: a person chooses for a handful of lenses.
const MAX_BYTES: u64 = 1 << 20;
const MAX_CHOICES: usize = 2000;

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

    /// Keeps `profile` for `key`; whether that changed anything. Refused past [`MAX_CHOICES`] for a new key.
    pub fn insert(&mut self, key: LensKey, profile: &str) -> bool {
        let profile = profile.trim();
        if profile.is_empty() || (!self.map.contains_key(&key) && self.map.len() >= MAX_CHOICES) {
            return false;
        }
        self.map.insert(key, profile.to_string()).as_deref() != Some(profile)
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
                memory.insert(key, &e.profile);
            }
        }
        Ok(memory)
    }

    fn to_bytes(&self) -> Vec<u8> {
        let choices = self.map.iter().filter_map(|(k, p)| Some(Entry { key: serde_json::to_value(k).ok()?, profile: p.clone() })).collect();
        serde_json::to_vec_pretty(&Saved { choices }).unwrap_or_default()
    }

    /// What `dir` holds; nothing when the file is missing, and nothing (with the reason logged) when it can't be read.
    pub fn load(dir: &Path) -> Memory {
        let path = dir.join(FILE);
        let mut bytes = Vec::new();
        match std::fs::File::open(&path).and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes)) {
            Ok(_) if bytes.len() as u64 > MAX_BYTES => log::warn!("lens choices {}: larger than {MAX_BYTES} bytes; ignored", path.display()),
            Ok(_) => match Memory::from_bytes(&bytes) {
                Ok(m) => return m,
                Err(e) => log::warn!("lens choices {}: {e}; ignored", path.display()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("lens choices {}: {e}; ignored", path.display()),
        }
        Memory::default()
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

/// Remembers `profile` for `key`, in the settings folder too; whether that changed anything. A file that can't be
/// written is logged: the choice still holds for this run.
pub fn remember(key: LensKey, profile: &str) -> bool {
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    // what is saved must be read back: a choice that would make the file larger than [`load`] reads is refused
    let mut next = s.memory.clone();
    let changed = next.insert(key, profile) && next.to_bytes().len() as u64 <= MAX_BYTES;
    if changed {
        s.memory = next;
        save(&s);
    }
    drop(s);
    if changed {
        crate::lens_profiles::note_choices_changed(true);
    }
    changed
}

/// Forgets every choice; how many there were. Photos that already took a profile from one keep it until they are read
/// again (Reload from Disk).
pub fn forget_all() -> usize {
    let mut s = STATE.write().unwrap_or_else(PoisonError::into_inner);
    let n = s.memory.clear();
    if n > 0 {
        save(&s);
    }
    drop(s);
    if n > 0 {
        // photos that have a profile keep it (until Reload from Disk): only those without one are read again
        crate::lens_profiles::note_choices_changed(false);
    }
    n
}

fn save(s: &State) {
    if let Some(dir) = &s.dir
        && let Err(e) = s.memory.save(dir)
    {
        log::warn!("lens choices {}: {e}", dir.join(FILE).display());
    }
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
        assert!(m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "Nikon AF-S Nikkor 24-70mm f/2.8E ED VR 170"));
        assert!(m.insert(key("nikon d850", "70.0-200.0 mm f/2.8"), "Nikon AF-S Nikkor 70-200mm f/2.8G ED VR II"));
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
        m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "A");
        let one = m.digest();
        assert_ne!(one, empty);
        assert!(!m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "A"), "the same choice again changes nothing");
        assert_eq!(m.digest(), one);
        m.insert(key("nikon d850", "24.0-70.0 mm f/2.8"), "B");
        assert_ne!(m.digest(), one);
        m.clear();
        assert_eq!(m.digest(), empty);
    }
}
