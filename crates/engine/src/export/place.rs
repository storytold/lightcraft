use super::ExportOptions;
use super::options::{Conflict, DestinationMode};
use super::prepare::{Destination, Exported, PreparedExport};
use super::record::{KnownExports, MadeFrom, Written};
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
    /// Where that can't be read (a volume without file indexes), resolved paths are compared
    /// ([`lightcraft_catalog::safe_file::same_file`]).
    pub fn native() -> Disk<'static> {
        fn exists(path: &str) -> bool {
            std::fs::symlink_metadata(path).is_ok()
        }
        fn same_file(a: &str, b: &str) -> bool {
            use lightcraft_catalog::safe_file::{same_file, same_file_identity};
            let (a, b) = (std::path::Path::new(a), std::path::Path::new(b));
            same_file_identity(a, b).unwrap_or_else(|| same_file(a, b))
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
fn group<'e>(main: &str, sidecars: impl IntoIterator<Item = &'e str>, is_separator: fn(char) -> bool) -> Vec<String> {
    std::iter::once(main.to_owned()).chain(sidecars.into_iter().map(|ext| sidecar_path(main, ext, is_separator))).collect()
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

/// Why [`Conflict::Update`] leaves a file as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Left {
    /// The photo would come out the same.
    UpToDate,
    /// It isn't as an export wrote it.
    Changed,
    /// No export of this library is known to have written it.
    Unknown,
}

impl Left {
    fn reason(self) -> &'static str {
        match self {
            Self::UpToDate => "upToDate",
            Self::Changed => "changed",
            Self::Unknown => "unknown",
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
    /// What they were like when they were looked at.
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
        let known = &self.item.known;
        let _folder = self.files.first().and_then(|image| hold_folder(image));
        known.refresh();
        if known.of_another(&self.files, disk, self.item.photo) {
            return false;
        }
        if self.why == Left::UpToDate {
            self.stamps.iter().all(Option::is_some) && stamps(&self.files) == self.stamps
        } else if self.why == Left::Changed {
            // (a file of the group that was missing then is missing still)
            stamps(&self.files) == self.stamps
        } else {
            self.files.iter().any(|f| (disk.exists)(f)) && self.files.first().is_none_or(|image| known.get(image).is_none())
        }
    }
}

fn stamps(files: &[String]) -> Vec<Option<FileStamp>> {
    files.iter().map(|f| FileStamp::read(f)).collect()
}

/// What [`Conflict::Update`] finds in a photo's place before the photo is made.
pub(super) struct Found {
    /// The names of the image and its sidecars.
    files: Vec<String>,
    /// The export of this photo that is there; `None` for files no export is known to have written.
    written: Option<Written>,
}

impl Found {
    /// Why the files are left alone without making the photo, from `made_from`.
    fn verdict(&self, made_from: MadeFrom) -> Option<Left> {
        match &self.written {
            None => Some(Left::Unknown),
            // (another program's change stays whatever the photo is now: not worth making it to find that out, each time)
            Some(written) if !written.untouched(&self.files) => Some(Left::Changed),
            Some(written) => {
                (written.made_from(made_from) && self.files.first().is_some_and(|main| written.complete(main))).then_some(Left::UpToDate)
            }
        }
    }
}

