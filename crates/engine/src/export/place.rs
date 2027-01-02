use super::ExportOptions;
use super::options::{Conflict, DestinationMode};
use super::prepare::{Destination, Exported, PreparedExport, XMP};
use super::record::{KnownExports, MadeFrom, Written};
use crate::import::{EXTENSIONS, is_raw_extension};
use crate::sidecar::SidecarNaming;
use crate::sync::FileStamp;
use lightcraft_catalog::PhotoId;

/// Write an exported or rendered file on disk: its folder is created if needed, and the file is
/// replaced atomically ([`lightcraft_catalog::safe_file::write_atomic_nosync`]: a temp file
/// renamed into place), so a failure part-way leaves any previous file intact and no truncated
/// one. Not synced to disk (issue #134): an export can always be made again from the original.
/// The native writer behind exports, renders and screenshots (app, CLI, MCP).
pub fn write_file(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, false)
}

/// [`write_file`], synced to disk: for a written file that becomes a library photo (Edit a Copy)
/// and so can't simply be exported again once the catalog points at it.
pub fn write_file_durable(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, true)
}

/// Write `path` only when nothing exists there: the destination is prepared as a complete temp
/// file and published with create-new semantics, so a file that appears after a caller's check is
/// never replaced. Screenshots of an initially absent path use this instead of the overwriting
/// writer.
pub fn write_file_new(path: &str, bytes: &[u8]) -> Result<(), String> {
    let p = std::path::Path::new(path);
    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    lightcraft_catalog::safe_file::write_new(p, bytes).map_err(|e| format!("{path}: {e}"))
}

/// Publish sidecars followed by their image, returning AlreadyExists on a late collision.
pub type PublishNew = fn(&[(&std::path::Path, &[u8])]) -> std::io::Result<()>;

/// What an export asks of the disk it writes to ([`run_batch`](super::run_batch)).
#[derive(Clone, Copy)]
pub struct Disk<'a> {
    /// Native no-replace publication for Unique and Skip. Virtual disks use the supplied writer.
    pub publish_new: Option<PublishNew>,
    /// Whether a path is taken.
    pub exists: &'a dyn Fn(&str) -> bool,
    /// Whether two existing paths are one file: on a disk that doesn't tell letter case apart,
    /// `sunset.jpg` is the `Sunset.jpg` written before; on one that doesn't tell Unicode forms
    /// apart (APFS, HFS+), a decomposed `Café.jpg` is the composed one.
    pub same_file: &'a dyn Fn(&str, &str) -> bool,
}

impl Disk<'static> {
    /// The file system the native writers write to (app, CLI, MCP): [`std::fs::symlink_metadata`],
    /// and the files' identity on disk ([`lightcraft_catalog::safe_file::same_file_identity`]).
    /// Where that can't be read (a volume without file indexes), compare the canonical paths.
    pub fn native() -> Disk<'static> {
        fn exists(path: &str) -> bool {
            std::fs::symlink_metadata(path).is_ok()
        }
        fn same_file(a: &str, b: &str) -> bool {
            use lightcraft_catalog::safe_file::same_file_identity;
            let (a, b) = (std::path::Path::new(a), std::path::Path::new(b));
            same_file_identity(a, b).unwrap_or_else(|| std::fs::canonicalize(a).is_ok_and(|a| std::fs::canonicalize(b).is_ok_and(|b| a == b)))
        }
        Disk { publish_new: Some(lightcraft_catalog::safe_file::write_new_group), exists: &exists, same_file: &same_file }
    }
}

impl<'a> Disk<'a> {
    /// A disk that answers `exists` and on which no two paths are one file.
    pub fn with_exists(exists: &'a dyn Fn(&str) -> bool) -> Disk<'a> {
        fn never(_: &str, _: &str) -> bool {
            false
        }
        Disk { publish_new: None, exists, same_file: &never }
    }
}

fn write_with(path: &str, bytes: &[u8], durable: bool) -> Result<(), String> {
    use lightcraft_catalog::safe_file::{write_atomic, write_atomic_nosync};
    let p = std::path::Path::new(path);
    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if durable { write_atomic(p, bytes) } else { write_atomic_nosync(p, bytes) }.map_err(|e| format!("{path}: {e}"))
}

/// Serialize native exports: Overwrite with group publication and rollback, and each file with its record
/// ([`Written`]). A lock on the sidecar itself would move with the old file when Overwrite replaces it. Only creating the
/// folder can fail: where the lock can't be taken the export goes on without it.
fn prepare_folder(path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    // Like the library lock, go on unlocked where locking is unsupported or not permitted.
    match lock_file(dir).and_then(|l| l.lock().map(|()| l)) {
        Ok(l) => Ok(Some(l)),
        Err(e) => {
            log::warn!("export to {}: can't lock ({e}); writing without protection against a concurrent export", dir.display());
            Ok(None)
        }
    }
}

/// What an export to `dir` locks.
#[cfg(unix)]
pub(crate) fn lock_file(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(dir)
}

/// What an export locks. Windows cannot lock a directory handle: a persistent lock is shared across the user's desktop and
/// CLI processes without leaving artifacts in export folders.
#[cfg(not(unix))]
pub(crate) fn lock_file(_dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    let lock = std::env::temp_dir().join("lightcraft-export.lock");
    lightcraft_catalog::safe_file::open_or_create_regular(&lock, std::fs::OpenOptions::new().read(true).write(true)).map(|(file, _)| file)
}

/// Hold off exports to the folder of `image` while it and its record are looked at: an export records its files before
/// it lets go of the folder. The folder isn't made for it; `None` where it can't be locked.
fn hold_folder(image: &str) -> Option<std::fs::File> {
    let dir = std::path::Path::new(image).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    lock_file(dir).and_then(|l| l.lock_shared().map(|()| l)).ok()
}

/// Publish the image last so it only appears once its sidecars are in place.
fn publish_group(publish: PublishNew, main: &str, sidecars: &[String], export: &Exported) -> std::io::Result<()> {
    use std::path::Path;
    let path = Path::new(main);
    let mut outputs: Vec<_> = sidecars.iter().zip(&export.sidecars).map(|(p, (_, bytes))| (Path::new(p), bytes.as_slice())).collect();
    outputs.push((path, &export.bytes));
    publish(&outputs)
}

/// The paths `files` of an export, each with what goes there.
fn contents<'a>(files: &'a [String], export: &'a Exported) -> Vec<(&'a str, &'a [u8])> {
    let bytes = std::iter::once(export.bytes.as_slice()).chain(export.sidecars.iter().map(|(_, bytes)| bytes.as_slice()));
    files.iter().map(String::as_str).zip(bytes).collect()
}

