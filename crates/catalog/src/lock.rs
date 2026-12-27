//! One process per library: an exclusive OS lock on `<library>/catalog.lock`, held for as long as
//! the library is open (issue #99).
//!
//! Two processes on the same library (the app and `lightcraft-cli --library`, two app instances,
//! two computers on a shared folder) would each keep their own catalog and `seq` counter, and
//! whichever wrote the last snapshot would silently drop the other's edits. So opening a library
//! takes the lock first, and a second opener is refused: [`LockError::InUse`] when another program
//! (or one that can't be identified) holds it, [`LockError::InThisProcess`] when this process does.
//!
//! - The lock is the OS's (`flock` on Unix, `LockFileEx` on Windows, via [`std::fs::File::try_lock`]):
//!   it is released explicitly when the [`LibraryLock`] is dropped and, after a crash or a kill, by
//!   the OS when the process ends. A `catalog.lock` file left behind is therefore never "stale":
//!   only a lock that's actually held refuses the open.
//! - Dropping the lock calls [`std::fs::File::unlock`] rather than relying on the handle closing.
//!   On Unix an `flock` lock belongs to the open file description and lasts while *any* descriptor
//!   on it is open; a process that another thread is spawning holds a copy of every descriptor
//!   (`O_CLOEXEC` only closes them at `execve`), so closing ours would leave the library "already
//!   open" for a moment and a re-open would be refused (issue #680). `LOCK_UN` through our
//!   descriptor frees the lock whatever copies a child still holds.
//! - Who holds it (process id, computer, program, version) is written to `catalog.lock.owner`, for
//!   the error message. Only dropping the [`LibraryLock`] removes it, so a program that ends with
//!   `std::process::exit` releases the lock first (`Session::release_library_lock`). Dropping
//!   removes only the note this lock wrote itself, with the bytes it wrote, and only while the
//!   path still leads to the folder it locked (a folder that holds exactly that note is it, whatever
//!   its numbers say: [`OpenedFolder::vouch`]): a note in another folder (a share mounted over the
//!   library's folder), or one another process wrote over ours, belongs to whoever has that library
//!   open (issue #3240). It's a separate file because a Windows lock also blocks reading the
//!   locked file. It's only a hint: it may be missing or left over from a crash. The note holds a
//!   value no other lock's note has ([`LockOwner::token`]), so no two folders hold the same note.
//! - A refused open is checked against the locks this process holds ([`HELD`], issue #2683): if one
//!   of them is on a file with the same identity as the one that refused it (same device and inode
//!   on Unix, same volume and file ID on Windows), the library is taken to be open in this process
//!   already ([`LockError::InThisProcess`]), not blamed on another program. Not the folder: a copy of
//!   the folder holds a copy of the note. The identity is usually that file's alone, but not always:
//!   some systems give distinct files one number (empty files, as `catalog.lock` is, on FAT and
//!   exFAT volumes on macOS), and two volumes can carry the same numbers (a sector-by-sector copy of
//!   a drive). So a match decides only when the note in the refused folder agrees with that lock or
//!   tells nothing: it is missing, unreadable or has no token, it is the note that lock wrote, or that
//!   lock couldn't write its own and the note is the one that was already there (a stale note) or
//!   what was there couldn't be read then. Any other note was written there after this process took
//!   that lock, which no LightCraft holding that same file could do, so it names who has the library
//!   open, as it would without a match. Only where the system can't tell a file's identity does the
//!   note's token alone decide: a refusal whose note carries the token of one of this process's locks
//!   of unknown identity is that lock's (a copy of that note in a copied folder could then still be
//!   taken for it: on such systems nothing better is known).
//!   Taking a lock and writing its note, and removing the note and releasing the lock, are each one
//!   step, listed in [`HELD`] while under way; a step waits only for another one on the same lock
//!   file ([`Order`]: its identity, or where that is unknown its own path), and a refused attempt
//!   reads the note and the list before it leaves the list. So a refusal never sees one of this
//!   process's locks half taken or half released, nor without the note it wrote, and a library on a
//!   share that doesn't answer holds up no other library, whether its identity is known or not.
//!   Otherwise the note names who has the library open, unless it names this process, which then
//!   doesn't hold it (or can't tell its file): who does is unknown.
//! - File systems without lock support (some network shares): the library opens unlocked, with a
//!   warning — refusing it would lock the user out of their own library. Locks over SMB/NFS are
//!   advisory and depend on the server; the owner file is then the only hint.
//! - A `catalog.lock` that is a link, or anything else that isn't a regular file, is never created
//!   or locked through (issue #2552): the library opens unlocked, with a warning that says to remove
//!   it ([`LibraryLock::refused_entry`]). Until it is removed, a second program can open the library
//!   too, as on a file system without locks; deleting what the user put there unasked seemed worse.
//! - Browser storage (OPFS) has no file locks: see the web host for its own guard.

