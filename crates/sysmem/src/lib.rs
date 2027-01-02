//! Give memory the system allocator keeps after frees back to the operating system.
//!
//! macOS's allocator keeps freed large blocks mapped as "reusable": they no longer count in the
//! process's memory footprint but stay in its resident size until the system runs short. After a
//! raw decode (hundreds of MB of temporaries) that made the resident size climb towards the sum of
//! everything ever decoded. `malloc_zone_pressure_relief` (libSystem) returns those pages now.
//! Elsewhere (glibc, Windows) blocks this large are unmapped when freed: nothing to do.
//!
//! This is one of LightCraft's crates allowed `unsafe` (with `wincolor` and `cameras`): FFI calls in
//! `macos` (`malloc_zone_pressure_relief`) and `win32` (the thread's error mode, and
//! `GlobalMemoryStatusEx` and `QueryInformationJobObject`, which only read numbers that [`limits`]
//! interprets). Its API is safe, and a call that fails releases nothing or reports "unknown".
//!
//! It also says how much memory the process may use ([`limits`], safe code): physical RAM held to
//! the process's cgroup limit on Linux, or to its job object's memory limit on Windows, for the
//! engine's memory budget and, on Linux, `cargo xtask ci`.
//!
//! And it lets a thread look at drives quietly ([`quiet_drive_errors`]): on Windows, a drive with no
//! medium in it (an empty card reader) otherwise answers with a "No Disk" dialog the user must click.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod limits;

pub use limits::{available, effective_total, job_headroom, job_limit};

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

/// The Windows calls: the calling thread's error mode, for [`quiet_drive_errors`]; and the RAM and job
/// memory limits behind [`limits::effective_total`] and [`limits::job_limit`], each of which fills a
/// struct we own and reports failure as `None`.
#[cfg(windows)]
#[allow(unsafe_code)]
mod win32 {
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECT_LIMIT_VIOLATION_INFORMATION, JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2,
        JobObjectExtendedLimitInformation, JobObjectLimitViolationInformation, JobObjectNotificationLimitInformation2, QueryInformationJobObject,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    use crate::limits::JobLimits;

    /// `SEM_FAILCRITICALERRORS` (errhandlingapi.h): the system returns a critical error, such as a drive
    /// without a medium, to the caller instead of asking the user in a message box.
    pub const SEM_FAILCRITICALERRORS: u32 = 0x0001;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// kernel32 (errhandlingapi.h): the calling thread's error mode.
        fn GetThreadErrorMode() -> u32;
        /// kernel32 (errhandlingapi.h): set the calling thread's error mode to `new`, and store the one it
        /// replaces in `old` unless it is null. Nonzero on success.
        fn SetThreadErrorMode(new: u32, old: *mut u32) -> i32;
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

