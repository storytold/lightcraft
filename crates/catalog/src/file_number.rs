//! Telling a file from another that took its place under the same name, with the same size and dates, by the number its
//! file system gave it.

use std::fs::{File, Metadata};
use std::path::Path;

/// The number of the open `file` on its volume, and the volume's. `None` when the file system gives none. Whether the
/// file has the same one when it is opened again depends on the file system ([`numbers_last`]). On Windows the number is
/// the full 128-bit file ID, not the shorter index, which two files on ReFS can share; where the volume gives no full ID
/// the result is `None`.
pub fn file_number(file: &File, meta: &Metadata) -> Option<(u64, u128)> {
    #[cfg(unix)]
    let number = {
        use std::os::unix::fs::MetadataExt;
        let _ = file;
        Some((meta.dev(), u128::from(meta.ino())))
    };
    #[cfg(windows)]
    let number = {
        let _ = meta;
        lightcraft_wincolor::open_file_id(file).map(|(volume, id)| (volume, u128::from_le_bytes(id)))
    };
    #[cfg(not(any(unix, windows)))]
    let number = {
        let _ = (file, meta);
        None
    };
    number.filter(|(_, file)| *file != 0)
}

/// Whether the file system the file `path` is on is known to give a file the same number for as long as it exists. Many don't:
/// Linux makes numbers up for FAT and exFAT, the disks of memory cards, as often as it forgets a file, and so do some
/// network shares. Two numbers from such a disk say nothing.
pub fn numbers_last(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        // (the magic numbers of `statfs(2)`: ext2 to ext4, XFS, Btrfs, F2FS, tmpfs, NTFS (ntfs3), ZFS, bcachefs)
        const LASTING: [u32; 8] = [0xef53, 0x5846_5342, 0x9123_683e, 0xf2f5_2010, 0x0102_1994, 0x7366_746e, 0x2fc1_2fc1, 0xca45_1a4e];
        rustix::fs::statfs(path).is_ok_and(|fs| LASTING.contains(&(fs.f_type as u32)))
    }
    #[cfg(target_os = "macos")]
    {
        rustix::fs::statfs(path).is_ok_and(|fs| {
            let name: Vec<u8> = fs.f_fstypename.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
            name == b"apfs" || name == b"hfs"
        })
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        // (a share answers with the name of the server's file system, whatever numbers it gives)
        let local = std::fs::canonicalize(path)
            .is_ok_and(|real| matches!(real.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_))));
        local
            && File::open(path)
                .ok()
                .and_then(|file| lightcraft_wincolor::open_file_system(&file))
                .is_some_and(|name| matches!(name.as_str(), "NTFS" | "ReFS"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = path;
        false
    }
}
