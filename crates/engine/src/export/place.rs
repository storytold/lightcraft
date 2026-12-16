use super::ExportOptions;
use super::Ran;
use super::options::{Conflict, DestinationMode};
use super::prepare::Destination;

/// Write an exported or rendered file on disk: its folder is created if needed, and the file is
/// replaced atomically ([`lightcraft_catalog::safe_file::write_atomic_nosync`]: a temp file
/// renamed into place), so a failure part-way leaves any previous file intact and no truncated
/// one. Not synced to disk (issue #134): an export can always be made again from the original.
/// The native writer behind exports, renders and screenshots (app, CLI, MCP).
pub fn write_file(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, false)
}

/// Copy an Original video atomically with bounded memory, checking location on the same open
/// file when requested. There is no clip-size limit on this destination-backed path.
pub fn copy_original(source: &str, destination: &str, remove_location: bool) -> Result<u64, String> {
    use std::io::{Read, Seek, SeekFrom};
    use std::path::Path;
    if lightcraft_catalog::safe_file::same_file(Path::new(source), Path::new(destination)) {
        return Err(format!("{destination}: won't overwrite the original"));
    }
    let mut file = std::fs::File::open(source).map_err(|e| format!("{source}: {e}"))?;
    let before = file.metadata().map_err(|e| format!("{source}: {e}"))?;
    if remove_location {
        let metadata = crate::files::read_video_metadata_from_with_fragments(&mut file, before.len(), source, true)?;
        lightcraft_meta::verify_video_location_absent(&metadata).map_err(|e| format!("{source}: {e}"))?;
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{source}: {e}"))?;
    let target = Path::new(destination);
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    lightcraft_catalog::safe_file::write_atomic_nosync_with_check(
        target,
        &mut |out| {
            let n = std::io::copy(&mut (&mut file).take(before.len()), out)?;
            let after = file.metadata()?;
            if n != before.len() || after.len() != before.len() || after.modified()? != before.modified()? {
                return Err(std::io::Error::other("original changed during export; retry when the file is no longer being written"));
            }
            Ok(())
        },
        // The check sees the bytes that would be published, not just the source: a file that
        // gained a location between the first check and the copy never reaches its destination.
        &mut |tmp| {
            if remove_location {
                let mut copied = std::fs::File::open(tmp)?;
                let len = copied.metadata()?.len();
                let metadata =
                    crate::files::read_video_metadata_from_with_fragments(&mut copied, len, source, true).map_err(std::io::Error::other)?;
                lightcraft_meta::verify_video_location_absent(&metadata).map_err(|e| std::io::Error::other(format!("{destination}: {e}")))?;
            }
            Ok(())
        },
    )
    .map_err(|e| format!("{destination}: {e}"))
}

/// Host copier for an unchanged Original: source path, destination path, location-removal policy.
pub type OriginalCopier<'a> = dyn FnMut(&str, &str, bool) -> Result<u64, String> + 'a;

/// Thread-safe host copier for background Original exports.
pub type SharedOriginalCopier = std::sync::Arc<dyn Fn(&str, &str, bool) -> Result<u64, String> + Send + Sync>;

/// Host preflight for an unchanged Original the copier will stream: source path and the
/// location-removal policy. It only checks (the bytes stay unread), so a host whose download starts
/// before the copy can refuse before writing anything.
pub type OriginalCheck<'a> = dyn Fn(&str, bool) -> Result<(), String> + 'a;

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

/// What an export asks of the disk it writes to ([`run_batch`](super::run_batch)).
#[derive(Clone, Copy)]
pub struct Disk<'a> {
    /// Whether a path is taken.
    pub exists: &'a dyn Fn(&str) -> bool,
    /// Whether two existing paths are one file: on a disk that doesn't tell letter case apart,
    /// `sunset.jpg` is the `Sunset.jpg` written before; on one that doesn't tell Unicode forms
    /// apart (APFS, HFS+), a decomposed `Café.jpg` is the composed one.
    pub same_file: &'a dyn Fn(&str, &str) -> bool,
}

impl Disk<'static> {
    /// The file system the native writers write to (app, CLI, MCP): [`std::path::Path::exists`],
    /// and the files' identity on disk ([`lightcraft_catalog::safe_file::same_file_identity`]).
    /// Where that can't be read (a volume without file indexes), resolved paths are compared
    /// ([`lightcraft_catalog::safe_file::same_file`]).
    pub fn native() -> Disk<'static> {
        fn exists(path: &str) -> bool {
            std::path::Path::new(path).exists()
        }
        fn same_file(a: &str, b: &str) -> bool {
            use lightcraft_catalog::safe_file::{same_file, same_file_identity};
            let (a, b) = (std::path::Path::new(a), std::path::Path::new(b));
            same_file_identity(a, b).unwrap_or_else(|| same_file(a, b))
        }
        Disk { exists: &exists, same_file: &same_file }
    }
}