/// Native writers use the host's separators. Virtual disks also accept Windows paths on Unix.
fn path_separator(disk: Disk<'_>) -> fn(char) -> bool {
    if disk.publish_new.is_some() { std::path::is_separator } else { |c| matches!(c, '/' | '\\') }
}

fn sidecar_path(main: &str, ext: &str, is_separator: fn(char) -> bool) -> String {
    let (folder, stem, _) = split_file_name(main, is_separator);
    format!("{folder}{stem}.{ext}")
}

/// The image `main` and its sidecars.
fn group(main: &str, sidecars: &[&str], naming: SidecarNaming, is_separator: fn(char) -> bool) -> Vec<String> {
    let sidecars = sidecars.iter().map(|ext| match naming {
        SidecarNaming::Stem => sidecar_path(main, ext, is_separator),
        SidecarNaming::Full => format!("{main}.{ext}"),
    });
    std::iter::once(main.to_owned()).chain(sidecars).collect()
}

/// Whether the file at `path` is a camera raw, by its extension.
fn is_raw(path: &str, is_separator: fn(char) -> bool) -> bool {
    split_file_name(path, is_separator).2.is_some_and(is_raw_extension)
}

/// `path` without its extension, as [`fold_key`] spells it.
fn stem_key(path: &str, is_separator: fn(char) -> bool) -> String {
    let (folder, stem, _) = split_file_name(path, is_separator);
    fold_key(&format!("{folder}{stem}"))
}

/// Keep the folder spelling and treat a leading dot as part of the stem.
fn split_file_name(path: &str, is_separator: fn(char) -> bool) -> (&str, &str, Option<&str>) {
    let (folder, name) = path.split_at(path.rfind(is_separator).map_or(0, |i| i + 1));
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (folder, stem, Some(ext)),
        _ => (folder, name, None),
    }
}

/// Every policy refuses an explicitly requested folder or protected file.
fn exact_target_refusal(requested: &str, guard: &crate::originals::OriginalGuard, is_separator: fn(char) -> bool) -> Result<(), String> {
    let path = std::path::Path::new(requested);
    if requested.ends_with(is_separator) || path.is_dir() {
        return Err(format!("{requested}: is a folder; give the file's own name (or `dir` for a folder export)"));
    }
    guard.check(path)
}

/// Why [`Conflict::Update`] or [`Conflict::Skip`] leaves a file as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Left {
    /// The photo would come out the same.
    UpToDate,
    /// It isn't as an export wrote it.
    Changed,
    /// No export of this library is known to have written it.
    Unknown,
    /// It is there, which is all that Skip asks.
    Exists,
}

impl Left {
    /// What the result says; Skip has just one reason, which it doesn't name.
    fn reason(self) -> Option<&'static str> {
        match self {
            Self::UpToDate => Some("upToDate"),
            Self::Changed => Some("changed"),
            Self::Unknown => Some("unknown"),
            Self::Exists => None,
        }
    }
}

/// What a photo's export came to.
pub(super) enum Made {
    /// The files to write, and what they were made from.
    Files(Exported, MadeFrom),
    /// Nothing was made.
    Left(Box<LeftAlone>),
}

/// A photo that wasn't made, for the files in its place.
pub(super) struct LeftAlone {
    /// The image and its sidecars.
    files: Vec<String>,
    /// The output paths before adding recorded sidecars.
    requested: Vec<String>,
    /// What the photo would be made from.
    made_from: MadeFrom,
    /// What a changed group was like when it was looked at.
    stamps: Vec<Option<FileStamp>>,
    why: Left,
    /// To make it after all.
    pub(super) item: PreparedExport,
}

impl LeftAlone {
    /// Whether the files the photo wasn't made for are still there when its turn comes, those that were up to date or
    /// changed elsewhere unchanged again and the others still of no known export, and none with a name that another photo's
    /// export took since, also with the same content: photos before it may take long.
    pub(super) fn holds(&self, disk: Disk<'_>) -> bool {
        if self.why == Left::Exists {
            return self.requested.iter().any(|f| (disk.exists)(f));
        }
        let known = &self.item.known;
        let _folder = self.files.first().and_then(|image| hold_folder(image));
        known.refresh();
        let busy = self.requested.iter().any(|f| (disk.exists)(f));
        let Ok(written) = known.target(&self.requested, disk, self.item.photo, busy) else { return false };
        match self.why {
            Left::Unknown | Left::Exists => written.is_none() && self.files.iter().any(|f| (disk.exists)(f)),
            Left::UpToDate | Left::Changed => {
                let Some(written) = written else { return false };
                let files = written.protected_files(&self.requested);
                if files != self.files || (self.why == Left::Changed && stamps(&files) != self.stamps) {
                    return false;
                }
                verdict(&written, &files, self.requested.len(), self.made_from, disk) == Some(self.why)
            }
        }
    }
}

fn stamps(files: &[String]) -> Vec<Option<FileStamp>> {
    files.iter().map(|f| FileStamp::read(f)).collect()
}

/// What [`Conflict::Update`] or [`Conflict::Skip`] finds in a photo's place before the photo is made.
pub(super) struct Found {
    /// The names of the image and its sidecars.
    files: Vec<String>,
    /// Whether they stay whatever they are ([`Conflict::Skip`]).
    skip: bool,
}

/// Why the files are left alone without making the photo.
fn verdict(written: &Written, files: &[String], required: usize, made_from: MadeFrom, disk: Disk<'_>) -> Option<Left> {
    match written.check(files, required, disk) {
        None => Some(Left::Changed),
        Some(complete) => (complete && written.made_from(made_from)).then_some(Left::UpToDate),
    }
}

