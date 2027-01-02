//! The system Trash: where `photo.trashFiles` moves a photo's file, so that taking a photo out
//! of the library for good can take its file along without destroying it. Nothing else in
//! LightCraft removes a photo's file.
//!
//! [`Bin`] is the Trash as the engine uses it; [`SystemBin`] is the real one:
//! - macOS: the Finder's Trash (`NSFileManager`), which says where the file went, so undo can
//!   put it back.
//! - Linux and the other Unixes: the freedesktop.org Trash ([`xdg`]), likewise.
//! - Windows: the Recycle Bin (`lightcraft_recycle`), likewise.
//! - The web: there is none. Asking is refused, and no file is touched.
//!
//! A disk without a Trash (many network shares) answers [`BinError::NoTrash`]: the file stays,
//! and only an explicit second question may erase it ([`Bin::erase`]).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Whether this build has a Trash to move files to (not in the browser).
pub fn available() -> bool {
    cfg!(any(unix, windows))
}

/// How many photos one `photo.trashFiles` call may name.
pub const MAX_PHOTOS: usize = 1_000_000;

/// Why `n` photos are too many for one `photo.trashFiles` call, if they are: said before the
/// person is asked, and again by the command itself.
pub fn too_many(n: usize) -> Option<String> {
    (n > MAX_PHOTOS).then(|| format!("more than {MAX_PHOTOS} photos in one call"))
}

/// Why a file did not go to the Trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BinError {
    /// The disk the file is on has no Trash: it can only be erased, which is asked separately.
    NoTrash,
    /// Anything else, as a sentence for the person (the file is where it was).
    Failed(String),
    /// The move was stopped and the original could not be verified at its path.
    Unverified(String),
    /// The original is gone from its place or the system reported a move without a verified destination.
    /// The message describes what happened and gives any available recovery guidance.
    Lost(String),
}

/// Whether a folder's disk has a Trash, as far as the system says before anything is moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashHere {
    Yes,
    /// A hint that files can only be erased. A real attempt confirms it before any file is erased.
    No,
    /// Not known: each file is tried.
    Unknown,
}

/// A Trash. Implementations move, never copy-and-forget: after `trash` returned `Ok` the file is
/// in the Trash and not at `path`; after an error it is at `path`, unless the error is [`BinError::Lost`] or [`BinError::Unverified`].
pub trait Bin: Send + Sync {
    /// Move the file at `path` to the Trash. `Ok(Some(at))`: where it is now, when the Trash
    /// tells (then [`Bin::put_back`] can undo it); `Ok(None)`: in the Trash, somewhere.
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError>;

    /// Move the inspected entry and return the mark of the file at the reported destination.
    fn trash_checked(&self, path: &Path, _expected: Option<&FileMark>) -> Result<Option<(PathBuf, Option<FileMark>)>, BinError> {
        self.trash(path).map(|at| {
            at.map(|at| {
                let mark = FileMark::of(&at);
                (at, mark)
            })
        })
    }

    /// Move a trashed file from `at` back to `to`, never replacing what is at `to` now.
    fn put_back(&self, at: &Path, to: &Path) -> std::io::Result<()> {
        move_back(at, to)
    }

    /// Erase the file at `path` for good: only for a file on a disk without a Trash, after the
    /// person was asked about exactly that.
    fn erase(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }

    /// Whether this Trash can take files at all here (the system's can't in the
    /// browser: asking is then refused before any photo leaves the library).
    fn works_here(&self) -> bool {
        true
    }

    /// Whether the disk folder `folder` is on has a Trash, asked before any file there moves (so
    /// the person can be asked about erasing first). [`TrashHere::No`] is a hint that a real
    /// Trash attempt must confirm before erasing.
    /// [`TrashHere::Unknown`]: try each file.
    fn trash_here(&self, _folder: &Path) -> TrashHere {
        TrashHere::Unknown
    }

    /// The Trash that takes the files of `folder` (a name to tell it from another disk's) and how many bytes it holds,
    /// when it erases its oldest files to make room. `None`: no such limit, or not known.
    fn capacity(&self, _folder: &Path) -> Option<(String, u64)> {
        None
    }
}

/// The system's Trash.
pub struct SystemBin;

impl Bin for SystemBin {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        system_trash(path)
    }

    #[cfg(windows)]
    fn trash_checked(&self, path: &Path, expected: Option<&FileMark>) -> Result<Option<(PathBuf, Option<FileMark>)>, BinError> {
        let Some(expected) = expected else {
            return Err(BinError::Unverified(format!("{}: the source file could not be verified, so nothing was moved", path.display())));
        };
        lightcraft_recycle::recycle_checked(path, expected.entry_id)
            .map(|(at, entry)| Some((at, Some(FileMark::from_entry(&entry)))))
            .map_err(recycle_error)
    }

    fn works_here(&self) -> bool {
        available()
    }

    fn trash_here(&self, folder: &Path) -> TrashHere {
        system_trash_here(folder)
    }

    #[cfg(windows)]
    fn capacity(&self, folder: &Path) -> Option<(String, u64)> {
        lightcraft_recycle::capacity(folder)
    }

    #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
    fn put_back(&self, at: &Path, to: &Path) -> std::io::Result<()> {
        move_back(at, to)?;
        // (the file is back either way, readable for the person who put it there)
        #[cfg(windows)]
        if let Err(e) = lightcraft_recycle::inherit_rights(to) {
            log::warn!("{}: put back without the access rights of its folder: {e}", to.display());
        }
        // the Trash's note about it goes with it (the file is back either way: a note that
        // can't be removed is written to the log, not reported as a file that stayed out)
        #[cfg(windows)]
        if let Err(e) = lightcraft_recycle::remove_note(at) {
            log::warn!("{}: the Recycle Bin's note about a file put back can't be removed: {e}", at.display());
        }
        #[cfg(unix)]
        if let Some(info) = xdg::info_of(at)
            && let Err(e) = std::fs::remove_file(&info)
        {
            log::warn!("{}: the Trash's note about a file put back can't be removed: {e}", info.display());
        }
        Ok(())
    }
}

/// Moves a trashed file from `at` back to `to`, never replacing what is at `to` now. The folders
/// missing on the way (removed since, when they were left empty) are made, and taken away again,
/// while still empty, when the file can't be moved.
fn move_back(at: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        lightcraft_recycle::check_path_spelling(at)?;
        lightcraft_recycle::check_path_spelling(to)?;
    }
    // (deepest first)
    let missing: Vec<&Path> = to.ancestors().skip(1).take_while(|d| !d.as_os_str().is_empty() && std::fs::symlink_metadata(d).is_err()).collect();
    // made one at a time from the top, so what was made is known when one can't be
    let mut made = Vec::new();
    let mut moved = Ok(());
    for dir in missing.into_iter().rev() {
        if let Err(e) = std::fs::create_dir(dir) {
            moved = Err(e);
            break;
        }
        made.push(dir);
    }
    let moved = moved.and_then(|()| rename_no_replace(at, to));
    if moved.is_err() {
        // deepest first; a folder something was put in since stays, and so do the ones above it
        for dir in made.into_iter().rev() {
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
    moved
}

/// Reserve the destination atomically, including on filesystems without exclusive rename.
/// If neither operation is available, leave the file where it is for a later retry.
fn rename_no_replace(a: &Path, b: &Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::io::Errno;
        match rustix::fs::renameat_with(rustix::fs::CWD, a, rustix::fs::CWD, b, rustix::fs::RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(()),
            Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => {}
            Err(e) => return Err(e.into()),
        }
    }
    #[cfg(windows)]
    return lightcraft_recycle::rename_no_replace(a, b);
    #[cfg(not(windows))]
    link_no_replace(a, b)
}

#[cfg(not(windows))]
fn link_no_replace(a: &Path, b: &Path) -> std::io::Result<()> {
    std::fs::hard_link(a, b)?;
    std::fs::remove_file(a).inspect_err(|_| {
        let _ = std::fs::remove_file(b);
    })
}

/// A folder is not moved to the Trash, only a file (a link goes as the link): a folder found
/// where a photo's file was, such as at a redo after the file was replaced, is refused before the
/// move and stays where it is.
#[cfg(unix)]
fn refuse_folder(path: &Path) -> Result<(), BinError> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Err(BinError::Failed(format!("{}: is a folder, and only files go to the Trash: nothing was changed", path.display()))),
        _ => Ok(()),
    }
}

/// A file a step moved out of its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trashed {
    /// Where it was, under its exact name (a sidecar's spelling is its own).
    pub from: PathBuf,
    pub now: Whereabouts,
}

impl Trashed {
    /// Remember the parent before moving the entry, including when this is a redo.
    pub(crate) fn take(from: &Path, bin: &dyn Bin, expected: Option<&FileMark>) -> Result<Self, BinError> {
        let parent = RestoreParent::of(from).map_err(|e| BinError::Failed(format!("{}: its folder could not be identified: {e}", from.display())))?;
        let now = match bin.trash_checked(from, expected)? {
            None => Whereabouts::InTrash,
            Some((path, mark)) => Whereabouts::At { path, mark, parent },
        };
        Ok(Self { from: from.to_path_buf(), now })
    }

    /// `from` is gone from its place, and it is not known where it is. `mark` is what it looked like there.
    pub(crate) fn lost(from: &Path, why: String, mark: Option<FileMark>) -> Self {
        Self { from: from.to_path_buf(), now: Whereabouts::Lost { why, mark } }
    }

    pub(crate) fn is_lost(&self) -> bool {
        matches!(self.now, Whereabouts::Lost { .. })
    }

    pub(crate) fn has_known_location(&self) -> bool {
        matches!(self.now, Whereabouts::At { .. })
    }
}

/// What one run (a move, or its redo) put in each Trash that has a [`Bin::capacity`]. Together it is never more than the
/// Trash holds, or the system would erase the files that went first. What was in there before is older, and goes before them.
#[derive(Default)]
pub(crate) struct Room {
    moved: HashMap<String, u64>,
    /// For the sidecars of the originals that went, which follow when all originals have moved.
    held: HashMap<String, u64>,
    /// The sidecars in `held`, by lower-cased path: two photos may share one, and it is looked for under several spellings.
    counted: HashSet<String>,
}

impl Room {
    /// [`Trashed::take`], unless the file and the `sidecars` that may follow it don't fit beside what this run moved.
    pub(crate) fn take(
        &mut self,
        from: &Path,
        bin: &dyn Bin,
        expected: Option<&FileMark>,
        sidecars: impl FnOnce() -> Vec<PathBuf>,
    ) -> Result<Trashed, BinError> {
        let capacity = || from.parent().and_then(|folder| bin.capacity(folder));
        let size_of = |path: &Path| std::fs::symlink_metadata(path).ok().filter(|m| !m.is_dir()).map(|m| m.len());
        let size = expected.map(|mark| mark.len).or_else(|| size_of(from)).unwrap_or(0);
        // (a lost file is probably in the Trash)
        let went = |taken: &Result<Trashed, BinError>| matches!(taken, Ok(_) | Err(BinError::Lost(_)));
        let add = |sizes: &mut HashMap<String, u64>, disk: String, more: u64| {
            let sum = sizes.entry(disk).or_default();
            *sum = sum.saturating_add(more);
        };
        let Some((disk, largest)) = capacity() else {
            let taken = Trashed::take(from, bin, expected);
            // (a bin that was never used may get its size with the first file)
            if went(&taken)
                && let Some((disk, _)) = capacity()
            {
                add(&mut self.moved, disk, size);
            }
            return taken;
        };
        let (mut follow, mut names) = (0u64, HashSet::new());
        for sidecar in sidecars() {
            let name = sidecar.to_string_lossy().to_lowercase();
            if !self.counted.contains(&name)
                && let Some(len) = size_of(&sidecar)
                && names.insert(name)
            {
                follow = follow.saturating_add(len);
            }
        }
        let of = |sizes: &HashMap<String, u64>| sizes.get(&disk).copied().unwrap_or(0);
        let together = [of(&self.moved), of(&self.held), follow].into_iter().fold(size, u64::saturating_add);
        // (a file too large by itself is refused by the Trash, which says so)
        if size <= largest && together > largest {
            return Err(BinError::Failed(format!(
                "{}: the Recycle Bin of its disk is too small for all the files of this move. Another move could erase the files that are in it now",
                from.display()
            )));
        }
        let taken = Trashed::take(from, bin, expected);
        if went(&taken) {
            add(&mut self.moved, disk.clone(), size);
            add(&mut self.held, disk, follow);
            self.counted.extend(names);
        }
        taken
    }

    /// The originals have moved: the room held for their sidecars is there for them now.
    pub(crate) fn sidecars_next(&mut self) {
        self.held.clear();
        self.counted.clear();
    }
}

/// What became of a file `photo.trashFiles` took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whereabouts {
    /// In the Trash, at this path: undo moves it back. `mark` is what the file looked like
    /// there (`None`: it could not be read, and then it is not checked). The original directory
    /// must be reachable at the recorded path before a restore.
    At { path: PathBuf, mark: Option<FileMark>, parent: RestoreParent },
    /// In the Trash, the system did not say where: the person puts it back from there.
    InTrash,
    /// Gone from its place, and it is not known where it is ([`BinError::Lost`], with what it said): the person looks
    /// for it. `mark` is what it looked like before it went (`None`: it could not be read).
    Lost { why: String, mark: Option<FileMark> },
    /// Erased (a disk without a Trash): it is not coming back.
    Erased,
    /// At its place after compensation or a failed redo. The next redo tries again unless
    /// another file is there by then. `mark` is what the file looked like when it was put back
    /// (`None`: not checked).
    InPlace { mark: Option<FileMark> },
}

/// Identity of the directory that held the file, following any links in its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreParent {
    volume: u64,
    file_id: u64,
    created: Option<std::time::SystemTime>,
}