use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use crate::opened_folder::OpenedFolder;

/// The lock file in the library directory.
pub const LOCK: &str = "catalog.lock";
/// Who holds the lock (JSON, see [`LockOwner`]).
pub const OWNER: &str = "catalog.lock.owner";

/// Who has the library open (as written in [`OWNER`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LockOwner {
    pub pid: u32,
    /// Computer name, if known.
    pub host: String,
    /// The program (`LightCraft`, `lightcraft-cli`…) and its version.
    pub program: String,
    pub version: String,
    /// When it opened the library (seconds since 1970).
    pub since: u64,
    /// This lock's alone, also among those one process takes in the same second: the note is what
    /// tells the folder that was locked from every other ([`OpenedFolder::vouch`], issue #3240), so
    /// no two may be the same. A count of locks mixed with a random key. Not a secret.
    pub token: String,
}

impl LockOwner {
    /// This process, as `program`.
    pub fn this_process(program: &str) -> LockOwner {
        LockOwner {
            pid: std::process::id(),
            host: host_name(),
            program: program.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            since: web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            token: lock_token(),
        }
    }

    /// "LightCraft 0.3.0 (process 123 on studio-mac)".
    pub fn describe(&self) -> String {
        let program = if self.program.is_empty() { "another LightCraft" } else { self.program.as_str() };
        let version = if self.version.is_empty() { String::new() } else { format!(" {}", self.version) };
        let host = if self.host.is_empty() {
            String::new()
        } else if self.host == host_name() {
            " on this computer".to_string()
        } else {
            format!(" on {}", self.host)
        };
        format!("{program}{version} (process {}{host})", self.pid)
    }
}

/// The computer's name, best effort (empty if unknown).
fn host_name() -> String {
    let env = ["COMPUTERNAME", "HOSTNAME"].iter().find_map(|k| std::env::var(k).ok().filter(|h| !h.trim().is_empty()));
    env.or_else(|| std::fs::read_to_string("/etc/hostname").ok()).map(|h| h.trim().to_string()).filter(|h| !h.is_empty()).unwrap_or_default()
}

/// A value no other lock's note has ([`LockOwner::token`]).
fn lock_token() -> String {
    static LOCKS: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(LOCKS.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", h.finish())
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another program, or one that can't be identified, has the library open.
    #[error("{}", in_use_message(.0.as_ref()))]
    InUse(Option<LockOwner>),
    /// This process already holds the library's lock, taken for the program named (issue #2683):
    /// the library is open in it, or was and a task on it hasn't finished. Nothing else has it open.
    #[error("This library is already open in this {0} (or was, and a task on it hasn't finished), so it can't be opened a second time.")]
    InThisProcess(String),
}

/// What [`LockError::InUse`] says: who has the library open, or that no one can tell.
fn in_use_message(owner: Option<&LockOwner>) -> String {
    match owner {
        Some(owner) => format!("This library is already open in {}. Close it there first.", owner.describe()),
        // anything that locks the file is refused the same way, so the holder may not be a LightCraft at all
        None => "This library is already open in a program that can't be identified. Close that program first.".to_string(),
    }
}

/// A lock this process holds: the locked file's identity ([`file_id`], `None`: unknown), its note's
/// [`LockOwner::token`], the program it was taken for and which owner note its folder may hold.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Held {
    pub(crate) file: Option<FileId>,
    pub(crate) token: String,
    pub(crate) program: String,
    pub(crate) beside: Beside,
}