impl PreparedExport {
    /// What Update or Skip found in the photo's place, when that is left alone without making the photo from `made_from`.
    pub(super) fn left_alone(mut self, made_from: MadeFrom, disk: Disk<'_>) -> Result<Made, Box<Self>> {
        let Some(Found { files: requested, skip }) = self.found.take() else { return Err(Box::new(self)) };
        if skip {
            let left = LeftAlone { files: requested.clone(), requested, made_from, stamps: Vec::new(), why: Left::Exists, item: self };
            return if left.holds(disk) { Ok(Made::Left(Box::new(left))) } else { Err(Box::new(left.item)) };
        }
        let _folder = requested.first().and_then(|image| hold_folder(image));
        // Another export of the library may have written the files since the look.
        self.known.refresh();
        let busy = requested.iter().any(|f| (disk.exists)(f));
        let Ok(written) = self.known.target(&requested, disk, self.photo, busy) else { return Err(Box::new(self)) };
        let files = written.as_ref().map_or_else(|| requested.clone(), |written| written.protected_files(&requested));
        let stamps = stamps(&files);
        let why = match written {
            Some(written) => verdict(&written, &files, requested.len(), made_from, disk),
            None => busy.then_some(Left::Unknown),
        };
        match why {
            Some(why) => Ok(Made::Left(Box::new(LeftAlone { files, requested, made_from, stamps, why, item: self }))),
            None => Err(Box::new(self)),
        }
    }
}

/// What became of writing a photo's files over what was there, one after another.
enum Put {
    All,
    /// None was written: the first isn't as the export before left it any more.
    Changed,
    /// So many were written before one failed.
    Stopped(usize, String),
}

/// Write `files` (path and content, the image first) over those of the export `known`, each only while it is still as
/// that export left it; over anything without one. The first goes in place only while all of them are as it left them, so
/// one that another program saved in the meantime keeps the whole photo as it is. A file that comes out the same keeps its
/// date and must still be present when the other files are published.
fn put_group(
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    files: &[(&str, &[u8])],
    known: Option<&Written>,
    protected: &[String],
    disk: Disk<'_>,
) -> Put {
    let mut wrote = false;
    let mut identical = Vec::new();
    for (done, (path, bytes)) in files.iter().enumerate() {
        let put = match known {
            None => write(path, bytes).map(|()| true),
            Some(known) if known.has(path, bytes, disk) => {
                identical.push((*path).to_owned());
                continue;
            }
            Some(known) => {
                let (check, required) = if wrote {
                    identical.push((*path).to_owned());
                    (identical.as_slice(), identical.len() - 1)
                } else {
                    (protected, done)
                };
                let put = if disk.publish_new.is_some() {
                    replace_untouched(path, bytes, known, check, required, disk)
                } else {
                    check_for_publication(known, check, required, disk).and_then(|ok| if ok { write(path, bytes).map(|()| true) } else { Ok(false) })
                };
                if wrote {
                    identical.pop();
                }
                put.map_err(|err| if disk.publish_new.is_some() { format!("{path}: {err}") } else { err })
            }
        };
        match put {
            Ok(true) => wrote = true,
            Ok(false) if !wrote => return Put::Changed,
            Ok(false) => return Put::Stopped(done, format!("{path}: changed or could not be verified during the export")),
            Err(err) => return Put::Stopped(if wrote { done } else { 0 }, err),
        }
    }
    if let Some(known) = known {
        let (check, required) = if wrote { (identical.as_slice(), identical.len()) } else { (protected, files.len()) };
        match check_for_publication(known, check, required, disk) {
            Ok(true) => {}
            Ok(false) if !wrote => return Put::Changed,
            Err(err) if !wrote => return Put::Stopped(0, err),
            _ => return Put::Stopped(files.len(), "An unchanged output went missing or changed during export".into()),
        }
    }
    Put::All
}

/// Files skipped as identical must still be present, including when publication retries.
fn check_for_publication(known: &Written, of: &[String], required: usize, disk: Disk<'_>) -> Result<bool, String> {
    match known.check(of, required, disk) {
        Some(true) => Ok(true),
        Some(false) => Err("An unchanged output went missing during export".into()),
        None => Ok(false),
    }
}

/// Put `bytes` at `path` only while `of` still match `known`. Check content and revalidate each directory entry when
/// the new file is ready to take its place, before each try of the rename. A save between revalidation and the rename
/// can still be overwritten.
fn replace_untouched(path: &str, bytes: &[u8], known: &Written, of: &[String], required: usize, disk: Disk<'_>) -> Result<bool, String> {
    let mut checked = Ok(true);
    let put = lightcraft_catalog::safe_file::write_atomic_nosync_if_unchanged(std::path::Path::new(path), bytes, &mut || {
        checked = check_for_publication(known, of, required, disk);
        checked == Ok(true)
    });
    match checked {
        Ok(true) => put.map(|()| true).map_err(|e| e.to_string()),
        other => other,
    }
}

/// The names a batch has written to.
#[derive(Default)]
struct Names {
    exact: std::collections::HashSet<String>,
    /// The first suffix whose image name is not already reserved by this batch.
    next: std::collections::HashMap<String, usize>,
    /// [`Names::exact`] by [`fold_key`]: the batch's files a name in another case or Unicode
    /// form may be.
    folded: std::collections::HashMap<String, Vec<String>>,
}

impl Names {
    fn add(&mut self, path: &str) {
        self.folded.entry(fold_key(path)).or_default().push(path.to_owned());
        self.exact.insert(path.to_owned());
    }

    /// The names of a photo whose `files` stay as they are, for `why`. The sidecars go with an export of ours; whose a
    /// sidecar beside an unknown file is isn't known either.
    fn add_left(&mut self, files: &[String], why: Left) {
        files.iter().take(if why == Left::Unknown { 1 } else { files.len() }).for_each(|f| self.add(f));
    }

    fn start(&self, requested: &str) -> usize {
        self.next.get(requested).copied().unwrap_or(1)
    }

    fn reserved_image(&mut self, requested: &str, suffix: usize, path: &str) -> bool {
        if !self.exact.contains(path) {
            return false;
        }
        if suffix == self.start(requested) {
            self.next.insert(requested.to_owned(), suffix + 1);
        }
        true
    }

    /// Whether `path` is one of them, including aliases on disks that don't distinguish case or Unicode forms.
    fn has(&self, disk: Disk<'_>, path: &str) -> bool {
        self.exact.contains(path) || self.folded.get(&fold_key(path)).is_some_and(|ours| ours.iter().any(|f| (disk.same_file)(f, path)))
    }
}

