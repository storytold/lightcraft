//! Give memory the system allocator keeps after frees back to the operating system.
//!
//! macOS's allocator keeps freed large blocks mapped as "reusable": they no longer count in the
//! process's memory footprint but stay in its resident size until the system runs short. After a
//! raw decode (hundreds of MB of temporaries) that made the resident size climb towards the sum of
//! everything ever decoded. `malloc_zone_pressure_relief` (libSystem) returns those pages now.
//! Elsewhere (glibc, Windows) blocks this large are unmapped when freed: nothing to do.
//!
//! This is one of LightCraft's two crates allowed `unsafe` (FFI calls, in `macos` and `win32`). Its
//! API is safe, and on failure or on other platforms it simply releases nothing.
//!
//! It also says how much memory the process may use ([`limits`], safe std-only code): physical RAM
//! held to the process's cgroup limit on Linux, for the engine's memory budget and `cargo xtask ci`;
//! and the installed memory and swap ([`installed_memory`]: `/proc/meminfo` on Linux, one kernel32
//! call on Windows, `sysctl` on FreeBSD), for the engine's check that a photo can be decoded at all.
//!
//! And it lets a thread look at drives quietly ([`quiet_drive_errors`]): on Windows, a drive with no
//! medium in it (an empty card reader) otherwise answers with a "No Disk" dialog the user must click.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod limits;

pub use limits::{Installed, address_space_limit, available, effective_total};

/// The computer's installed memory and swap ([`Installed`]), whatever is free now and whatever a
/// cgroup allows: `MemTotal` and `SwapTotal` on Linux, `GlobalMemoryStatusEx` on Windows (physical
/// memory, and the commit limit beyond it: the page files), `hw.physmem` and `vm.swap_total` on FreeBSD.
/// `None` elsewhere (macOS, whose swap grows as needed) or when it can't be read.
pub fn installed_memory() -> Option<Installed> {
    #[cfg(windows)]
    {
        win32::installed_memory()
    }
    #[cfg(not(windows))]
    {
        limits::installed_memory()
    }
}