/// Which owner note the folder of a lock this process holds may hold, besides one with the lock's own
/// token: nothing else can write one there while the lock is held.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Beside {
    /// The lock wrote its own note: no other.
    Nothing,
    /// The lock couldn't write its own; the note already there then has this token (empty: there was
    /// none, or one without a token).
    Stale(String),
    /// The lock couldn't write its own, nor read what was there: any note may be its folder's.
    Unknown,
}

impl Held {
    /// A note with `token` (not empty) can be in this lock's folder.
    fn may_have(&self, token: &str) -> bool {
        token == self.token
            || match &self.beside {
                Beside::Nothing => false,
                Beside::Stale(stale) => stale == token,
                Beside::Unknown => true,
            }
    }
}

/// Every lock this process holds, takes or releases now. Its mutex covers this list only, never disk
/// work: a step that waits on a share that doesn't answer stops no other library's open or close. The
/// order of the steps for one library is kept by its entry's [`State`]: a step on a file (taking or
/// releasing its lock, with its owner note) starts only when no other step on the same lock file
/// ([`Order`]) is under way ([`Step::begin`]), and its entry says which step it is. So a refusal, which
/// is told while its own attempt is still listed as being taken, never sees one of this process's
/// locks half taken or half released, nor one without the note it wrote. The [`Order`] key is worked
/// out before the mutex is taken. The list and the OS's
/// locks agree except after an unlock that failed: the entry goes, but a copy of the handle that a
/// spawning child still has keeps the OS lock until that copy is closed too.
static HELD: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// Told whenever a step ends, for the steps waiting on it.
static STEP_ENDED: Condvar = Condvar::new();

fn held_locks() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A lock of this process in [`HELD`], and where it stands.
#[derive(Debug)]
struct Entry {
    lock: Held,
    order: Order,
    state: State,
}

/// Which lock file a step is on, for the order of steps ([`Step::begin`]): its identity where the
/// system tells it, else the lock file's own path, resolved (links followed) where it can be. An
/// unknown identity is a normal case (Windows volumes and shares that give no file ID, a failed
/// `fstat`, systems without file identity), so it must not be one key for every library: then a
/// library on a share that doesn't answer would hold up every other such library's open and close.
/// Two paths to one such folder that don't resolve to one path (two share names for one folder, or
/// a path that can't be resolved) are not ordered against each other; the OS lock alone decides
/// whether the lock is given, so that only changes which refusal message a racing open gets.
#[derive(Clone, Debug, PartialEq)]
enum Order {
    File(FileId),
    Path(PathBuf),
}

impl Order {
    /// The order key of the lock file at `path`, with identity `id`. May touch the disk (resolving
    /// `path`), so never called with [`HELD`]'s mutex held; never fails: a path that can't be
    /// resolved is taken as given (made absolute where it can be).
    fn of(id: Option<FileId>, path: &Path) -> Order {
        match id {
            Some(id) => Order::File(id),
            None => Order::Path(std::fs::canonicalize(path).or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_path_buf())),
        }
    }
}

/// Where a lock of this process stands.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    /// Its file is being locked and its note written, or the attempt is being refused.
    Taking,
    /// Held, its note written (or known not to be).
    Held,
    /// Its note is being removed and its file unlocked.
    Releasing,
}

/// A step on one lock's file under way, listed in [`HELD`] as [`State::Taking`] or
/// [`State::Releasing`]. Ending it any way but [`Step::hold`] (a refusal, a failure, an early return
/// or a panic) takes the lock's entry out of the list.
struct Step {
    token: String,
    kept: bool,
}