impl RestoreParent {
    fn of(file: &Path) -> std::io::Result<Self> {
        #[cfg(windows)]
        lightcraft_recycle::check_path_spelling(file)?;
        let folder = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let meta = std::fs::metadata(folder)?;
        if !meta.is_dir() {
            return Err(std::io::Error::other("the parent is not a folder"));
        }
        let (volume, file_id) = Self::id(folder, &meta)?;
        Ok(Self { volume, file_id, created: meta.created().ok() })
    }

    /// Whether `now` is the same folder. On Unix the device number can change when a disk is connected again, so it
    /// decides only where the folder has no creation time, which otherwise tells it from another disk's folder with
    /// the same inode. (A Windows volume serial number stays with the disk.)
    fn is_same(&self, now: &Self) -> bool {
        let device_may_change = cfg!(unix) && self.created.is_some();
        self.file_id == now.file_id && self.created == now.created && (device_may_change || self.volume == now.volume)
    }

    #[cfg(unix)]
    fn id(_folder: &Path, meta: &std::fs::Metadata) -> std::io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        Ok((meta.dev(), meta.ino()))
    }

    #[cfg(windows)]
    fn id(folder: &Path, _meta: &std::fs::Metadata) -> std::io::Result<(u64, u64)> {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS lets Windows open a directory.
        let handle = std::fs::OpenOptions::new().access_mode(0).custom_flags(0x0200_0000).open(folder)?;
        let info = winapi_util::file::information(&handle)?;
        if info.file_index() == 0 {
            return Err(std::io::Error::other("the folder has no file ID"));
        }
        Ok((info.volume_serial_number(), info.file_index()))
    }

    #[cfg(not(any(unix, windows)))]
    fn id(_folder: &Path, _meta: &std::fs::Metadata) -> std::io::Result<(u64, u64)> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// What tells a trashed file from another one that took its name in the Trash after it was
/// emptied. The device number is left out: it can change when a disk is connected again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMark {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    entry_id: Option<lightcraft_recycle::FileNumber>,
}

impl FileMark {
    /// The mark of the file at `path`, if it can be read.
    #[cfg(not(windows))]
    pub(crate) fn of(path: &Path) -> Option<FileMark> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(FileMark {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            inode: m.ino(),
        })
    }

    #[cfg(windows)]
    pub(crate) fn of(path: &Path) -> Option<FileMark> {
        let entry = lightcraft_recycle::file_entry(path).ok()?;
        (!entry.metadata.is_dir()).then(|| Self::from_entry(&entry))
    }

    #[cfg(windows)]
    pub(crate) fn from_entry(entry: &lightcraft_recycle::FileEntry) -> Self {
        Self { len: entry.metadata.len(), modified: entry.metadata.modified().ok(), entry_id: entry.number }
    }

    /// Whether Undo should refuse the recorded location, and why.
    fn trash_location_error(was: &Option<FileMark>, path: &Path) -> Option<&'static str> {
        let was = was.as_ref()?;
        match Self::of(path) {
            Some(now) if *was != now => Some("another file has its name in the Trash now"),
            #[cfg(windows)]
            None => Some("the file at its Trash location could not be verified"),
            _ => None,
        }
    }

    /// A sidecar retry requires a positive match against a mark captured before the retry.
    fn verifies(&self, path: &Path) -> bool {
        #[cfg(unix)]
        let has_id = self.inode != 0;
        #[cfg(windows)]
        let has_id = self.entry_id.is_some();
        #[cfg(not(any(unix, windows)))]
        let has_id = false;
        has_id && self.modified.is_some() && Self::of(path).as_ref() == Some(self)
    }
}

/// A file undo put back, which a redo takes to the Trash again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Restored {
    /// Where it is.
    from: PathBuf,
    /// What it looked like when it was put back (`None`: not checked, as for a sidecar).
    mark: Option<FileMark>,
}

impl Restored {
    /// The file just put back at `from`. A sidecar is not marked: LightCraft and other apps
    /// rewrite sidecars, and whatever is there is still the photo's.
    fn at(from: &Path) -> Restored {
        let sidecar = from.extension().is_some_and(|x| x.eq_ignore_ascii_case("xmp"));
        Restored { from: from.to_path_buf(), mark: if sidecar { None } else { FileMark::of(from) } }
    }
}

/// A photo's file that went, and the sidecars that went with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Taken {
    pub original: Trashed,
    pub sidecars: Vec<Trashed>,
    /// Other selected paths that disappeared when the original moved.
    pub aliases: Vec<PathBuf>,
}

impl Taken {
    /// The original, then its sidecars.
    pub(crate) fn files(&self) -> impl Iterator<Item = &Trashed> {
        std::iter::once(&self.original).chain(&self.sidecars)
    }
}

/// Where a file is after an undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Put back (or never left): a redo takes it to the Trash again.
    Back(Restored),
    /// Still out (in the Trash, or erased): the next undo tries it again.
    Out(Trashed),
}

impl Place {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Back(file) => &file.from,
            Self::Out(file) => &file.from,
        }
    }

    pub(crate) fn verified_at_destination(&self) -> bool {
        let mark = match self {
            Self::Back(file) => &file.mark,
            Self::Out(Trashed { now: Whereabouts::At { mark, .. } | Whereabouts::InPlace { mark }, .. }) => mark,
            Self::Out(_) => return false,
        };
        mark.as_ref().is_some_and(|mark| mark.verifies(self.path()))
    }
}

/// A photo's file after an undo, and its sidecars: they stay together, so that a redo can tell
/// whether the original went before it decides about a sidecar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Returned {
    pub original: Place,
    pub sidecars: Vec<Place>,
    pub aliases: Vec<PathBuf>,
}

impl Returned {
    /// The original, then its sidecars, as [`Taken::files`].
    fn files(&self) -> impl Iterator<Item = &Place> {
        std::iter::once(&self.original).chain(&self.sidecars)
    }
}

/// The file work of an undo or redo step of `photo.trashFiles`, done with its catalog op.
#[derive(Clone, Debug)]
pub(crate) enum TrashStep {
    /// Undo: put these files back where they were.
    PutBack(Vec<Taken>),
    /// Redo: move what undo put back to the Trash again, except an original that another file
    /// has taken the place of since: it stays, and so do its sidecars. A sidecar that another
    /// file or a photo of the library may use stays too.
    Again(Vec<Returned>),
    /// The files are being put back or moved elsewhere ([`crate::trash_job::HistoryFiles`]); the
    /// step that reverses that work takes the place of this.
    Pending,
}

/// What running a [`TrashStep`] did.
pub(crate) struct Ran {
    /// The step that reverses it.
    pub next: TrashStep,
    /// A sentence saying what was not done, when not everything was.
    pub note: Option<String>,
    /// The note reports a file without a known recovery location.
    pub reported_loss: bool,
    /// The files it really put back where they were (not those that never left).
    pub back: Vec<PathBuf>,
    /// The files a redo really took to the Trash, and the selected paths that led to an original
    /// among them (not those that stayed where they were).
    pub left: Vec<PathBuf>,
}

/// "1 file" / "3 files".
pub(crate) fn files(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// Files that are gone from their places without it being known where they are.
#[derive(Default)]
struct Lost {
    files: usize,
    why: Option<String>,
}

impl Lost {
    fn add(&mut self, why: &str) {
        self.files += 1;
        self.why.get_or_insert_with(|| why.to_string());
    }

    fn note(&self) -> Option<String> {
        let why = self.why.as_ref()?;
        let (are, their) = if self.files == 1 { ("is", "its folder") } else { ("are", "their folders") };
        Some(format!("{} {are} gone from {their} ({why})", files(self.files)))
    }

    /// The same of files whose places hold a file again, which can't be told to be the lost one.
    fn doubt(&self) -> Option<String> {
        let why = self.why.as_ref()?;
        let doubt = if self.files == 1 {
            "was lost, and the file under its name now may be another one"
        } else {
            "were lost, and the files under their names now may be others"
        };
        Some(format!("{} {doubt} ({why})", files(self.files)))
    }
}

/// What an undo could not put back.
#[derive(Default)]
pub(crate) struct Undone {
    failed: usize,
    elsewhere: usize,
    lost: Lost,
    doubtful: Lost,
    erased: usize,
    why: Option<String>,
}

impl Undone {
    /// Put `t` back, if it can be; where it is now.
    pub(crate) fn put(&mut self, t: &Trashed, bin: &dyn Bin, aliases: &[PathBuf], back: &mut Vec<PathBuf>) -> Place {
        match &t.now {
            Whereabouts::At { path, mark, parent } => {
                // (another file under that name: not put back, the Trash is not asked)
                let put = if let Some(why) = FileMark::trash_location_error(mark, path) {
                    Err(why.to_string())
                } else if !RestoreParent::of(&t.from).is_ok_and(|now| parent.is_same(&now)) {
                    Err(format!("{}: the original folder changed or cannot be reached", t.from.display()))
                } else {
                    bin.put_back(path, &t.from).map_err(|e| e.to_string())
                };
                match put {
                    Ok(()) => {
                        back.push(t.from.clone());
                        back.extend(aliases.iter().filter(|alias| crate::walk::same_link(&t.from, alias)).cloned());
                        return Place::Back(Restored::at(&t.from));
                    }
                    Err(e) => {
                        self.failed += 1;
                        self.why.get_or_insert(e);
                    }
                }
            }
            Whereabouts::InTrash => self.elsewhere += 1,
            // (someone who found it and put it back needs no word)
            Whereabouts::Lost { mark: Some(mark), .. } if mark.verifies(&t.from) => {}
            Whereabouts::Lost { why, .. } if std::fs::symlink_metadata(&t.from).is_ok() => self.doubtful.add(why),
            Whereabouts::Lost { why, .. } => self.lost.add(why),
            Whereabouts::Erased => self.erased += 1,
            // it never left: nothing to put back, and the next redo takes it again (it keeps its
            // mark: the file may have been swapped while it was in place)
            Whereabouts::InPlace { mark } => return Place::Back(Restored { from: t.from.clone(), mark: mark.clone() }),
        }
        Place::Out(t.clone())
    }

    /// Compensate a move that belongs to a surviving catalog undo entry. Undo retries any
    /// put-back that failed; redo can take the compensated file using its restored mark.
    pub(crate) fn put_for_history(&mut self, t: &mut Trashed, bin: &dyn Bin, aliases: &[PathBuf], back: &mut Vec<PathBuf>) {
        if let Place::Back(restored) = self.put(t, bin, aliases, back) {
            t.now = Whereabouts::InPlace { mark: restored.mark };
        }
    }

    /// Count files that stay in the Trash for the person to put back from there.
    pub(crate) fn left_in_trash(&mut self, n: usize) {
        self.elsewhere += n;
    }

    pub(crate) fn note(&self) -> Option<String> {
        let mut notes = Vec::new();
        if self.failed > 0 {
            notes.push(format!("{} could not be put back from the Trash ({})", files(self.failed), self.why.clone().unwrap_or_default()));
        }
        if self.elsewhere > 0 {
            let (are, them) = if self.elsewhere == 1 { ("1 file is".to_string(), "it") } else { (format!("{} files are", self.elsewhere), "them") };
            notes.push(format!("{are} still in the Trash: put {them} back from there"));
        }
        notes.extend(self.lost.note());
        notes.extend(self.doubtful.doubt());
        if self.erased > 0 {
            let (were, are) = if self.erased == 1 { ("1 file was".to_string(), "is") } else { (format!("{} files were", self.erased), "are") };
            notes.push(format!("{were} erased and {are} not coming back"));
        }
        (!notes.is_empty()).then(|| notes.join("; "))
    }
}

/// How an original fared at a redo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Original {
    Went,
    /// Already out, as it was.
    Out,
    /// It could not go, and is where it was.
    Stayed,
    /// The move was stopped, and the original may no longer be there.
    Unverified,
}

/// `r` stays where it is (a redo could not move it to the Trash).
fn in_place(r: &Restored) -> Trashed {
    Trashed { from: r.from.clone(), now: Whereabouts::InPlace { mark: r.mark.clone() } }
}

/// Move `r` to the Trash again and record what is known about its location.
fn take_again(r: &Restored, bin: &dyn Bin, room: &mut Room, sidecars: impl FnOnce() -> Vec<PathBuf>) -> (Trashed, Original) {
    let mark = FileMark::of(&r.from);
    // A sidecar can have been rewritten since Undo. Take the current one if its owner still allows it.
    if matches!((&r.mark, &mark), (Some(was), Some(now)) if was != now) {
        return (in_place(r), Original::Stayed);
    }
    let expected = r.mark.as_ref().or(mark.as_ref());
    match room.take(&r.from, bin, expected, sidecars) {
        Ok(t) => (t, Original::Went),
        Err(BinError::Lost(why)) => (Trashed::lost(&r.from, why, r.mark.clone().or(mark)), Original::Went),
        Err(BinError::Unverified(_)) => {
            let t = Trashed { from: r.from.clone(), now: Whereabouts::InPlace { mark: r.mark.clone().or(mark) } };
            (t, Original::Unverified)
        }
        Err(BinError::NoTrash | BinError::Failed(_)) => (in_place(r), Original::Stayed),
    }
}

/// Whether another file may use `sidecar`, or its folder can't be listed (one listing per folder).
fn used_beside(owners: &mut HashMap<PathBuf, Option<HashSet<String>>>, sidecar: &Path) -> bool {
    let Some(folder) = sidecar.parent() else { return true };
    let Some(of) = sidecar.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { return true };
    // (the names a file in the folder may own sidecars under: built once per folder)
    match owners.entry(folder.to_path_buf()).or_insert_with(|| list(folder).map(|entries| owner_names(&entries))) {
        Some(names) => names.contains(&of),
        None => true,
    }
}

