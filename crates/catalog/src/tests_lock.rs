//! Issue #99: one process per library.

use std::path::PathBuf;

use crate::lock::{LOCK, OWNER};
use crate::*;

/// Taken by every test here that holds a lock in this process. On Unix, spawning the child of
/// [`lock_held_by_another_process_is_released_when_it_dies`] briefly copies this process's file
/// descriptors, close-on-exec lock files included, until the child's exec closes them. A lock
/// another test drops in that moment stays held by the copy, so acquiring it again could fail with
/// "in use".
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-lock-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn second_opener_is_refused_until_the_first_lets_go() {
    let _serial = serial();
    let dir = temp_dir("twice");
    let first = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(first.held());
    let owner: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    assert_eq!((owner.pid, owner.program.as_str()), (std::process::id(), "LightCraft"));

    // this very process holds it: refused, and said so, never blamed on another LightCraft (#2683)
    let e = LibraryLock::acquire(&dir, "lightcraft-cli").unwrap_err();
    assert!(matches!(&e, LockError::InThisProcess(program) if program == "LightCraft"), "the program that holds it: {e:?}");
    let msg = e.to_string();
    assert!(msg.contains("this LightCraft") && !msg.contains("another") && !msg.contains("Close it there"), "{msg}");

    drop(first);
    assert!(!dir.join(OWNER).exists(), "the owner note goes with the lock");
    assert!(dir.join(LOCK).exists(), "the lock file itself may stay: only a held lock refuses");
    let again = LibraryLock::acquire(&dir, "lightcraft-cli").unwrap();
    assert!(again.held());
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Files left behind by a crash (lock file + owner note) don't lock anyone out.
#[test]
fn leftover_lock_files_are_not_a_lock() {
    let _serial = serial();
    let dir = temp_dir("stale");
    std::fs::write(dir.join(LOCK), b"").unwrap();
    std::fs::write(dir.join(OWNER), br#"{"pid":999999,"host":"elsewhere","program":"LightCraft","version":"0.2.0","since":1}"#).unwrap();
    let l = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(l.held());
    let owner: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    assert_eq!(owner.pid, std::process::id(), "the note now names this process");
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A link planted at the owner note's name (`catalog.lock.owner`) in a library folder someone else
/// prepared is removed, never written through: the file it points to keeps its bytes, and the note
/// still lands in the library (as for the catalog's staging files, issue #1502).
#[cfg(unix)]
#[test]
fn a_link_at_the_owner_note_is_never_written_through() {
    let _serial = serial();
    let dir = temp_dir("owner-link");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"keep").unwrap();
    std::os::unix::fs::symlink(&victim, dir.join(OWNER)).unwrap();
    let l = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(l.held());
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    assert!(!std::fs::symlink_metadata(dir.join(OWNER)).unwrap().file_type().is_symlink(), "the link was replaced by the note");
    let owner: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    assert_eq!(owner.pid, std::process::id());
    drop(l);
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The note is what tells the folder that was locked from every other folder (issue #3240), so no two
/// locks write the same one, also when one process takes them in the same second. A note written
/// before it had a value of its own is still read.
#[test]
fn every_lock_writes_a_note_of_its_own() {
    let notes: std::collections::HashSet<Vec<u8>> =
        (0..2_000).map(|_| serde_json::to_vec_pretty(&LockOwner::this_process("LightCraft")).unwrap()).collect();
    assert_eq!(notes.len(), 2_000, "one note for each lock");
    let old: LockOwner = serde_json::from_slice(br#"{"pid":7,"host":"elsewhere","program":"LightCraft","version":"0.2.0","since":1}"#).unwrap();
    assert!(old.pid == 7 && old.token.is_empty());
}

/// Two libraries locked by one process in the same second: the folder of the second, put at the
/// path of the first, doesn't hold the first lock's note, so it isn't taken for the folder that was
/// locked.
#[cfg(unix)]
#[test]
fn the_folder_of_another_lock_taken_in_the_same_second_is_not_the_folder_that_was_locked() {
    let _serial = serial();
    let (first_dir, second_dir) = (temp_dir("same-second-one"), temp_dir("same-second-two"));
    let first = LibraryLock::acquire(&first_dir, "LightCraft").unwrap();
    let second = LibraryLock::acquire(&second_dir, "LightCraft").unwrap();
    assert_ne!(first.note(), second.note(), "each lock wrote its own note");

    let away = first_dir.with_extension("away");
    std::fs::rename(&first_dir, &away).unwrap();
    std::fs::rename(&second_dir, &first_dir).unwrap();
    let msg = first.folder().unwrap().check().expect_err("another library's folder is at the path now").to_string();
    assert!(msg.contains("is no longer the folder this library was opened from"), "{msg}");
    drop(second);
    drop(first);
    let _ = std::fs::remove_dir_all(&first_dir);
    let _ = std::fs::remove_dir_all(&away);
}

/// Another process holds the lock; when it is killed (a crash), the OS releases it.
#[test]
fn lock_held_by_another_process_is_released_when_it_dies() {
    let _serial = serial();
    let dir = temp_dir("child");
    let mut child = spawn_holder(&dir);
    let e = LibraryLock::acquire(&dir, "LightCraft").unwrap_err();
    let LockError::InUse(Some(who)) = &e else { panic!("{e:?}") };
    assert_eq!(who.pid, child.id());
    assert!(e.to_string().contains("on this computer") || who.host.is_empty(), "{e}");

    child.kill().unwrap(); // SIGKILL: no clean-up runs, like a crash
    child.wait().unwrap();
    assert!(dir.join(OWNER).exists(), "the crashed holder's note is left behind");
    let l = LibraryLock::acquire(&dir, "LightCraft").expect("the OS released the dead process's lock");
    assert!(l.held());
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2683: a note another process wrote names it, also when its process id is this process's (each
/// instance in its own PID namespace, as Flatpak runs them, has the same small id on one computer), and
/// so does one of a released version, whose token has no process key or which has no token.
#[test]
fn a_note_with_this_process_id_written_elsewhere_names_its_writer() {
    let _serial = serial();
    let dir = temp_dir("same-pid");
    let mut child = spawn_holder(&dir);
    let theirs: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    let me = std::process::id();
    let released = LockOwner { token: "0123456789abcdef".into(), ..theirs.clone() };
    let tokenless = LockOwner { token: String::new(), ..theirs.clone() };
    for note in [theirs, released, tokenless] {
        let same_pid = LockOwner { pid: me, ..note };
        std::fs::write(dir.join(OWNER), serde_json::to_vec(&same_pid).unwrap()).unwrap();
        let e = LibraryLock::acquire(&dir, "LightCraft").unwrap_err();
        assert!(matches!(&e, LockError::InUse(Some(who)) if *who == same_pid), "names its writer: {e:?}");
        assert!(e.to_string().contains(&format!("process {me}")), "{e}");
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2683: a note this process wrote while no lock of it is on the file (one being taken or
/// released in another thread, or a copy of one of its notes) names no one, whatever process id it
/// carries: who holds the lock is unknown.
#[test]
fn a_note_this_process_wrote_without_its_lock_names_no_one() {
    let _serial = serial();
    let dir = temp_dir("mine-unheld");
    let mut child = spawn_holder(&dir);
    let child_pid = child.id();
    for pid in [std::process::id(), child_pid] {
        let ours = LockOwner { pid, ..LockOwner::this_process("LightCraft") };
        std::fs::write(dir.join(OWNER), serde_json::to_vec(&ours).unwrap()).unwrap();
        let e = LibraryLock::acquire(&dir, "LightCraft").unwrap_err();
        assert!(matches!(e, LockError::InUse(None)), "who holds it is unknown: {e:?}");
        let msg = e.to_string();
        assert!(!msg.contains(&format!("process {pid}")) && !msg.contains("LightCraft"), "names no one: {msg}");
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2683: whether this process holds a library is told by its locks, not by the owner note,
/// which can be missing while this process holds the lock: not written (here a folder is at its
/// name, so it can't be), or not yet written or already removed by another thread's lock. A second
/// open is still told it is this process's own. (Unix only: how a folder at the note's name refuses
/// the note there is the file system's.)
#[cfg(unix)]
#[test]
fn a_lock_without_its_note_is_still_this_process_s() {
    let _serial = serial();
    let dir = temp_dir("no-note");
    std::fs::create_dir_all(dir.join(OWNER).join("blocked")).unwrap();
    let first = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(first.held() && first.note().is_none(), "held, with no note written");
    let e = LibraryLock::acquire(&dir, "lightcraft-cli").unwrap_err();
    assert!(matches!(&e, LockError::InThisProcess(program) if program == "LightCraft"), "{e:?}");
    drop(first);

    // a note removed while the lock is held: the same
    std::fs::remove_dir_all(dir.join(OWNER)).unwrap();
    let first = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    std::fs::remove_file(dir.join(OWNER)).unwrap();
    let e = LibraryLock::acquire(&dir, "lightcraft-cli").unwrap_err();
    assert!(matches!(&e, LockError::InThisProcess(_)), "{e:?}");
    drop(first);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2683: a copy of the note of a lock this process holds, in another library's folder (the
/// folder copied while open), doesn't make that library this process's: its lock is on another file.
/// Here a child process holds the copy's lock and hasn't replaced the copied note. Where the system
/// can't tell a file's identity, the copied note's token is all there is to go by, so the refusal is
/// then taken for this process's lock, as the module documents.
#[test]
fn a_copied_note_does_not_make_another_library_this_process_s() {
    let _serial = serial();
    for unknown_identity in [false, true] {
        crate::lock::UNKNOWN_IDENTITY.set(unknown_identity);
        let (a, b) = (temp_dir("copied-from"), temp_dir("copied-to"));
        let first = LibraryLock::acquire(&a, "LightCraft").unwrap();
        let mut child = spawn_holder(&b);
        std::fs::write(b.join(OWNER), first.note().expect("a note was written")).unwrap();
        let e = LibraryLock::acquire(&b, "lightcraft-cli").unwrap_err();
        child.kill().unwrap();
        child.wait().unwrap();
        if crate::lock::file_id(&std::fs::File::open(a.join(LOCK)).unwrap()).is_some() {
            assert!(matches!(e, LockError::InUse(None)), "held by someone this process can't name, not by itself: {e:?}");
        } else {
            assert!(matches!(e, LockError::InThisProcess(_)), "identity unknown: the copied token is taken for the lock: {e:?}");
        }
        // the library this process does hold is still told apart
        assert!(matches!(LibraryLock::acquire(&a, "lightcraft-cli"), Err(LockError::InThisProcess(_))));
        drop(first);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }
    crate::lock::UNKNOWN_IDENTITY.set(false);
}

/// Issue #2683: while two threads of this process take and release the same library over and over,
/// the OS lock alone decides: never two holders at once, and a refusal never names another program.
/// It is this process's (the lock is listed), or no one can tell (the attempt raced the other's take
/// or release, see the module documentation).
#[test]
fn a_refusal_while_another_thread_takes_or_releases_the_lock_names_no_other_program() {
    churn("churn", false);
}

/// The same where the system can't tell a file's identity, so the owner note's token tells this
/// process's lock.
#[test]
fn a_refusal_while_another_thread_takes_or_releases_a_lock_of_unknown_identity_names_no_other_program() {
    churn("churn-unknown", true);
}

/// Two threads take and release the library in `tag` over and over (as if the system can't tell
/// files apart: `unknown_identity`): one holder at a time, and every refusal names this process or no
/// one.
fn churn(tag: &str, unknown_identity: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let _serial = serial();
    let dir = temp_dir(tag);
    crate::lock::UNKNOWN_IDENTITY.set(unknown_identity);
    // one refusal for certain: another thread tries while this one holds the lock
    let held = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    let refused = std::thread::scope(|s| {
        s.spawn(|| {
            crate::lock::UNKNOWN_IDENTITY.set(unknown_identity);
            LibraryLock::acquire(&dir, "lightcraft-cli").err()
        })
        .join()
        .unwrap()
    });
    assert!(matches!(refused, Some(LockError::InThisProcess(_))), "{refused:?}");
    drop(held);
    let (wrong, holders, twice, raced) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for program in ["LightCraft", "lightcraft-cli"] {
            let (dir, wrong, holders, twice, raced) = (&dir, &wrong, &holders, &twice, &raced);
            s.spawn(move || {
                crate::lock::UNKNOWN_IDENTITY.set(unknown_identity);
                for _ in 0..1500 {
                    match LibraryLock::acquire(dir, program) {
                        Ok(lock) => {
                            if holders.fetch_add(1, SeqCst) > 0 {
                                twice.fetch_add(1, SeqCst);
                            }
                            holders.fetch_sub(1, SeqCst);
                            drop(lock);
                        }
                        Err(LockError::InThisProcess(_)) => {}
                        Err(LockError::InUse(None)) => {
                            raced.fetch_add(1, SeqCst);
                        }
                        Err(e) => {
                            eprintln!("{e:?}");
                            wrong.fetch_add(1, SeqCst);
                        }
                    }
                }
            });
        }
    });
    crate::lock::UNKNOWN_IDENTITY.set(false);
    eprintln!("{tag}: {} refusals in a race told no one could be identified", raced.into_inner());
    assert_eq!(twice.into_inner(), 0, "two holders at once");
    assert_eq!(wrong.into_inner(), 0, "refusals blamed on another program");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child process (see [`lock_holder_child`]) that holds the lock on `dir` once this returns.
fn spawn_holder(dir: &std::path::Path) -> std::process::Child {
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "tests_lock::lock_holder_child", "--ignored", "--test-threads=1"])
        .env("LC_LOCK_CHILD_DIR", dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !dir.join("child-locked").exists() {
        assert!(child.try_wait().unwrap().is_none(), "child exited before locking");
        assert!(std::time::Instant::now() < deadline, "child never locked");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child
}

/// The note a lock of another process with id `pid`, running `program`, writes: its token starts with
/// another process's key.
fn written_elsewhere(pid: u32, program: &str) -> LockOwner {
    let ours = LockOwner::this_process(program);
    let (key, rest) = ours.token.split_once('-').unwrap();
    let theirs = !u64::from_str_radix(key, 16).unwrap();
    LockOwner { pid, token: format!("{theirs:016x}-{rest}"), ..ours }
}

/// Run by [`spawn_holder`] in a child process: take the lock, say so, and wait to be killed.
#[test]
#[ignore = "helper process for spawn_holder"]
fn lock_holder_child() {
    let Some(dir) = std::env::var_os("LC_LOCK_CHILD_DIR") else { return };
    let _l = LibraryLock::acquire(std::path::Path::new(&dir), "lightcraft-cli").unwrap();
    std::fs::write(std::path::Path::new(&dir).join("child-locked"), b"").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(120));
}

/// Issue #680: a process spawned by any thread holds a copy of every descriptor until it execs
/// (close-on-exec only closes them then), and `flock` lasts while any copy of the descriptor is
/// open. Dropping the `LibraryLock` must still free the library, so it releases explicitly rather
/// than relying on its handle closing. A `try_clone` of the descriptor stands in for the child's
/// copy: it refers to the same open file description, which is exactly what the child gets.
#[cfg(unix)]
#[test]
fn the_library_is_free_once_dropped_even_if_a_child_holds_a_copy() {
    let dir = temp_dir("copy");
    let first = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    let copy = first.descriptor_copy().unwrap();
    drop(first);
    let again = LibraryLock::acquire(&dir, "lightcraft-cli").expect("the library is free once its LibraryLock is dropped");
    assert!(again.held());
    drop((again, copy));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #680, as it happens in practice: one thread spawns cheap children while another acquires,
/// drops and re-acquires the lock on its own directory. Every acquire must succeed (before the fix
/// a few per cent were refused with `InUse(None)`). Bounded: about two seconds of cycles, and on a
/// slow or loaded machine (the FreeBSD CI VM, where a spawn can take longer than that) until a few
/// children have been spawned during them, at most a minute.
#[cfg(unix)]
#[test]
fn dropping_the_lock_frees_the_library_while_another_thread_spawns_processes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// Children spawned while the lock cycles, at least, before the test may stop.
    const CHILDREN: usize = 5;

    let dir = temp_dir("spawn");
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let spawner = {
        let (stop, count) = (Arc::clone(&stop), Arc::clone(&count));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(mut c) = std::process::Command::new("true").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()
                {
                    let _ = c.wait();
                    count.fetch_add(1, Ordering::Relaxed);
                }
            }
            count.load(Ordering::Relaxed)
        })
    };
    let t0 = Instant::now();
    let enough = |cycles: usize| (cycles >= 200_000 || t0.elapsed() >= Duration::from_secs(2)) && count.load(Ordering::Relaxed) >= CHILDREN;
    let mut cycles = 0usize;
    let mut refused = Vec::new();
    while !enough(cycles) && t0.elapsed() < Duration::from_secs(60) {
        match LibraryLock::acquire(&dir, "LightCraft") {
            Ok(l) => assert!(l.held()), // dropped here: the next cycle must get it back
            Err(e) => refused.push(format!("cycle {cycles}: {e:?}")),
        }
        cycles += 1;
    }
    stop.store(true, Ordering::Relaxed);
    let spawned = spawner.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(spawned > 0, "the spawning thread never got a child off the ground");
    assert!(
        refused.is_empty(),
        "{} of {cycles} re-acquires refused while {spawned} children were spawned: {:?}",
        refused.len(),
        &refused[..refused.len().min(3)]
    );
}

/// Issue #2552: a `catalog.lock` planted as a link is never created or locked through. The library
/// opens unprotected (with a warning), the file the link points to isn't locked, and a dangling
/// link makes nothing at its target.
#[cfg(any(unix, windows))]
#[test]
fn a_link_at_the_lock_file_is_never_created_or_locked_through() {
    use crate::safe_file::plant_link as symlink;
    let _serial = serial();
    let dir = temp_dir("lock-link");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"keep").unwrap();
    if let Err(e) = symlink(&victim, &dir.join(LOCK)) {
        lightcraft_testkit::skip!(System, "can't make a file link here: {e}");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let l = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(!l.held(), "locked through the link");
    assert!(l.refused_entry(), "the link isn't named as the reason");
    assert!(std::fs::File::open(&victim).unwrap().try_lock().is_ok(), "the link's target is locked");
    drop(l);

    let dangling = temp_dir("lock-dangling");
    let target = dangling.join("made-through-link");
    symlink(&target, &dangling.join(LOCK)).unwrap();
    assert!(!LibraryLock::acquire(&dangling, "LightCraft").unwrap().held());
    assert!(!target.exists(), "a dangling link's target was created");
    for d in [&dir, &dangling] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Issue #3240: dropping the lock removes the owner note it wrote, and only that one. Another
/// process that has the folder open (the library on a share that the folder was mounted over)
/// wrote the note in the folder at the path now; removing it, as dropping the lock did before,
/// took away the only hint of who holds that library.
#[cfg(unix)]
#[test]
fn dropping_the_lock_keeps_the_owner_note_of_a_folder_that_replaced_the_locked_one() {
    let _serial = serial();
    let base = temp_dir("owner-replaced");
    let dir = base.join("lib");
    std::fs::create_dir(&dir).unwrap();
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(lock.held());
    std::fs::rename(&dir, base.join("lib.away")).unwrap();
    std::fs::create_dir(&dir).unwrap();
    let theirs = br#"{"pid":999999,"host":"elsewhere","program":"LightCraft","version":"0.2.0","since":1}"#;
    std::fs::write(dir.join(OWNER), theirs).unwrap();
    drop(lock);
    assert_eq!(std::fs::read(dir.join(OWNER)).ok().as_deref(), Some(&theirs[..]), "the note of the folder at the path now is theirs");
    let _ = std::fs::remove_dir_all(&base);
}

/// A folder that holds this lock's note, byte for byte, is the locked folder whatever its numbers say
/// ([`OpenedFolder::vouch`]): a copy of the library's folder made while it was open, put where the
/// locked one was, counts as it. So the note goes from there too, as from the locked folder.
/// (A note with other bytes is another's, as the test above has it.)
#[cfg(unix)]
#[test]
fn dropping_the_lock_removes_a_copy_of_its_note_from_the_folder_that_holds_it() {
    let _serial = serial();
    let base = temp_dir("owner-copied");
    let dir = base.join("lib");
    std::fs::create_dir(&dir).unwrap();
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    let note = std::fs::read(dir.join(OWNER)).unwrap();
    std::fs::rename(&dir, base.join("lib.away")).unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(OWNER), note).unwrap();
    drop(lock);
    assert!(!dir.join(OWNER).exists(), "the folder at the path holds exactly this lock's note: it is the locked folder");
    let _ = std::fs::remove_dir_all(&base);
}

/// The lock vouches for the note it wrote in the record of its folder: that is what recognizes the
/// folder when a file system numbers it anew (a drive mounted again), and what the library takes
/// over for its stores.
#[test]
fn the_lock_vouches_for_the_note_it_wrote_in_the_record_of_its_folder() {
    let _serial = serial();
    let dir = temp_dir("vouch");
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    let written = std::fs::read(dir.join(OWNER)).unwrap();
    assert_eq!(lock.note(), Some(written.as_slice()), "the bytes in the folder");
    assert_eq!(lock.folder().and_then(OpenedFolder::note), Some(written.as_slice()), "are what its folder's record vouches for");
    drop(lock);
    let _ = std::fs::remove_dir_all(&dir);
}

/// In the locked folder itself, a note another process wrote over this lock's is theirs too (a
/// share that lost this lock's hold and gave it to another computer): it stays when this lock
/// is dropped. On every system.
#[test]
fn dropping_the_lock_keeps_an_owner_note_another_process_wrote() {
    let _serial = serial();
    let dir = temp_dir("owner-theirs");
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(lock.held());
    let theirs = br#"{"pid":999999,"host":"elsewhere","program":"LightCraft","version":"0.2.0","since":1}"#;
    std::fs::write(dir.join(OWNER), theirs).unwrap();
    drop(lock);
    assert_eq!(std::fs::read(dir.join(OWNER)).ok().as_deref(), Some(&theirs[..]), "a note another process wrote is not ours to remove");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The inverse: the folder is the locked one and the note is as this lock wrote it, so it goes
/// (the library can be opened by the next program, with no note left naming this one).
#[test]
fn dropping_the_lock_removes_its_own_note_from_its_own_folder() {
    let _serial = serial();
    let dir = temp_dir("owner-own");
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    assert!(dir.join(OWNER).is_file());
    drop(lock);
    assert!(!dir.join(OWNER).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2683: where the system can't tell a file's identity (some Windows volumes, other systems),
/// this process's lock on it is recognised by the token in the owner note, so a second open in this
/// process is not blamed on a program that can't be identified. Only the locks of unknown identity
/// are tried that way.
#[test]
fn a_lock_of_unknown_identity_is_told_by_its_note_s_token() {
    use crate::lock::{Beside, Held, own_lock, refusal};
    let dir = std::path::Path::new("library");
    let ours = LockOwner::this_process("LightCraft");
    let held = vec![
        Held { file: None, token: ours.token.clone(), program: "LightCraft".into(), beside: Beside::Nothing },
        Held { file: Some((1, 2)), token: "elsewhere".into(), program: "lightcraft-cli".into(), beside: Beside::Nothing },
    ];
    for id in [None, Some((3, 4))] {
        let own = own_lock(&held, id);
        assert!(own.same.is_empty(), "no identity matches");
        assert!(own.unknown.iter().all(|h| h.token != "elsewhere"), "a lock of known identity on another file is not a candidate");
        let e = refusal(dir, own, Some(ours.clone()));
        assert!(matches!(&e, LockError::InThisProcess(p) if p == "LightCraft"), "{e:?}");
    }
    // a note this process wrote names no one when no lock of it matches; another's names it
    let stranger = LockOwner { pid: std::process::id(), ..LockOwner::this_process("LightCraft") };
    assert!(matches!(refusal(dir, own_lock(&held, None), Some(stranger)), LockError::InUse(None)));
    let other = LockOwner { host: "elsewhere-host".into(), ..written_elsewhere(std::process::id().wrapping_add(1), "someone") };
    assert!(matches!(refusal(dir, own_lock(&held, None), Some(other.clone())), LockError::InUse(Some(o)) if o == other));
    // this process's id on another computer is another process
    let same_pid_elsewhere = LockOwner { host: "elsewhere-host".into(), ..written_elsewhere(std::process::id(), "someone") };
    let e = refusal(dir, own_lock(&held, None), Some(same_pid_elsewhere.clone()));
    assert!(matches!(&e, LockError::InUse(Some(o)) if *o == same_pid_elsewhere), "{e:?}");
    assert!(e.to_string().contains("on elsewhere-host"), "{e}");
    assert!(matches!(refusal(dir, own_lock(&held, None), None), LockError::InUse(None)));
}

/// Issue #2683: a match by identity is this process's lock only when the owner note in the refused
/// folder agrees with it or tells nothing. Some systems give distinct files one identity (empty files
/// on FAT and exFAT volumes on macOS), so a note written there after this process took its lock names
/// who has that library open. Every pair of identity (same, other, unknown) and note (this lock's,
/// another process's, stale, copied from another lock of this process, missing).
#[test]
fn an_identity_match_decides_only_when_the_note_agrees_or_tells_nothing() {
    use crate::lock::{Beside, Held, own_lock, refusal};
    let dir = std::path::Path::new("library");
    let me = std::process::id();
    let ours = LockOwner::this_process("LightCraft");
    let sibling = LockOwner::this_process("LightCraft");
    let other = written_elsewhere(me.wrapping_add(1), "lightcraft-cli");
    let stale = written_elsewhere(me.wrapping_add(2), "LightCraft");
    let tokenless = LockOwner { token: String::new(), ..other.clone() };
    let lock = |file, owner: &LockOwner, beside| Held { file, token: owner.token.clone(), program: "LightCraft".into(), beside };
    // a second lock of this process, elsewhere, whose note may have been copied
    let sibling_held = Held { file: Some((9, 9)), token: sibling.token.clone(), program: "lightcraft-cli".into(), beside: Beside::Nothing };
    let mine = |e: &LockError| matches!(e, LockError::InThisProcess(p) if p == "LightCraft");
    let names = |e: &LockError, o: &LockOwner| matches!(e, LockError::InUse(Some(n)) if n == o);
    let no_one = |e: &LockError| matches!(e, LockError::InUse(None));

    for beside in [Beside::Nothing, Beside::Stale(stale.token.clone()), Beside::Stale(String::new()), Beside::Unknown] {
        let could_not_read = beside == Beside::Unknown;
        // the refused file has the identity of this process's lock
        let held = vec![lock(Some((1, 1)), &ours, beside.clone()), sibling_held.clone()];
        let same = |note: Option<&LockOwner>| refusal(dir, own_lock(&held, Some((1, 1))), note.cloned());
        let case = format!("{beside:?}");
        assert!(mine(&same(Some(&ours))), "same, this lock's note ({case})");
        assert!(mine(&same(None)), "same, note missing ({case})");
        assert!(mine(&same(Some(&tokenless))), "same, note without a token ({case})");
        let e = same(Some(&other));
        assert!(if could_not_read { mine(&e) } else { names(&e, &other) }, "same, another process's note ({case}): {e:?}");
        let e = same(Some(&stale));
        let stale_beside_it = beside == Beside::Stale(stale.token.clone());
        assert!(if stale_beside_it || could_not_read { mine(&e) } else { names(&e, &stale) }, "same, stale note ({case}): {e:?}");
        let e = same(Some(&sibling));
        assert!(if could_not_read { mine(&e) } else { no_one(&e) }, "same, copied note of another of this process's locks ({case}): {e:?}");

        // the refused file has another identity, or none
        for id in [Some((2, 2)), None] {
            let other_id = |note: Option<&LockOwner>| refusal(dir, own_lock(&held, id), note.cloned());
            assert!(no_one(&other_id(Some(&ours))), "{id:?}, a copy of this lock's note ({case})");
            assert!(no_one(&other_id(None)), "{id:?}, note missing ({case})");
            assert!(names(&other_id(Some(&other)), &other), "{id:?}, another process's note ({case})");
            assert!(names(&other_id(Some(&stale)), &stale), "{id:?}, stale note ({case})");
            assert!(no_one(&other_id(Some(&sibling))), "{id:?}, copied note ({case})");
        }
        // this process's lock is of unknown identity: its token tells it, whatever the refused file's
        let held = vec![lock(None, &ours, beside.clone()), sibling_held.clone()];
        for id in [Some((2, 2)), None] {
            let unknown = |note: Option<&LockOwner>| refusal(dir, own_lock(&held, id), note.cloned());
            assert!(mine(&unknown(Some(&ours))), "unknown, this lock's note ({case})");
            assert!(no_one(&unknown(None)), "unknown, note missing ({case})");
            assert!(names(&unknown(Some(&other)), &other), "unknown, another process's note ({case})");
            assert!(names(&unknown(Some(&stale)), &stale), "unknown, stale note ({case})");
            assert!(no_one(&unknown(Some(&sibling))), "unknown, copied note ({case})");
        }
    }

    // two of this process's locks share the identity: the one the note agrees with is named
    let held = vec![
        lock(Some((1, 1)), &ours, Beside::Nothing),
        Held { file: Some((1, 1)), token: sibling.token.clone(), program: "lightcraft-cli".into(), beside: Beside::Nothing },
    ];
    let e = refusal(dir, own_lock(&held, Some((1, 1))), Some(sibling.clone()));
    assert!(matches!(&e, LockError::InThisProcess(p) if p == "lightcraft-cli"), "{e:?}");
    assert!(names(&refusal(dir, own_lock(&held, Some((1, 1))), Some(other.clone())), &other));
}

/// Issue #2683, end to end: on a system that gives distinct lock files one identity, a library that
/// another process holds is not taken for the one this process holds: the other process's note
/// names it, as it would without the match.
#[test]
fn a_library_another_process_holds_under_a_shared_identity_is_told_by_its_note() {
    let _serial = serial();
    let (a, b) = (temp_dir("shared-id-a"), temp_dir("shared-id-b"));
    crate::lock::SHARED_IDENTITY.set(Some((7, 7)));
    let first = LibraryLock::acquire(&a, "LightCraft").unwrap();
    let mut child = spawn_holder(&b);
    let e = LibraryLock::acquire(&b, "LightCraft").unwrap_err();
    // and the library this process holds is still its own
    let again = LibraryLock::acquire(&a, "lightcraft-cli").unwrap_err();
    // with the child's note gone, the identity is all there is: it decides
    std::fs::remove_file(b.join(OWNER)).unwrap();
    let silent = LibraryLock::acquire(&b, "LightCraft").unwrap_err();
    crate::lock::SHARED_IDENTITY.set(None);
    let child_pid = child.id();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(&e, LockError::InUse(Some(o)) if o.pid == child_pid && o.program == "lightcraft-cli"), "{e:?}");
    assert!(matches!(&again, LockError::InThisProcess(p) if p == "LightCraft"), "{again:?}");
    assert!(matches!(&silent, LockError::InThisProcess(_)), "{silent:?}");
    drop(first);
    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

/// Issue #2683: a lock this process holds whose own note couldn't be written leaves the note that was
/// already there (left by a program that crashed); a second open is still told it is this process's.
#[test]
fn a_stale_note_beside_a_lock_that_could_not_write_its_own_is_still_this_process_s() {
    let _serial = serial();
    let dir = temp_dir("stale-beside");
    let crashed = written_elsewhere(std::process::id().wrapping_add(1), "LightCraft");
    std::fs::write(dir.join(OWNER), serde_json::to_vec(&crashed).unwrap()).unwrap();
    crate::lock::NOTE_UNWRITABLE.set(true);
    let first = LibraryLock::acquire(&dir, "LightCraft");
    crate::lock::NOTE_UNWRITABLE.set(false);
    let first = first.unwrap();
    assert!(first.held() && first.note().is_none(), "held, with no note written");
    let e = LibraryLock::acquire(&dir, "lightcraft-cli").unwrap_err();
    assert!(matches!(&e, LockError::InThisProcess(p) if p == "LightCraft"), "{e:?}");
    // a note written after the lock was taken is not the stale one: it names its writer
    let later = written_elsewhere(std::process::id().wrapping_add(3), "lightcraft-cli");
    std::fs::write(dir.join(OWNER), serde_json::to_vec(&later).unwrap()).unwrap();
    let e = LibraryLock::acquire(&dir, "lightcraft-cli").unwrap_err();
    if crate::lock::file_id(&std::fs::File::open(dir.join(LOCK)).unwrap()).is_some() {
        assert!(matches!(&e, LockError::InUse(Some(o)) if *o == later), "{e:?}");
    }
    drop(first);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2683: what a lock that couldn't write its owner note records about the note already in
/// its folder: that note's token, none, or (when it can't be read, or the path now leads to another
/// folder) that any note there may be its folder's.
#[test]
fn a_lock_that_could_not_write_its_note_records_the_note_already_there() {
    use crate::lock::{Beside, note_left};
    let dir = temp_dir("left");
    let folder = crate::opened_folder::OpenedFolder::at(&dir).ok();
    assert_eq!(note_left(&dir, folder.as_ref()), Beside::Stale(String::new()), "no note");
    let crashed = LockOwner::this_process("LightCraft");
    std::fs::write(dir.join(OWNER), serde_json::to_vec(&crashed).unwrap()).unwrap();
    assert_eq!(note_left(&dir, folder.as_ref()), Beside::Stale(crashed.token.clone()), "a stale note");
    std::fs::write(dir.join(OWNER), b"not a note").unwrap();
    assert_eq!(note_left(&dir, folder.as_ref()), Beside::Stale(String::new()), "something that is no note");
    // unreadable: a folder at the note's name
    std::fs::remove_file(dir.join(OWNER)).unwrap();
    std::fs::create_dir_all(dir.join(OWNER)).unwrap();
    assert_eq!(note_left(&dir, folder.as_ref()), Beside::Unknown, "unreadable");
    std::fs::remove_dir_all(dir.join(OWNER)).unwrap();
    // the path leads to another folder now (Windows: no folder is told from another there, see `opened_folder`)
    #[cfg(unix)]
    {
        let moved = dir.with_file_name(format!("{}-moved", dir.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_dir_all(&moved);
        std::fs::rename(&dir, &moved).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(note_left(&dir, folder.as_ref()), Beside::Unknown, "another folder at the path");
        let _ = std::fs::remove_dir_all(&moved);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// How many of this process's listed locks have the identity of `dir`'s lock file.
fn listed(dir: &std::path::Path) -> usize {
    crate::lock::listed(&dir.join(LOCK))
}

/// On this thread, stop every lock step `at` until `go` says so, telling `reached` first.
fn stop_at(at: crate::lock::TestStep, reached: std::sync::mpsc::Sender<()>, go: std::sync::mpsc::Receiver<()>) {
    crate::lock::STEP_HOOK.set(Some(Box::new(move |step| {
        if step == at {
            let _ = reached.send(());
            let _ = go.recv();
        }
        Ok(())
    })));
}

/// Its value, or a failure if it hasn't come in a minute (then something waits that shouldn't).
fn soon<T>(rx: &std::sync::mpsc::Receiver<T>, what: &str) -> T {
    rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap_or_else(|_| panic!("{what} didn't come: it waits on another step"))
}

/// `f` run on a thread of its own with `unknown` identities, its result back once it comes (see
/// [`soon`]).
fn on_thread<T: Send + 'static>(unknown: bool, what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        crate::lock::UNKNOWN_IDENTITY.set(unknown);
        let _ = tx.send(f());
    });
    let value = soon(&rx, what);
    thread.join().unwrap();
    value
}

/// A library stopped in each step (its lock call, note write, note removal or unlock: a share that
/// doesn't answer) holds up nothing else: another library opens and closes, another folder put at its
/// old path opens, and a second opener of that same library, through another path, is answered at
/// once from what the OS lock and the list say then. Known and unknown identities alike: nothing waits
/// for anything (issue #2683, review of the waits keyed by identity or path).
#[test]
fn a_slow_step_on_one_library_holds_up_nothing_and_its_own_second_opener_is_answered_at_once() {
    use crate::lock::TestStep;
    use std::sync::mpsc::channel;
    let _serial = serial();
    let steps = [TestStep::Lock, TestStep::WriteNote, TestStep::RemoveNote, TestStep::Unlock];
    for (unknown, at) in [false, true].into_iter().flat_map(|u| steps.map(|at| (u, at))) {
        let case = format!("{}-{at:?}", if unknown { "unknown" } else { "known" });
        crate::lock::UNKNOWN_IDENTITY.set(unknown);
        let a = temp_dir(&format!("slow-a-{case}"));
        let b = temp_dir(&format!("slow-b-{case}"));
        #[cfg(unix)]
        let a_again = {
            let link = std::env::temp_dir().join(format!("lc-lock-slow-link-{case}-{}", std::process::id()));
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&a, &link).unwrap();
            link
        };
        #[cfg(not(unix))]
        let a_again = a.clone();
        let releasing = matches!(at, TestStep::RemoveNote | TestStep::Unlock);
        // A, on its own thread, stopped at `at`; what its attempt gave comes back here
        let (reached_tx, reached) = channel();
        let (go, go_rx) = channel();
        let (a_tx, a_done) = channel();
        let worker = {
            let a = a.clone();
            std::thread::spawn(move || {
                crate::lock::UNKNOWN_IDENTITY.set(unknown);
                let early = releasing.then(|| LibraryLock::acquire(&a, "LightCraft").unwrap());
                stop_at(at, reached_tx, go_rx);
                match early {
                    Some(lock) => {
                        drop(lock);
                        let _ = a_tx.send(None);
                    }
                    None => {
                        let _ = a_tx.send(Some(LibraryLock::acquire(&a, "LightCraft")));
                    }
                }
            })
        };
        soon(&reached, "A reaching its step");
        // another library opens and closes meanwhile
        let b_held = {
            let b = b.clone();
            on_thread(unknown, "B's open and close", move || LibraryLock::acquire(&b, "lightcraft-cli").map(|l| l.held()))
        };
        assert!(b_held.is_ok_and(|h| h), "{case}: B opened");
        // another folder put at A's path (A's moved away: a renamed folder, a share mounted again) opens
        #[cfg(unix)]
        {
            let moved = a.with_extension("moved");
            std::fs::rename(&a, &moved).unwrap();
            std::fs::create_dir(&a).unwrap();
            let other = a.clone();
            let got = on_thread(unknown, "the other folder at A's path", move || LibraryLock::acquire(&other, "lightcraft-cli").map(|l| l.held()));
            assert!(got.is_ok_and(|h| h), "{case}: the other folder at A's path opened");
            std::fs::remove_dir_all(&a).unwrap();
            std::fs::rename(&moved, &a).unwrap();
        }
        // A's own second opener: answered at once, from where A stands
        let again = a_again.clone();
        let second = on_thread(unknown, "the second opener of A", move || LibraryLock::acquire(&again, "lightcraft-cli"));
        match (&second, at) {
            // A hasn't locked yet: the second opener gets the lock
            (Ok(l), TestStep::Lock) => assert!(l.held(), "{case}"),
            // listed from the lock on, until unlocked: its own, told by identity whether the note is
            // there or not, by the note's token where identity is unknown (so not before the note is
            // written or after it is removed: no one can be identified)
            (Err(LockError::InThisProcess(_)), TestStep::RemoveNote) => {}
            (Err(LockError::InThisProcess(_)), TestStep::WriteNote | TestStep::Unlock) if !unknown => {}
            (Err(LockError::InUse(None)), TestStep::WriteNote | TestStep::Unlock) if unknown => {}
            _ => panic!("{case}: second opener of A told {:?}", second.as_ref().map(LibraryLock::held)),
        }
        go.send(()).unwrap();
        let a_lock = soon(&a_done, "A's step");
        match (&a_lock, at) {
            (None, TestStep::RemoveNote | TestStep::Unlock) => {}
            // refused: the second opener holds it now
            (Some(Err(LockError::InThisProcess(_))), TestStep::Lock) => {}
            (Some(Ok(l)), TestStep::WriteNote) => assert!(l.held(), "{case}"),
            _ => panic!("{case}: A's step ended with {:?}", a_lock.as_ref().map(|r| r.as_ref().map(LibraryLock::held))),
        }
        drop(a_lock);
        drop(second);
        worker.join().unwrap();
        crate::lock::UNKNOWN_IDENTITY.set(unknown);
        assert_eq!(listed(&a), 0, "{case}: no entry left for A");
        crate::lock::UNKNOWN_IDENTITY.set(false);
        #[cfg(unix)]
        let _ = std::fs::remove_file(&a_again);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }
    crate::lock::UNKNOWN_IDENTITY.set(false);
}

/// A step that fails, returns early or panics leaves no entry behind: the library can be opened
/// again, and a later refusal isn't taken for this process's.
#[test]
fn a_failed_step_leaves_no_entry_behind() {
    use crate::lock::TestStep;
    let _serial = serial();
    let dir = temp_dir("failed-step");
    let fail_at = |at: TestStep, panics: bool| {
        crate::lock::STEP_HOOK.set(Some(Box::new(move |step| {
            if step == at {
                assert!(!panics, "a panic at {at:?} (test)");
                return Err(std::io::Error::other("failed (test)"));
            }
            Ok(())
        })));
    };
    let clear = || crate::lock::STEP_HOOK.set(None);
    let reopens = |why: &str| {
        let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap_or_else(|e| panic!("{why}: {e}"));
        assert!(lock.held(), "{why}");
        assert_eq!(listed(&dir), 1, "{why}: listed while held");
        drop(lock);
        assert_eq!(listed(&dir), 0, "{why}: not listed once released");
    };
    // the lock call fails: opened unlocked, not listed
    fail_at(TestStep::Lock, false);
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    clear();
    assert!(!lock.held());
    assert_eq!(listed(&dir), 0, "a failed lock call");
    drop(lock);
    reopens("after a failed lock call");
    // the note can't be written: held and listed, gone once released
    fail_at(TestStep::WriteNote, false);
    let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
    clear();
    assert!(lock.held());
    assert_eq!(listed(&dir), 1, "held without its note");
    // a refusal leaves no entry of its own
    assert!(matches!(LibraryLock::acquire(&dir, "lightcraft-cli"), Err(LockError::InThisProcess(_))));
    assert_eq!(listed(&dir), 1, "a refusal");
    drop(lock);
    reopens("after a note that couldn't be written");
    // the note can't be removed, or the unlock fails
    for at in [TestStep::RemoveNote, TestStep::Unlock] {
        let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
        fail_at(at, false);
        drop(lock);
        clear();
        assert_eq!(listed(&dir), 0, "{at:?} failed");
        let _ = std::fs::remove_file(dir.join(OWNER));
        reopens(&format!("after {at:?} failed"));
    }
    // a panic in the middle of each step
    for at in [TestStep::Lock, TestStep::WriteNote] {
        fail_at(at, true);
        let r = std::panic::catch_unwind(|| LibraryLock::acquire(&dir, "LightCraft").map(|l| l.held()));
        clear();
        assert!(r.is_err(), "{at:?}: the test's panic");
        assert_eq!(listed(&dir), 0, "a panic at {at:?}");
        let _ = std::fs::remove_file(dir.join(OWNER));
        reopens(&format!("after a panic at {at:?}"));
    }
    for at in [TestStep::RemoveNote, TestStep::Unlock] {
        let lock = LibraryLock::acquire(&dir, "LightCraft").unwrap();
        fail_at(at, true);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(lock)));
        clear();
        assert!(r.is_err(), "{at:?}: the test's panic");
        assert_eq!(listed(&dir), 0, "a panic at {at:?}");
        let _ = std::fs::remove_file(dir.join(OWNER));
        reopens(&format!("after a panic at {at:?}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