impl Step {
    /// Start a step for `lock` (new: taking it; listed already: releasing it) once no other step with
    /// the same `order` key is under way. A second opener of a library this process is taking or
    /// releasing therefore waits for that step, on that library's disk only, and is then told as
    /// after it: refused as this process's while held, or given the lock once released.
    fn begin(lock: Held, order: Order) -> Step {
        let mut list = held_locks();
        while list.iter().any(|e| e.state != State::Held && e.lock.token != lock.token && e.order == order) {
            #[cfg(test)]
            let _ = test_step(TestStep::Wait);
            list = STEP_ENDED.wait(list).unwrap_or_else(PoisonError::into_inner);
        }
        match list.iter_mut().find(|e| e.lock.token == lock.token) {
            Some(listed) => listed.state = State::Releasing,
            None => list.push(Entry { lock: lock.clone(), order, state: State::Taking }),
        }
        Step { token: lock.token, kept: false }
    }

    /// The lock is taken: list it as held, with which note its folder may hold besides its own.
    fn hold(mut self, beside: Beside) {
        let mut list = held_locks();
        if let Some(e) = list.iter_mut().find(|e| e.lock.token == self.token) {
            e.lock.beside = beside;
            e.state = State::Held;
        }
        self.kept = true;
        STEP_ENDED.notify_all();
    }