/// Return free allocator pages to the system. Returns the number of bytes released (always 0 on
/// platforms where freed large blocks are already unmapped). Safe to call at any time, from any
/// thread.
pub fn release_free_memory() -> usize {
    #[cfg(target_os = "macos")]
    {
        macos::release()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// Run `f` with Windows' critical-error dialogs off on the calling thread, so that looking at a drive
/// with no medium in it (an empty card reader, a phone or player charging over USB) fails quietly, as
/// a missing path, instead of putting up a "There is no disk in the drive" box. The thread's earlier
/// setting is restored afterwards, also when `f` panics. Elsewhere `f` simply runs.
pub fn quiet_drive_errors<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(windows)]
    {
        let _quiet = win32::QuietErrors::start();
        f()
    }
    #[cfg(not(windows))]
    {
        f()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win32 {
    /// `SEM_FAILCRITICALERRORS` (errhandlingapi.h): the system returns a critical error, such as a drive
    /// without a medium, to the caller instead of asking the user in a message box.
    pub const SEM_FAILCRITICALERRORS: u32 = 0x0001;

    /// `MEMORYSTATUSEX` (sysinfoapi.h).
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// kernel32 (sysinfoapi.h): fill `buffer`, whose `length` the caller has set to its size, with
        /// the system's memory figures. Nonzero on success.
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        /// kernel32 (errhandlingapi.h): the calling thread's error mode.
        fn GetThreadErrorMode() -> u32;
        /// kernel32 (errhandlingapi.h): set the calling thread's error mode to `new`, and store the one it
        /// replaces in `old` unless it is null. Nonzero on success.
        fn SetThreadErrorMode(new: u32, old: *mut u32) -> i32;
    }

    /// Physical memory and the page files beyond it (the commit limit less physical memory).
    pub fn installed_memory() -> Option<crate::Installed> {
        let mut status = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, ..Default::default() };
        // SAFETY: a documented, thread-safe kernel32 function that only writes the structure it is
        // given. `status` is a live, writable `MEMORYSTATUSEX` (same layout, `repr(C)`) for the whole
        // call, with `dwLength` set to its size as the function requires; nothing keeps the pointer.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
        (ok && status.total_phys > 0)
            .then(|| crate::Installed { ram: status.total_phys, swap: status.total_page_file.saturating_sub(status.total_phys) })
    }

    /// The calling thread's error mode, for the test.
    #[cfg(test)]
    pub fn mode() -> u32 {
        // SAFETY: a documented, thread-safe kernel32 function without parameters that only reads the
        // calling thread's error mode.
        unsafe { GetThreadErrorMode() }
    }

    /// Critical-error dialogs off on the calling thread until dropped (`None`: the mode couldn't be set,
    /// and nothing is restored).
    pub struct QuietErrors(Option<u32>);

    impl QuietErrors {
        pub fn start() -> Self {
            let mut old = 0u32;
            // SAFETY: documented, thread-safe kernel32 functions that read and set only the calling
            // thread's error mode. `old` is a live, writable u32 for the whole call, as `lpOldMode`
            // requires, and nothing keeps the pointer afterwards.
            let set = unsafe { SetThreadErrorMode(GetThreadErrorMode() | SEM_FAILCRITICALERRORS, &mut old) } != 0;
            Self(set.then_some(old))
        }
    }

    impl Drop for QuietErrors {
        fn drop(&mut self) {
            if let Some(old) = self.0 {
                // SAFETY: as in `start`; a null `lpOldMode` is allowed (the mode it replaces isn't wanted).
                unsafe { SetThreadErrorMode(old, std::ptr::null_mut()) };
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    unsafe extern "C" {
        /// libSystem malloc: release free memory of `zone` (all zones when null) back to the
        /// system, up to `goal` bytes (0 = as much as possible). Returns the bytes released.
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }

    pub fn release() -> usize {
        // SAFETY: `malloc_zone_pressure_relief` is a documented, thread-safe libSystem function
        // (malloc/malloc.h). A null zone means "every zone" and a goal of 0 means "as much as
        // possible". It only returns already-free pages to the system: it reads and writes no
        // memory we own, takes no pointers we must keep alive, and has no failure mode beyond
        // releasing 0 bytes.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::release_free_memory;

    /// Linux, Windows and FreeBSD say how much memory the computer has.
    #[cfg(any(target_os = "linux", windows, target_os = "freebsd"))]
    #[test]
    fn installed_memory_is_known() {
        let m = super::installed_memory();
        assert!(m.is_some_and(|m| m.ram > 0), "{m:?}");
    }

    #[test]
    fn releasing_with_nothing_freed_is_harmless() {
        // Twice in a row: the second call usually has nothing left to release.
        let _ = release_free_memory();
        let _ = release_free_memory();
    }

    #[test]
    fn freed_large_blocks_can_be_released_and_memory_stays_usable() {
        // Allocate and free well over the allocator's large-block threshold, then release.
        let blocks: Vec<Vec<u8>> = (0..8).map(|i| vec![i as u8; 16 << 20]).collect();
        let sum: u64 = blocks.iter().map(|b| u64::from(b[b.len() - 1])).sum();
        assert_eq!(sum, (0..8u64).sum());
        drop(blocks);
        let released = release_free_memory();
        if cfg!(not(target_os = "macos")) {
            assert_eq!(released, 0);
        }
        // The allocator must still work normally afterwards.
        let again = vec![7u8; 16 << 20];
        assert_eq!(again[again.len() - 1], 7);
    }

    #[test]
    fn concurrent_calls_are_safe() {
        let handles: Vec<_> = (0..4).map(|_| std::thread::spawn(release_free_memory)).collect();
        for h in handles {
            assert!(h.join().is_ok());
        }
    }

    /// The dialogs are off while the closure runs, and the thread gets its own setting back after it,
    /// also when it panics.
    #[cfg(windows)]
    #[test]
    fn drive_errors_are_quiet_inside_and_restored_after() {
        use super::{quiet_drive_errors, win32};
        let before = win32::mode();
        let inside = quiet_drive_errors(win32::mode);
        assert_ne!(inside & win32::SEM_FAILCRITICALERRORS, 0, "dialogs still on inside: {inside:#x}");
        assert_eq!(win32::mode(), before, "not restored");
        let unwound = std::panic::catch_unwind(|| quiet_drive_errors(|| panic!("inside")));
        assert!(unwound.is_err());
        assert_eq!(win32::mode(), before, "not restored after a panic");
    }
}