/// `requested`, then the same name with `-2`, `-3`, ….
fn numbered(requested: &str, is_separator: fn(char) -> bool, start: usize) -> impl Iterator<Item = (usize, String)> + '_ {
    let (folder, stem, ext) = split_file_name(requested, is_separator);
    (start..1_000_000).map(move |n| {
        (
            n,
            match (n, ext) {
                (1, _) => requested.to_owned(),
                (n, None) => format!("{folder}{stem}-{n}"),
                (n, Some(ext)) => format!("{folder}{stem}-{n}.{ext}"),
            },
        )
    })
}

/// Where a batch's files go: each photo's path (destination folder, subfolder, conflict policy,
/// sidecars, never an original) and its write, in batch order.
pub(super) struct Placer<'a> {
    o: &'a ExportOptions,
    pub(super) to: &'a Destination,
    taken: Names,
    /// [`stem_key`] of the names that the batch's raws with a sidecar ask for, also of those still to come.
    raws: std::collections::HashSet<String>,
    /// The library's exports: those [`Conflict::Update`] may replace.
    pub(super) known: KnownExports,
    /// How many exports went into the library's record.
    pub(super) recorded: usize,
    pub(super) out: Vec<serde_json::Value>,
    /// How many photos were placed so far (their results arrive in the order of the batch's items).
    placed: usize,
    /// The positions in the batch of the items whose looks were written.
    pub(super) published: Vec<usize>,
    write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'a>,
    stop_on_error: bool,
}

/// `path` in one case and one Unicode form, so names that differ only in letter case
/// (`Sunset.jpg`, `sunset.jpg`) or in how their accents are encoded (`Café.jpg` with a composed
/// `é` or with `e` and a combining accent, as names from macOS and from typed text can be) share
/// it. Upper case: lower case tells the Greek final sigma apart (`Φως`, `ΦΩΣ` → `φως`, `φωσ`).
/// Lower case first: some letters are upper case already and still fold to another one, as a
/// disk folds them (`ϴ` and `θ`, `ẞ` and `ß`). Decomposed before the case change, so canonically
/// equivalent names give one key. Wider than a disk's own folding, which only costs a
/// [`Disk::same_file`] question.
pub(crate) fn fold_key(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.nfd().collect::<String>().to_lowercase().to_uppercase().nfd().collect()
}

fn join_path(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_string() } else { format!("{}/{b}", a.trim_end_matches('/')) }
}

/// A subfolder that stays inside the destination folder (issue #2571): `\`, `:` and NUL become `_`
/// (so no drive, root or Windows separator), and empty, `.` and `..` parts are dropped; `a/b` still
/// nests. Applied where the folder is used, so presets and the Export dialog's field are covered too.
pub fn clean_subfolder(s: &str) -> String {
    let s = s.trim().replace(['\\', ':', '\0'], "_");
    s.split('/').map(str::trim).filter(|p| !p.is_empty() && *p != "." && *p != "..").collect::<Vec<_>>().join("/")
}

/// Clean an album name so it is safe to use as a directory or path component.
///
/// Characters `/ \ : * ? " < > | \0` and control characters become `_`, and surrounding
/// whitespace and dots are trimmed. Windows-reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1`–`COM9`, `LPT1`–`LPT9`, plus superscript forms `COM¹`–`COM³`, `LPT¹`–`LPT³`, case-insensitive)
/// get `_` inserted after the base component so they remain usable directory components. The result
/// may be empty if the album name consisted entirely of dots or whitespace.
pub fn clean_album_name(album: &str) -> String {
    let mut s: String = album
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') || c.is_control() { '_' } else { c })
        .collect();
    loop {
        let trimmed = s.trim().trim_matches('.');
        if trimmed == s {
            break;
        }
        s = trimmed.to_string();
    }
    let base = s.split('.').next().unwrap_or(&s);
    let upper = base.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "COM¹"
            | "COM²"
            | "COM³"
            | "LPT¹"
            | "LPT²"
            | "LPT³"
    ) {
        s.insert(base.len(), '_');
    }
    s
}

/// Expand `{album}`, `{date}`, `{hour}` variables in a subfolder template, and clean the result
/// so it stays safely inside the destination folder.
///
/// `{date}` and `{hour}` are expanded before `{album}`, so an album name that contains token-like
/// text (such as `{date}` or `{hour}`) is never double-expanded.
///
/// - `album`: the active album name, cleaned with [`clean_album_name`]; `None` expands `{album}` to `""`.
/// - `now`: the local date and time for `{date}` (YYYYMMDD) and `{hour}` (HHMM), as the person's clock shows it
///   ([`local_now`]); `None` uses the time now.
/// - Unknown tokens are left unchanged. The result passes through [`clean_subfolder`].
///
/// E.g. `"{album}/{date}_{hour}"` with album `"Vacation"` produces `"Vacation/20261107_0230"`.
///
/// Returns immediately without timestamp formatting or album lookup if `template` is empty or has no `{`.
pub fn expand_subfolder(template: &str, album: Option<&str>, now: Option<chrono::NaiveDateTime>) -> String {
    if template.is_empty() || !template.contains('{') {
        return clean_subfolder(template);
    }
    let now = now.or_else(local_now).unwrap_or_default();
    let date_str = now.format("%Y%m%d").to_string();
    let hour_str = now.format("%H%M").to_string();
    let album_str = album.map(clean_album_name).unwrap_or_default();

    let res = template.replace("{date}", &date_str).replace("{hour}", &hour_str).replace("{album}", &album_str);

    clean_subfolder(&res)
}

/// The date and time now on the person's clock, for `{date}` and `{hour}`: the host's zone, with the offset in force
/// now ([`crate::import::local_civil`]; the web build has no zone to read and uses UTC). A folder named by its
/// export date is named by the day the person exported on, not by UTC's, which is the next or the previous day
/// for part of every day away from UTC.
pub(super) fn local_now() -> Option<chrono::NaiveDateTime> {
    let since = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default();
    let secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    chrono::NaiveDateTime::parse_from_str(&crate::import::local_civil(secs), "%Y-%m-%dT%H:%M:%S").ok()
}