    /// Installed physical memory (bytes): `MEMORYSTATUSEX::ullTotalPhys`. `None` if the call fails.
    pub fn total_physical() -> Option<u64> {
        let mut status = MEMORYSTATUSEX { dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).ok()?, ..MEMORYSTATUSEX::default() };
        // SAFETY: `GlobalMemoryStatusEx` (kernel32, sysinfoapi.h) writes one `MEMORYSTATUSEX` through
        // the pointer, which points to a live, properly aligned local of that type whose `dwLength` is
        // set to its size as the function requires. It keeps no pointer after returning and has no
        // other effect; on failure it returns 0 and we don't read the fields.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        (ok != 0 && status.ullTotalPhys > 0).then_some(status.ullTotalPhys)
    }

    /// The memory limits of the job object this process runs in (`None` if it is in none or the call
    /// fails). The flags say which limits are set ([`crate::limits::job_memory_limit`]).
    pub fn job_limits() -> Option<JobLimits> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).ok()?;
        // SAFETY: `QueryInformationJobObject` (kernel32, jobapi2.h) with a null job handle queries the
        // job of the calling process; no handle is opened or needs closing. With
        // `JobObjectExtendedLimitInformation` it writes at most `len` bytes, the size of the live,
        // properly aligned `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` local the pointer points to. The
        // returned-length pointer is optional and passed as null. It keeps no pointer after
        // returning; on failure (e.g. the process is in no job) it returns 0 and we don't read the
        // fields.
        let ok = unsafe {
            QueryInformationJobObject(std::ptr::null_mut(), JobObjectExtendedLimitInformation, (&raw mut info).cast(), len, std::ptr::null_mut())
        };
        if ok == 0 {
            return None;
        }
        Some(JobLimits {
            flags: info.BasicLimitInformation.LimitFlags,
            // a `usize` fits a `u64` on every Windows target; the fallback is "no limit"
            process_memory: u64::try_from(info.ProcessMemoryLimit).unwrap_or(u64::MAX),
            job_memory: u64::try_from(info.JobMemoryLimit).unwrap_or(u64::MAX),
        })
    }

    /// Whether the job this process runs in has any notification limit: whoever started it may be waiting on a
    /// completion port to hear that the job went over. `None` if it is in no job or the call fails. Reading this
    /// changes nothing. `JobObjectNotificationLimitInformation`, the older class, leaves out the limits only this
    /// one can set (a low-memory limit, for example).
    fn job_has_notification_limits() -> Option<bool> {
        let mut info = JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2::default();
        let len = u32::try_from(size_of::<JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2>()).ok()?;
        // SAFETY: as in `job_limits`: a null job handle names the calling process's job, and with
        // `JobObjectNotificationLimitInformation2` (Windows 10 and later) the call writes at most `len` bytes, the size
        // of the live, properly aligned `JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2` local the pointer points to. The
        // returned-length pointer is optional and passed as null. It keeps no pointer after returning; on failure it
        // returns 0 and we don't read the fields.
        let ok = unsafe {
            QueryInformationJobObject(std::ptr::null_mut(), JobObjectNotificationLimitInformation2, (&raw mut info).cast(), len, std::ptr::null_mut())
        };
        (ok != 0).then_some(info.LimitFlags != 0)
    }

    /// The memory (bytes) all processes in this process's job have committed now. `None` if it is in none, a call
    /// fails, or the job has a notification limit: this query is also how a launcher learns which limit was exceeded,
    /// and the answer is given only once, so asking here would take it from the launcher. Microsoft documents
    /// `JobMemory` only for a job over a notification limit; Windows fills it for any job, with the current use,
    /// which `job_headroom_leaves_out_what_the_job_uses` checks. Were it 0, a limit would count whole.
    pub fn job_memory_used() -> Option<u64> {
        if job_has_notification_limits()? {
            return None;
        }
        let mut info = JOBOBJECT_LIMIT_VIOLATION_INFORMATION::default();
        let len = u32::try_from(size_of::<JOBOBJECT_LIMIT_VIOLATION_INFORMATION>()).ok()?;
        // SAFETY: as in `job_limits`: a null job handle names the calling process's job, and with
        // `JobObjectLimitViolationInformation` (Windows 8 and later) the call writes at most `len` bytes, the size of
        // the live, properly aligned `JOBOBJECT_LIMIT_VIOLATION_INFORMATION` local the pointer points to. The
        // returned-length pointer is optional and passed as null. It keeps no pointer after returning; on failure it
        // returns 0 and we don't read the fields.
        let ok = unsafe {
            QueryInformationJobObject(std::ptr::null_mut(), JobObjectLimitViolationInformation, (&raw mut info).cast(), len, std::ptr::null_mut())
        };
        (ok != 0).then_some(info.JobMemory)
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

    /// The job query reads real limits (#3652): a child copy of this test joins nested jobs in turn, a
    /// per-process limit, a whole-job limit, then both, and must read back exactly what each set (a
    /// nested job reports only its own). Those limits are far above any machine's RAM, so they
    /// constrain nothing; a last job's limit, half the RAM (still gigabytes more than the child
    /// uses), must then hold the total down. The child keeps this process out of any job it makes.
    #[test]
    #[cfg(all(windows, target_pointer_width = "64"))] // the limits don't fit a 32-bit `usize`
    #[allow(unsafe_code)]
    fn a_job_with_known_limits_is_read_back_exactly() {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        use crate::limits::{JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_PROCESS_MEMORY, effective_total, job_limit};

        const CHILD: &str = "LIGHTCRAFT_SYSMEM_JOB_TEST_CHILD";
        const PROCESS: u64 = 1 << 45; // 32 TiB
        const JOB: u64 = 1 << 44; // 16 TiB
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::a_job_with_known_limits_is_read_back_exactly", "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success(), "child failed:\n{text}");
            assert!(text.contains("1 passed"), "the child didn't run the test:\n{text}");
            return;
        }
        let join = |flags: u32, process: u64, job: u64| {
            // SAFETY: test-only. `CreateJobObjectW` with null attributes and a null name makes an
            // unnamed job and returns its handle (null on failure, checked). `SetInformationJobObject`
            // reads one `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` from a live local of that type and the
            // size passed. `AssignProcessToJobObject` puts this (child) process in the job; the
            // pseudo-handle from `GetCurrentProcess` needs no closing, and the job handle is left
            // open until the child exits. Nothing keeps a pointer past the call.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                assert!(!handle.is_null(), "CreateJobObjectW failed");
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = flags;
                info.ProcessMemoryLimit = usize::try_from(process).unwrap();
                info.JobMemoryLimit = usize::try_from(job).unwrap();
                let len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap();
                assert!(
                    SetInformationJobObject(handle, JobObjectExtendedLimitInformation, (&raw const info).cast(), len) != 0,
                    "SetInformationJobObject failed"
                );
                assert!(AssignProcessToJobObject(handle, GetCurrentProcess()) != 0, "AssignProcessToJobObject failed (nested jobs need Windows 8)");
            }
        };
        let physical = crate::win32::total_physical().unwrap();
        join(JOB_OBJECT_LIMIT_PROCESS_MEMORY, PROCESS, 0);
        assert_eq!(job_limit(), Some(PROCESS), "a per-process limit");
        join(JOB_OBJECT_LIMIT_JOB_MEMORY, 0, JOB);
        assert_eq!(job_limit(), Some(JOB), "a whole-job limit (the nested job's own)");
        join(JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY, PROCESS, JOB);
        assert_eq!(job_limit(), Some(JOB), "both: the smaller");
        assert_eq!(effective_total(), Some(physical.min(JOB)));
        let below = (physical / 2) >> 20 << 20; // whole MiB
        join(JOB_OBJECT_LIMIT_JOB_MEMORY, 0, below);
        assert_eq!(job_limit(), Some(below), "a whole-job limit below the RAM");
        assert_eq!(effective_total(), Some(below), "the total is held to a job limit below the RAM");
    }

    /// Whether this is the child copy of `test`, which may put itself in jobs; otherwise run that child, which must pass.
    #[cfg(all(windows, target_pointer_width = "64"))]
    fn in_child(test: &str) -> bool {
        const CHILD: &str = "LIGHTCRAFT_SYSMEM_HEADROOM_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("1 passed"), "the child failed or didn't run the test:\n{text}");
        false
    }

    /// Put this (child) process in a new job limited to half the RAM, where nothing else runs. Returns the job's
    /// handle, open until the child exits, and its limit.
    #[cfg(all(windows, target_pointer_width = "64"))] // the limit may not fit a 32-bit `usize`
    #[allow(unsafe_code)]
    fn join_job_limited_to_half_the_ram() -> (windows_sys::Win32::Foundation::HANDLE, u64) {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let limit = (crate::win32::total_physical().unwrap() / 2) >> 20 << 20; // whole MiB
        // SAFETY: as in `a_job_with_known_limits_is_read_back_exactly`: an unnamed job, limits read from a live local
        // of the type and size passed, and this process put in it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            assert!(!job.is_null());
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = crate::limits::JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = usize::try_from(limit).unwrap();
            let len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap();
            assert!(SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const info).cast(), len) != 0);
            assert!(AssignProcessToJobObject(job, GetCurrentProcess()) != 0);
            (job, limit)
        }
    }

    /// Memory the job's processes hold is not in its headroom, and is back once they free it.
    #[test]
    #[cfg(all(windows, target_pointer_width = "64"))]
    fn job_headroom_leaves_out_what_the_job_uses() {
        use crate::limits::job_headroom;

        const HELD: usize = 256 << 20;
        if !in_child("tests::job_headroom_leaves_out_what_the_job_uses") {
            return;
        }
        join_job_limited_to_half_the_ram();
        let held = vec![1u8; HELD];
        let while_held = job_headroom().unwrap();
        assert_eq!(std::hint::black_box(&held).len(), HELD);
        drop(held);
        let after = job_headroom().unwrap();
        // half of it leaves room for what the test harness itself allocates meanwhile
        assert!(after >= while_held + (HELD as u64) / 2, "{while_held} bytes of room with {HELD} held, {after} after");
    }

    /// A launcher told that its job crossed a notification limit can still ask which one after `job_headroom` ran in
    /// the job: Windows answers that once. Checked for a low-memory limit, which the older query for notification
    /// limits doesn't report, and for a high one; the job's memory limit then counts whole.
    #[test]
    #[cfg(all(windows, target_pointer_width = "64"))]
    #[allow(unsafe_code)]
    fn job_headroom_leaves_a_launchers_notification_alone() {
        use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus};
        use windows_sys::Win32::System::JobObjects::{
            JOB_OBJECT_LIMIT_JOB_MEMORY_HIGH, JOB_OBJECT_LIMIT_JOB_MEMORY_LOW, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
            JOBOBJECT_LIMIT_VIOLATION_INFORMATION_2, JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2, JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2_0,
            JobObjectAssociateCompletionPortInformation, JobObjectLimitViolationInformation2, JobObjectNotificationLimitInformation2,
            QueryInformationJobObject, SetInformationJobObject,
        };

        use crate::limits::job_headroom;

        const MARK: u64 = 128 << 20;
        /// `JOB_OBJECT_MSG_NOTIFICATION_LIMIT` (winnt.h)
        const LIMIT_CROSSED: u32 = 11;

        /// A completion port that hears from `job` when its memory use crosses `MARK` in the direction `flag` names.
        fn watch(job: HANDLE, flag: u32) -> HANDLE {
            let limits = JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2 {
                LimitFlags: flag,
                Anonymous1: JOBOBJECT_NOTIFICATION_LIMIT_INFORMATION_2_0 { JobHighMemoryLimit: MARK },
                JobLowMemoryLimit: MARK,
                ..Default::default()
            };
            // SAFETY: `job` is an open job handle, and the new port stays open until this child exits. Each
            // `SetInformationJobObject` reads the size passed from a live local of the type its class takes. Nothing
            // keeps a pointer.
            unsafe {
                let port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1);
                assert!(!port.is_null());
                let listen = JOBOBJECT_ASSOCIATE_COMPLETION_PORT { CompletionKey: std::ptr::null_mut(), CompletionPort: port };
                let len = u32::try_from(size_of_val(&listen)).unwrap();
                assert!(SetInformationJobObject(job, JobObjectAssociateCompletionPortInformation, (&raw const listen).cast(), len) != 0);
                let len = u32::try_from(size_of_val(&limits)).unwrap();
                assert!(SetInformationJobObject(job, JobObjectNotificationLimitInformation2, (&raw const limits).cast(), len) != 0);
                port
            }
        }
        fn wait_until_notified(port: HANDLE) {
            let (mut message, mut key, mut process) = (0, 0, std::ptr::null_mut());
            while message != LIMIT_CROSSED {
                // SAFETY: `port` is an open completion port and the three pointers are to live locals of the types the
                // call fills. `process` receives a process id, not a pointer, and is not used.
                let ok = unsafe { GetQueuedCompletionStatus(port, &raw mut message, &raw mut key, &raw mut process, 60_000) };
                assert!(ok != 0, "no notification from the job");
            }
        }
        /// What a launcher asks once notified: which limits were crossed.
        fn crossed(job: HANDLE) -> u32 {
            let mut info = JOBOBJECT_LIMIT_VIOLATION_INFORMATION_2::default();
            let len = u32::try_from(size_of_val(&info)).unwrap();
            // SAFETY: `job` is an open job handle; the call writes at most `len` bytes, the size of the live local of
            // the type this class fills, and keeps no pointer; the returned-length pointer may be null.
            let ok =
                unsafe { QueryInformationJobObject(job, JobObjectLimitViolationInformation2, (&raw mut info).cast(), len, std::ptr::null_mut()) };
            assert!(ok != 0);
            info.ViolationLimitFlags
        }

        if !in_child("tests::job_headroom_leaves_a_launchers_notification_alone") {
            return;
        }
        let over_the_mark = || std::hint::black_box(vec![1u8; 256 << 20]);

        let (job, limit) = join_job_limited_to_half_the_ram();
        let held = over_the_mark();
        let port = watch(job, JOB_OBJECT_LIMIT_JOB_MEMORY_LOW);
        drop(held);
        wait_until_notified(port);
        let room = job_headroom();
        assert_eq!(crossed(job), JOB_OBJECT_LIMIT_JOB_MEMORY_LOW, "the launcher still learns that the job fell below its mark");
        assert_eq!(room, Some(limit));

        let (job, limit) = join_job_limited_to_half_the_ram();
        let port = watch(job, JOB_OBJECT_LIMIT_JOB_MEMORY_HIGH);
        let held = over_the_mark();
        wait_until_notified(port);
        let room = job_headroom();
        assert_eq!(crossed(job), JOB_OBJECT_LIMIT_JOB_MEMORY_HIGH, "the launcher still learns that the job went over its mark");
        assert_eq!(room, Some(limit));
        drop(held);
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
