//! Reading a display's ICC profile file for the screen-profile services (`colord` on Linux,
//! `win_screen_profile` on Windows).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// The largest profile file read (real display profiles are a few KiB to a few MiB).
pub const MAX_PROFILE: u64 = 16 << 20;

/// The bytes of profile file `path`. `Ok(None)` is a file that is refused (empty or implausibly
/// large); `Err` is a read that failed, which may work when tried again.
fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE + 1).read_to_end(&mut bytes)?;
    Ok((!bytes.is_empty() && bytes.len() as u64 <= MAX_PROFILE).then_some(bytes))
}

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(target_os = "linux")]
    identity: (u64, u64, i64, i64),
    /// The file's id and when it last changed in any way; neither where it can't be opened or the drive has none.
    #[cfg(windows)]
    identity: (Option<(u64, [u8; 16])>, Option<i64>),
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
            #[cfg(windows)]
            identity: {
                use std::os::windows::fs::OpenOptionsExt as _;
                // (no access to the content: that opens a file another program has locked too, as `metadata` does)
                std::fs::OpenOptions::new()
                    .access_mode(0)
                    .open(path)
                    .map(|file| (lightcraft_wincolor::open_file_id(&file), lightcraft_wincolor::open_file_change_time(&file)))
                    .unwrap_or_default()
            },
        })
    }
}

/// A profile file read again only when it changes, including a rewrite under the same name.
#[derive(Default)]
pub struct Cached {
    stamp: Option<Stamp>,
    bytes: Option<Arc<Vec<u8>>>,
    /// The last read failed while `bytes` was kept: read again at the next update whatever the stamp says.
    retry: bool,
}

impl Cached {
    /// Refresh the selected file and report whether its contents changed.
    pub fn update(&mut self, path: Option<&Path>) -> bool {
        let stamp = path.and_then(Stamp::read);
        if stamp == self.stamp && !self.retry {
            return false;
        }
        let (bytes, read_failed) = match stamp.as_ref().map(|stamp| read(&stamp.path)) {
            Some(Ok(bytes)) => (bytes, false),
            // Replaced by a file that can't be read yet (still locked by the tool writing it): the last readable
            // version stays in use, and so does its stamp. The next update reads the file again even when its stamp
            // then equals that one (a rewrite that ended with the same size and dates, where the drive has no change time).
            Some(Err(_)) if self.bytes.is_some() && self.stamp.as_ref().map(|old| &old.path) == stamp.as_ref().map(|new| &new.path) => {
                self.retry = true;
                return false;
            }
            Some(Err(_)) => (None, true),
            None => (None, false),
        };
        self.retry = false;
        // A failed read is not remembered, so the next update reads the file again.
        self.stamp = if read_failed { None } else { stamp };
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

    fn load(path: &Path) -> Option<Vec<u8>> {
        read(path).ok().flatten()
    }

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

    #[cfg(any(target_os = "linux", windows))]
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
        // written over in place, which keeps the file's id (after a moment: some drives date changes in steps)
        std::thread::sleep(std::time::Duration::from_millis(50));
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::io::Write::write_all(&mut &file, b"third").unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        drop(file);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert!(cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"third");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A program that has the unchanged file locked for a moment, as a calibration tool can, doesn't take the profile away.
    #[cfg(windows)]
    #[test]
    fn a_locked_profile_stays_in_use() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("profile-locked-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("profile.icc");
        std::fs::write(&path, b"first").unwrap();
        let mut cache = Cached::default();
        assert!(cache.update(Some(&path)));
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(read(&path).is_err(), "the file is locked");
        assert!(!cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"first");
        drop(lock);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A replacement that can't be read yet (a locked file, say) leaves the last readable profile in use, until it can be read.
    #[test]
    fn an_unreadable_replacement_keeps_the_last_readable_profile() {
        let dir = std::env::temp_dir().join(format!("profile-unreadable-replacement-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("profile.icc");
        std::fs::write(&path, b"first").unwrap();
        let mut cache = Cached::default();
        assert!(cache.update(Some(&path)));
        // Replaced by something whose metadata is there but that can't be read (a directory).
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(read(&path).is_err());
        assert!(!cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"first");
        // still unreadable on the next poll
        assert!(!cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"first");
        // readable again
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"other").unwrap();
        assert!(cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"other");
        // another path that can't be read does not keep it
        std::fs::create_dir(dir.join("other.icc")).unwrap();
        assert!(cache.update(Some(&dir.join("other.icc"))));
        assert!(cache.bytes().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// After an unreadable moment the file is read again even if its stamp matches the retained one.
    #[test]
    fn a_kept_profile_is_refreshed_even_when_the_stamp_matches_again() {
        let dir = std::env::temp_dir().join(format!("profile-retry-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("profile.icc");
        std::fs::write(&path, b"first").unwrap();
        let mut cache = Cached::default();
        assert!(cache.update(Some(&path)));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(!cache.update(Some(&path)));
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"other").unwrap();
        // as if the finished file looked just like the one first read
        cache.stamp = Stamp::read(&path);
        assert!(cache.update(Some(&path)));
        assert_eq!(cache.bytes().unwrap().as_slice(), b"other");
        assert!(!cache.update(Some(&path)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_read_is_not_remembered_but_a_refused_file_is() {
        let dir = std::env::temp_dir().join(format!("profile-failed-read-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = Cached::default();
        // The metadata is there but reading a directory fails.
        assert!(read(&dir).is_err());
        assert!(!cache.update(Some(&dir)));
        assert!(cache.stamp.is_none(), "the next update must read again");
        let empty = dir.join("empty.icc");
        std::fs::write(&empty, b"").unwrap();
        assert!(!cache.update(Some(&empty)));
        assert!(cache.stamp.is_some(), "a refused file is not read again until it changes");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