impl<'a> Disk<'a> {
    /// A disk that answers `exists` and on which no two paths are one file.
    pub fn with_exists(exists: &'a dyn Fn(&str) -> bool) -> Disk<'a> {
        fn never(_: &str, _: &str) -> bool {
            false
        }
        Disk { exists, same_file: &never }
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

/// The path of the sidecar with extension `ext` of the exported file `main`.
fn sidecar_path(main: &str, ext: &str) -> String {
    std::path::Path::new(main).with_extension(ext).to_string_lossy().to_string()
}

/// How large a previous sidecar may be to keep a copy for restoring after a failed export.
const MAX_SIDECAR_BACKUP: u64 = 16 * 1024 * 1024;

/// Put the sidecars a failed export replaced back, or remove the ones it created. Returns the
/// paths that could not be restored so the export's own error can name them.
fn restore_sidecars(write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>, previous: &[(String, Option<Vec<u8>>)]) -> Vec<String> {
    let mut unrestored = Vec::new();
    for (path, bytes) in previous {
        let restored = match bytes {
            Some(bytes) => write(path, bytes).is_ok(),
            // The sidecar did not exist before this export; remove what it created. A file that
            // was never created is already in the desired state.
            None => match std::fs::remove_file(path) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            },
        };
        if !restored {
            unrestored.push(path.clone());
        }
    }
    unrestored
}

/// A failed export's error, keeping its cause first and naming the sidecars it could not put back.
fn restore_error(error: String, unrestored: Vec<String>) -> String {
    if unrestored.is_empty() { error } else { format!("{error}; could not restore sidecar(s): {}", unrestored.join(", ")) }
}

/// Where a batch's files go: each photo's path (destination folder, subfolder, conflict policy,
/// sidecars, never an original) and its write, in batch order.
pub(super) struct Placer<'a> {
    o: &'a ExportOptions,
    to: &'a Destination,
    pub(super) single: bool,
    taken: std::collections::HashSet<String>,
    /// [`Placer::taken`] by [`fold_key`]: the batch's files a name in another case or Unicode
    /// form may be.
    taken_folded: std::collections::HashMap<String, Vec<String>>,
    pub(super) out: Vec<serde_json::Value>,
    write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'a>,
    stop_on_error: bool,
    pub(super) copy: Option<&'a mut OriginalCopier<'a>>,
    pub(super) check: Option<&'a OriginalCheck<'a>>,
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
        let (taken, taken_folded) = Default::default();
        Placer { o, to, single: false, taken, taken_folded, out: Vec::new(), write, disk, stop_on_error, copy: None, check: None }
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
        photo: lightcraft_catalog::PhotoId,
        name: String,
        source_dir: Option<&str>,
        subfolder: Option<&str>,
        guard: &crate::originals::OriginalGuard,
        e: Result<Ran, String>,
    ) -> Result<(), String> {
        use serde_json::json;
        // a photo the batch leaves out (a video in a rendered format) still reports on its entry
        let mut original = None;
        let e = match e {
            Ok(Ran::Exported(e)) => Ok(e),
            Ok(Ran::Original { exported, source, remove_location }) => {
                original = Some((source, remove_location));
                Ok(exported)
            }
            Ok(Ran::Skipped(why)) => {
                self.out.push(json!({"photo": photo.0, "file": name, "warning": why}));
                return Ok(());
            }
            Err(err) => Err(err),
        };
        // an exact file path needs no folder
        let dir = if self.to.exact.is_some() && self.single { Ok(String::new()) } else { self.folder_for(&name, source_dir, subfolder) };
        let (o, exists) = (self.o, self.disk.exists);
        let (dir, e) = match dir.and_then(|dir| e.map(|e| (dir, e))) {
            Ok(v) => v,
            Err(err) if self.stop_on_error => return Err(err),
            Err(err) => {
                self.out.push(json!({"photo": photo.0, "file": name, "error": err}));
                return Ok(());
            }
        };
        let dir = dir.as_str();
        // the exported file and its sidecars
        let group = |main: &str| std::iter::once(main.to_string()).chain(e.sidecars.iter().map(|(x, _)| sidecar_path(main, x))).collect::<Vec<_>>();
        let path = match self.to.exact.as_deref().filter(|_| self.single) {
            Some(p) => Ok(p.to_string()),
            None => {
                let path = join_path(dir, &e.file_name);
                let (taken, folded, same_file) = (&self.taken, &self.taken_folded, self.disk.same_file);
                // a name in another case or Unicode form is the batch's own file where the disk says
                // it is that file (a disk that doesn't tell them apart); elsewhere it is another file
                let in_batch = |main: &str| {
                    group(main).iter().any(|p| taken.contains(p) || folded.get(&fold_key(p)).is_some_and(|ours| ours.iter().any(|f| same_file(f, p))))
                };
                let on_disk = |main: &str| group(main).iter().any(|p| exists(p));
                // a name an earlier photo of this batch took gets a number whatever the policy
                // (a raw and the JPEG beside it, both named `{name}`): Overwrite and Skip are
                // about files that were on disk before, never about the batch's own files
                let clash = |main: &str| in_batch(main) || (o.conflict == Conflict::Unique && on_disk(main));
                let free = if !clash(&path) {
                    Ok(path.clone())
                } else {
                    let (stem, ext) = e.file_name.rsplit_once('.').map_or((e.file_name.as_str(), None), |(a, b)| (a, Some(b)));
                    let name = |n: usize| join_path(dir, &ext.map_or(format!("{stem}-{n}"), |x| format!("{stem}-{n}.{x}")));
                    (2..1_000_000).map(name).find(|p| !clash(p)).ok_or_else(|| format!("{path}: no free file name"))
                };
                match free {
                    Ok(p) if o.conflict == Conflict::Skip && on_disk(&p) => {
                        self.out.push(json!({"skipped": p}));
                        return Ok(());
                    }
                    free => free,
                }
            }
        };
        let file = path.clone().unwrap_or_else(|_| name.clone());
        let check = self.check;
        let write = &mut *self.write;
        let copy = &mut self.copy;
        let mut byte_count = e.bytes.len() as u64;
        let written = path.and_then(|path| {
            let files = group(&path);
            // never over an original, whatever the conflict policy or the exact path said
            for f in &files {
                guard.check(std::path::Path::new(f))?;
            }
            // A streaming host (the browser) starts a download as soon as it is asked to copy:
            // check that the original is loaded and may be published before writing any sidecar.
            if let (Some((source, remove_location)), Some(check)) = (&original, check) {
                check(source, *remove_location)?;
            }
            // Keep the previous sidecars in memory so a failure after replacing some (or after
            // replacing the clip) can put the group back together instead of pairing a new clip
            // with old metadata, or the reverse.
            // Every existing sidecar is backed up before any is replaced (or the export stops here, with
            // nothing touched), so a failed clip copy can always put the metadata back.
            let mut previous: Vec<(String, Option<Vec<u8>>)> = Vec::new();
            for sc in files.iter().skip(1) {
                match std::fs::metadata(sc) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => previous.push((sc.clone(), None)),
                    // The browser has no filesystem to back up from (its writes are downloads): a
                    // failed export then names the sidecar as not restored instead of refusing.
                    Err(e) if e.kind() == std::io::ErrorKind::Unsupported => previous.push((sc.clone(), None)),
                    Err(e) => return Err(format!("{sc}: can't inspect the existing sidecar before export: {e}")),
                    Ok(m) if m.is_file() => {
                        if m.len() > MAX_SIDECAR_BACKUP {
                            return Err(format!("{sc}: the existing sidecar is too large to back up before export"));
                        }
                        let bytes = std::fs::read(sc).map_err(|e| format!("{sc}: can't back up the existing sidecar: {e}"))?;
                        previous.push((sc.clone(), Some(bytes)));
                    }
                    Ok(_) => {}
                }
            }
            // Sidecars first: a metadata write failure leaves the previous clip untouched.
            let mut sidecars = Vec::new();
            for ((_, bytes), sc) in e.sidecars.iter().zip(files.iter().skip(1)) {
                if let Err(e) = write(sc, bytes) {
                    let unrestored = restore_sidecars(&mut *write, &previous);
                    return Err(restore_error(e, unrestored));
                }
                sidecars.push(sc.clone());
            }
            let main: Result<(), String> = if let Some((source, remove_location)) = &original {
                let copier = copy.as_mut().ok_or("this destination cannot stream an Original video")?;
                copier(source, &path, *remove_location).map(|n| byte_count = n)
            } else {
                write(&path, &e.bytes)
            };
            if let Err(e) = main {
                let unrestored = restore_sidecars(&mut *write, &previous);
                return Err(restore_error(e, unrestored));
            }
            Ok((path, files, sidecars))
        });
        match written {
            Ok((path, files, sidecars)) => {
                for f in &files {
                    self.taken_folded.entry(fold_key(f)).or_default().push(f.clone());
                }
                self.taken.extend(files);
                let mut entry = json!({"path": path, "width": e.width, "height": e.height, "bytes": byte_count, "sidecars": sidecars});
                if let Some(why) = &e.gpu_fallback {
                    entry["gpuFallback"] = json!(why);
                }
                if let Some(why) = &e.location_removed {
                    entry["locationRemoved"] = json!(why);
                }
                self.out.push(entry);
            }
            Err(err) if self.stop_on_error => return Err(err),
            Err(err) => self.out.push(json!({"photo": photo.0, "file": file, "error": err})),
        }
        Ok(())
    }
}