impl TrashStep {
    /// Hand off files for recovery when the catalog history can no longer restore them.
    pub(crate) fn into_recovery_groups(self) -> Vec<Returned> {
        match self {
            TrashStep::PutBack(groups) => groups
                .into_iter()
                .map(|group| Returned {
                    original: Place::Out(group.original),
                    sidecars: group.sidecars.into_iter().map(Place::Out).collect(),
                    aliases: group.aliases,
                })
                .collect(),
            TrashStep::Again(groups) => groups,
            TrashStep::Pending => Vec::new(),
        }
    }

    /// Do the step's file work with `bin`. At a redo, `library_uses` says whether a photo that
    /// stays in the library may use a sidecar. The answer has the step that reverses it and,
    /// when not everything could be done, a sentence saying what was not. It never fails as a
    /// whole: the catalog step goes ahead, and a photo whose file did not come back shows as
    /// missing.
    pub(crate) fn run(&self, bin: &dyn Bin, mut library_uses: impl FnMut(&Path) -> bool) -> Ran {
        match self {
            TrashStep::Pending => Ran { next: TrashStep::Pending, note: None, reported_loss: false, back: Vec::new(), left: Vec::new() },
            TrashStep::PutBack(list) => {
                let (mut undone, mut back, mut returned) = (Undone::default(), Vec::new(), Vec::with_capacity(list.len()));
                for taken in list {
                    let original = undone.put(&taken.original, bin, &taken.aliases, &mut back);
                    let mut sidecars = Vec::with_capacity(taken.sidecars.len());
                    for t in &taken.sidecars {
                        sidecars.push(undone.put(t, bin, &[], &mut back));
                    }
                    returned.push(Returned { original, sidecars, aliases: taken.aliases.clone() });
                }
                Ran {
                    next: TrashStep::Again(returned),
                    note: undone.note(),
                    reported_loss: undone.lost.files > 0 || undone.doubtful.files > 0,
                    back,
                    left: Vec::new(),
                }
            }
            TrashStep::Again(groups) => {
                let (mut failed, mut stays, mut unverified) = (0usize, 0usize, 0usize);
                let (mut left, mut room) = (Vec::new(), Room::default());
                // every original first, then the sidecars: one may be shared by an original of
                // another group, and what is beside it is known only when they have moved
                let (mut states, mut next) = (Vec::with_capacity(groups.len()), Vec::with_capacity(groups.len()));
                for g in groups {
                    let (original, state) = match &g.original {
                        Place::Out(t) => (t.clone(), Original::Out),
                        Place::Back(r) => {
                            let sidecars = || g.sidecars.iter().filter(|p| matches!(p, Place::Back(_))).map(|p| p.path().to_path_buf()).collect();
                            let (t, state) = take_again(r, bin, &mut room, sidecars);
                            match state {
                                Original::Went => {
                                    left.push(r.from.clone());
                                    left.extend(g.aliases.iter().cloned());
                                }
                                Original::Unverified => unverified += 1,
                                _ => failed += 1,
                            }
                            (t, state)
                        }
                    };
                    states.push(state);
                    next.push(Taken { original, sidecars: Vec::new(), aliases: g.aliases.clone() });
                }
                room.sidecars_next();
                let mut listings = HashMap::new();
                for ((g, state), taken) in groups.iter().zip(&states).zip(&mut next) {
                    for place in &g.sidecars {
                        let t = match place {
                            Place::Out(t) => t.clone(),
                            // (its original stayed: so does it)
                            Place::Back(r) if matches!(state, Original::Stayed | Original::Unverified) => {
                                failed += 1;
                                in_place(r)
                            }
                            // (as at the first move: it goes only when it is nobody else's)
                            Place::Back(r) if library_uses(&r.from) || used_beside(&mut listings, &r.from) => {
                                stays += 1;
                                in_place(r)
                            }
                            Place::Back(r) => {
                                let (t, state) = take_again(r, bin, &mut room, Vec::new);
                                match state {
                                    Original::Went => left.push(r.from.clone()),
                                    Original::Unverified => unverified += 1,
                                    _ => failed += 1,
                                }
                                t
                            }
                        };
                        taken.sidecars.push(t);
                    }
                }
                let mut notes = Vec::new();
                let mut lost = Lost::default();
                for (g, taken) in groups.iter().zip(&next) {
                    // (one lost before, which this redo had nothing to do with, was told then)
                    for (_, now) in g.files().zip(taken.files()).filter(|(was, _)| matches!(was, Place::Back(_))) {
                        if let Whereabouts::Lost { why, .. } = &now.now {
                            lost.add(why);
                        }
                    }
                }
                notes.extend(lost.note());
                if failed > 0 {
                    let (stay, it) = if failed == 1 { ("stays", "it was") } else { ("stay", "they were") };
                    notes.push(format!("{} could not be moved to the Trash and {stay} where {it}", files(failed)));
                }
                if unverified > 0 {
                    notes.push(format!("{} could not be moved to the Trash and may no longer be in the original location", files(unverified)));
                }
                if stays > 0 {
                    let (n, stay, them) =
                        if stays == 1 { ("1 sidecar".to_string(), "stays", "it") } else { (format!("{stays} sidecars"), "stay", "them") };
                    notes.push(format!("{n} {stay}: another file may use {them}"));
                }
                Ran {
                    next: TrashStep::PutBack(next),
                    note: (!notes.is_empty()).then(|| notes.join("; ")),
                    reported_loss: lost.files > 0,
                    back: Vec::new(),
                    left,
                }
            }
        }
    }
}

/// A folder's entries: name, and whether it is a file (or a link to one). `None`: it can't be
/// listed.
pub(crate) type Listing = Option<Vec<(OsString, bool)>>;

pub(crate) fn list(folder: &Path) -> Listing {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        // (a link counts when it leads to a file, as the probes see it)
        let kind = entry.file_type().ok()?;
        let file = if kind.is_symlink() {
            match std::fs::metadata(entry.path()) {
                Ok(meta) => meta.is_file(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => return None,
            }
        } else {
            kind.is_file()
        };
        out.push((entry.file_name(), file));
    }
    Some(out)
}

/// The names `S` of the sidecars (`S.xmp`) a file in `entries` (a folder's listing) may own. A
/// sidecar is `S`'s when a file is named `S` (`IMG_1.jpg.xmp` for `IMG_1.jpg`) and the sidecar of
/// everything whose name without its extension is `S` (`IMG_1.xmp` for `IMG_1.dng`, `IMG_1.mov`…:
/// other apps write those for files LightCraft does not import). So another file may use a sidecar
/// when one in the folder, other than a sidecar, is named `S` or has the stem `S`.
fn owner_names(entries: &[(OsString, bool)]) -> HashSet<String> {
    entries.iter().filter(|(_, file)| *file).flat_map(|(entry, _)| sidecar_owner_names(Path::new(entry))).collect()
}

/// The names of the sidecars a file may own, without the sidecar extension.
pub(crate) fn sidecar_owner_names(path: &Path) -> impl Iterator<Item = String> {
    let original = !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("xmp"));
    [path.file_name(), path.file_stem()].into_iter().flatten().filter(move |_| original).map(|part| part.to_string_lossy().to_lowercase())
}

/// `NSFeatureUnsupportedError` (in `NSCocoaErrorDomain`): what a volume without a Trash answers.
#[cfg(target_os = "macos")]
const FEATURE_UNSUPPORTED: isize = 3328;

#[cfg(target_os = "macos")]
fn system_trash(path: &Path) -> Result<Option<PathBuf>, BinError> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let Some(text) = path.to_str() else { return Err(BinError::Failed(format!("{}: not a name the Trash can take", path.display()))) };
    refuse_folder(path)?;
    // (a pool of its own: this runs on worker threads, which have none)
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(text));
        let mut at = None;
        match NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, Some(&mut at)) {
            Ok(()) => Ok(at.and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string()))),
            // (only that one answer means "no Trash": anything else leaves the file not erasable)
            Err(e) if e.code() == FEATURE_UNSUPPORTED && e.domain().to_string() == "NSCocoaErrorDomain" => Err(BinError::NoTrash),
            Err(e) => Err(BinError::Failed(e.localizedDescription().to_string())),
        }
    })
}

/// The Finder's Trash for a file in `folder`, without making one: a volume without a Trash
/// answers what `trashItemAtURL` does there (measured on SMB shares, 2026-10-20).
#[cfg(target_os = "macos")]
fn system_trash_here(folder: &Path) -> TrashHere {
    use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL};
    let Some(text) = folder.to_str() else { return TrashHere::Unknown };
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(text));
        match NSFileManager::defaultManager().URLForDirectory_inDomain_appropriateForURL_create_error(
            NSSearchPathDirectory::TrashDirectory,
            NSSearchPathDomainMask::UserDomainMask,
            Some(&url),
            false,
        ) {
            Ok(_) => TrashHere::Yes,
            Err(e) if e.code() == FEATURE_UNSUPPORTED && e.domain().to_string() == "NSCocoaErrorDomain" => TrashHere::No,
            Err(_) => TrashHere::Unknown,
        }
    })
}

#[cfg(all(unix, not(target_os = "macos"), not(target_arch = "wasm32")))]
fn system_trash(path: &Path) -> Result<Option<PathBuf>, BinError> {
    let Some(places) = xdg::Places::of_this_user() else {
        return Err(BinError::Failed("there is no home folder to keep a Trash in (HOME is not set): nothing was changed".into()));
    };
    xdg::trash(path, &places).map(Some)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_arch = "wasm32")))]
fn system_trash_here(folder: &Path) -> TrashHere {
    match xdg::Places::of_this_user() {
        Some(places) => xdg::trash_here(folder, &places),
        None => TrashHere::Unknown,
    }
}

#[cfg(windows)]
fn system_trash(path: &Path) -> Result<Option<PathBuf>, BinError> {
    lightcraft_recycle::recycle(path).map(Some).map_err(recycle_error)
}

#[cfg(windows)]
pub(crate) fn recycle_error(error: lightcraft_recycle::Error) -> BinError {
    match error {
        lightcraft_recycle::Error::NoBin => BinError::NoTrash,
        lightcraft_recycle::Error::Failed(why) => BinError::Failed(why),
        lightcraft_recycle::Error::Replaced(why) => BinError::Unverified(why),
        lightcraft_recycle::Error::Lost(why) => BinError::Lost(why),
    }
}

#[cfg(windows)]
fn system_trash_here(folder: &Path) -> TrashHere {
    trash_here_for_drive(lightcraft_recycle::can_have_bin(folder))
}

#[cfg(windows)]
pub(crate) fn trash_here_for_drive(fixed: Option<bool>) -> TrashHere {
    if fixed == Some(false) { TrashHere::No } else { TrashHere::Unknown }
}

#[cfg(not(any(unix, windows)))]
fn system_trash_here(_folder: &Path) -> TrashHere {
    TrashHere::Unknown
}

#[cfg(not(any(unix, windows)))]
fn system_trash(_path: &Path) -> Result<Option<PathBuf>, BinError> {
    Err(BinError::Failed("there is no Trash in the browser: nothing was changed".into()))
}

/// The freedesktop.org Trash (specification 1.0), in plain file operations: a file goes to
/// `<trash>/files/<name>` beside a `<trash>/info/<name>.trashinfo` that records where it was and
/// when, which is what file managers read to list it and put it back.
///
/// The home Trash (`$XDG_DATA_HOME/Trash`) takes files of the disk it is on. A file on another
/// disk goes to that disk's own `.Trash-<uid>` at its top, made when missing; where that can't
/// be made (a read-only disk, or one that can't hold a folder private to the user, as some network
/// shares and FAT-like disks, or whose top folder others could rename our folders in: writable by
/// group or others without the sticky bit, or owned by neither the user nor root), the disk has
/// no Trash. A folder of that name that is there but
/// unsafe (a link, not the user's, open to others) is a failure to put right, never "no Trash",
/// even on a disk that could not hold a private folder: only a folder just made is taken for that.
/// The same on a disk whose top folder others could rename entries in: with no `.Trash-<uid>`
/// there it has no Trash, with anything at that name (even a private folder of the user's) it is
/// a failure, as the folder can't be trusted there and erasing would lose what is in it.
///
/// The specification's other per-disk Trash, a shared `$topdir/.Trash/<uid>` that an administrator
/// sets up (sticky, not a link), is deliberately neither written nor read: only `.Trash-<uid>` is
/// used. So files another app put in `$topdir/.Trash/<uid>` are not seen here, which costs nothing
/// LightCraft does (it puts back only what it trashed), and there is one fewer shared folder to trust.
#[cfg(unix)]
pub mod xdg {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use super::BinError;

    /// Where this user's Trash is, and who they are.
    #[derive(Clone, Debug)]
    pub struct Places {
        /// `$XDG_DATA_HOME/Trash` (`~/.local/share/Trash`).
        pub home_trash: PathBuf,
        pub uid: u32,
        /// The time written to `DeletionDate` (`YYYY-MM-DDThh:mm:ss`, local time, as the
        /// specification asks).
        pub now: String,
    }