impl<'a> Placer<'a> {
    pub(super) fn new(
        o: &'a ExportOptions,
        to: &'a Destination,
        write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
        disk: Disk<'a>,
        stop_on_error: bool,
    ) -> Placer<'a> {
        let (taken, raws, known) = Default::default();
        Placer { o, to, taken, raws, known, recorded: 0, out: Vec::new(), placed: 0, published: Vec::new(), write, disk, stop_on_error }
    }

    /// Whether photo `left` stays unmade when its turn comes: [`LeftAlone::holds`], and under Skip the file in its place
    /// is none this batch wrote, since the one found there went, for another photo of the same name.
    pub(super) fn leaves(&self, left: &LeftAlone) -> bool {
        left.holds(self.disk) && (left.why != Left::Exists || !left.requested.iter().any(|f| self.taken.has(self.disk, f)))
    }

    /// The files of an export to `file`, a name for the one that asked for `requested`: the image and its `sidecars`.
    fn files(&self, requested: &str, file: &str, sidecars: &[&str]) -> Vec<String> {
        let naming = if sidecars.is_empty() { SidecarNaming::Stem } else { self.naming(requested, file) };
        group(file, sidecars, naming, path_separator(self.disk))
    }

    /// How the sidecar of an export to `file` is named. `<stem>.xmp` is the raw's when one has that stem in the folder or
    /// gets it in this batch, and another image takes `<file>.xmp` (issue #7785). One that was exported there alone,
    /// before the raw, keeps the `<stem>.xmp` it has.
    fn naming(&self, requested: &str, file: &str) -> SidecarNaming {
        let is_separator = path_separator(self.disk);
        let exists = self.disk.exists;
        // (an image named `.xmp` has to meet the name of its sidecar, which is refused)
        if split_file_name(file, is_separator).2.is_some_and(|ext| is_raw_extension(ext) || ext.eq_ignore_ascii_case(XMP)) {
            return SidecarNaming::Stem;
        }
        // (it keeps the one it has, also once the raw is gone)
        if exists(&format!("{file}.{XMP}")) {
            return SidecarNaming::Full;
        }
        // (looking for a raw takes many lookups, so only where a sidecar may be one's)
        if !exists(&sidecar_path(file, XMP, is_separator)) {
            return if self.raws.contains(&stem_key(requested, is_separator)) { SidecarNaming::Full } else { SidecarNaming::Stem };
        }
        // Unique and Skip leave a taken name alone whatever its sidecar is called: no need to look for a raw.
        if matches!(self.o.conflict, Conflict::Unique | Conflict::Skip) && exists(file) {
            return SidecarNaming::Stem;
        }
        // (Overwrite gives a sidecar left there without its image to the raw that is still to come)
        let to_come = self.o.conflict == Conflict::Overwrite && self.raws.contains(&stem_key(requested, is_separator)) && !exists(file);
        if to_come || self.beside(file, true).next().is_some() { SidecarNaming::Full } else { SidecarNaming::Stem }
    }

    /// The raws, or the other images, that are on the disk with the folder and stem of `file`.
    fn beside(&self, file: &str, raw: bool) -> impl Iterator<Item = String> {
        let (folder, stem, _) = split_file_name(file, path_separator(self.disk));
        let exists = self.disk.exists;
        EXTENSIONS
            .iter()
            .filter(move |ext| is_raw_extension(ext) == raw)
            .flat_map(move |ext| [format!("{folder}{stem}.{ext}"), format!("{folder}{stem}.{}", ext.to_uppercase())])
            .filter(move |path| exists(path))
    }

    /// Whether the raw and sidecar `files` would replace the `<stem>.xmp` of another image, exported there without the raw.
    fn takes_sidecar(&self, files: &[String]) -> bool {
        let [image, sidecar, ..] = files else { return false };
        is_raw(image, path_separator(self.disk))
            && (self.disk.exists)(sidecar)
            && self.beside(image, true).next().is_none()
            && self.beside(image, false).any(|other| !(self.disk.exists)(&format!("{other}.{XMP}")))
    }

    /// Where `item` asks to go, before the conflict policy.
    fn requested(&self, item: &PreparedExport) -> Result<String, String> {
        if let Some(path) = &self.to.exact {
            return Ok(path.clone());
        }
        let dir = self.folder_for(&item.file_name, item.source_dir.as_deref(), Some(&item.subfolder))?;
        Ok(join_path(&dir, &item.file_name))
    }

    /// Note the names of the batch's raws for [`Self::naming`]. Under [`Conflict::Update`] and [`Conflict::Skip`], look what
    /// is in each photo's place before any is made: one whose file is up to date needn't be, nor one whose file stays
    /// anyway. [`Placer::place`] decides again on what it finds then.
    pub(super) fn look(&mut self, items: &mut [PreparedExport], cancelled: &mut dyn FnMut() -> bool) -> bool {
        self.known = items.first().map(|item| item.known.clone()).unwrap_or_default();
        let is_separator = path_separator(self.disk);
        for item in items.iter().filter(|item| !item.sidecars().is_empty() && is_raw(&item.file_name, is_separator)) {
            if let Ok(requested) = self.requested(item) {
                self.raws.insert(stem_key(&requested, is_separator));
            }
        }
        let skip = self.o.conflict == Conflict::Skip;
        if !skip && self.o.conflict != Conflict::Update {
            return true;
        }
        if cancelled() {
            return false;
        }
        if !skip {
            self.known.refresh();
        }
        let mut taken = Names::default();
        for item in items {
            if cancelled() {
                return false;
            }
            if item.is_missing() {
                continue;
            }
            let Ok(requested) = self.requested(item) else { continue };
            if skip {
                // (a photo whose name another of the batch takes is numbered when that one is written, if it is)
                let files = self.files(&requested, &requested, item.sidecars());
                // (an image that would be its own sidecar is refused, whether it is there or not)
                if files[1..].iter().any(|f| f.eq_ignore_ascii_case(&requested)) || files.iter().any(|f| taken.has(self.disk, f)) {
                    continue;
                }
                if files.iter().any(|f| (self.disk.exists)(f)) {
                    item.found = Some(Found { files, skip });
                } else {
                    files.iter().for_each(|f| taken.add(f));
                }
                continue;
            }
            for (suffix, file) in numbered(&requested, is_separator, taken.start(&requested)) {
                if cancelled() {
                    return false;
                }
                if taken.reserved_image(&requested, suffix, &file) {
                    continue;
                }
                let files = self.files(&requested, &file, item.sidecars());
                if files.iter().any(|f| taken.has(self.disk, f)) {
                    continue;
                }
                let busy = files.iter().any(|f| (self.disk.exists)(f));
                let Ok(written) = self.known.target(&files, self.disk, item.photo, busy) else { continue };
                match &written {
                    Some(written) => taken.add_left(&written.protected_files(&files), Left::UpToDate),
                    None if busy => taken.add_left(&files, Left::Unknown),
                    None => files.iter().for_each(|f| taken.add(f)),
                }
                if busy || written.is_some() {
                    item.found = Some(Found { files, skip });
                }
                break;
            }
        }
        !cancelled()
    }

    /// The folder photo `name` (its original in `source_dir`) is written to: the batch's folder or
    /// the photo's own ([`DestinationMode`]), plus the subfolder. An error for a photo with no
    /// folder of its own, or whose folder is gone: never a file written somewhere else instead.
    fn folder_for(&self, name: &str, source_dir: Option<&str>, subfolder: Option<&str>) -> Result<String, String> {
        let base = match self.o.destination_mode {
            DestinationMode::SpecificFolder => self.to.dir.clone(),
            DestinationMode::SameAsOriginal => {
                let Some(d) = source_dir else {
                    return Err(format!(
                        "{name}: the photo has no folder on disk (a demo photo or one in the browser's storage), so it can't be exported to the same folder as its original; choose a specific folder"
                    ));
                };
                if !(self.disk.exists)(d) {
                    return Err(format!("{name}: the original's folder is missing ({d}); reconnect it or choose a specific folder"));
                }
                d.to_string()
            }
        };
        let sub = subfolder.map(clean_subfolder).unwrap_or_else(|| expand_subfolder(&self.o.subfolder, None, None));
        Ok(if sub.is_empty() { base } else { join_path(&base, &sub) })
    }

    /// Publish the record under the folder lock, in the same order as the files.
    fn record(&mut self, written: Option<Written>, before: Option<&Written>, update: bool) {
        if let Some(written) = written {
            self.known.save(self.known.with_beside(written, before, self.disk, update));
            self.recorded += 1;
        }
    }

    /// Place photo `photo`'s export result (file `name`, its original in `source_dir`): write it
    /// and record the outcome. `Err` only when it failed and `stop_on_error` is set.
    pub(super) fn place(
        &mut self,
        photo: PhotoId,
        name: String,
        source_dir: Option<&str>,
        subfolder: Option<&str>,
        guard: &crate::originals::OriginalGuard,
        made: Result<Made, String>,
    ) -> Result<(), String> {
        use serde_json::json;
        use std::path::Path;
        let position = self.placed;
        self.placed += 1;
        let exact = self.to.exact.as_deref();
        // (a photo that failed and has no folder says why it failed: one gone from the library has none either)
        let no_folder = exact.is_some() || (source_dir.is_none() && made.is_err());
        let dir = if no_folder { Ok(String::new()) } else { self.folder_for(&name, source_dir, subfolder) };
        let conflict = self.o.conflict;
        let is_separator = path_separator(self.disk);
        let (dir, e, made_from) = match dir.and_then(|dir| made.map(|made| (dir, made))) {
            Ok((dir, Made::Files(e, made_from))) => (dir, e, made_from),
            Ok((_, Made::Left(left))) => {
                // (a photo that wasn't made never gets to the check before writing)
                match exact.map_or(Ok(()), |path| exact_target_refusal(path, guard, is_separator)) {
                    Ok(()) => {
                        let mut entry = json!({"skipped": left.files.first()});
                        if let Some(reason) = left.why.reason() {
                            self.taken.add_left(&left.files, left.why);
                            entry["reason"] = json!(reason);
                        }
                        self.out.push(entry);
                    }
                    Err(err) if self.stop_on_error => return Err(err),
                    Err(err) => self.out.push(json!({"photo": photo.0, "file": exact, "error": err})),
                }
                return Ok(());
            }
            Err(err) if self.stop_on_error => return Err(err),
            Err(err) => {
                self.out.push(json!({"photo": photo.0, "file": name, "error": err}));
                return Ok(());
            }
        };
        let dir = dir.as_str();
        let sidecars: Vec<_> = e.sidecars.iter().map(|(ext, _)| *ext).collect();
        let requested = exact.map_or_else(|| join_path(dir, &e.file_name), str::to_owned);
        let mut file = requested.clone();
        let mut skipped_files = Vec::new();
        let written = (|| {
            if exact.is_some() {
                exact_target_refusal(&requested, guard, is_separator)?;
            }
            for (suffix, name) in numbered(&requested, is_separator, self.taken.start(&requested)) {
                if self.taken.reserved_image(&requested, suffix, &name) {
                    continue;
                }
                file = name;
                let files = self.files(&requested, &file, &sidecars);
                if files[1..].iter().any(|p| p.eq_ignore_ascii_case(&file)) {
                    return Err(format!("{file}: the image and its sidecar need different file names"));
                }
                // A batch never overwrites or skips its own files.
                if files.iter().any(|p| self.taken.has(self.disk, p)) {
                    continue;
                }
                let locked = || match self.disk.publish_new {
                    Some(_) => prepare_folder(Path::new(&file)).map_err(|err| format!("{file}: {err}")),
                    None => Ok(None),
                };
                // Update decides on the files and the record as the export before this one left them.
                let update = conflict == Conflict::Update;
                let _lock = if update { locked()? } else { None };
                let busy =
                    files.iter().any(|p| (self.disk.exists)(p)) || (exact.is_some() && files.iter().any(|p| guard.check(Path::new(p)).is_err()));
                let mut known = None;
                if update {
                    self.known.refresh();
                    let Ok(written) = self.known.target(&files, self.disk, photo, busy) else { continue };
                    if busy && written.is_none() {
                        return Ok(Err(Left::Unknown));
                    }
                    known = written;
                }
                let known = known.as_ref();
                let replace = conflict == Conflict::Overwrite || known.is_some();
                if !busy || replace {
                    let _lock = if update { None } else { locked()? };
                    let before = if update {
                        None
                    } else {
                        self.known.refresh();
                        self.known.before(&file, self.disk, photo)
                    };
                    let before = known.or(before.as_ref());
                    let protected = known.map_or_else(|| files.clone(), |written| written.protected_files(&files));
                    // Recheck the whole group after probing and waiting for other writers.
                    for f in &files {
                        guard.check(Path::new(f))?;
                    }
                    if conflict == Conflict::Overwrite && self.takes_sidecar(&files) {
                        if exact.is_some() {
                            return Err(format!("{}: is the sidecar of another photo; choose another name", files[1]));
                        }
                        continue;
                    }
                    let new = contents(&files, &e);
                    if let Some(written) = known {
                        let Some(complete) = written.check(&protected, files.len(), self.disk) else {
                            skipped_files = protected;
                            return Ok(Err(Left::Changed));
                        };
                        // the same after all: the file keeps its date, and the record says what it is up to date with
                        if complete && written.same_content(&new, self.disk) {
                            self.record(Written::new(photo, made_from, &new), before, update);
                            skipped_files = protected;
                            return Ok(Err(Left::UpToDate));
                        }
                    }
                    if let Some(publish) = self.disk.publish_new.filter(|_| !replace) {
                        match publish_group(publish, &file, &files[1..], &e) {
                            Ok(()) => {
                                self.record(Written::new(photo, made_from, &new), before, update);
                                return Ok(Ok(files));
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(err) => return Err(format!("{file}: {err}")),
                        }
                    } else {
                        match put_group(self.write, &new, known, &protected, self.disk) {
                            Put::All => {
                                self.record(Written::new(photo, made_from, &new), before, update);
                                return Ok(Ok(files));
                            }
                            Put::Changed => {
                                skipped_files = protected;
                                return Ok(Err(Left::Changed));
                            }
                            Put::Stopped(0, err) => return Err(err),
                            // The image is there: its names stay this photo's, so a later photo of the batch
                            // doesn't replace it. It is not published: sidecars come only with an original
                            // file, copied as it is, so the sidecar that failed held the look. No boundary.
                            // What was written is recorded, so that a later Update can finish it.
                            Put::Stopped(done, err) => {
                                files.iter().for_each(|f| self.taken.add(f));
                                if let Some(written) = Written::unfinished(photo, &new[..done], before, self.disk) {
                                    self.known.save(written);
                                }
                                return Err(err);
                            }
                        }
                    }
                }
                // A competing writer can take the name between the probe and publication.
                if matches!(conflict, Conflict::Skip | Conflict::Update) {
                    return Ok(Err(Left::Unknown));
                }
            }
            Err(format!("{requested}: no free file name"))
        })();
        match written {
            Ok(Err(why)) => {
                let mut entry = json!({"skipped": file});
                if conflict == Conflict::Update {
                    if skipped_files.is_empty() {
                        skipped_files = self.files(&requested, &file, &sidecars);
                    }
                    self.taken.add_left(&skipped_files, why);
                    entry["reason"] = json!(why.reason());
                }
                self.out.push(entry);
            }
            Ok(Ok(files)) => {
                let path = &file;
                let sidecars = files[1..].to_vec();
                for f in &files {
                    self.taken.add(f);
                }
                let mut entry = json!({"path": path, "width": e.width, "height": e.height, "bytes": e.bytes.len(), "sidecars": sidecars});
                if let Some(why) = &e.gpu_fallback {
                    entry["gpuFallback"] = json!(why);
                }
                if let Some(why) = &e.location_removed {
                    entry["locationRemoved"] = json!(why);
                }
                if let Some(q) = e.limit_quality {
                    entry["quality"] = json!(q);
                }
                if let Some(warning) = e.transparency_warning {
                    entry["transparencyWarning"] = json!(warning);
                }
                if let Some(warning) = e.exposure_warning {
                    entry["exposureWarning"] = json!(warning);
                }
                self.out.push(entry);
                self.published.push(position);
            }
            Err(err) if self.stop_on_error => return Err(err),
            Err(err) => self.out.push(json!({"photo": photo.0, "file": file, "error": err})),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_saved_by_another_program_as_it_is_replaced_stays() {
        let file = std::env::temp_dir().join(format!("lc-export-replace-{}", std::process::id()));
        let path = file.to_string_lossy().into_owned();
        std::fs::write(&file, b"ours").unwrap();
        let made_from = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
        let known = Written::new(PhotoId(1), made_from, &[(&path, b"ours")]).unwrap();
        let of = std::slice::from_ref(&path);
        assert_eq!(replace_untouched(&path, b"new", &known, of, 0, Disk::native()), Ok(true));
        assert_eq!(replace_untouched(&path, b"newer", &known, of, 0, Disk::native()), Ok(false));
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        let _ = std::fs::remove_file(&file);
    }

    /// Another program saves the sidecar while the new image is written beside the old one: both stay.
    #[test]
    fn a_sidecar_saved_as_its_image_is_replaced_keeps_both() {
        let dir = std::env::temp_dir().join(format!("lc-export-replace-pair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [image, sidecar] = ["shot.jpg", "shot.xmp"].map(|name| dir.join(name).to_string_lossy().into_owned());
        std::fs::write(&image, b"image").unwrap();
        std::fs::write(&sidecar, b"sidecar").unwrap();
        let made_from = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
        let known = Written::new(PhotoId(1), made_from, &[(&image, b"image"), (&sidecar, b"sidecar")]).unwrap();
        let put = |files: &[(&str, &[u8])]| {
            let outputs = files.iter().map(|(path, _)| (*path).to_owned()).collect::<Vec<_>>();
            let disk = Disk::native();
            put_group(&mut |_, _| Err("not over anything".into()), files, Some(&known), &known.protected_files(&outputs), disk)
        };

        std::fs::write(&sidecar, b"retouched elsewhere").unwrap();
        assert!(matches!(put(&[(&image, b"new"), (&sidecar, b"new sidecar")]), Put::Changed));
        assert_eq!(std::fs::read(&image).unwrap(), b"image");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"retouched elsewhere");
        assert!(matches!(put(&[(&image, b"new")]), Put::Changed));
        assert_eq!(std::fs::read(&image).unwrap(), b"image");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"retouched elsewhere");
        std::fs::write(&sidecar, b"sidecar").unwrap();
        assert!(matches!(put(&[(&image, b"new"), (&sidecar, b"new sidecar")]), Put::All));
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"new sidecar");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sidecar_alias_lost_during_staging_stops_image_creation() {
        use crate::export::record::inspection_fault::{self, Step};
        use std::path::Path;

        let dir = crate::tests::TestDir::new("export-staged-sidecar-alias");
        let [image, sidecar, alternate, alias] =
            ["shot.jpg", "shot.xmp", "SHOT.jpg", "SHOT.xmp"].map(|name| dir.join(name).to_string_lossy().into_owned());
        std::fs::write(&sidecar, b"before").unwrap();
        if !Path::new(&alias).exists() {
            std::fs::hard_link(&sidecar, &alias).unwrap();
        }
        let made_from = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
        let known = KnownExports::default();
        known.save(Written::new(PhotoId(1), made_from, &[(&image, b"image"), (&sidecar, b"before")]).unwrap());
        let outputs = [alternate.clone()];
        let disk = Disk::native();
        let before = known.target(&outputs, disk, PhotoId(1), false).unwrap().unwrap();
        let protected = before.protected_files(&outputs);
        assert_eq!(before.check(&protected, 1, disk), Some(false));

        let target = alternate.clone();
        let result = inspection_fault::with(
            Box::new(move |path, step| {
                if step == Step::Inspect && path == Path::new(&target) {
                    std::fs::remove_file(&alias)?;
                }
                Ok(())
            }),
            || put_group(&mut write_file, &[(&alternate, b"new image")], Some(&before), &protected, disk),
        );
        assert!(matches!(result, Put::Changed));
        assert!(!Path::new(&alternate).exists());
    }

    #[test]
    fn a_deleted_identical_image_stops_sidecar_publication() {
        use crate::export::record::inspection_fault::{self, Step};
        use std::path::Path;

        let dir = crate::tests::TestDir::new("export-staged-sidecar");
        let [image, sidecar] = ["shot.jpg", "shot.xmp"].map(|name| dir.join(name).to_string_lossy().into_owned());
        std::fs::write(&image, b"image").unwrap();
        std::fs::write(&sidecar, b"before").unwrap();
        let made_from = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
        let known = Written::new(PhotoId(1), made_from, &[(&image, b"image"), (&sidecar, b"before")]).unwrap();
        let protected = [image.clone(), sidecar.clone()];
        let target = image.clone();
        let mut inspected = false;
        let put = || put_group(&mut write_file, &[(&image, b"image"), (&sidecar, b"after")], Some(&known), &protected, Disk::native());
        let result = inspection_fault::with(
            Box::new(move |path, step| {
                if step == Step::Inspect && path == Path::new(&target) {
                    // First the image is skipped as identical, then the staged sidecar asks to publish.
                    if inspected {
                        std::fs::remove_file(path)?;
                    }
                    inspected = true;
                }
                Ok(())
            }),
            put,
        );
        assert!(matches!(result, Put::Stopped(0, err) if err.contains("went missing")));
        assert!(!Path::new(&image).exists());
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"before");
        assert!(matches!(put(), Put::All));
        assert_eq!(std::fs::read(&image).unwrap(), b"image");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"after");
    }

    #[test]
    fn a_replacement_during_the_final_content_hash_is_kept() {
        use crate::export::record::inspection_fault::{self, Step};
        use std::{cell::Cell, path::Path, rc::Rc};

        let dir = crate::tests::TestDir::new("export-final-hash");
        let disk = Disk::native();
        let made_from = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
        for change_while_hashing in ["shot.jpg", "shot.xmp"] {
            let [image, sidecar] = ["shot.jpg", "shot.xmp"].map(|name| dir.join(name).to_string_lossy().into_owned());
            let original = vec![b'a'; (1 << 20) + 1];
            std::fs::write(&image, &original).unwrap();
            std::fs::write(&sidecar, b"sidecar").unwrap();
            let known = Written::new(PhotoId(1), made_from, &[(&image, &original), (&sidecar, b"sidecar")]).unwrap();
            let replaced = Rc::new(Cell::new(false));
            let during_hash = replaced.clone();
            let target = image.clone();
            let result = inspection_fault::with(
                Box::new(move |path, step| {
                    // Replace the image during its hash, or after its hash while reading the XMP.
                    if step == Step::HashChunk && path.ends_with(change_while_hashing) && !during_hash.replace(true) {
                        lightcraft_catalog::safe_file::write_atomic_nosync(Path::new(&target), b"external save")?;
                    }
                    Ok(())
                }),
                || replace_untouched(&image, b"new image", &known, &[image.clone(), sidecar.clone()], 0, disk),
            );
            assert!(replaced.get());
            assert_eq!(result, Ok(false));
            assert_eq!(std::fs::read(&image).unwrap(), b"external save");
            assert_eq!(std::fs::read(&sidecar).unwrap(), b"sidecar");
        }
    }

    #[test]
    fn a_final_inspection_error_keeps_the_destination() {
        use crate::export::record::inspection_fault::{self, Step};

        let dir = crate::tests::TestDir::new("export-final-inspection");
        let path = dir.join("shot.jpg").to_string_lossy().into_owned();
        std::fs::write(&path, b"ours").unwrap();
        let made_from = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
        let known = Written::new(PhotoId(1), made_from, &[(&path, b"ours")]).unwrap();
        let group = std::slice::from_ref(&path);
        let disk = Disk::native();
        assert_eq!(known.check(group, 1, disk), Some(true));
        let result = inspection_fault::with(
            Box::new(|_, step| {
                if step == Step::Inspect {
                    return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected metadata failure"));
                }
                Ok(())
            }),
            || replace_untouched(&path, b"new", &known, group, 0, disk),
        );
        assert_eq!(result, Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), b"ours");
    }

    #[test]
    fn virtual_paths_keep_dotted_folders_and_hidden_names() {
        let separator = path_separator(Disk::with_exists(&|_| false));
        assert_eq!(sidecar_path(r"C:\album.v1\chosen-2", "xmp", separator), r"C:\album.v1\chosen-2.xmp");
        assert_eq!(sidecar_path("album.v1/chosen.name-3.jpg", "xmp", separator), "album.v1/chosen.name-3.xmp");
        assert_eq!(sidecar_path("/a/.hidden", "xmp", separator), "/a/.hidden.xmp");
        assert_eq!(split_file_name(r"C:\album.v1\chosen", separator), (r"C:\album.v1\", "chosen", None));
        assert_eq!(split_file_name("a/b.tar.gz", separator), ("a/", "b.tar", Some("gz")));
    }
}