    /// What this process's held locks say about the file `id`, whose lock this step was refused.
    fn refused(self, id: Option<FileId>) -> Own {
        let held: Vec<Held> = held_locks().iter().filter(|e| e.state == State::Held).map(|e| e.lock.clone()).collect();
        own_lock(&held, id)
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        if !self.kept {
            held_locks().retain(|e| e.lock.token != self.token);
            STEP_ENDED.notify_all();
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TestStep {
    /// The OS lock call.
    Lock,
    /// Writing the owner note.
    WriteNote,
    /// Removing the owner note.
    RemoveNote,
    /// The OS unlock call.
    Unlock,
    /// About to wait for another step on the same file (the list's mutex is held: don't block here).
    Wait,
}

#[cfg(test)]
thread_local! {
    /// Tests only: called at each [`TestStep`] of this thread's locks; an error fails that step.
    #[allow(clippy::type_complexity)]
    pub(crate) static STEP_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(TestStep) -> io::Result<()>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests only: how many of this process's locks (held, being taken or released) are on the lock file
/// at `path` (by [`Order`], with this thread's identity hooks).
#[cfg(test)]
pub(crate) fn listed(path: &Path) -> usize {
    let order = Order::of(File::open(path).ok().and_then(|f| file_id(&f)), path);
    held_locks().iter().filter(|e| e.order == order).count()
}

#[cfg(test)]
fn test_step(step: TestStep) -> io::Result<()> {
    STEP_HOOK.with(|h| h.borrow_mut().as_mut().map_or(Ok(()), |hook| hook(step)))
}

/// A file's volume and its number there.
pub(crate) type FileId = (u64, u128);

/// Which file `file` is: its device and inode number on Unix, its volume and full file ID on Windows
/// ([`crate::safe_file::open_file_id`]) (`None`: unknown: Windows volumes and shares that give no file
/// ID, a failed `fstat`, and systems without file identity).
pub(crate) fn file_id(file: &File) -> Option<FileId> {
    #[cfg(test)]
    if UNKNOWN_IDENTITY.with(std::cell::Cell::get) {
        return None;
    }
    #[cfg(test)]
    if let Some(id) = SHARED_IDENTITY.with(std::cell::Cell::get) {
        return Some(id);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata().ok().map(|m| (m.dev(), u128::from(m.ino())))
    }
    #[cfg(windows)]
    {
        crate::safe_file::open_file_id(file).map(|(volume, id)| (volume, u128::from_le_bytes(id)))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

#[cfg(test)]
thread_local! {
    /// Tests only: locks this thread takes act as on a system that can't tell a file's identity.
    pub(crate) static UNKNOWN_IDENTITY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests only: every lock file this thread opens has this identity, as on a system that gives
    /// distinct files one number.
    pub(crate) static SHARED_IDENTITY: std::cell::Cell<Option<FileId>> = const { std::cell::Cell::new(None) };
    /// Tests only: locks this thread takes can't write their owner note.
    pub(crate) static NOTE_UNWRITABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What this process's locks say about a refused open of the file `id`.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Own {
    /// This process's locks on a file with that identity: it may be theirs (see [`refusal`]).
    pub(crate) same: Vec<Held>,
    /// This process's locks whose file's identity is unknown: any of them may be on this file, which
    /// only the owner note's token can then tell.
    pub(crate) unknown: Vec<Held>,
}

/// Look `id` up in `held` (see [`Own`]).
pub(crate) fn own_lock(held: &[Held], id: Option<FileId>) -> Own {
    Own {
        same: held.iter().filter(|h| id.is_some() && h.file == id).cloned().collect(),
        unknown: held.iter().filter(|h| h.file.is_none()).cloned().collect(),
    }
}

/// The refusal for a lock held when `dir` was opened, `own` being what this process's locks say
/// about that file and `note` the owner note there (`None`: missing or unreadable).
pub(crate) fn refusal(dir: &Path, own: Own, note: Option<LockOwner>) -> LockError {
    let me = std::process::id();
    let token = note.as_ref().map(|n| n.token.as_str()).filter(|t| !t.is_empty());
    // a lock on a file of the same identity is this one, unless the note there was written after that
    // lock was taken (the identity is then another file's too); where identities are unknown the
    // note's token is the one sign that the lock is one of ours
    let by_id = own.same.iter().find(|h| token.is_none_or(|t| h.may_have(t)));
    let by_note = || own.unknown.iter().find(|h| token.is_some_and(|t| t == h.token));
    if let Some(h) = by_id.or_else(by_note) {
        // by design too: a library closed or switched away from keeps its lock until a task on it ends
        log::warn!("library {}: not opened, because this process ({me}) still holds its lock, taken for {}", dir.display(), h.program);
        if log::log_enabled!(log::Level::Debug) {
            // only then: resolving a backtrace can take a while
            log::debug!("library {}: refused open at:\n{}", dir.display(), std::backtrace::Backtrace::force_capture());
        }
        return LockError::InThisProcess(h.program.clone());
    }
    // the note names this process only if it names this computer too (a share reaches other computers);
    // it may be a copy, made with the folder, of a note one of this process's locks wrote elsewhere
    if !note.as_ref().is_some_and(|n| n.pid == me && (n.host.is_empty() || n.host == host_name())) {
        return LockError::InUse(note);
    }
    log::warn!(
        "library {}: {LOCK} is held, so it was not opened. Its owner note names this process id ({me}) but this process doesn't hold the lock; who does is unknown",
        dir.display()
    );
    LockError::InUse(None)
}

/// The exclusive lock on a library directory; released on drop (and by the OS if the process
/// dies).
#[derive(Debug)]
pub struct LibraryLock {
    dir: PathBuf,
    /// `None` when the file system can't lock (the library is open unlocked).
    file: Option<File>,
    held: bool,
    /// The folder `dir` named when the lock was taken: the lock file and the owner note are in it
    /// (`None`: it couldn't be looked at).
    folder: Option<OpenedFolder>,
    /// The owner note as this lock wrote it (`None`: it wrote none).
    note: Option<Vec<u8>>,
    /// Not held because `catalog.lock` is a link, a folder or anything else that isn't a regular file.
    refused_entry: bool,
    /// This lock's [`LockOwner::token`], under which [`HELD`] lists it while held (empty: not held).
    token: String,
}

impl LibraryLock {
    /// Lock `dir` (which must exist) for this process. Fails when the lock is held: by another program
    /// ([`LockError::InUse`]) or by a lock this process already holds ([`LockError::InThisProcess`]).
    pub fn acquire(dir: &Path, program: &str) -> Result<LibraryLock, LockError> {
        let folder = OpenedFolder::at(dir).ok();
        let unlocked = |why: io::Error| {
            log::warn!("library {}: can't lock {LOCK} ({why}); opening it without protection against a second program", dir.display());
            // what is at the name now, not the error's kind, which a file system can give for other reasons too
            let refused_entry = std::fs::symlink_metadata(dir.join(LOCK)).is_ok_and(|m| !m.file_type().is_file());
            LibraryLock { dir: dir.to_path_buf(), file: None, held: false, folder: folder.clone(), note: None, refused_entry, token: String::new() }
        };
        // never through a link at the name, which would create or lock a file elsewhere (issue #2552)
        let file = match crate::safe_file::open_or_create_regular(&dir.join(LOCK), OpenOptions::new().read(true).write(true)) {
            Ok((f, _)) => f,
            Err(e) => return Ok(unlocked(e)),
        };
        let id = file_id(&file);
        // outside HELD's mutex: resolving the path may wait on this library's disk
        let order = Order::of(id, &dir.join(LOCK));
        let owner = LockOwner::this_process(program);
        // the attempt is listed as being taken until its note is written, or until it is told as refused:
        // a refusal never reads the note of this process's lock before it's written (see HELD)
        let step = Step::begin(Held { file: id, token: owner.token.clone(), program: program.to_string(), beside: Beside::Unknown }, order);
        #[cfg(test)]
        let tried = test_step(TestStep::Lock).map_err(TryLockError::Error).and_then(|()| file.try_lock());
        #[cfg(not(test))]
        let tried = file.try_lock();
        let note = match tried {
            Ok(()) => {
                let note = serde_json::to_vec_pretty(&owner).ok().and_then(|json| match write_note(dir, folder.as_ref(), &json) {
                    Ok(()) => Some(json),
                    Err(e) => {
                        log::warn!("library {}: can't write {OWNER}: {e}", dir.display());
                        None
                    }
                });
                step.hold(if note.is_some() { Beside::Nothing } else { note_left(dir, folder.as_ref()) });
                note
            }
            // this process's lock on this very file, if it holds one, and the note there
            Err(TryLockError::WouldBlock) => {
                let note = read_note(dir).ok().flatten();
                return Err(refusal(dir, step.refused(id), note));
            }
            Err(TryLockError::Error(e)) => {
                drop(step);
                return Ok(unlocked(e));
            }
        };
        // from now on the folder that holds this note is the locked one, whatever its numbers say
        if let (Some(folder), Some(json)) = (&folder, &note) {
            folder.vouch(json);
        }
        Ok(LibraryLock { dir: dir.to_path_buf(), file: Some(file), held: true, folder, note, refused_entry: false, token: owner.token })
    }

    /// The OS lock is held (`false`: opened unprotected, because the file system can't lock or
    /// `catalog.lock` isn't a regular file, see [`Self::refused_entry`]).
    pub fn held(&self) -> bool {
        self.held
    }

    /// Not held because `catalog.lock` is a link, a folder or anything else that isn't a regular file
    /// (issue #2552), rather than because the file system can't lock: removing it fixes it.
    pub fn refused_entry(&self) -> bool {
        self.refused_entry
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The folder the lock was taken in, as `dir` named it then (`None`: it couldn't be looked at).
    pub fn folder(&self) -> Option<&OpenedFolder> {
        self.folder.as_ref()
    }

    /// The owner note this lock wrote (`None`: it wrote none, so no folder is told by it).
    pub fn note(&self) -> Option<&[u8]> {
        self.note.as_deref()
    }

    /// Another descriptor on the locked file: what a process spawned by another thread holds
    /// between fork and exec (a `dup` refers to the same open file description). Tests only (the
    /// test that uses it is Unix-only: `flock` semantics).
    #[cfg(all(test, unix))]
    pub(crate) fn descriptor_copy(&self) -> Option<File> {
        self.file.as_ref().and_then(|f| f.try_clone().ok())
    }

    /// Remove the owner note if it is this lock's: the path still leads to the folder the lock was
    /// taken in (or to one that holds this very note), and the note has the bytes this lock wrote
    /// there (issue #3240).
    fn remove_own_note(&self) {
        let Some(ours) = &self.note else { return };
        if self.folder.as_ref().is_some_and(|f| f.check().is_err()) {
            return;
        }
        #[cfg(test)]
        if test_step(TestStep::RemoveNote).is_err() {
            return;
        }
        let path = self.dir.join(OWNER);
        if crate::opened_folder::holds_exactly(&path, ours) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The owner note in `dir` (`None`: there is none, or it isn't one).
fn read_note(dir: &Path) -> io::Result<Option<LockOwner>> {
    match crate::safe_file::read_regular(dir.join(OWNER), 64 << 10) {
        Ok(b) => Ok(serde_json::from_slice::<LockOwner>(&b).ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// What a lock just taken in `dir` (opened as `folder`) that couldn't write its owner note leaves there.
pub(crate) fn note_left(dir: &Path, folder: Option<&OpenedFolder>) -> Beside {
    // a path that leads elsewhere now shows another folder's note
    if folder.is_some_and(|f| f.check().is_err()) {
        return Beside::Unknown;
    }
    match read_note(dir) {
        Ok(note) => Beside::Stale(note.map(|n| n.token).unwrap_or_default()),
        Err(_) => Beside::Unknown,
    }
}

/// Write the owner note into `dir`: a new file in place of whatever is at the name (a link planted
/// there in a library folder someone else prepared is removed, never written through, as for the
/// staging files, #1502), and only while `dir` still leads to the folder the lock file was opened in.
fn write_note(dir: &Path, folder: Option<&OpenedFolder>, json: &[u8]) -> io::Result<()> {
    #[cfg(test)]
    if NOTE_UNWRITABLE.with(std::cell::Cell::get) {
        return Err(io::Error::other("note unwritable (test)"));
    }
    #[cfg(test)]
    test_step(TestStep::WriteNote)?;
    if let Some(folder) = folder {
        folder.check()?;
    }
    crate::store::create_staging(&dir.join(OWNER))?.write_all(json)
}

impl Drop for LibraryLock {
    /// Remove the owner note, if it is ours, while still holding the lock (so it can't delete the
    /// next holder's), then release the lock explicitly. Closing the handle isn't enough on Unix:
    /// `flock` lasts while any copy of the descriptor is open, and a process another thread is
    /// spawning holds a copy of every descriptor until it execs (issue #680). If the unlock fails
    /// the handle is closed there, under the same step, which releases the lock once every copy is
    /// gone, as before; until then the OS still holds a lock that [`HELD`] no longer lists.
    fn drop(&mut self) {
        if self.held {
            // listed as being released until the note is gone and the lock released: a refusal sees the
            // lock held, listed and its note there, or none of them
            let listed = held_locks().iter().find(|e| e.lock.token == self.token).map(|e| (e.lock.clone(), e.order.clone()));
            let _step = listed.map(|(lock, order)| Step::begin(lock, order));
            self.remove_own_note();
            #[cfg(test)]
            let unlocked = test_step(TestStep::Unlock).and_then(|()| self.file.as_ref().map_or(Ok(()), File::unlock));
            #[cfg(not(test))]
            let unlocked = self.file.as_ref().map_or(Ok(()), File::unlock);
            if let Err(e) = unlocked {
                log::warn!("library {}: can't release {LOCK}: {e}", self.dir.display());
                // closing it releases the lock once no copy of the handle is left
                self.file = None;
            }
        }
    }
}