    impl Places {
        /// `None` without a home folder to keep the Trash in (`HOME` unset or not absolute).
        pub fn of_this_user() -> Option<Places> {
            let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())?;
            let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/share"));
            let uid = rustix::process::geteuid().as_raw();
            let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let now = crate::import::local_civil(i64::try_from(since.as_secs()).unwrap_or(i64::MAX));
            Some(Places { home_trash: data.join("Trash"), uid, now })
        }
    }

    /// The device a path is on (`None`: it can't be asked).
    /// (Of what the path leads to: a folder reached through a link is on the disk it is on.)
    fn device(p: &Path) -> Option<u64> {
        std::fs::metadata(p).ok().map(|m| m.dev())
    }

    /// A Trash folder at the top of another disk could not be made. Only a disk that takes no
    /// such folder at all (read-only, or no folders of that kind) has no Trash. A full disk, a
    /// folder that is not ours to write to or any other trouble is a failure: something to put
    /// right, and the file is then never offered for erasing.
    fn no_place(path: &Path, e: std::io::Error) -> BinError {
        use std::io::ErrorKind as K;
        match e.kind() {
            K::ReadOnlyFilesystem | K::Unsupported => BinError::NoTrash,
            _ => BinError::Failed(format!("{}: the Trash on its disk can't be written to: {e}", path.display())),
        }
    }

    /// What a disk's own Trash folders must be: the top one (`.Trash-<uid>`) private to us, the
    /// two in it (`files/`, `info/`) ours (what is in them is then reached only through the
    /// private one).
    #[derive(Clone, Copy, PartialEq)]
    enum Need {
        Private,
        Ours,
    }

    /// Opens a folder without following a link and without waiting on anything that is not a
    /// folder (a FIFO would block a plain open): a link or a non-folder is an error at once.
    fn open_folder(dir: &Path) -> std::io::Result<std::fs::File> {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        open(dir, flags, Mode::empty()).map(std::fs::File::from).map_err(std::io::Error::from)
    }

    fn unsafe_dir(dir: &Path, why: &str) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{} {why}", dir.display()))
    }

    /// Refuses a Trash folder of a disk that is not what it must be (`need`) for `uid`: a symlink
    /// (it could lead anywhere), anything but a folder, one owned by someone else or, for the
    /// private one, one that group or others can enter or read (the `info/` notes say where
    /// files were). On a disk everybody writes to, anyone could otherwise plant such a folder
    /// first.
    ///
    /// The folder is opened without following a link or waiting on a non-folder, and judged by
    /// that handle (`fstat`), so what is judged is what was opened. The writes that follow go by
    /// path again: a folder swapped for a link between the check and them is not caught. The
    /// check is complete only where nobody else can rename our folders (a top that
    /// `top_allows_replacement` accepts: sticky or not writable, owned by us or root); the later
    /// writes still go by path.
    fn check(dir: &Path, uid: u32, need: Need) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        // (the path's own `lstat` first: a plain answer for a link or a file)
        let at_path = std::fs::symlink_metadata(dir)?;
        if at_path.file_type().is_symlink() {
            return Err(unsafe_dir(dir, "is a symbolic link: remove it so a Trash folder can be made"));
        }
        if !at_path.is_dir() {
            return Err(unsafe_dir(dir, "is not a folder: remove it so a Trash folder can be made"));
        }
        let handle = match open_folder(dir) {
            Ok(f) => f.metadata()?,
            // (swapped for a link or a file since the `lstat`)
            Err(e)
                if [rustix::io::Errno::LOOP, rustix::io::Errno::NOTDIR, rustix::io::Errno::MLINK]
                    .iter()
                    .any(|n| e.raw_os_error() == Some(n.raw_os_error())) =>
            {
                return Err(unsafe_dir(dir, "changed while it was checked"));
            }
            Err(e) => return Err(e),
        };
        if handle.uid() != uid {
            return Err(unsafe_dir(dir, "belongs to someone else: remove it, or ask its owner to; it is never taken for \"no Trash\""));
        }
        if need == Need::Private && handle.permissions().mode() & 0o077 != 0 {
            return Err(unsafe_dir(
                dir,
                &format!(
                    "can be read or entered by others: make it private with `chmod 700 {0}` (or remove it, if it holds nothing you need)",
                    dir.display()
                ),
            ));
        }
        Ok(())
    }

    /// The home Trash folder to use, made when missing. Keep existing modes. A shared mode is safe
    /// only inside a private directory of ours. The home Trash itself may be a link that we own
    /// (to keep the Trash on a bigger disk, say): the folder it leads to is then the Trash, and
    /// must be ours and private, or inside a private folder of ours, like any other. A link of
    /// someone else's, or one that leads nowhere, is refused. (`files/` and `info/` in it, and
    /// a disk's own Trash, are never links.) The home Trash counts as being on the disk it leads
    /// to, so it takes only files of that disk: a file on the disk the link is on, when that is
    /// another one, goes to its own disk's Trash (a file is never moved across disks).
    fn home_dirs(bin: &Path, uid: u32) -> std::io::Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        let bin = match std::fs::symlink_metadata(bin) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if meta.uid() != uid {
                    return Err(unsafe_dir(bin, "is a symbolic link that belongs to someone else, so it isn't used as the Trash"));
                }
                bin.canonicalize().map_err(|e| unsafe_dir(bin, &format!("is a symbolic link to a folder that can't be reached: {e}")))?
            }
            _ => bin.to_path_buf(),
        };
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&bin)?;
        check(&bin, uid, Need::Ours)?;
        // (what is done about it is always the Trash folder's own mode, whichever folder above it
        // failed the walk: a private Trash ends the walk at once)
        let put_right = || format!("make the Trash private with `chmod 700 {0}` (or remove it, if it holds nothing you need)", bin.display());
        for dir in bin.ancestors() {
            let meta = std::fs::symlink_metadata(dir)?;
            if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
                return Err(unsafe_dir(dir, &format!("does not protect the home Trash {0}: {1}", bin.display(), put_right())));
            }
            if meta.mode() & 0o077 == 0 {
                return Ok(bin);
            }
        }
        Err(unsafe_dir(&bin, &format!("is not inside a private folder: {}", put_right())))
    }

    /// One folder of a disk's own Trash: made with mode 700 when missing (the parent first, one
    /// level at a time: never through a link), then checked.
    ///
    /// A disk that can't hold a private folder of ours (it ignores the mode or shows another
    /// owner: some network shares and FAT-like disks, mounted with a fixed mode and owner) makes
    /// the folder just made fail the check: see [`make_private`]. A folder that was already there
    /// is never loosened or removed, and never taken for a disk without a Trash, whatever the
    /// disk: it is refused, with how to put it right (including removing it).
    fn make(dir: &Path, uid: u32, need: Need) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let made = match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e),
        };
        match check(dir, uid, need) {
            Err(e) if made && need == Need::Private && e.kind() == std::io::ErrorKind::PermissionDenied => make_private(dir, uid, e),
            other => other,
        }
    }

    /// A private Trash folder just made that [`check`] refused (`refused`): made private when the
    /// disk shows it as ours, else taken away. Only a disk that shows another owner, or refuses or
    /// ignores the mode, has no Trash (`Unsupported`). A folder this process can't open (a umask
    /// that took its own bits) is a failure.
    fn make_private(dir: &Path, uid: u32, refused: std::io::Error) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let (folder, meta) = match open_folder(dir).and_then(|f| f.metadata().map(|m| (f, m))) {
            Ok(opened) => opened,
            Err(e) => return taken_away(dir, std::io::Error::other(format!("{} was just made but can't be opened: {e}", dir.display()))),
        };
        // (only a folder the disk shows as ours is changed: never one it shows as another's)
        let fixed = if meta.uid() == uid {
            folder.set_permissions(std::fs::Permissions::from_mode(0o700)).and_then(|()| check(dir, uid, Need::Private))
        } else {
            Err(refused)
        };
        drop(folder);
        match fixed {
            Ok(()) => Ok(()),
            // (the disk refuses or ignores the mode, or shows another owner: no Trash)
            Err(e) if matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported) => {
                taken_away(dir, std::io::Error::new(std::io::ErrorKind::Unsupported, format!("{} can't be made private on this disk", dir.display())))
            }
            // (anything else, such as a read or write error, may pass: a failure, so nothing is erased)
            Err(e) => taken_away(dir, std::io::Error::other(format!("{} can't be made private: {e}", dir.display()))),
        }
    }

    /// Takes away a folder just made that can't be used, then answers `why`. One that can't be
    /// taken away is a failure (an unusable folder is left there), never "no Trash".
    fn taken_away(dir: &Path, why: std::io::Error) -> std::io::Result<()> {
        match std::fs::remove_dir(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(std::io::Error::other(format!("{why}; it can't be taken away again: {e}"))),
            _ => Err(why),
        }
    }

    #[cfg(test)]
    pub(super) fn make_for_test(dir: &Path, uid: u32, private: bool) -> std::io::Result<()> {
        make(dir, uid, if private { Need::Private } else { Need::Ours })
    }

    #[cfg(test)]
    pub(super) fn disk_trash_is_ours(dir: &Path, uid: u32) -> bool {
        check(dir, uid, Need::Private).is_ok()
    }

    /// Whether someone else could replace our Trash folders by renaming or removing them in the
    /// disk's top folder `top`: it can be written to by group or others, has no sticky bit (which
    /// keeps a user from touching another's entries), whoever owns it: another local user with
    /// write and search on a world-writable top of ours can rename our folders too, so a share
    /// mounted with a fixed 0777 mode has no Trash (the safe side). Or it is owned by neither us
    /// nor root: its owner can rename entries even under a sticky bit. The checks of the Trash
    /// folders are only as good as this: the writes that follow go by path.
    fn top_allows_replacement(top: &Path, uid: u32) -> std::io::Result<bool> {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(top)?;
        Ok(replaceable_by_others(m.permissions().mode(), m.uid(), uid))
    }

    /// [`top_allows_replacement`] on what a folder shows: its mode and its owner, for user `uid`.
    pub(super) fn replaceable_by_others(mode: u32, owner: u32, uid: u32) -> bool {
        (mode & 0o022 != 0 && mode & 0o1000 == 0) || (owner != uid && owner != 0)
    }

    #[cfg(test)]
    pub(super) fn top_allows_replacement_for_test(top: &Path, uid: u32) -> std::io::Result<bool> {
        top_allows_replacement(top, uid)
    }

    /// The top folder of the disk `dir` is on: the highest folder above it still on that device.
    fn top_of_disk(dir: &Path) -> Option<PathBuf> {
        let dev = device(dir)?;
        let mut top = dir.to_path_buf();
        // (bounded: a path has no more levels than this)
        for _ in 0..4096 {
            match top.parent() {
                Some(up) if device(up) == Some(dev) => top = up.to_path_buf(),
                _ => break,
            }
        }
        Some(top)
    }

    #[cfg(test)]
    pub(super) fn top_of_disk_for_test(dir: &Path) -> Option<PathBuf> {
        top_of_disk(dir)
    }

    /// `p` with its links resolved (itself when that fails: it is then not found either).
    fn real(p: &Path) -> PathBuf {
        p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
    }

    /// A path as `Path=` wants it: percent-encoded, `/` kept.
    fn encoded(p: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let mut out = String::new();
        for b in p.as_os_str().as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(*b as char),
                b => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    /// Move `path` to the Trash; returns where it is now.
    pub fn trash(path: &Path, places: &Places) -> Result<PathBuf, BinError> {
        trash_in(path, None, places)
    }

    /// [`trash`] for a file on a disk whose top folder is `top`, whichever disk the home Trash is
    /// on: the way to reach the disk's own Trash (and the top-folder rules before it) without a
    /// second disk.
    #[cfg(test)]
    pub(super) fn trash_at_top(path: &Path, top: &Path, places: &Places) -> Result<PathBuf, BinError> {
        trash_in(path, Some(top), places)
    }

    /// What a disk whose top folder lets others rename our folders says when asked for a Trash:
    /// "no Trash" only when it has no `.Trash-<uid>` at all (nothing there is then lost by
    /// erasing). A folder, link or file of that name that is there is something to put right,
    /// never "no Trash": the file is not offered for erasing.
    fn replaceable_top(top: &Path, uid: u32, path: &Path) -> BinError {
        let bin = top.join(format!(".Trash-{uid}"));
        match std::fs::symlink_metadata(&bin) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BinError::NoTrash,
            Ok(_) => BinError::Failed(format!(
                "{}: {} is there, but the top folder of its disk lets others rename it, so it can't be trusted: the top folder must be owned by you or root, and be sticky or not writable by others (the files in {} are kept)",
                path.display(),
                bin.display(),
                bin.display()
            )),
            Err(e) => BinError::Failed(format!(
                "{}: {} can't be read ({e}), and the top folder of its disk lets others rename it",
                path.display(),
                bin.display()
            )),
        }
    }

    /// `top`: the top folder of the file's disk when the caller says (tests); else found, and
    /// the home Trash is used for a file on its disk.
    fn trash_in(path: &Path, top: Option<&Path>, places: &Places) -> Result<PathBuf, BinError> {
        let failed = |what: &str, e: std::io::Error| BinError::Failed(format!("{}: {what}: {e}", path.display()));
        let path = std::path::absolute(path).map_err(|e| failed("not a path", e))?;
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(BinError::Failed(format!("{}: not a file", path.display())));
        };
        // (the folder with its links resolved, as the disk's top and `Path=` are found from it:
        // the file itself is not resolved, so a link is moved as a link)
        let dir = dir.canonicalize().map_err(|e| failed("its folder can't be read", e))?;
        let (dir, path) = (dir.as_path(), dir.join(name));
        let top = top.map(real);
        let top = top.as_deref();
        super::refuse_folder(&path)?;
        let Some(dev) = device(dir) else { return Err(BinError::Failed(format!("{}: its folder can't be read", path.display()))) };
        // the home Trash for files of its disk, else the disk's own. The home Trash's disk is
        // that of the first folder above it that is there: it is made only for a file of its disk
        let home = top.is_none() && places.home_trash.ancestors().take(4096).find_map(device) == Some(dev);
        let (bin, relative_to) = if home {
            (places.home_trash.clone(), None)
        } else {
            let top = match top {
                Some(t) => t.to_path_buf(),
                None => top_of_disk(dir).ok_or_else(|| BinError::Failed(format!("{}: its disk can't be found", path.display())))?,
            };
            // (a top that others can replace our folders in holds no safe Trash; a top that
            // can't be read is a failure: only that answer can lead to "no Trash")
            if top_allows_replacement(&top, places.uid).map_err(|e| failed("the top folder of its disk can't be read", e))? {
                return Err(replaceable_top(&top, places.uid, &path));
            }
            (top.join(format!(".Trash-{}", places.uid)), Some(top))
        };
        let (mut files, mut info) = (bin.join("files"), bin.join("info"));
        if home {
            // (a home Trash that can't be made is a failure, never "no Trash": the disk the home
            // folder is on has one, it only needs putting right; one that is a link of ours is
            // used where it leads)
            let bin = home_dirs(&bin, places.uid).map_err(|e| failed("the Trash can't be written to", e))?;
            (files, info) = (bin.join("files"), bin.join("info"));
            make(&files, places.uid, Need::Ours)
                .and_then(|()| make(&info, places.uid, Need::Ours))
                .map_err(|e| failed("the Trash can't be written to", e))?;
        } else {
            // (a disk's own Trash is on a disk others may write to: only a private one of ours)
            make(&bin, places.uid, Need::Private)
                .and_then(|()| make(&files, places.uid, Need::Ours))
                .and_then(|()| make(&info, places.uid, Need::Ours))
                .map_err(|e| no_place(&path, e))?;
        }
        // in a disk's own Trash the path is written from the disk's top
        let original = relative_to.as_deref().and_then(|top| path.strip_prefix(top).ok()).unwrap_or(&path);
        let record = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", encoded(original), places.now);
        move_in(&path, name, &files, &info, &record)
    }

    /// The longest name a file may have on the usual file systems, in bytes.
    const NAME_MAX: usize = 255;
    /// What a note's name adds to the name of its file.
    const NOTE: &str = ".trashinfo";
    /// Names numbered in order (`photo.1.jpg`, `photo.2.jpg`…) before numbers are drawn at random.
    const IN_ORDER: u64 = 100;
    /// Random numbers tried after those.
    const DRAWN: u64 = 32;

    /// The name in the Trash for `base`, numbered `n` (0: as it is). The number goes before the
    /// extension (`photo.1.jpg`), as GLib's file managers name them, so the copy keeps its type; a
    /// name without an extension (no dot, or one only at its start or end) takes it at the end. A
    /// name too long to have a note beside it is cut short (`Path=` in the note keeps it whole).
    fn candidate(base: &OsStr, n: u64) -> OsString {
        // (the name's own bytes: a name that is not UTF-8 keeps them in the Trash)
        let base = base.as_bytes();
        let (stem, ext) = match base.iter().rposition(|&b| b == b'.') {
            Some(dot) if dot > 0 && dot + 1 < base.len() => (&base[..dot], Some(&base[dot + 1..])),
            _ => (base, None),
        };
        let number = if n == 0 { Vec::new() } else { format!(".{n}").into_bytes() };
        let room = NAME_MAX - NOTE.len();
        let tail = ext.map_or_else(
            || number.clone(),
            |ext| {
                let mut tail = number.clone();
                tail.push(b'.');
                tail.extend_from_slice(ext);
                tail
            },
        );
        if stem.len() + tail.len() <= room {
            let mut name = stem.to_vec();
            name.extend_from_slice(&tail);
            return OsString::from_vec(name);
        }
        // (an "extension" that long is no type to keep)
        let (stem, tail) = if ext.is_some_and(|ext| ext.len() > 32) { (base, number) } else { (stem, tail) };
        let mut end = stem.len().min(room.saturating_sub(tail.len()));
        // (not in the middle of a UTF-8 character)
        while end > 0 && stem.get(end).is_some_and(|&b| b & 0xC0 == 0x80) {
            end -= 1;
        }
        let mut name = stem.get(..end).unwrap_or_default().to_vec();
        name.extend_from_slice(&tail);
        OsString::from_vec(name)
    }

    /// Moves `path` into `files` under a name of its own, its note `record` in `info`. The info
    /// file is made first and never replaces one (the specification's way of reserving the name).
    fn move_in(path: &Path, base: &OsStr, files: &Path, info: &Path, record: &str) -> Result<PathBuf, BinError> {
        use std::hash::BuildHasher;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let failed = |what: &str, e: std::io::Error| BinError::Failed(format!("{}: {what}: {e}", path.display()));
        // (numbers in order first, then random ones: a folder holding very many files of one
        // name is not walked through one by one)
        let drawn = (0..DRAWN).map(|k| std::collections::hash_map::RandomState::new().hash_one(k) % 1_000_000_000);
        for n in (0..IN_ORDER).chain(drawn) {
            let unique = candidate(base, n);
            let mut note = unique.clone();
            note.push(NOTE);
            let (info_file, to) = (info.join(note), files.join(&unique));
            // (mode 600: the note holds an original path)
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&info_file) {
                Ok(mut f) => {
                    // (never replacing a file of that name in the Trash, even one that came
                    // after the note was made)
                    let moved = f.write_all(record.as_bytes()).and_then(|()| f.sync_all()).and_then(|()| super::rename_no_replace(path, &to));
                    match moved {
                        Ok(()) => return Ok(to),
                        Err(e) => {
                            // nothing went: the reservation goes too
                            drop(f);
                            if let Err(removed) = std::fs::remove_file(&info_file) {
                                log::warn!("{}: the note that reserved a name in the Trash can't be removed: {removed}", info_file.display());
                            }
                            // (a file of that name left in the Trash without its note: the next name)
                            if e.kind() == std::io::ErrorKind::AlreadyExists {
                                continue;
                            }
                            return Err(failed("can't be moved to the Trash", e));
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                // (a full disk, a name too long…: a failure, never "no Trash")
                Err(e) => return Err(failed("the Trash can't take a note about it", e)),
            }
        }
        Err(BinError::Failed(format!("{}: the Trash holds too many files of that name", path.display())))
    }

    /// Whether `dir`'s disk has a Trash, without making one: the home Trash's disk does (it is
    /// made when first needed), another disk when its `.Trash-<uid>` is there. Otherwise not
    /// known: [`trash`] tries to make one, and only its answer says "no Trash". (Never `No`
    /// from here, so a top that others can replace our folders in, with or without a
    /// `.Trash-<uid>` on it, is `Unknown`, and [`trash`] says which of "no Trash" and a failure.)
    pub fn trash_here(dir: &Path, places: &Places) -> super::TrashHere {
        trash_here_in(dir, None, places)
    }

    /// [`trash_here`] with the top folder of the disk given (tests) as `top`, else found.
    fn trash_here_in(dir: &Path, top: Option<&Path>, places: &Places) -> super::TrashHere {
        use super::TrashHere;
        // (its links resolved: the disk's top is found from the folder the disk has)
        let (dir, top) = (real(dir), top.map(real));
        let (dir, top) = (dir.as_path(), top.as_deref());
        let Some(dev) = device(dir) else { return TrashHere::Unknown };
        // (the home Trash may not be made yet: the first folder above it that is there)
        let home_dev = places.home_trash.ancestors().take(4096).find_map(device);
        if top.is_none() && home_dev == Some(dev) {
            return TrashHere::Yes;
        }
        match top.map(Path::to_path_buf).or_else(|| top_of_disk(dir)) {
            // (a link or a folder that isn't ours and private is not known to be a Trash: `trash` reports why)
            Some(top)
                if !top_allows_replacement(&top, places.uid).unwrap_or(true)
                    && check(&top.join(format!(".Trash-{}", places.uid)), places.uid, Need::Private).is_ok() =>
            {
                TrashHere::Yes
            }
            _ => TrashHere::Unknown,
        }
    }

    #[cfg(test)]
    pub(super) fn trash_here_at_top(dir: &Path, top: &Path, places: &Places) -> super::TrashHere {
        trash_here_in(dir, Some(top), places)
    }

    /// The `.trashinfo` of a file in a Trash (`<trash>/files/<name>`), to remove once the file
    /// was put back.
    pub fn info_of(at: &Path) -> Option<PathBuf> {
        let (files, name) = (at.parent()?, at.file_name()?);
        (files.file_name()? == "files").then(|| {
            files.parent().map(|bin| {
                let mut note = name.to_os_string();
                note.push(NOTE);
                bin.join("info").join(note)
            })
        })?
    }
}

/// A fresh test directory that is cleaned up even if setup panics.
#[cfg(test)]
pub(crate) struct Scratch(pub(crate) PathBuf);

#[cfg(test)]
impl Scratch {
    pub(crate) fn claim(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        for _ in 0..1000 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("lc-trash-{tag}-{}-{n}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Scratch(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("could not create {}: {e}", path.display()),
            }
        }
        panic!("could not claim a scratch directory");
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    /// The limit is checked before anyone is asked, with the command's own words.
    #[test]
    fn a_list_over_the_limit_is_refused_with_the_commands_words() {
        assert_eq!(too_many(MAX_PHOTOS), None);
        assert_eq!(too_many(MAX_PHOTOS + 1).as_deref(), Some("more than 1000000 photos in one call"));
    }

    use super::xdg::{Places, info_of, trash};
    use super::*;

    /// Feature: the freedesktop Trash's note about a file
    ///   Scenario: the deletion date is the local time now, with no zone written
    ///     Given the host has a time zone
    ///     When the Trash's places are read for this user
    ///     Then their DeletionDate reads YYYY-MM-DDTHH:MM:SS
    ///     And it is the host zone's reading of a moment between just before and just after
    #[test]
    fn the_deletion_date_is_the_local_time_now_without_a_zone() {
        let secs = || i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()).unwrap();
        let before = crate::import::local_civil(secs());
        let now = Places::of_this_user().expect("HOME is set").now;
        let after = crate::import::local_civil(secs());
        assert!(before <= now && now <= after, "{before} <= {now} <= {after}");
        let shape: Vec<bool> = now.chars().map(|c| c.is_ascii_digit()).collect();
        assert_eq!(shape, "0000-00-00T00:00:00".chars().map(|c| c == '0').collect::<Vec<_>>(), "{now}");
    }

    /// Feature: moving a file into or out of the Trash
    ///   Scenario: a move never replaces what is at the destination
    ///     Given a file "a.jpg" and a file "b.jpg" in one folder
    ///     When "a.jpg" is moved to "b.jpg"
    ///     Then the move fails as "already exists"
    ///     And both files keep their contents
    ///     When "b.jpg" is removed and "a.jpg" is moved to "b.jpg" again
    ///     Then "b.jpg" holds what "a.jpg" held and "a.jpg" is gone
    #[test]
    fn a_move_never_replaces_what_is_at_the_destination() {
        let (dir, _) = scratch("noreplace");
        let (a, b) = (dir.0.join("photos/a.jpg"), dir.0.join("photos/b.jpg"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        assert_eq!(super::link_no_replace(&a, &b).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        let e = super::rename_no_replace(&a, &b).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{e}");
        assert_eq!((std::fs::read_to_string(&a).unwrap(), std::fs::read_to_string(&b).unwrap()), ("a".into(), "b".into()));
        std::fs::remove_file(&b).unwrap();
        super::rename_no_replace(&a, &b).unwrap();
        assert!(!a.exists() && std::fs::read_to_string(&b).unwrap() == "a");
    }

    /// A new scratch folder (never one that was there) with a `photos` folder in it.
    fn scratch(tag: &str) -> (Scratch, Places) {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::claim(tag);
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(dir.0.join("photos")).unwrap();
        let places = Places { home_trash: dir.0.join("data/Trash"), uid: rustix::process::geteuid().as_raw(), now: "2026-10-11T12:00:00".into() };
        (dir, places)
    }

    /// A file goes to `files/`, with an info file that says where it was and when; a second file
    /// of the same name gets a name of its own (still a `.jpg`), and nothing in the Trash is replaced.
    #[test]
    fn a_file_goes_to_the_freedesktop_trash_with_its_info() {
        let (dir, places) = scratch("basic");
        let photo = dir.0.join("photos/my photo é.jpg");
        std::fs::write(&photo, "one").unwrap();
        let at = trash(&photo, &places).unwrap();
        assert_eq!(at, places.home_trash.join("files/my photo é.jpg"));
        assert!(!photo.exists());
        assert_eq!(std::fs::read_to_string(&at).unwrap(), "one");
        let info = std::fs::read_to_string(info_of(&at).unwrap()).unwrap();
        let mut lines = info.lines();
        assert_eq!(lines.next(), Some("[Trash Info]"));
        let path = lines.next().unwrap();
        assert!(path.starts_with("Path=/") && path.ends_with("/photos/my%20photo%20%C3%A9.jpg"), "{path}");
        assert_eq!(lines.next(), Some("DeletionDate=2026-10-11T12:00:00"));
        // the same name again
        std::fs::write(&photo, "two").unwrap();
        let second = trash(&photo, &places).unwrap();
        assert_ne!(second, at, "a name of its own");
        assert_eq!(second.parent(), at.parent(), "in the same Trash");
        assert_eq!(second.extension(), at.extension(), "it keeps its extension");
        assert_eq!(std::fs::read_to_string(&at).unwrap(), "one", "the first is untouched");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "two");
        assert!(info_of(&second).unwrap().exists());
    }

    /// A name with no extension to keep (no dot, or a dot only at its start or end) takes its number at the
    /// end, never as an empty stem or an empty extension.
    #[test]
    fn a_name_without_an_extension_is_numbered_at_its_end() {
        let (dir, places) = scratch("no-ext");
        for name in [".hidden", "name", "name."] {
            let photo = dir.0.join("photos").join(name);
            std::fs::write(&photo, "one").unwrap();
            let first = trash(&photo, &places).unwrap();
            std::fs::write(&photo, "two").unwrap();
            let second = trash(&photo, &places).unwrap();
            let (first, second) = (first.file_name().unwrap().to_string_lossy(), second.file_name().unwrap().to_string_lossy());
            assert_eq!(first, name);
            assert_ne!(second, first, "{name}: a name of its own");
            // the whole name in front, then only `.<number>` (`.hidden.1`, `name.1`, `name..1`)
            let number = second.strip_prefix(name).and_then(|rest| rest.strip_prefix('.'));
            assert!(number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())), "{name}: {second}");
        }
    }

    /// A file that is not there is not trashed, and leaves nothing behind in the Trash.
    #[test]
    fn a_file_that_can_t_be_moved_leaves_no_info_behind() {
        let (dir, places) = scratch("gone");
        let e = trash(&dir.0.join("photos/none.jpg"), &places).unwrap_err();
        assert!(matches!(e, BinError::Failed(_)), "{e:?}");
        let left: Vec<_> = std::fs::read_dir(places.home_trash.join("info")).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Feature: moving a file to the Trash
    ///   Scenario: a file left in the Trash without its note is never replaced
    ///     Given the Trash's files folder holds "a.jpg" with no note about it
    ///     When a photo "a.jpg" is moved to the Trash
    ///     Then it goes into the Trash's files folder under another name
    ///     And the "a.jpg" that was there keeps its contents
    #[test]
    fn a_file_left_in_the_trash_without_its_note_is_never_replaced() {
        let (dir, places) = scratch("orphan");
        std::fs::create_dir_all(places.home_trash.join("files")).unwrap();
        std::fs::write(places.home_trash.join("files/a.jpg"), "left").unwrap();
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "new").unwrap();
        let at = trash(&photo, &places).unwrap();
        let files = places.home_trash.join("files");
        assert_ne!(at, files.join("a.jpg"));
        assert_eq!(at.parent(), Some(files.as_path()));
        assert_eq!(std::fs::read_to_string(places.home_trash.join("files/a.jpg")).unwrap(), "left");
        assert_eq!(std::fs::read_to_string(&at).unwrap(), "new");
    }

    /// Feature: moving a file to the Trash
    ///   Scenario: a long name goes to the Trash with a note that fits beside it
    ///     Given a photo whose name is nearly as long as a disk takes
    ///     When it is moved to the Trash, and then another of the same name
    ///     Then both go, each under a name of its own that is still a .jpg
    ///     And each note's name fits the disk and says the photo's whole name
    #[test]
    fn a_long_name_goes_to_the_trash_with_a_note_that_fits_beside_it() {
        let (dir, places) = scratch("long-name");
        let name = format!("{}.jpg", "x".repeat(246));
        let photo = dir.0.join("photos").join(&name);
        let mut seen = Vec::new();
        for contents in ["one", "two"] {
            std::fs::write(&photo, contents).unwrap();
            let at = trash(&photo, &places).unwrap();
            let note = info_of(&at).unwrap();
            assert!(note.file_name().unwrap().len() <= 255, "{note:?}");
            assert_eq!(at.extension(), photo.extension());
            let info = std::fs::read_to_string(&note).unwrap();
            assert!(info.lines().nth(1).is_some_and(|path| path.ends_with(&format!("/{name}"))), "{info}");
            assert_eq!(std::fs::read_to_string(&at).unwrap(), contents);
            seen.push(at);
        }
        assert_ne!(seen.first(), seen.last());
    }

    /// Feature: moving a file to the Trash
    ///   Scenario: a Trash with very many files of one name still takes one more
    ///     Given the Trash has notes for "a.jpg" and for 10000 numbered copies of it
    ///     When another "a.jpg" is moved to the Trash
    ///     Then it goes, under a name none of them has
    #[test]
    fn a_trash_with_many_files_of_one_name_still_takes_one_more() {
        let (dir, places) = scratch("many-names");
        let info = places.home_trash.join("info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(info.join("a.jpg.trashinfo"), "").unwrap();
        for n in 1..=10_000 {
            std::fs::write(info.join(format!("a.{n}.jpg.trashinfo")), "").unwrap();
        }
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        let at = trash(&photo, &places).unwrap();
        assert!(!photo.exists() && at.exists(), "{at:?}");
        // (its note was made by this move, not one of the empty ones)
        assert!(std::fs::metadata(info_of(&at).unwrap()).unwrap().len() > 0, "{at:?}");
    }

    /// Feature: finding the disk a folder is on
    ///   Scenario: the top of a folder's disk is the highest folder above it on that disk
    ///     Given a folder that is there
    ///     When the top of its disk is found
    ///     Then it is the folder or a folder above it
    ///     And it is on the same disk as the folder
    ///     And the folder above it is on another disk, or there is none
    #[test]
    fn the_top_of_a_folder_s_disk_is_the_highest_folder_above_it_on_that_disk() {
        use std::os::unix::fs::MetadataExt;
        let (dir, _) = scratch("top-of-disk");
        let folder = dir.0.join("photos").canonicalize().unwrap();
        let top = super::xdg::top_of_disk_for_test(&folder).expect("a folder that is there is on a disk");
        let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
        assert!(top.is_absolute() && folder.starts_with(&top), "{top:?} above {folder:?}");
        assert_eq!(dev(&top), dev(&folder));
        if let Some(up) = top.parent() {
            assert_ne!(dev(up), dev(&folder), "{up:?} is on the same disk");
        }
    }

    /// Feature: moving a file to the Trash
    ///   Scenario: a folder is never moved to the Trash
    ///     Given a folder sits where a photo's file was, with a file in it
    ///     When that path is moved to the Trash
    ///     Then it fails, and is not "no Trash"
    ///     And the folder and the file in it stay where they are
    #[test]
    fn a_folder_is_never_moved_to_the_trash() {
        let (dir, places) = scratch("folder");
        let folder = dir.0.join("photos/a.jpg");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("inside.jpg"), "x").unwrap();
        let e = trash(&folder, &places);
        assert!(matches!(e, Err(BinError::Failed(_))), "{e:?}");
        assert!(folder.join("inside.jpg").exists());
    }

    /// Feature: moving a file to the Trash of its disk
    ///   Scenario: a disk's own Trash takes a file when the home Trash can't be made
    ///     Given a file on a disk whose top folder is ours and not writable by others
    ///     And the home Trash can't be made, as a file sits where its folder would go
    ///     When the file is moved to the Trash
    ///     Then it is in that disk's .Trash-<uid>
    ///     And it is no longer at its place
    #[test]
    fn a_disk_s_own_trash_takes_a_file_when_the_home_trash_can_t_be_made() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, places) = scratch("home-unmakeable");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        let top = dir.0.join("top");
        std::fs::create_dir_all(top.join("photos")).unwrap();
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o755)).unwrap();
        let photo = top.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        // a file where the home Trash's folder would go: no home Trash can be made
        std::fs::write(dir.0.join("blocked"), "").unwrap();
        let places = Places { uid, home_trash: dir.0.join("blocked/Trash"), ..places };
        let at = super::xdg::trash_at_top(&photo, &top, &places).unwrap();
        assert!(at.starts_with(top.canonicalize().unwrap().join(format!(".Trash-{uid}"))), "{at:?}");
        assert!(!photo.exists());
    }

    /// What goes into the home Trash is private (the specification sets no mode; GLib and KDE make
    /// the folders 0700): the folders new (0700) and each note about a file (0600), since they hold
    /// original paths. A folder that was there is never changed.
    #[test]
    fn a_new_home_trash_and_its_notes_are_private_and_an_old_one_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // private: no read, write or entry for group or others (whatever the owner's own bits are)
        let private = |p: &Path| mode(p) & 0o077 == 0;
        let (dir, places) = scratch("home-private");
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        let at = trash(&photo, &places).unwrap();
        for d in [places.home_trash.clone(), places.home_trash.join("files"), places.home_trash.join("info")] {
            assert!(private(&d), "{}: {:o}", d.display(), mode(&d));
        }
        assert!(private(&info_of(&at).unwrap()), "the note: {:o}", mode(&info_of(&at).unwrap()));
        // folders that were there, shared with others on purpose, keep their mode
        let (dir, places) = scratch("home-existing");
        for d in [places.home_trash.clone(), places.home_trash.join("files"), places.home_trash.join("info")] {
            std::fs::create_dir_all(&d).unwrap();
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let photo = dir.0.join("photos/b.jpg");
        std::fs::write(&photo, "x").unwrap();
        trash(&photo, &places).unwrap();
        for d in [places.home_trash.clone(), places.home_trash.join("files"), places.home_trash.join("info")] {
            assert_eq!(mode(&d), 0o755, "{}", d.display());
        }
    }

    #[test]
    fn an_exposed_or_redirected_home_trash_leaves_the_photo_in_place() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, places) = scratch("home-exposed");
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        std::fs::create_dir_all(&places.home_trash).unwrap();
        std::fs::set_permissions(&places.home_trash, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(trash(&photo, &places), Err(BinError::Failed(_))));
        // (a Trash left at 0775 by another tool: the answer names the Trash folder and the way to fix it)
        std::fs::set_permissions(&places.home_trash, std::fs::Permissions::from_mode(0o775)).unwrap();
        let Err(BinError::Failed(why)) = trash(&photo, &places) else { panic!("a shared home Trash must be refused") };
        assert!(why.contains(&format!("chmod 700 {}", places.home_trash.display())), "{why}");
        std::fs::set_permissions(&places.home_trash, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(dir.0.join("photos"), places.home_trash.join("files")).unwrap();
        assert!(matches!(trash(&photo, &places), Err(BinError::Failed(_))));
        assert!(photo.exists());
    }

    /// A home Trash that is a link of ours is used where it leads; a link that leads nowhere is a
    /// failure and nothing moves. The folders inside it are never links.
    #[test]
    fn a_home_trash_that_is_a_link_of_ours_is_used_where_it_leads() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, places) = scratch("home-linked");
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        std::fs::create_dir_all(dir.0.join("data")).unwrap();
        let elsewhere = dir.0.join("bigger");
        // (a link that leads nowhere yet)
        symlink(&elsewhere, &places.home_trash).unwrap();
        let e = trash(&photo, &places);
        assert!(matches!(e, Err(BinError::Failed(_))), "{e:?}");
        assert!(photo.exists());
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
        // (where the link leads is found with its own links resolved, as a temp folder may be under one)
        let real = elsewhere.canonicalize().unwrap();
        let at = trash(&photo, &places).unwrap();
        assert_eq!(at, real.join("files/a.jpg"));
        assert!(!photo.exists() && real.join("info/a.jpg.trashinfo").exists());
        assert!(std::fs::symlink_metadata(&places.home_trash).unwrap().file_type().is_symlink());
    }

    /// A home Trash that can't be written to is a failure to put right, never "no Trash": the
    /// file is then not offered for erasing. A file stands where the Trash needs a folder: no
    /// permission is involved, so this holds for root too.
    #[test]
    fn a_home_trash_that_can_t_be_written_is_a_failure_not_a_missing_trash() {
        let (dir, places) = scratch("unwritable-home");
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        // the Trash folder is there but takes no note
        std::fs::create_dir_all(places.home_trash.join("files")).unwrap();
        std::fs::write(places.home_trash.join("info"), "").unwrap();
        let e = trash(&photo, &places);
        assert!(matches!(e, Err(BinError::Failed(_))), "{e:?}");
        assert!(photo.exists());
        // nor one that can't be made at all
        let nowhere = Places { home_trash: dir.0.join("photos/a.jpg/Trash"), ..places };
        let e = trash(&photo, &nowhere);
        assert!(matches!(e, Err(BinError::Failed(_))), "{e:?}");
        assert!(photo.exists());
    }

    /// A folder on the disk of the home Trash has a Trash, whether or not it was made yet; the
    /// question makes nothing.
    #[test]
    fn a_folder_on_the_home_trash_s_disk_has_a_trash() {
        let (dir, places) = scratch("here");
        assert_eq!(super::xdg::trash_here(&dir.0.join("photos"), &places), TrashHere::Yes);
        assert!(!places.home_trash.exists(), "nothing was made");
        assert_eq!(super::xdg::trash_here(&dir.0.join("not there"), &places), TrashHere::Unknown);
    }

    /// A disk's own Trash is made with mode 700, `files/` and `info/` too, and is then fine.
    #[test]
    fn a_disk_s_own_trash_is_made_private() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, _) = scratch("private-new");
        let bin = dir.0.join(".Trash-1000");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        // (the parent first, as `trash` makes them)
        for d in [bin.clone(), bin.join("files"), bin.join("info")] {
            super::xdg::make_for_test(&d, uid, true).unwrap();
            let mode = std::fs::metadata(&d).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{}: not open to group or others: {mode:o}", d.display());
        }
    }

    /// A disk's top that others could replace our Trash folders in holds no Trash: writable by
    /// group or others without sticky (whoever owns it), or owned by neither us nor root. Sticky
    /// or not writable, owned by us or root, is fine.
    #[test]
    fn a_top_others_can_replace_our_trash_in_holds_no_trash() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, _) = scratch("top");
        let top = dir.0.join("top");
        std::fs::create_dir(&top).unwrap();
        let ours = std::fs::metadata(&top).unwrap().uid();
        let on_disk = |mode| {
            std::fs::set_permissions(&top, std::fs::Permissions::from_mode(mode)).unwrap();
            super::xdg::top_allows_replacement_for_test(&top, ours).unwrap()
        };
        assert!(on_disk(0o777) && on_disk(0o775) && on_disk(0o757));
        assert!(!on_disk(0o1777) && !on_disk(0o755));
        // (owners are given: a foreign one or root needs no root to be tried)
        let (me, other) = (1000, 1001);
        let replaceable = |mode, owner| super::xdg::replaceable_by_others(mode, owner, me);
        assert!(replaceable(0o777, me), "world-writable, ours");
        assert!(!replaceable(0o1777, me), "sticky, ours");
        assert!(!replaceable(0o1777, 0), "sticky, root's");
        assert!(!replaceable(0o755, 0), "not writable, root's");
        assert!(replaceable(0o777, 0), "root's, but no sticky");
        assert!(replaceable(0o1777, other), "sticky, but owned by another user");
        assert!(replaceable(0o755, other), "not writable, but owned by another user");
    }

    /// A symlink, a plain file, a folder others can enter and a folder of someone else are all
    /// refused.
    #[test]
    fn an_unsafe_disk_trash_is_refused() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let (dir, _) = scratch("private-bad");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        let refused =
            |p: &std::path::Path| matches!(super::xdg::make_for_test(p, uid, true), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied);
        // a link, to a good folder and to nothing
        let real = dir.0.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.0.join("link");
        symlink(&real, &link).unwrap();
        assert!(refused(&link));
        let dangling = dir.0.join("dangling");
        symlink(dir.0.join("nowhere"), &dangling).unwrap();
        assert!(super::xdg::make_for_test(&dangling, uid, true).is_err());
        // a file
        let file = dir.0.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(refused(&file));
        // a folder others can read, or enter
        for mode in [0o755, 0o750, 0o705] {
            let open = dir.0.join(format!("open-{mode:o}"));
            std::fs::create_dir(&open).unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(refused(&open), "{mode:o}");
        }
        // someone else's (the owner is compared, so another uid stands in for another user)
        assert!(matches!(super::xdg::make_for_test(&real, uid.wrapping_add(1), true), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied));
        // the one that is fine
        super::xdg::make_for_test(&real, uid, true).unwrap();
    }

    /// A folder others can read or enter is still fine inside our private Trash (`files/`, `info/`
    /// of older tools), but a link there is not; and a FIFO where the Trash should be is refused
    /// at once, not waited on.
    #[test]
    fn the_folders_in_a_private_trash_need_only_be_ours_and_a_fifo_never_hangs() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let (dir, _) = scratch("private-children");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        let open = dir.0.join("files");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        super::xdg::make_for_test(&open, uid, false).unwrap();
        let link = dir.0.join("info");
        symlink(&open, &link).unwrap();
        assert!(matches!(super::xdg::make_for_test(&link, uid, false), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied));
        // the error says how to put a loose folder right
        let loose = super::xdg::make_for_test(&open, uid, true).unwrap_err().to_string();
        assert!(loose.contains("chmod 700"), "{loose}");
        // a FIFO: answered, not waited on (a hang fails the test after 10 s)
        let fifo = dir.0.join(".Trash-1000");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let (f, u) = (fifo.clone(), uid);
        std::thread::spawn(move || {
            let _ = tx.send((super::xdg::make_for_test(&f, u, true).is_err(), super::xdg::disk_trash_is_ours(&f, u)));
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a FIFO hung the check"), (true, false));
    }

    /// A disk that can't hold a folder of ours (it shows another owner: a share mounted with a
    /// fixed one) has no Trash, the same way every time, and no folder is left; a folder that
    /// was there already, with that other owner, is refused instead.
    #[test]
    fn a_disk_that_can_t_hold_a_private_folder_has_no_trash() {
        use std::os::unix::fs::MetadataExt;
        let (dir, _) = scratch("private-unsupported");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        let bin = dir.0.join(".Trash-1000");
        for _ in 0..2 {
            let e = super::xdg::make_for_test(&bin, uid.wrapping_add(1), true).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
            assert!(!bin.exists(), "nothing is left behind");
        }
        // the same folder, there before: refused, and kept
        std::fs::create_dir(&bin).unwrap();
        let e = super::xdg::make_for_test(&bin, uid.wrapping_add(1), true).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
        assert!(bin.exists());
        assert!(e.to_string().contains("remove it") && e.to_string().contains("never taken for"), "{e}");
    }

    /// A disk's top folder that others could rename our folders in (0777, no sticky bit) with no
    /// `.Trash-<uid>` there: "no Trash", and nothing is made. With one there (a folder, a link
    /// or a file), never "no Trash": the file would be erased under `noTrash: "delete"` while a
    /// Trash folder exists. The dialog's answer is never `No` for it, and `Yes` only for a safe
    /// top with a private Trash.
    #[test]
    fn a_replaceable_top_is_no_trash_only_when_it_has_no_trash_folder() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let (dir, places) = scratch("replaceable-top");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        let places = Places { uid, ..places };
        let top = dir.0.join("top");
        std::fs::create_dir_all(top.join("photos")).unwrap();
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o777)).unwrap();
        let bin = top.join(format!(".Trash-{uid}"));
        let photo = top.join("photos/a.jpg");
        std::fs::write(&photo, "x").unwrap();
        let (here, at_top) = (top.join("photos"), top.as_path());

        // (a) no folder of that name: no Trash, and none is made
        assert!(matches!(super::xdg::trash_at_top(&photo, at_top, &places), Err(BinError::NoTrash)));
        assert!(photo.exists() && std::fs::symlink_metadata(&bin).is_err(), "nothing was changed or made");
        assert_eq!(super::xdg::trash_here_at_top(&here, at_top, &places), TrashHere::Unknown);

        // (b) a folder of that name: a failure that says what to do, the file stays
        std::fs::create_dir(&bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let e = super::xdg::trash_at_top(&photo, at_top, &places).unwrap_err();
        assert!(matches!(&e, BinError::Failed(m) if m.contains("lets others rename")), "{e:?}");
        assert!(photo.exists());
        assert_eq!(super::xdg::trash_here_at_top(&here, at_top, &places), TrashHere::Unknown, "not a usable Trash");
        std::fs::remove_dir(&bin).unwrap();

        // (c) a link of that name: a failure, and what it leads to is untouched
        let target = dir.0.join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        symlink(&target, &bin).unwrap();
        let e = super::xdg::trash_at_top(&photo, at_top, &places).unwrap_err();
        assert!(matches!(e, BinError::Failed(_)), "{e:?}");
        assert!(photo.exists());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0, "the link's target is untouched");
        assert_eq!(super::xdg::trash_here_at_top(&here, at_top, &places), TrashHere::Unknown);
        // (a file too)
        std::fs::remove_file(&bin).unwrap();
        std::fs::write(&bin, "").unwrap();
        assert!(matches!(super::xdg::trash_at_top(&photo, at_top, &places), Err(BinError::Failed(_))));
        assert!(photo.exists());
        // (a dangling link too)
        std::fs::remove_file(&bin).unwrap();
        symlink(dir.0.join("nowhere"), &bin).unwrap();
        assert!(matches!(super::xdg::trash_at_top(&photo, at_top, &places), Err(BinError::Failed(_))));
        assert!(photo.exists());
        std::fs::remove_file(&bin).unwrap();

        // (control) the same top made safe (sticky) takes a private Trash and the file goes in it
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let at = super::xdg::trash_at_top(&photo, at_top, &places).unwrap();
        // (the top is found with its links resolved: /var is /private/var on macOS)
        assert!(at.starts_with(bin.canonicalize().unwrap()) && !photo.exists());
        std::fs::write(&photo, "y").unwrap();
        assert_eq!(super::xdg::trash_here_at_top(&here, at_top, &places), TrashHere::Yes);
    }

    /// The user is the process's effective user, not whoever owns `$HOME`.
    #[test]
    fn the_user_is_the_process_s_own() {
        use std::os::unix::fs::MetadataExt;
        let (dir, _) = scratch("uid");
        let probe = dir.0.join("probe");
        std::fs::write(&probe, "x").unwrap();
        let places = super::xdg::Places::of_this_user().expect("HOME is set");
        assert_eq!(places.uid, std::fs::metadata(&probe).unwrap().uid());
    }

    /// `trash_here` takes a private `.Trash-<uid>` only (the same check): a link is no Trash.
    #[test]
    fn a_disk_trash_that_is_a_link_is_not_ours() {
        use std::os::unix::fs::symlink;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, places) = scratch("private-here");
        let uid = std::fs::metadata(&dir.0).unwrap().uid();
        let real = dir.0.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.0.join(format!(".Trash-{}", places.uid));
        symlink(&real, &link).unwrap();
        assert!(!super::xdg::disk_trash_is_ours(&link, uid));
        assert!(super::xdg::disk_trash_is_ours(&real, uid));
    }

    /// Putting a file back never replaces what is at its place now.
    #[test]
    fn putting_back_never_replaces() {
        let (dir, places) = scratch("back");
        let photo = dir.0.join("photos/a.jpg");
        std::fs::write(&photo, "old").unwrap();
        let at = trash(&photo, &places).unwrap();
        std::fs::write(&photo, "new").unwrap();
        assert!(SystemBin.put_back(&at, &photo).is_err());
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "new");
        std::fs::remove_file(&photo).unwrap();
        SystemBin.put_back(&at, &photo).unwrap();
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "old");
    }

    /// Feature: putting a file back from the Trash
    ///   Scenario: a failed put-back leaves no folder it made
    ///     Given a photo's folder "photos/gone/deeper" no longer exists
    ///     And the file to put back is not in the Trash
    ///     When the file is put back to "photos/gone/deeper/a.jpg"
    ///     Then the put-back fails
    ///     And "photos/gone" is not there
    ///     And "photos", which was there before, stays
    #[test]
    fn a_failed_put_back_leaves_no_folder_it_made() {
        let (dir, _) = scratch("back-folders");
        let to = dir.0.join("photos/gone/deeper/a.jpg");
        assert!(SystemBin.put_back(&dir.0.join("not in the trash.jpg"), &to).is_err());
        assert!(!dir.0.join("photos/gone").exists());
        assert!(dir.0.join("photos").exists(), "a folder that was there stays");
    }

    /// Feature: putting a file back from the Trash
    ///   Scenario: a put-back whose folders can be made only in part leaves none of them
    ///     Given a photo's folder "photos/gone" no longer exists
    ///     And the folder below it has a name too long for the disk
    ///     When the file is put back below it
    ///     Then the put-back fails
    ///     And "photos/gone" is not there
    #[test]
    fn a_put_back_whose_folders_can_be_made_only_in_part_leaves_none() {
        let (dir, _) = scratch("back-partial");
        let to = dir.0.join("photos/gone").join("x".repeat(300)).join("a.jpg");
        assert!(SystemBin.put_back(&dir.0.join("not in the trash.jpg"), &to).is_err());
        assert!(!dir.0.join("photos/gone").exists());
    }

    /// Feature: putting a file back from the Trash
    ///   Scenario: a put-back makes again the folders removed since
    ///     Given a photo was moved to the Trash
    ///     And its folder "photos/gone/deeper" was removed since
    ///     When the file is put back
    ///     Then it is at its place with its own contents
    #[test]
    fn a_put_back_makes_again_the_folders_removed_since() {
        let (dir, places) = scratch("back-remade");
        let photo = dir.0.join("photos/gone/deeper/a.jpg");
        std::fs::create_dir_all(photo.parent().unwrap()).unwrap();
        std::fs::write(&photo, "x").unwrap();
        let at = trash(&photo, &places).unwrap();
        std::fs::remove_dir_all(dir.0.join("photos/gone")).unwrap();
        SystemBin.put_back(&at, &photo).unwrap();
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "x");
    }

    /// Feature: putting a file back from the Trash
    ///   Scenario: a Trash that keeps the default put-back never replaces either
    ///     Given a Trash that only says how to trash (the Finder's, on macOS)
    ///     And a file was taken to it and a new file now sits at its place
    ///     When the file is put back
    ///     Then the put-back fails and the new file keeps its contents
    ///     When the new file is removed and the file is put back again
    ///     Then the file is at its place with its own contents
    #[test]
    fn a_trash_that_keeps_the_default_put_back_never_replaces_either() {
        struct OnlyTrash;
        impl Bin for OnlyTrash {
            fn trash(&self, _path: &Path) -> Result<Option<PathBuf>, BinError> {
                Err(BinError::NoTrash)
            }
        }
        let (dir, _) = scratch("back-default");
        let (at, photo) = (dir.0.join("in the trash.jpg"), dir.0.join("photos/a.jpg"));
        std::fs::write(&at, "old").unwrap();
        std::fs::write(&photo, "new").unwrap();
        assert!(OnlyTrash.put_back(&at, &photo).is_err());
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "new");
        std::fs::remove_file(&photo).unwrap();
        OnlyTrash.put_back(&at, &photo).unwrap();
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "old");
        assert!(!at.exists());
    }

    /// The real Trash of this Mac (run by hand: `cargo test -p lightcraft-engine -- --ignored
    /// the_system_trash`): a file goes there and comes back, so nothing is left in it.
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn the_system_trash_takes_a_file_and_says_where_it_went() {
        let (dir, _) = scratch("system");
        let photo = dir.0.join("lightcraft-trash-test.jpg");
        std::fs::write(&photo, "x").unwrap();
        let at = SystemBin.trash(&photo).unwrap().expect("the Finder's Trash says where");
        assert!(!photo.exists() && at.exists(), "{at:?}");
        SystemBin.put_back(&at, &photo).unwrap();
        assert!(photo.exists() && !at.exists());
    }

    /// The Finder says a folder of the startup disk has a Trash (run by hand, like the test above).
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn the_system_trash_is_there_for_a_folder_of_the_startup_disk() {
        assert_eq!(SystemBin.trash_here(&std::env::temp_dir()), TrashHere::Yes);
    }

    /// The bytes a percent-encoded `Path=` value stands for.
    fn decoded(value: &str) -> Vec<u8> {
        let mut bytes = value.bytes();
        let mut out = Vec::new();
        while let Some(b) = bytes.next() {
            if b == b'%' {
                let hex = [bytes.next().unwrap(), bytes.next().unwrap()];
                out.push(u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap());
            } else {
                out.push(b);
            }
        }
        out
    }

    /// A folder reached through a link is judged, and written in the note, as the folder it is.
    #[test]
    fn a_folder_reached_through_a_link_is_noted_by_its_real_path() {
        use std::os::unix::ffi::OsStrExt;
        let (dir, places) = scratch("link");
        let real = dir.0.join("photos").canonicalize().unwrap();
        let link = dir.0.join("shortcut");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let photo = link.join("a b.jpg");
        std::fs::write(&photo, "x").unwrap();
        let at = trash(&photo, &places).unwrap();
        let info = std::fs::read_to_string(info_of(&at).unwrap()).unwrap();
        let path = info.lines().nth(1).unwrap();
        let value = path.strip_prefix("Path=").expect(path);
        // (compared decoded: the temporary folder's own name may need escapes too)
        assert_eq!(decoded(value), real.join("a b.jpg").as_os_str().as_bytes(), "{path}");
        assert!(value.ends_with("/a%20b.jpg"), "the space is escaped: {path}");
        assert!(!real.join("a b.jpg").exists());
    }

    /// A Trash of the tests' own: answers as told, and records what it was asked to do.
    #[derive(Default)]
    struct FakeBin {
        /// `trash` answers `Err(Failed)` for these paths, `Err(NoTrash)` for `no_trash`.
        refuse: Vec<String>,
        no_trash: Vec<String>,
        /// `put_back` fails from these places.
        stuck: Vec<String>,
        calls: std::sync::Mutex<Vec<String>>,
    }
    impl Bin for FakeBin {
        fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
            let p = path.to_string_lossy().to_string();
            self.calls.lock().unwrap().push(format!("trash {p}"));
            if self.no_trash.contains(&p) {
                return Err(BinError::NoTrash);
            }
            if self.refuse.contains(&p) {
                return Err(BinError::Failed("no".into()));
            }
            Ok(Some(PathBuf::from(format!("/bin{p}"))))
        }
        fn put_back(&self, at: &Path, to: &Path) -> std::io::Result<()> {
            let at = at.to_string_lossy().to_string();
            self.calls.lock().unwrap().push(format!("put_back {at} {}", to.display()));
            if self.stuck.contains(&at) { Err(std::io::Error::other("busy")) } else { Ok(()) }
        }
        fn erase(&self, path: &Path) -> std::io::Result<()> {
            self.calls.lock().unwrap().push(format!("erase {}", path.display()));
            Ok(())
        }
    }

    fn in_trash(from: &str) -> Trashed {
        trashed(from, Whereabouts::At { path: in_bin(from).into(), mark: None, parent: RestoreParent::of(Path::new(from)).unwrap() })
    }

    /// A file put back that is not there to be read, so it carries no mark.
    fn restored(from: &str) -> Restored {
        Restored { from: from.into(), mark: None }
    }

    fn trashed(from: &str, now: Whereabouts) -> Trashed {
        Trashed { from: from.into(), now }
    }

    fn taken(original: Trashed, sidecars: Vec<Trashed>) -> Taken {
        Taken { original, sidecars, aliases: Vec::new() }
    }

    /// An empty scratch folder, to be listed by a redo, and its path as text.
    fn folder(tag: &str) -> (Scratch, String) {
        let dir = Scratch::claim(tag);
        let text = dir.0.to_string_lossy().to_string();
        (dir, text)
    }

    /// Where the fake Trash puts `path`.
    fn in_bin(path: &str) -> String {
        format!("/bin{path}")
    }

    /// Undo puts back what the Trash says where it is, says what stayed out and why, and redo
    /// takes the same files again, originals first; nothing is ever erased.
    #[test]
    fn a_put_back_and_the_redo_after_it_come_back_to_the_same_files() {
        let (_dir, d) = folder("round");
        let [a, ax, b, c, e, x] = ["a.jpg", "a.xmp", "b.jpg", "c.jpg", "e.xmp", "x.jpg"].map(|n| format!("{d}/{n}"));
        let bin = FakeBin { stuck: vec![in_bin(&b)], ..Default::default() };
        let step = TrashStep::PutBack(vec![
            taken(in_trash(&a), vec![in_trash(&ax)]),
            taken(in_trash(&b), vec![trashed(&c, Whereabouts::InTrash)]),
            taken(trashed(&x, Whereabouts::Erased), vec![trashed(&e, Whereabouts::InPlace { mark: None })]),
        ]);
        let ran = step.run(&bin, |_| false);
        assert_eq!(
            ran.note.as_deref(),
            Some(
                "1 file could not be put back from the Trash (busy); 1 file is still in the Trash: put it back from there; 1 file was erased and is not coming back"
            )
        );
        assert_eq!(ran.back, [PathBuf::from(&a), PathBuf::from(&ax)], "only what really came back, not what never left");
        let TrashStep::Again(groups) = &ran.next else { panic!("{:?}", ran.next) };
        assert_eq!(
            groups,
            &[
                Returned { original: Place::Back(restored(&a)), sidecars: vec![Place::Back(restored(&ax))], aliases: vec![] },
                Returned { original: Place::Out(in_trash(&b)), sidecars: vec![Place::Out(trashed(&c, Whereabouts::InTrash))], aliases: vec![] },
                Returned { original: Place::Out(trashed(&x, Whereabouts::Erased)), sidecars: vec![Place::Back(restored(&e))], aliases: vec![] },
            ]
        );
        let again = ran.next.run(&bin, |_| false);
        assert_eq!(again.note, None);
        let TrashStep::PutBack(list) = &again.next else { panic!("{:?}", again.next) };
        assert_eq!(
            list,
            &[
                taken(in_trash(&a), vec![in_trash(&ax)]),
                taken(in_trash(&b), vec![trashed(&c, Whereabouts::InTrash)]),
                taken(trashed(&x, Whereabouts::Erased), vec![in_trash(&e)]),
            ]
        );
        let calls = bin.calls.lock().unwrap().clone();
        assert!(calls.iter().all(|c| !c.starts_with("erase")), "{calls:?}");
        let trashes: Vec<&String> = calls.iter().filter(|c| c.starts_with("trash")).collect();
        assert_eq!(trashes, [&format!("trash {a}"), &format!("trash {ax}"), &format!("trash {e}")], "originals before sidecars");
    }

    /// A disk connected again can get another device number: undo still puts its files back. A folder made since then,
    /// or one on another device where nothing else tells the two apart, is not the one the file came from.
    #[test]
    fn undo_puts_a_file_back_after_its_disk_got_another_device_number() {
        let (_dir, d) = folder("reconnected");
        let photo = format!("{d}/a.jpg");
        let here = RestoreParent::of(Path::new(&photo)).unwrap();
        let elsewhere = here.volume.wrapping_add(1);
        let later = here.created.unwrap_or(std::time::UNIX_EPOCH) + std::time::Duration::from_secs(60);
        let puts_back = |parent: RestoreParent| {
            let from = trashed(&photo, Whereabouts::At { path: in_bin(&photo).into(), mark: None, parent });
            let bin = FakeBin::default();
            let ran = TrashStep::PutBack(vec![taken(from, vec![])]).run(&bin, |_| false);
            assert_eq!(ran.back.is_empty(), bin.calls.lock().unwrap().is_empty(), "the Trash is asked only for what may go back");
            !ran.back.is_empty()
        };
        assert!(puts_back(here.clone()));
        // (a file system without creation times has only the device number to go by)
        assert_eq!(puts_back(RestoreParent { volume: elsewhere, ..here.clone() }), here.created.is_some());
        assert!(!puts_back(RestoreParent { created: Some(later), ..here.clone() }), "another folder at that path");
        assert!(!puts_back(RestoreParent { file_id: here.file_id.wrapping_add(1), ..here.clone() }), "another folder at that path");
        // (the same on every file system, whether or not this one has creation times)
        let dated = RestoreParent { created: Some(later), ..here.clone() };
        assert!(dated.is_same(&RestoreParent { volume: elsewhere, ..dated.clone() }));
        let undated = RestoreParent { created: None, ..here.clone() };
        assert!(undated.is_same(&undated));
        assert!(!undated.is_same(&RestoreParent { volume: elsewhere, ..undated.clone() }), "nothing else tells the disks apart");
    }

    /// A redo whose file can't go to the Trash again leaves it where it is, whatever the reason
    /// (a disk without a Trash included), says so, and keeps it for the next redo. It is not
    /// erased, and a sidecar whose original stayed stays too.
    #[test]
    fn a_redo_that_can_t_trash_a_file_keeps_it_in_place_and_never_erases_it() {
        let (_dir, d) = folder("stuck");
        let [a, ax, b, c, x] = ["a.jpg", "a.xmp", "b.jpg", "c.jpg", "x.jpg"].map(|n| format!("{d}/{n}"));
        let bin = FakeBin { refuse: vec![a.clone()], no_trash: vec![b.clone()], ..Default::default() };
        let step = TrashStep::Again(vec![
            Returned { original: Place::Back(restored(&a)), sidecars: vec![Place::Back(restored(&ax))], aliases: vec![] },
            Returned { original: Place::Back(restored(&b)), sidecars: vec![], aliases: vec![] },
            Returned { original: Place::Back(restored(&c)), sidecars: vec![], aliases: vec![] },
            Returned { original: Place::Out(trashed(&x, Whereabouts::InTrash)), sidecars: vec![], aliases: vec![] },
        ]);
        let ran = step.run(&bin, |_| false);
        assert_eq!(ran.note.as_deref(), Some("3 files could not be moved to the Trash and stay where they were"));
        let TrashStep::PutBack(list) = &ran.next else { panic!("{:?}", ran.next) };
        let in_place = |p: &str| trashed(p, Whereabouts::InPlace { mark: None });
        assert_eq!(
            list,
            &[
                taken(in_place(&a), vec![in_place(&ax)]),
                taken(in_place(&b), vec![]),
                taken(in_trash(&c), vec![]),
                taken(trashed(&x, Whereabouts::InTrash), vec![]),
            ]
        );
        let calls = bin.calls.lock().unwrap().clone();
        assert_eq!(calls, [format!("trash {a}"), format!("trash {b}"), format!("trash {c}")], "the sidecar of a file that stayed is not offered");
        let one = FakeBin { refuse: vec![c.clone()], ..Default::default() };
        let ran = TrashStep::Again(vec![Returned { original: Place::Back(restored(&c)), sidecars: vec![], aliases: vec![] }]).run(&one, |_| false);
        assert_eq!(ran.note.as_deref(), Some("1 file could not be moved to the Trash and stays where it was"));
    }

    #[test]
    fn redo_keeps_the_mark_when_the_stopped_move_cannot_verify_the_source() {
        struct UnverifiedBin;
        impl Bin for UnverifiedBin {
            fn trash(&self, _: &Path) -> Result<Option<PathBuf>, BinError> {
                Err(BinError::Unverified("the source could not be verified".into()))
            }
        }
        let (_dir, d) = folder("unverified-redo");
        let path = PathBuf::from(d).join("a.jpg");
        std::fs::write(&path, "photo").unwrap();
        let file = Restored::at(&path);
        let step = TrashStep::Again(vec![Returned { original: Place::Back(file.clone()), sidecars: vec![], aliases: vec![] }]);
        let ran = step.run(&UnverifiedBin, |_| false);
        assert!(ran.left.is_empty());
        assert_eq!(ran.note.as_deref(), Some("1 file could not be moved to the Trash and may no longer be in the original location"));
        let TrashStep::PutBack(next) = ran.next else { panic!("expected an Undo step") };
        assert_eq!(next, [taken(in_place(&file), vec![])]);
    }

    /// A sidecar is nobody's owner, in any letter case, so a folder holding only sidecars (the one
    /// asked about included) keeps none of them from going again.
    #[test]
    fn a_sidecar_entry_owns_no_sidecar_but_a_file_beside_it_does() {
        let entries = |names: &[&str]| names.iter().map(|n| (OsString::from(n), true)).collect::<Vec<_>>();
        assert!(owner_names(&entries(&["IMG_1.xmp", "IMG_1.XMP", "IMG_1.jpg.XmP"])).is_empty());
        let owners = owner_names(&entries(&["IMG_1.XMP", "IMG_2.JPG"]));
        assert!(!owners.contains("img_1") && owners.contains("img_2") && owners.contains("img_2.jpg"));
    }

    /// A sidecar that another file in its folder, or a photo that stays in the library, may use
    /// is not taken at a redo, and is said apart from files that could not move.
    #[test]
    fn a_redo_leaves_a_sidecar_another_file_or_a_photo_may_use() {
        let (_dir, d) = folder("owner");
        let [a, ax, b, bx, c, cx] = ["a.jpg", "a.xmp", "b.jpg", "b.xmp", "c.jpg", "c.xmp"].map(|n| format!("{d}/{n}"));
        // a video beside a.jpg: a.xmp may be its
        std::fs::write(format!("{d}/a.mov"), "v").unwrap();
        let bin = FakeBin::default();
        let group = |o: &str, s: &str| Returned { original: Place::Back(restored(o)), sidecars: vec![Place::Back(restored(s))], aliases: vec![] };
        let step = TrashStep::Again(vec![group(&a, &ax), group(&b, &bx), group(&c, &cx)]);
        // b.xmp may be used by a photo of the library
        let b_text = bx.clone();
        let ran = step.run(&bin, |p| p == Path::new(&b_text));
        assert_eq!(ran.note.as_deref(), Some("2 sidecars stay: another file may use them"));
        let TrashStep::PutBack(list) = &ran.next else { panic!("{:?}", ran.next) };
        let in_place = |p: &str| trashed(p, Whereabouts::InPlace { mark: None });
        assert_eq!(
            list,
            &[taken(in_trash(&a), vec![in_place(&ax)]), taken(in_trash(&b), vec![in_place(&bx)]), taken(in_trash(&c), vec![in_trash(&cx)]),]
        );
    }
}
