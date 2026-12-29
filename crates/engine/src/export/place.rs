use super::ExportOptions;
use super::options::{Conflict, DestinationMode};
use super::prepare::{Destination, Exported};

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

/// [`write_file`] (or [`write_file_durable`]) for a target that must pass `check` first, with the check and the write
/// resolving the target's folder once: the folder is created if needed and held open, `check` is asked about the
/// target inside that folder (`check(path to operate on, resolved path)`; the first for an in-process check, the
/// second for one asked of another process), and the file is written inside the same folder. A parent folder
/// replaced by a link after `check` can no longer redirect the write (Linux; elsewhere the window is the time between
/// resolving the folder and the write, not the time between an earlier check and the write).
pub fn write_file_guarded(
    path: &str,
    bytes: &[u8],
    durable: bool,
    check: &dyn Fn(&std::path::Path, &std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    use lightcraft_catalog::safe_file::{PinnedFolder, write_atomic, write_atomic_nosync};
    let p = std::path::Path::new(path);
    let Some(name) = p.file_name() else { return Err(format!("{path}: not a file path")) };
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let pin = PinnedFolder::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let target = pin.entry(name);
    check(&target, &pin.resolved(name)).map_err(|e| pin.explain(e))?;
    if durable { write_atomic(&target, bytes) } else { write_atomic_nosync(&target, bytes) }
        .map_err(|e| format!("{path}: {}", pin.explain(e.to_string())))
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

/// Serialize native Overwrite with group publication and rollback. A lock on the
/// sidecar itself would move with the old file when Overwrite replaces it. Only creating the
/// folder can fail: where the lock can't be taken the export goes on without it.
fn prepare_folder(path: &std::path::Path, exclusive: bool) -> std::io::Result<Option<std::fs::File>> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    if !exclusive {
        return Ok(None);
    }
    #[cfg(unix)]
    let lock = std::fs::File::open(dir);
    // Windows cannot lock a directory handle. Share a persistent lock across the
    // user's desktop and CLI processes without leaving artifacts in export folders.
    #[cfg(not(unix))]
    let lock = lightcraft_catalog::safe_file::open_or_create_regular(
        &std::env::temp_dir().join("lightcraft-export.lock"),
        std::fs::OpenOptions::new().read(true).write(true),
    )
    .map(|(file, _)| file);
    // Like the library lock, go on unlocked where locking is unsupported or not permitted.
    match lock.and_then(|l| l.lock().map(|()| l)) {
        Ok(l) => Ok(Some(l)),
        Err(e) => {
            log::warn!("export to {}: can't lock ({e}); writing without protection against a concurrent export", dir.display());
            Ok(None)
        }
    }
}

/// Publish the image last so it only appears once its sidecars are in place.
fn publish_group(publish: PublishNew, main: &str, sidecars: &[String], export: &Exported) -> std::io::Result<()> {
    use std::path::Path;
    let path = Path::new(main);
    let mut outputs: Vec<_> = sidecars.iter().zip(&export.sidecars).map(|(p, (_, bytes))| (Path::new(p), bytes.as_slice())).collect();
    outputs.push((path, &export.bytes));
    publish(&outputs)
}

/// Native writers use the host's separators. Virtual disks also accept Windows paths on Unix.
fn path_separator(disk: Disk<'_>) -> fn(char) -> bool {
    if disk.publish_new.is_some() { std::path::is_separator } else { |c| matches!(c, '/' | '\\') }
}

fn sidecar_path(main: &str, ext: &str, is_separator: fn(char) -> bool) -> String {
    let (folder, stem, _) = split_file_name(main, is_separator);
    format!("{folder}{stem}.{ext}")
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

/// Where a batch's files go: each photo's path (destination folder, subfolder, conflict policy,
/// sidecars, never an original) and its write, in batch order.
pub(super) struct Placer<'a> {
    o: &'a ExportOptions,
    pub(super) to: &'a Destination,
    taken: std::collections::HashSet<String>,
    /// [`Placer::taken`] by [`fold_key`]: the batch's files a name in another case or Unicode
    /// form may be.
    taken_folded: std::collections::HashMap<String, Vec<String>>,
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
        let (taken, taken_folded) = Default::default();
        Placer { o, to, taken, taken_folded, out: Vec::new(), placed: 0, published: Vec::new(), write, disk, stop_on_error }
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
        e: Result<Exported, String>,
    ) -> Result<(), String> {
        use serde_json::json;
        use std::path::Path;
        let position = self.placed;
        self.placed += 1;
        let exact = self.to.exact.as_deref();
        let dir = if exact.is_some() { Ok(String::new()) } else { self.folder_for(&name, source_dir, subfolder) };
        let conflict = self.o.conflict;
        let (dir, e) = match dir.and_then(|dir| e.map(|e| (dir, e))) {
            Ok(v) => v,
            Err(err) if self.stop_on_error => return Err(err),
            Err(err) => {
                self.out.push(json!({"photo": photo.0, "file": name, "error": err}));
                return Ok(());
            }
        };
        let dir = dir.as_str();
        let is_separator = path_separator(self.disk);
        let group = |main: &str| {
            std::iter::once(main.to_string()).chain(e.sidecars.iter().map(|(x, _)| sidecar_path(main, x, is_separator))).collect::<Vec<_>>()
        };
        let requested = exact.map_or_else(|| join_path(dir, &e.file_name), str::to_owned);
        let (folder, stem, ext) = split_file_name(&requested, is_separator);
        let mut file = requested.clone();
        let written = (|| {
            if exact.is_some() {
                exact_target_refusal(&requested, guard, is_separator)?;
            }
            for n in 1..1_000_000 {
                if n > 1 {
                    file = ext.map_or_else(|| format!("{folder}{stem}-{n}"), |x| format!("{folder}{stem}-{n}.{x}"));
                }
                let files = group(&file);
                if files[1..].iter().any(|p| p.eq_ignore_ascii_case(&file)) {
                    return Err(format!("{file}: the image and its sidecar need different file names"));
                }
                // A batch never overwrites or skips its own files, including aliases on disks
                // that don't distinguish case or Unicode forms.
                if files.iter().any(|p| {
                    self.taken.contains(p) || self.taken_folded.get(&fold_key(p)).is_some_and(|ours| ours.iter().any(|f| (self.disk.same_file)(f, p)))
                }) {
                    continue;
                }
                let busy =
                    files.iter().any(|p| (self.disk.exists)(p)) || (exact.is_some() && files.iter().any(|p| guard.check(Path::new(p)).is_err()));
                if !busy || conflict == Conflict::Overwrite {
                    let _lock = if self.disk.publish_new.is_some() {
                        let exclusive = conflict == Conflict::Overwrite || !e.sidecars.is_empty();
                        prepare_folder(Path::new(&file), exclusive).map_err(|err| format!("{file}: {err}"))?
                    } else {
                        None
                    };
                    // Recheck the whole group after probing and waiting for other writers.
                    for f in &files {
                        guard.check(Path::new(f))?;
                    }
                    if let Some(publish) = self.disk.publish_new.filter(|_| conflict != Conflict::Overwrite) {
                        match publish_group(publish, &file, &files[1..], &e) {
                            Ok(()) => return Ok(Some(files)),
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(err) => return Err(format!("{file}: {err}")),
                        }
                    } else {
                        (self.write)(&file, &e.bytes)?;
                        let sidecars = files[1..].iter().zip(&e.sidecars).try_for_each(|(p, (_, bytes))| (self.write)(p, bytes));
                        if let Err(err) = sidecars {
                            // The image is there: its names stay this photo's, so a later photo of the batch
                            // doesn't replace it. It is not published: sidecars come only with an original
                            // file, copied as it is, so the sidecar that failed held the look. No boundary.
                            for f in &files {
                                self.taken_folded.entry(fold_key(f)).or_default().push(f.clone());
                            }
                            self.taken.extend(files);
                            return Err(err);
                        }
                        return Ok(Some(files));
                    }
                }
                // A competing writer can take the name between the probe and publication.
                if conflict == Conflict::Skip {
                    return Ok(None);
                }
            }
            Err(format!("{requested}: no free file name"))
        })();
        match written {
            Ok(None) => self.out.push(json!({"skipped": file})),
            Ok(Some(files)) => {
                let path = &file;
                let sidecars = files[1..].to_vec();
                for f in &files {
                    self.taken_folded.entry(fold_key(f)).or_default().push(f.clone());
                }
                self.taken.extend(files);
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
    fn virtual_paths_keep_dotted_folders_and_hidden_names() {
        let separator = path_separator(Disk::with_exists(&|_| false));
        assert_eq!(sidecar_path(r"C:\album.v1\chosen-2", "xmp", separator), r"C:\album.v1\chosen-2.xmp");
        assert_eq!(sidecar_path("album.v1/chosen.name-3.jpg", "xmp", separator), "album.v1/chosen.name-3.xmp");
        assert_eq!(sidecar_path("/a/.hidden", "xmp", separator), "/a/.hidden.xmp");
        assert_eq!(split_file_name(r"C:\album.v1\chosen", separator), (r"C:\album.v1\", "chosen", None));
        assert_eq!(split_file_name("a/b.tar.gz", separator), ("a/", "b.tar", Some("gz")));
    }
}