impl PreparedExport {
    /// What Update found in the photo's place, when that is left alone without making the photo from `made_from`.
    pub(super) fn left_alone(mut self, made_from: MadeFrom) -> Result<Made, Box<Self>> {
        let Some(mut found) = self.found.take() else { return Err(Box::new(self)) };
        let folder = found.files.first().and_then(|image| hold_folder(image));
        // (before their content is read: a change after that shows)
        let stamps = stamps(&found.files);
        // Another export of the library may have written the files since the look, so the record is read again. When
        // it no longer has them as this photo's, `Placer::place` decides.
        if found.written.is_some() {
            self.known.refresh();
            found.written = found.files.first().and_then(|image| self.known.get(image));
            if !found.written.as_ref().is_some_and(|written| written.is_of(self.photo)) {
                return Err(Box::new(self));
            }
        }
        drop(folder);
        match found.verdict(made_from) {
            Some(why) => Ok(Made::Left(Box::new(LeftAlone { files: found.files, stamps, why, item: self }))),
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
/// date.
fn put_group(write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>, files: &[(&str, &[u8])], known: Option<&Written>) -> Put {
    let mut wrote = false;
    for (done, (path, bytes)) in files.iter().enumerate() {
        let put = match known {
            None => write(path, bytes).map(|()| true),
            Some(known) if known.has(path, bytes) => continue,
            Some(known) => {
                let of: Vec<_> = if wrote { &files[done..=done] } else { files }.iter().map(|(path, _)| (*path).to_owned()).collect();
                replace_untouched(path, bytes, known, &of)
            }
        };
        match put {
            Ok(true) => wrote = true,
            Ok(false) if !wrote => return Put::Changed,
            Ok(false) => return Put::Stopped(done, format!("{path}: changed by another program during the export")),
            Err(err) => return Put::Stopped(done, err),
        }
    }
    Put::All
}

/// Put `bytes` at `path`, unless one of the files `of` the export isn't as `known` says any more (`false`). They are looked
/// at when the new file is ready to take its place, before each try of the rename. Only what another program saves between
/// that and the rename, an instant later, isn't seen: file systems have no way to rename over a file only while it has a
/// certain content.
fn replace_untouched(path: &str, bytes: &[u8], known: &Written, of: &[String]) -> Result<bool, String> {
    let mut untouched = true;
    let put = lightcraft_catalog::safe_file::write_atomic_nosync_if_unchanged(std::path::Path::new(path), bytes, &mut || {
        untouched = known.untouched(of);
        untouched
    });
    match put {
        Ok(()) => Ok(true),
        Err(_) if !untouched => Ok(false),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// The names a batch has written to.
#[derive(Default)]
struct Names {
    exact: std::collections::HashSet<String>,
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

    /// Whether `path` is one of them, including aliases on disks that don't distinguish case or Unicode forms.
    fn has(&self, disk: Disk<'_>, path: &str) -> bool {
        self.exact.contains(path) || self.folded.get(&fold_key(path)).is_some_and(|ours| ours.iter().any(|f| (disk.same_file)(f, path)))
    }
}

/// `requested`, then the same name with `-2`, `-3`, ….
fn numbered(requested: &str, is_separator: fn(char) -> bool) -> impl Iterator<Item = String> + '_ {
    let (folder, stem, ext) = split_file_name(requested, is_separator);
    (1..1_000_000).map(move |n| match (n, ext) {
        (1, _) => requested.to_owned(),
        (n, None) => format!("{folder}{stem}-{n}"),
        (n, Some(ext)) => format!("{folder}{stem}-{n}.{ext}"),
    })
}

/// Where a batch's files go: each photo's path (destination folder, subfolder, conflict policy,
/// sidecars, never an original) and its write, in batch order.
pub(super) struct Placer<'a> {
    o: &'a ExportOptions,
    pub(super) to: &'a Destination,
    taken: Names,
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
        let (taken, known) = Default::default();
        Placer { o, to, taken, known, recorded: 0, out: Vec::new(), placed: 0, published: Vec::new(), write, disk, stop_on_error }
    }

    pub(super) fn disk(&self) -> Disk<'a> {
        self.disk
    }

    /// Under [`Conflict::Update`], look what is in each photo's place before any is made: one whose file is up to date
    /// needn't be, nor one whose file stays anyway. [`Placer::place`] decides again on what it finds then.
    pub(super) fn look(&mut self, items: &mut [PreparedExport]) {
        self.known = items.first().map(|item| item.known.clone()).unwrap_or_default();
        if self.o.conflict != Conflict::Update {
            return;
        }
        self.known.refresh();
        let is_separator = path_separator(self.disk);
        let mut taken = Names::default();
        for item in items {
            let requested = match &self.to.exact {
                Some(path) => path.clone(),
                None => match self.folder_for(&item.file_name, item.source_dir.as_deref(), Some(&item.subfolder)) {
                    Ok(dir) => join_path(&dir, &item.file_name),
                    Err(_) => continue,
                },
            };
            for file in numbered(&requested, is_separator) {
                let files = group(&file, item.sidecars().iter().copied(), is_separator);
                if files.iter().any(|f| taken.has(self.disk, f)) {
                    continue;
                }
                if !files.iter().any(|f| (self.disk.exists)(f)) {
                    files.iter().for_each(|f| taken.add(f));
                    break;
                }
                if self.known.of_another(&files, self.disk, item.photo) {
                    continue;
                }
                let written = self.known.get(&file);
                taken.add_left(&files, if written.is_some() { Left::UpToDate } else { Left::Unknown });
                item.found = Some(Found { files, written });
                break;
            }
        }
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
        let dir = if exact.is_some() { Ok(String::new()) } else { self.folder_for(&name, source_dir, subfolder) };
        let conflict = self.o.conflict;
        let is_separator = path_separator(self.disk);
        let (dir, e, made_from) = match dir.and_then(|dir| made.map(|made| (dir, made))) {
            Ok((dir, Made::Files(e, made_from))) => (dir, e, made_from),
            Ok((_, Made::Left(left))) => {
                // (a photo that wasn't made never gets to the check before writing)
                match exact.map_or(Ok(()), |path| exact_target_refusal(path, guard, is_separator)) {
                    Ok(()) => {
                        self.taken.add_left(&left.files, left.why);
                        self.out.push(json!({"skipped": left.files.first(), "reason": left.why.reason()}));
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
        let group = |main: &str| group(main, e.sidecars.iter().map(|(ext, _)| *ext), is_separator);
        let requested = exact.map_or_else(|| join_path(dir, &e.file_name), str::to_owned);
        let mut file = requested.clone();
        // (while the folder is locked, so that the record has two exports of a file in the order they wrote it)
        let mut record = |files: &[String], over: bool| {
            if let Some(written) = Written::new(photo, made_from, &contents(files, &e)) {
                self.known.save(if over { self.known.with_beside(written, self.disk) } else { written });
                self.recorded += 1;
            }
        };
        let written = (|| {
            if exact.is_some() {
                exact_target_refusal(&requested, guard, is_separator)?;
            }
            for name in numbered(&requested, is_separator) {
                file = name;
                let files = group(&file);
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
                if update && busy {
                    self.known.refresh();
                    if self.known.of_another(&files, self.disk, photo) {
                        continue;
                    }
                    known = self.known.get(&file);
                    if known.is_none() {
                        return Ok(Err(Left::Unknown));
                    }
                }
                let known = known.as_ref();
                let replace = conflict == Conflict::Overwrite || known.is_some();
                if !busy || replace {
                    let _lock = if update { None } else { locked()? };
                    // Recheck the whole group after probing and waiting for other writers.
                    for f in &files {
                        guard.check(Path::new(f))?;
                    }
                    if let Some(written) = known {
                        if !written.untouched(&files) {
                            return Ok(Err(Left::Changed));
                        }
                        // the same after all: the file keeps its date, and the record says what it is up to date with
                        if written.complete(&file) && written.same_content(&contents(&files, &e)) {
                            record(&files, true);
                            return Ok(Err(Left::UpToDate));
                        }
                    }
                    if let Some(publish) = self.disk.publish_new.filter(|_| !replace) {
                        match publish_group(publish, &file, &files[1..], &e) {
                            Ok(()) => {
                                record(&files, false);
                                return Ok(Ok(files));
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(err) => return Err(format!("{file}: {err}")),
                        }
                    } else {
                        let new = contents(&files, &e);
                        match put_group(self.write, &new, known.filter(|_| self.disk.publish_new.is_some())) {
                            Put::All => {
                                record(&files, busy);
                                return Ok(Ok(files));
                            }
                            Put::Changed => return Ok(Err(Left::Changed)),
                            Put::Stopped(0, err) => return Err(err),
                            // The image is there: its names stay this photo's, so a later photo of the batch
                            // doesn't replace it. It is not published: sidecars come only with an original
                            // file, copied as it is, so the sidecar that failed held the look. No boundary.
                            // What was written is recorded, so that a later Update can finish it.
                            Put::Stopped(done, err) => {
                                files.iter().for_each(|f| self.taken.add(f));
                                self.known.refresh();
                                let before = self.known.get(&file).filter(|before| before.is_of(photo));
                                if let Some(written) = Written::unfinished(photo, &new[..done], before.as_ref()) {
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
                    self.taken.add_left(&group(&file), why);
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
        assert_eq!(replace_untouched(&path, b"new", &known, of), Ok(true));
        assert_eq!(replace_untouched(&path, b"newer", &known, of), Ok(false));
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
        let put = |files: &[(&str, &[u8])]| put_group(&mut |_, _| Err("not over anything".into()), files, Some(&known));

        std::fs::write(&sidecar, b"retouched elsewhere").unwrap();
        assert!(matches!(put(&[(&image, b"new"), (&sidecar, b"new sidecar")]), Put::Changed));
        assert_eq!(std::fs::read(&image).unwrap(), b"image");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"retouched elsewhere");
        std::fs::write(&sidecar, b"sidecar").unwrap();
        assert!(matches!(put(&[(&image, b"new"), (&sidecar, b"new sidecar")]), Put::All));
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"new sidecar");
        let _ = std::fs::remove_dir_all(&dir);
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
