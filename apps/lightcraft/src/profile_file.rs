//! Reading a display's ICC profile file for the screen-profile services (`colord` on Linux,
//! `win_screen_profile` on Windows).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// The largest profile file read (real display profiles are a few KiB to a few MiB).
pub const MAX_PROFILE: u64 = 16 << 20;

/// The bytes of profile file `path`, `None` when it can't be read or is implausibly large.
pub fn load(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE + 1).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty() && bytes.len() as u64 <= MAX_PROFILE).then_some(bytes)
}

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(target_os = "linux")]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    fn read(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self {
            path: path.to_path_buf(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(target_os = "linux")]
            identity: {
                use std::os::unix::fs::MetadataExt as _;
                (metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
            },
        })
    }
}

/// A profile file read again only when it changes, including a rewrite under the same name.
#[derive(Default)]
pub struct Cached {
    stamp: Option<Stamp>,
    bytes: Option<Arc<Vec<u8>>>,
}

impl Cached {
    /// Refresh the selected file and report whether its contents changed.
    pub fn update(&mut self, path: Option<&Path>) -> bool {
        let stamp = path.and_then(Stamp::read);
        if stamp == self.stamp {
            return false;
        }
        let bytes = stamp.as_ref().and_then(|stamp| load(&stamp.path));
        self.stamp = stamp;
        if bytes.as_ref() == self.bytes.as_deref() {
            return false;
        }
        self.bytes = bytes.map(Arc::new);
        true
    }

    pub fn bytes(&self) -> Option<&Arc<Vec<u8>>> {
        self.bytes.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_files_are_read_with_a_size_cap() {
        let dir = std::env::temp_dir().join(format!("profile-file-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.icc");
        std::fs::write(&small, b"acsp").unwrap();
        assert_eq!(load(&small).as_deref(), Some(&b"acsp"[..]));
        let empty = dir.join("empty.icc");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(load(&empty), None);
        assert_eq!(load(&dir.join("missing.icc")), None);
        let big = dir.join("big.icc");
        std::fs::File::create(&big).unwrap().set_len(MAX_PROFILE + 1).unwrap();
        assert_eq!(load(&big), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cached_profile_is_read_again_when_the_file_changes() {
        let dir = std::env::temp_dir().join(format!("profile-cache-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.icc"), dir.join("b.icc"));
        std::fs::write(&a, b"first").unwrap();
        std::fs::write(&b, b"other").unwrap();
        let mut cache = Cached::default();
        assert!(cache.update(Some(&a)));
        let first = cache.bytes().unwrap().clone();
        assert_eq!(first.as_slice(), b"first");
        assert!(!cache.update(Some(&a)));
        assert!(Arc::ptr_eq(&first, cache.bytes().unwrap()));
        // another monitor's profile
        assert!(cache.update(Some(&b)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"other");
        // Another path with identical contents does not change the displayed profile.
        std::fs::write(&a, b"other").unwrap();
        let shared = cache.bytes().unwrap().clone();
        assert!(!cache.update(Some(&a)));
        assert!(Arc::ptr_eq(&shared, cache.bytes().unwrap()));
        assert!(!cache.update(Some(&b)));
        // rewritten under the same name (a different length, so the change shows whatever the
        // file system's time resolution)
        std::fs::write(&b, b"calibrated").unwrap();
        assert!(cache.update(Some(&b)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"calibrated");
        // gone: nothing, then read again once it is back
        std::fs::remove_file(&b).unwrap();
        assert!(cache.update(Some(&b)));
        assert!(cache.bytes().is_none());
        std::fs::write(&b, b"back").unwrap();
        assert!(cache.update(Some(&b)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"back");
        assert!(cache.update(None));
        assert!(!cache.update(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_replacement_with_the_same_length_and_mtime_is_read() {
        let dir = std::env::temp_dir().join(format!("profile-replacement-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("profile.icc");
        let temp = dir.join("replacement.icc");
        std::fs::write(&path, b"first").unwrap();
        let mut cache = Cached::default();
        assert!(cache.update(Some(&path)));
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&temp, b"other").unwrap();
        std::fs::OpenOptions::new().write(true).open(&temp).unwrap().set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        std::fs::rename(temp, &path).unwrap();
        assert!(cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"other");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
