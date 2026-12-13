use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, ptr::NonNull};

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSArray, NSNumber, NSURL, NSURLVolumeAvailableCapacityForImportantUsageKey};

/// Estimate the space macOS can make available for important writes to the volume containing
/// `path`, including reclaimable space. A missing or invalid value leaves the caller's filesystem
/// estimate in use.
pub fn important_available_capacity(path: &Path) -> Option<u64> {
    let path = std::path::absolute(path).ok()?;
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    autoreleasepool(|_| {
        // SAFETY: The CString keeps a valid NUL-terminated filesystem path alive through the call.
        // The Foundation key is a system-provided immutable NSString, available since macOS 10.13.
        let (url, key) = unsafe {
            (
                NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(NonNull::from(path.as_c_str()).cast(), true, None),
                NSURLVolumeAvailableCapacityForImportantUsageKey,
            )
        };
        let values = url.resourceValuesForKeys_error(&NSArray::from_slice(&[key])).ok()?;
        let capacity = values.objectForKey(key)?.downcast::<NSNumber>().ok()?;
        u64::try_from(capacity.longLongValue()).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::important_available_capacity;
    use std::path::Path;

    #[test]
    fn queries_the_volume_of_an_existing_directory() {
        assert!(important_available_capacity(&std::env::temp_dir()).is_some());
    }

    #[test]
    fn rejects_a_path_with_an_embedded_nul() {
        assert_eq!(important_available_capacity(Path::new("/\0")), None);
    }
}
