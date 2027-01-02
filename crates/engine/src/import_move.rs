//! Import → **Move**: the file transfer behind [`crate::import::ImportMode::Move`].
//!
//! Moving deletes the user's originals, so it is done in two phases and every step that could
//! lose data comes last:
//!
//! 1. [`place`] puts the photo (and its XMP sidecars) at the destination **without touching the
//!    source**: a hard link when source and destination share a volume (instant, no extra space,
//!    never overwrites), else a copy that is written to a new file (never overwriting), synced to
//!    disk and compared byte for byte with the original. A name that is taken gets -1, -2…
//!    Anything that fails is undone ([`rollback`]): the partial destination is removed and the
//!    source stays as it was.
//! 2. Only after the catalog records pointing at the destinations were committed and saved
//!    does [`finish`] remove each source — after checking once more that its destination is
//!    still there with the same size. A source that can't be removed (a read-only card, a
//!    locked file) stays and is reported; the photo is then imported from the copy.
//!
//! A `IMG_1.xmp` sidecar is shared by `IMG_1.CR3` and `IMG_1.JPG`: it goes along with the one
//! that owns it (the raw, [`crate::sidecar::ImportStems`]), never under the JPEG's new name, and is
//! removed from the source only once no photo with that name is left beside it.
//!
//! (Not `std::fs::rename`: it would remove the source before the catalog knows the new place,
//! and on Unix it silently replaces an existing destination.)

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

/// A photo put in place by [`place`]; its source is untouched.
#[derive(Clone, Debug)]
pub(crate) struct Placed {
    pub src: PathBuf,
    pub dst: PathBuf,
    /// The file [`place`] made at `dst`, to tell it from one that replaced it since ([`rollback`]).
    pub made: Option<FileId>,
    pub sidecars: Vec<PlacedSidecar>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlacedSidecar {
    pub src: PathBuf,
    pub dst: PathBuf,
    /// `false`: an identical sidecar was already there (the other half of a raw + JPEG pair).
    pub created: bool,
    /// The file [`place`] made at `dst` (when `created`).
    pub made: Option<FileId>,
    /// Named after the photo's stem (`IMG_1.xmp`), so possibly shared with a sibling photo.
    pub stem: bool,
}

/// Which file a path held when an import made it: its size and modification time, and on Unix its inode too. It tells most
/// other files apart without a read, not all: a program can write as many bytes into the same file and set the time back.
/// So nothing is removed on it alone: the content is compared too ([`rollback`], [`remove_written`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileId {
    #[cfg(unix)]
    inode: (u64, u64),
    size: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileId {
    /// The identity of the file at `path`, as it is now (`None`: it can't be read).
    pub(crate) fn of(path: &Path) -> Option<FileId> {
        let m = fs::symlink_metadata(path).ok()?;
        Some(FileId {
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                (m.dev(), m.ino())
            },
            size: m.len(),
            modified: m.modified().ok(),
        })
    }
}

/// Test-only fault injection (per thread), to exercise the failure paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Fault {
    #[default]
    None,
    /// Hard links fail, as across volumes: the copy path runs.
    NoLink,
    /// Writing the copy fails half-way (implies `NoLink`).
    FailWrite,
    /// The copy comes out different from the original, caught by the verification (implies `NoLink`).
    Corrupt,
    /// Removing the source fails (as on a read-only card).
    FailRemove,
    /// A backup copy ([`backup_copy`]) comes out different from the file it copies; the main copy
    /// is unaffected.
    CorruptBackup,
    /// Each copy takes a little longer and notes the thread it ran on ([`copy_threads`]), to see
    /// an import's copies run side by side.
    Slow,
}

#[cfg(test)]
thread_local! {
    static FAULT: std::cell::Cell<Fault> = const { std::cell::Cell::new(Fault::None) };
}

/// Inject a fault for the calling thread's next moves (tests only).
#[cfg(test)]
pub(crate) fn inject(f: Fault) {
    FAULT.with(|c| c.set(f));
}

/// The calling thread's injected fault (tests only), for the workers it starts to inherit.
#[cfg(test)]
pub(crate) fn injected_fault() -> Fault {
    FAULT.with(|c| c.get())
}

/// The threads copies made under [`Fault::Slow`] ran on (tests only).
#[cfg(test)]
static COPY_THREADS: std::sync::Mutex<Vec<std::thread::ThreadId>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
thread_local! {
    /// How many copies the calling thread made through [`copy_in_chunks`] (tests only), to see
    /// that a caller copies with it, not with `io::copy`'s 8 KiB writes.
    pub(crate) static CHUNKED_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn copy_threads() -> Vec<std::thread::ThreadId> {
    COPY_THREADS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn injected(f: Fault) -> bool {
    #[cfg(test)]
    {
        FAULT.with(|c| c.get()) == f
    }
    #[cfg(not(test))]
    {
        let _ = f;
        false
    }
}

/// Create each level of a watched layout only after checking its parent.
/// The chosen root can itself be a link. A layout must stay below its target.
pub(crate) fn prepare_directory(root: &Path, dir: &Path) -> io::Result<()> {
    crate::file_access::check_write_container(root).map_err(io::Error::other)?;
    let outside = || io::Error::other(format!("{} is outside the chosen import folder {}", dir.display(), root.display()));
    let relative = dir.strip_prefix(root).map_err(|_| outside())?;
    fs::create_dir_all(root)?;
    if relative.as_os_str().is_empty() {
        return Ok(());
    }
    let base = fs::canonicalize(root)?;
    let mut parent = base.clone();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else { return Err(outside()) };
        let child = parent.join(name);
        if let Err(e) = fs::create_dir(&child)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        parent = fs::canonicalize(child)?;
        if !parent.starts_with(&base) {
            return Err(outside());
        }
    }
    Ok(())
}

/// Is `path` inside `dir` (as written, or once symlinks and `..` are resolved)?
pub(crate) fn inside(path: &Path, dir: &Path) -> bool {
    if path.starts_with(dir) {
        return true;
    }
    match (fs::canonicalize(path), fs::canonicalize(dir)) {
        (Ok(p), Ok(d)) => p.starts_with(d),
        _ => false,
    }
}

/// `path` made absolute, with symbolic links and `..` resolved, also when it doesn't exist yet:
/// each part is followed in turn, through the links of the parts that exist, so a folder an import
/// is about to create still lands where its existing parents' links point, and a `..` after a part
/// that doesn't exist yet steps back from it. A Windows path always comes back in its plain form
/// (`C:\…`, `\\server\share\…`), never the `\\?\` form canonicalizing gives, so a path whose first
/// folder exists and one whose first folder doesn't compare alike.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    #[cfg(test)]
    RESOLVED.with(|n| n.set(n.get() + 1));
    let abs =
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf()) };
    let abs = plain_prefix(abs);
    let mut out = PathBuf::new();
    for part in abs.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(name) => {
                out.push(name);
                // (only after a name: a bare drive canonicalizes to that drive's current folder)
                if let Ok(real) = fs::canonicalize(&out) {
                    out = plain_prefix(real);
                }
            }
            root => out.push(root),
        }
    }
    out
}

/// `path` as [`resolved`] gives it, in a form to compare by: letter case doesn't tell Windows paths
/// apart, so there it is lower-cased.
pub(crate) fn compare_key(path: &Path) -> PathBuf {
    let r = resolved(path);
    if cfg!(windows) { PathBuf::from(r.to_string_lossy().to_lowercase()) } else { r }
}

/// [`compare_key`] for many files: each folder is resolved once, in `parents`, and a file's key is that folder's
/// with the file's own name resolved on it, which is what [`resolved`] ends with. Asking a network share about
/// every folder level of every file made thousands of files wait minutes. A folder that doesn't exist yet is
/// not kept: it may be made, or be made a link, before the next file asks.
pub(crate) fn compare_key_in(path: &Path, parents: &mut std::collections::HashMap<PathBuf, PathBuf>) -> PathBuf {
    #[cfg(test)]
    RESOLVED.with(|n| n.set(n.get() + 1));
    let abs =
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf()) };
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else { return compare_key(path) };
    let folder = match parents.get(parent) {
        Some(folder) => folder.clone(),
        None => {
            let folder = resolved(parent);
            if parent.exists() {
                parents.insert(parent.to_path_buf(), folder.clone());
            }
            folder
        }
    };
    let mut out = folder;
    out.push(name);
    if let Ok(real) = fs::canonicalize(&out) {
        out = plain_prefix(real);
    }
    if cfg!(windows) { PathBuf::from(out.to_string_lossy().to_lowercase()) } else { out }
}

/// Does `a` equal `b`, sit inside `b`, or contain `b` (once symlinks and `..` are resolved),
/// including when the two reach the same directory through equal-root mount aliases (same device
/// and inode on Unix, or full 128-bit file ID / legacy volume+index on Windows)?
/// Bind mounts of a destination subtree (e.g. `/mnt/alias` mounted from `/photos/2024`) are not
/// detected here because that would require OS mount-table inspection or a probe file.
pub(crate) fn folders_overlap(a: &Path, b: &Path) -> bool {
    folders_overlap_with(a, b, lightcraft_catalog::safe_file::same_file_identity)
}

pub(crate) fn folders_overlap_with(a: &Path, b: &Path, same_id: impl Fn(&Path, &Path) -> Option<bool>) -> bool {
    let (a_key, b_key) = (compare_key(a), compare_key(b));
    if a_key.starts_with(&b_key) || b_key.starts_with(&a_key) {
        return true;
    }
    let (a_res, b_res) = (resolved(a), resolved(b));
    inside_by_id(&a_res, &b_res, &same_id) || inside_by_id(&b_res, &a_res, &same_id)
}

fn inside_by_id(a: &Path, b: &Path, same_id: impl Fn(&Path, &Path) -> Option<bool>) -> bool {
    let Some((b_base, b_tail)) = existing_base_and_tail(b) else { return false };
    a.ancestors().any(|cand| strip_tail(cand, &b_tail).is_some_and(|a_base| same_id(a_base, b_base) == Some(true)))
}

fn existing_base_and_tail(path: &Path) -> Option<(&Path, Vec<std::path::Component<'_>>)> {
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        if fs::metadata(cur).is_ok() {
            tail.reverse();
            return Some((cur, tail));
        }
        let last = cur.components().next_back()?;
        if !matches!(last, std::path::Component::Normal(_)) {
            return None;
        }
        tail.push(last);
        cur = cur.parent()?;
    }
}

fn strip_tail<'a>(mut path: &'a Path, tail: &[std::path::Component<'_>]) -> Option<&'a Path> {
    for &expected in tail.iter().rev() {
        let actual = path.components().next_back()?;
        if !component_eq(actual, expected) {
            return None;
        }
        path = path.parent()?;
    }
    Some(path)
}

fn component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    let (std::path::Component::Normal(x), std::path::Component::Normal(y)) = (a, b) else { return false };
    if cfg!(windows) { x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase() } else { x == y }
}

/// A Windows `\\?\C:\…` or `\\?\UNC\server\…` path in its plain form (`C:\…`, `\\server\…`); any
/// other path as it is.
fn plain_prefix(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        // (a drive letter and a colon: other `\\?\` paths have no plain form)
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

pub(crate) fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// The XMP sidecars beside `src`, both naming conventions (`IMG_1.xmp`, `IMG_1.CR3.xmp`; the
/// `.xmp` extension in any case): (path, named after the stem).
pub(crate) fn sidecars_of(src: &Path) -> Vec<(PathBuf, bool)> {
    let (Some(dir), Some(name)) = (src.parent(), src.file_name().map(|n| n.to_string_lossy().to_string())) else { return Vec::new() };
    let stem = src.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(PathBuf, bool)> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            let (base, ext) = n.rsplit_once('.')?;
            // (a name the roots refuse is kept, for the preflight to refuse, and is not asked about)
            if !ext.eq_ignore_ascii_case("xmp") || (crate::file_access::may_probe(e.path()) && !e.path().is_file()) {
                return None;
            }
            // `IMG_1.cr3.xmp` names `IMG_1.CR3` too: some apps lower-case the photo's extension
            let full = base == name
                || base.rsplit_once('.').is_some_and(|(s, x)| s == stem && name.rsplit_once('.').is_some_and(|(_, y)| x.eq_ignore_ascii_case(y)));
            if full {
                Some((e.path(), false))
            } else if base == stem {
                Some((e.path(), true))
            } else {
                None
            }
        })
        .collect();
    out.sort();
    out
}

/// Put `src` into `dir` as `name` (-1, -2… when taken) with its sidecars, leaving the source
/// untouched. On failure nothing is left at the destination. The shared stem sidecar goes along
/// only when `owns_stem`: a file whose sibling owns it (a JPEG beside its raw, issue #4713) never
/// takes a copy of the sibling's packet under its own new name; the owner takes it.
pub(crate) fn place(src: &Path, dir: &Path, name: &str, owns_stem: bool) -> Result<Placed, String> {
    crate::file_access::check_read(src)?;
    crate::file_access::check_write(src)?;
    crate::file_access::check_write_container(dir)?;
    // before anything is placed, so a refusal leaves nothing behind
    // (the place only: a sidecar a sibling's move placed has two names, and is judged with its pair below)
    for (sc, shared) in sidecars_of(src) {
        if !shared || owns_stem {
            crate::file_access::check_place(&sc, crate::file_access::Access::Read)?;
            crate::file_access::check_place(&sc, crate::file_access::Access::Write)?;
        }
    }
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    let mut dst = None;
    for i in 0..100_000u32 {
        let d = if i == 0 { dir.join(name) } else { dir.join(format!("{stem}-{i}{ext}")) };
        match link_or_copy(src, &d) {
            Ok(()) => {
                dst = Some(d);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("move {}: {e} (the original is kept)", src.display())),
        }
    }
    let Some(dst) = dst else { return Err(format!("move {}: no free name in {}", src.display(), dir.display())) };
    let mut placed = Placed { src: src.to_path_buf(), made: FileId::of(&dst), dst, sidecars: Vec::new() };
    for (sc, stem_named) in sidecars_of(src).into_iter().filter(|(_, stem_named)| owns_stem || !stem_named) {
        let sc_ext = sc.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "xmp".into());
        let sc_dst =
            if stem_named { placed.dst.with_extension(&sc_ext) } else { PathBuf::from(format!("{}.{sc_ext}", placed.dst.to_string_lossy())) };
        // (nothing asks the disk about a name the roots refuse: a link there could lead anywhere)
        let r = if let Err(e) = crate::file_access::check_place(&sc_dst, crate::file_access::Access::Read)
            .and_then(|()| crate::file_access::check_place(&sc_dst, crate::file_access::Access::Write))
        {
            Err(e)
        } else if sc_dst.exists() {
            if lightcraft_catalog::safe_file::same_file_strict(&sc, &sc_dst).unwrap_or(false) {
                // A sibling's move placed it: two names of one file, which is no third name. Nothing to compare.
                crate::file_access::check_write_pair(&sc, &sc_dst).map(|()| false)
            } else {
                // one already there is compared, so it has to be readable: a link out of the roots isn't
                match crate::file_access::check_read(&sc)
                    .and_then(|()| crate::file_access::check_read(&sc_dst))
                    .and_then(|()| same_bytes(&sc, &sc_dst).map_err(|e| format!("{}: {e} (the original is kept)", sc_dst.display())))
                {
                    Ok(true) => Ok(false),
                    Ok(false) => Err(format!("a different sidecar is already at {} (the original is kept)", sc_dst.display())),
                    Err(e) => Err(e),
                }
            }
        } else {
            // a new name for it, so it has to be an ordinary file with one name
            crate::file_access::check_read(&sc)
                .and_then(|()| link_or_copy(&sc, &sc_dst).map_err(|e| format!("move {}: {e} (the original is kept)", sc.display())))
                .map(|()| true)
        };
        match r {
            Ok(created) => placed.sidecars.push(PlacedSidecar {
                src: sc,
                made: created.then(|| FileId::of(&sc_dst)).flatten(),
                dst: sc_dst,
                created,
                stem: stem_named,
            }),
            Err(e) => {
                rollback(&placed);
                return Err(e);
            }
        }
    }
    Ok(placed)
}

/// Import → **Copy**: copy `src` into `dir` as `name` (-1, -2… when taken) with the same checks as
/// a move's copy — a new file (never overwriting one, even one that appears meanwhile), synced to
/// disk and verified; a bad copy is removed and reported, so a card is never wiped on the strength
/// of it. Returns the new path and open file.
///
/// `expect` is the content hash the import's probe computed from its full read of the source
/// ([`lightcraft_preview::hash_bytes`]): the copy is read back and checked against it, which spares
/// a third read of the card (issue #134). It also catches a source that changed since the probe
/// (whose recorded metadata and hash would be stale). Without one the copy is compared byte for
/// byte with the source.
pub(crate) fn copy_new(src: &Path, dir: &Path, name: &str, expect: Option<lightcraft_preview::Hash128>) -> Result<(PathBuf, File), String> {
    crate::file_access::check_read(src)?;
    crate::file_access::check_write_container(dir)?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    for i in 0..100_000u32 {
        let d = if i == 0 { dir.join(name) } else { dir.join(format!("{stem}-{i}{ext}")) };
        match copy_verified(src, &d, expect) {
            Ok(file) => return Ok((d, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("copy {}: {e} (nothing was imported from it; the original is untouched)", src.display())),
        }
    }
    Err(format!("copy {}: no free name in {}", src.display(), dir.display()))
}

/// Import → backup copy ([`crate::import::ImportOptions::backup`]): copy `file`, which an import
/// put at a place inside `root`, to the same place inside `backup` — the same folders and the same
/// name, so the backup mirrors the destination. It gets the checks of [`copy_new`] (a new file,
/// synced to disk, verified against `expect` or byte for byte against `file`; a bad copy is
/// removed), but never another name: a separate file already there with the same bytes counts as
/// the backup, and one with other bytes is left alone and reported. A file there that is the same
/// file on disk as `file` (same identity: a hard link, or the file reached through a second mount)
/// is refused, whatever its bytes. Returns the backup's path, and whether this call made
/// it (`false`: an identical file was already there).
#[cfg(test)]
pub(crate) fn backup_copy(file: &Path, root: &Path, backup: &Path, expect: Option<lightcraft_preview::Hash128>) -> Result<(PathBuf, bool), String> {
    backup_copy_paired(file, root, backup, expect, None)
}

/// [`backup_copy`] carrying an optional Move source (`paired_src`) so an exact two-name hard-link
/// pair `(paired_src, file)` can be read for backup while rejecting any extra name.
pub(crate) fn backup_copy_paired(
    file: &Path,
    root: &Path,
    backup: &Path,
    expect: Option<lightcraft_preview::Hash128>,
    paired_src: Option<&Path>,
) -> Result<(PathBuf, bool), String> {
    let rel = file.strip_prefix(root).map_err(|_| format!("{} is not inside {}: no backup copy was made", file.display(), root.display()))?;
    let dst = backup.join(rel);
    if let Some(dir) = dst.parent() {
        crate::file_access::check_write_container(dir)?;
        fs::create_dir_all(dir).map_err(|e| format!("backup copy: {}: {e}", dir.display()))?;
    }
    // (a name already there may be a link out of the roots: judged before it is compared or written)
    crate::file_access::check_write(&dst)?;
    // (tests: the backup's copy comes out bad, not the main one)
    #[cfg(test)]
    let corrupt = injected(Fault::CorruptBackup);
    #[cfg(test)]
    if corrupt {
        inject(Fault::Corrupt);
    }
    let r = copy_verified_paired(file, &dst, expect, paired_src);
    #[cfg(test)]
    if corrupt {
        inject(Fault::CorruptBackup);
    }
    match r {
        Ok(_) => Ok((dst, true)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if lightcraft_catalog::safe_file::same_file_identity(file, &dst) == Some(true) {
                return Err(format!("the backup's place {} is the file being imported or its copy: no backup copy was made", dst.display()));
            }
            match same_bytes_paired(file, &dst, paired_src) {
                Ok(true) => Ok((dst, false)),
                Ok(false) => Err(format!("a different file is already at {}: it was left as it is, and no backup copy was made", dst.display())),
                Err(e) => Err(format!("backup copy: {}: {e}", dst.display())),
            }
        }
        Err(e) => Err(format!("backup copy to {}: {e}", dst.display())),
    }
}

/// A Move's backup ([`backup_copy`] of a placed photo, at `backup`) is still there before the
/// original is removed: the photo with the same bytes as its placed copy, and each placed sidecar
/// beside it with the same bytes as its own (the backup mirrors the destination, so they share a
/// folder there too). `Err`: what is missing or changed.
pub(crate) fn backup_intact(p: &Placed, backup: &Path) -> Result<(), String> {
    same_backup(&p.dst, backup, Some(&p.src))?;
    p.sidecars.iter().try_for_each(|sc| sidecar_backup_intact(sc, backup))
}

/// The backup of a placed sidecar, beside its photo's (`backup`), as [`backup_intact`] checks it.
fn sidecar_backup_intact(sc: &PlacedSidecar, backup: &Path) -> Result<(), String> {
    let dir = backup.parent().unwrap_or(backup);
    sc.dst.file_name().map_or(Ok(()), |name| same_backup(&sc.dst, &dir.join(name), Some(&sc.src)))
}

/// Verify that backup `copy` is distinct from `placed` and holds the same bytes (allowing an exact
/// two-name Move pair with `paired_src`).
fn same_backup(placed: &Path, copy: &Path, paired_src: Option<&Path>) -> Result<(), String> {
    if lightcraft_catalog::safe_file::same_file_identity(placed, copy) == Some(true) {
        return Err(format!("the backup copy {} is the placed file itself", copy.display()));
    }
    match same_bytes_paired(placed, copy, paired_src) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("the backup copy {} changed", copy.display())),
        Err(e) => Err(format!("the backup copy {} can't be read: {e}", copy.display())),
    }
}

/// Undo a [`place`]: remove what it created at the destination (the sources were never touched). A file is removed only
/// while its source still holds the same bytes, so nothing is lost with it: one that another process changed or replaced
/// since, or whose source is gone, stays where it is. Returns the files that stay.
pub(crate) fn rollback(p: &Placed) -> Vec<PathBuf> {
    rollback_claimed(p, &mut |remove| remove())
}

/// [`rollback`] whose last checks and removal of each file run inside `claim`, which may refuse them (`false`: the file
/// stays). The files are read before that.
pub(crate) fn rollback_claimed(p: &Placed, claim: &mut dyn FnMut(&mut dyn FnMut() -> bool) -> bool) -> Vec<PathBuf> {
    let sidecars = p.sidecars.iter().filter(|s| s.created).map(|s| (&s.src, &s.dst, &s.made));
    let mut left = Vec::new();
    for (src, dst, made) in sidecars.chain([(&p.src, &p.dst, &p.made)]) {
        let same = |original: &mut File| {
            // (a hard link [`place`] made: one file, nothing to compare)
            lightcraft_catalog::safe_file::names_handle(dst, original)
                || open_input(dst).is_ok_and(|(mut copy, _)| same_open_bytes(original, &mut copy, None).unwrap_or(false))
        };
        let spare = find_ours(dst, made.as_ref(), src, same);
        if !spare.map_or_else(|| is_gone(dst), |spare| claim(&mut || spare.remove())) {
            left.push(dst.clone());
        }
    }
    left
}

/// The file another one was made from, held open while the two are compared. A program can remove or replace it meanwhile:
/// the open file still gives the old bytes, so [`HeldOriginal::still_there`] looks at its path again.
#[derive(Debug)]
struct HeldOriginal {
    path: PathBuf,
    /// Where `path` leads (it may be a link).
    real: PathBuf,
    file: File,
    stamp: crate::import::RestoreStamp,
}

impl HeldOriginal {
    /// `None`: it can't be read, or it is by now a link to `copy` and so no second copy of its bytes.
    fn open(path: &Path, copy: &Path) -> Option<Self> {
        let real = fs::canonicalize(path).ok()?;
        if fs::canonicalize(copy).ok()? == real {
            return None;
        }
        let file = match open_input(&real) {
            Ok((file, _)) => file,
            Err(_) if crate::file_access::check_write_pair(path, copy).is_ok() => {
                lightcraft_catalog::safe_file::open_regular_max(&real, u64::MAX).ok()?.0
            }
            Err(_) => return None,
        };
        let stamp = crate::import::RestoreStamp::from_metadata(file.metadata().ok()?)?;
        Some(HeldOriginal { path: path.to_path_buf(), real, file, stamp })
    }

    /// Whether the path still leads to the file that was opened, and nothing wrote to it since.
    fn still_there(&self) -> bool {
        fs::canonicalize(&self.path).is_ok_and(|p| p == self.real)
            && lightcraft_catalog::safe_file::names_handle(&self.real, &self.file)
            && self.file.metadata().ok().and_then(crate::import::RestoreStamp::from_metadata) == Some(self.stamp)
    }
}

#[cfg(test)]
thread_local! {
    /// Called with the original's path once a file and its original were compared, before the file is removed; with the
    /// file's own path when its original is gone (tests only).
    pub(crate) static COMPARED: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> = const { std::cell::RefCell::new(None) };
    /// How many paths this thread asked the disk to resolve (tests only).
    pub(crate) static RESOLVED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A file found to be a spare copy an import made. Its contents were compared, which takes long enough for either file to
/// be replaced, so [`Spare::remove`] looks at both again.
#[derive(Debug)]
pub(crate) struct Spare {
    path: PathBuf,
    made: FileId,
    /// `None`: a temporary original that is gone, so no one misses the copy.
    original: Option<HeldOriginal>,
}

impl Spare {
    /// `false`: the file stays (and the log says so).
    pub(crate) fn remove(&self) -> bool {
        let removed = FileId::of(&self.path).as_ref() == Some(&self.made)
            && self.original.as_ref().is_none_or(HeldOriginal::still_there)
            && fs::remove_file(&self.path).inspect_err(|e| log::warn!("import: {} could not be removed: {e}", self.path.display())).is_ok();
        if !removed {
            log_left(&self.path);
        }
        removed
    }
}

/// Log that `path` was left in place because it could not be verified as a spare copy.
fn log_left(path: &Path) {
    log::warn!("import: {} is not known to be a spare copy the import made: left in place", path.display());
}

/// Whether `path` no longer exists without following a final symlink.
fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// The file at `path` when it is still `made`, and `same_content` finds in `original` (open, at its start) what makes it
/// safe to remove. `None`: it stays (and the log says so, unless it is gone already).
fn find_ours(path: &Path, made: Option<&FileId>, original: &Path, same_content: impl FnOnce(&mut File) -> bool) -> Option<Spare> {
    if is_gone(path) {
        return None;
    }
    let made = made.filter(|made| FileId::of(path).as_ref() == Some(made));
    let held = made.and_then(|_| HeldOriginal::open(original, path));
    let held = held.and_then(|mut held| same_content(&mut held.file).then_some(held));
    #[cfg(test)]
    COMPARED.with_borrow_mut(|f| f.iter_mut().for_each(|f| f(original)));
    let spare = made.zip(held).map(|(made, held)| Spare { path: path.to_path_buf(), made: made.clone(), original: Some(held) });
    if spare.is_none() {
        log_left(path);
    }
    spare
}

/// The file an import made another one from, with its content as the import read it.
#[derive(Clone, Debug)]
pub(crate) struct Original {
    pub path: PathBuf,
    /// `None`: not known, so nothing made from it is removed.
    pub content: Option<lightcraft_preview::Hash128>,
    /// A temporary download the import removes itself (`ImportOptions::temporary_sources`): its absence says nothing
    /// about the copy, which is no one's last copy of the photo.
    pub temporary: bool,
}

/// A file an import wrote at `path` (a Copy's photo, a backup copy), with its identity and content as written, and what it
/// was made from.
#[derive(Clone, Debug)]
pub(crate) struct Written {
    pub path: PathBuf,
    pub made: FileId,
    pub content: lightcraft_preview::Hash128,
    pub original: Original,
}

impl Written {
    /// The file at `path`, just written by the caller with the bytes of `original`, of the hash `content`; without one the
    /// file is read (`None`: it can't be).
    pub(crate) fn copy_of(original: &Path, path: &Path, content: Option<lightcraft_preview::Hash128>) -> Option<Written> {
        let content = content.or_else(|| hash_file(path).ok());
        Written::made_from(&Original { path: original.to_path_buf(), content, temporary: false }, path, content)
    }

    /// [`Written::copy_of`] for a file that may have other bytes than its original (a DNG made from a raw).
    pub(crate) fn made_from(original: &Original, path: &Path, content: Option<lightcraft_preview::Hash128>) -> Option<Written> {
        let made = FileId::of(path)?;
        let content = content.or_else(|| hash_file(path).ok())?;
        Some(Written { path: path.to_path_buf(), made, content, original: original.clone() })
    }
}

impl Written {
    /// This file, made from a temporary download when `temporary` ([`Original::temporary`]).
    pub(crate) fn with_temporary_original(mut self, temporary: bool) -> Written {
        self.original.temporary |= temporary;
        self
    }

    /// The file `dst` that [`place`] made (identified by `made`) from `src`, for a cleanup that removes it only while both
    /// still hold the same bytes. `None`: either can't be read now, or they differ, so nothing is removed on its account.
    pub(crate) fn placed(src: &Path, dst: &Path, made: FileId) -> Option<Written> {
        let content = hash_file(dst).ok()?;
        (hash_file(src).ok()? == content).then(|| Written {
            path: dst.to_path_buf(),
            made,
            content,
            original: Original { path: src.to_path_buf(), content: Some(content), temporary: false },
        })
    }
}

/// Undo what an import wrote with [`Written`]: remove each file that is still the one written, content included, while its
/// original still holds what the import read. A file another process changed or put there since is left where it is, and so
/// is one whose original is gone or was replaced: it may be the last copy. Returns the files that stay.
pub(crate) fn remove_written(files: &[Written]) -> Vec<PathBuf> {
    let stays = |w: &&Written| !find_spare(w).map_or_else(|| is_gone(&w.path), |spare| spare.remove());
    files.iter().filter(stays).map(|w| w.path.clone()).collect()
}

/// The reading half of [`remove_written`], for one file. `None`: it stays, or it is gone already.
pub(crate) fn find_spare(w: &Written) -> Option<Spare> {
    if w.original.temporary && is_gone(&w.original.path) {
        return find_orphan(w);
    }
    let same = |original: &mut File| {
        hash_file(&w.path).is_ok_and(|h| h == w.content) && w.original.content.is_some_and(|c| hash_open_file(original).is_ok_and(|h| h == c))
    };
    find_ours(&w.path, Some(&w.made), &w.original.path, same)
}

/// `w`, whose temporary original is gone, when it is still the file written (identity and content): a copy no catalog
/// record joined has no other use.
fn find_orphan(w: &Written) -> Option<Spare> {
    if is_gone(&w.path) {
        return None;
    }
    let same = FileId::of(&w.path).as_ref() == Some(&w.made) && hash_file(&w.path).is_ok_and(|h| h == w.content);
    #[cfg(test)]
    COMPARED.with_borrow_mut(|f| f.iter_mut().for_each(|f| f(&w.path)));
    if !same {
        log_left(&w.path);
    }
    same.then(|| Spare { path: w.path.clone(), made: w.made.clone(), original: None })
}

/// Verify that a placed photo's destination is still a regular file matching its source bytes.
pub(crate) fn destination_intact(p: &Placed) -> Result<(), String> {
    // The paths first: comparing the bytes opens both files, and either may have become a link out
    // of the roots since the copy was placed.
    crate::file_access::check_write_pair(&p.src, &p.dst)?;
    // compare the bytes now: either file may have changed since the copy was verified
    let same = match (fs::metadata(&p.src), fs::metadata(&p.dst)) {
        (Ok(s), Ok(d)) => s.is_file() && d.is_file() && same_pair_bytes(&p.src, &p.dst).unwrap_or(false),
        _ => false,
    };
    if !same {
        return Err(format!("{} is missing or changed: the original is kept", p.dst.display()));
    }
    Ok(())
}

/// Remove a placed photo's source (its catalog record is committed and saved): only when the
/// destination is still there with the same bytes. `Err` = the source was kept (why). Its sidecars
/// go afterwards ([`finish_sidecars`]).
pub(crate) fn finish(p: &Placed) -> Result<(), String> {
    // the paths first: the byte comparison opens both files, and either may be a link out of the roots
    crate::file_access::check_write_pair(&p.src, &p.dst)?;
    // compare the bytes now: either file may have changed since the copy was verified
    destination_intact(p)?;
    if injected(Fault::FailRemove) {
        return Err("could not remove the original (injected): it stays where it was".into());
    }
    fs::remove_file(&p.src).map_err(|e| format!("could not remove the original ({e}): it stays where it was"))?;
    Ok(())
}

/// Remove the source sidecars of a photo whose own source [`finish`] removed: each only when its
/// copy is still there with the same bytes, and so is its backup when the photo has one (`backup`);
/// a shared one only when no photo is left beside it.
/// Called once every photo of the import is finished, so a pair that both moved doesn't keep its
/// sidecar for each other. Lists the sidecars kept (path, why).
pub(crate) fn finish_sidecars(p: &Placed, backup: Option<&Path>) -> Vec<(String, String)> {
    let mut kept = Vec::new();
    for sc in &p.sidecars {
        let path = sc.src.to_string_lossy().to_string();
        if let Err(e) = crate::file_access::check_write_pair(&sc.src, &sc.dst) {
            kept.push((path, format!("could not remove the sidecar ({e})")));
            continue;
        }
        if !same_pair_bytes(&sc.src, &sc.dst).unwrap_or(false) {
            kept.push((path, format!("{} is missing or changed: the sidecar is kept", sc.dst.display())));
            continue;
        }
        // (looked at again: the rest of the import was finished since the photo's check)
        if let Some(Err(why)) = backup.map(|b| sidecar_backup_intact(sc, b)) {
            kept.push((path, format!("it has no backup copy ({why}): the sidecar is kept")));
            continue;
        }
        if sc.stem
            && let Some(other) = sibling_photo(&sc.src)
        {
            kept.push((path, format!("also the sidecar of {other}: kept beside it")));
            continue;
        }
        if let Err(e) = fs::remove_file(&sc.src) {
            kept.push((path, format!("could not remove the sidecar ({e})")));
        }
    }
    kept
}

/// A photo (by extension) still beside a stem-named sidecar, sharing its stem.
pub(crate) fn sibling_photo(sidecar: &Path) -> Option<String> {
    // listing a folder says what is in it: not one the roots refuse (its place only: a sidecar being
    // moved has a second name, its placed copy)
    crate::file_access::may_probe(sidecar).then_some(())?;
    let dir = sidecar.parent()?;
    let stem = sidecar.file_stem()?.to_string_lossy().to_string();
    fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find_map(|f| {
        let ok = f.file_stem().is_some_and(|s| s.to_string_lossy() == stem) && crate::import::is_supported(&f);
        ok.then(|| f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
    })
}

/// `dst` = `src` without touching `src`: a hard link when unconfined, else a verified single-name
/// copy. Under automation roots, copying trades extra disk space so prepared Auto white-balance and
/// negative-conversion reads via `fs_load` and any kept-source Move destination remain readable
/// under the single-name rule without relaxing `check_read`. Never overwrites (`AlreadyExists`
/// when `dst` is taken).
fn link_or_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let force_copy = crate::file_access::current().is_some() || injected(Fault::NoLink) || injected(Fault::FailWrite) || injected(Fault::Corrupt);
    if !force_copy && !is_symlink(src) {
        match fs::hard_link(src, dst) {
            Ok(()) => {
                let (a, b) = (fs::metadata(src)?, fs::metadata(dst)?);
                if a.len() == b.len() {
                    return Ok(());
                }
                let _ = fs::remove_file(dst);
                return Err(io::Error::other("the link doesn't match the original"));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            // another volume, or no hard links there (FAT/exFAT cards, some shares): copy
            Err(_) => {}
        }
    }
    // Move keeps the byte-for-byte comparison: the source is deleted on the strength of it
    copy_verified(src, dst, None).map(|_| ())
}

/// Copy into a new file, sync it to disk and verify it: against `expect` (the probe's hash of the
/// source) when given, else byte for byte against the source. On any failure the partial copy is
/// removed.
pub(crate) fn copy_verified(src: &Path, dst: &Path, expect: Option<lightcraft_preview::Hash128>) -> io::Result<File> {
    copy_verified_paired(src, dst, expect, None)
}

/// [`copy_verified`] allowing `src` to be read when it forms an exact two-name hard-link pair with `paired_src`.
fn copy_verified_paired(src: &Path, dst: &Path, expect: Option<lightcraft_preview::Hash128>, paired_src: Option<&Path>) -> io::Result<File> {
    let mut out = OpenOptions::new().read(true).write(true).create_new(true).open(dst)?;
    let r = (|| {
        let (mut inp, _) = open_input_paired(src, paired_src)?;
        if injected(Fault::FailWrite) {
            out.write_all(b"partial")?;
            return Err(io::Error::other("write failed (injected)"));
        }
        copy_in_chunks(&mut inp, &mut out)?;
        #[cfg(test)]
        if injected(Fault::Slow) {
            COPY_THREADS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(std::thread::current().id());
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if injected(Fault::Corrupt) {
            out.write_all(b"!")?;
        }
        // (an SMB share mounted by macOS refuses the full flush, issue #7641)
        lightcraft_catalog::safe_file::sync_file(&out)?;
        if let Ok(m) = fs::metadata(src).and_then(|m| m.modified()) {
            let _ = out.set_modified(m);
        }
        out.rewind()?;
        match expect {
            Some(h) if hash_open_file(&mut out)? != h => {
                Err(io::Error::other("the copy differs from the original as it was read for the import (a bad copy, or the file changed meanwhile)"))
            }
            Some(_) => Ok(()),
            None if !same_bytes_paired(src, dst, paired_src)? => Err(io::Error::other("the copy differs from the original")),
            None => Ok(()),
        }
    })();
    #[cfg(windows)]
    if lightcraft_catalog::safe_file::open_file_id(&out).is_none() {
        return finish_unidentified_copy(dst, out, r);
    }
    if !lightcraft_catalog::safe_file::names_handle(dst, &out) {
        return Err(io::Error::other("the destination changed during copy verification"));
    }
    match r {
        Ok(()) => Ok(out),
        Err(e) => {
            drop(out);
            let _ = fs::remove_file(dst);
            Err(e)
        }
    }
}

/// Some Windows shares return neither file ID. Check the bytes at the actual
/// destination against the verified writer. This grants no right to delete by
/// name: on failure discard only the writer, even if its name was reused.
#[cfg(windows)]
pub(crate) fn finish_unidentified_copy(dst: &Path, mut out: File, verified: io::Result<()>) -> io::Result<File> {
    use lightcraft_catalog::safe_file::{discard_open_output, open_regular};
    let checked = verified.and_then(|()| {
        let mut current = open_regular(dst, OpenOptions::new().read(true))?
            .ok_or_else(|| io::Error::other("the destination disappeared during copy verification"))?;
        out.rewind()?;
        if out.metadata()?.len() != current.metadata()?.len() || !same_open_bytes(&mut out, &mut current, None)? {
            return Err(io::Error::other("the destination changed during copy verification"));
        }
        Ok(())
    });
    if let Err(e) = checked {
        discard_open_output(&out).map_err(|cleanup| io::Error::other(format!("{e}; could not remove the failed copy ({cleanup})")))?;
        return Err(e);
    }
    Ok(out)
}

/// Largest write of [`copy_in_chunks`] (a file's last write is what is left). `io::copy` from one
/// `File` to another writes 8 KiB at a time on Windows, and on a network share every write waits
/// for the server: 1.9 MB/s on gigabit SMB, against 17 MB/s in 1 MiB writes (issue #3561).
pub(crate) const COPY_CHUNK: usize = 1 << 20;

/// Copy `from` into `to` in writes of about [`COPY_CHUNK`], however little each read returns.
/// Returns the number of bytes copied. Still `io::copy`, through a [`io::BufWriter`] of that
/// capacity: on Linux std sees through the `BufWriter` to the files and copies in the kernel
/// (`copy_file_range`, `sendfile`), and where the kernel declines, std's fallback loop fills the
/// buffer, so the writes stay large. Flushes `to` before returning but doesn't sync it: a caller
/// that needs the copy on disk calls `sync_all` itself.
pub(crate) fn copy_in_chunks<W: Write>(from: &mut impl Read, to: &mut W) -> io::Result<u64> {
    #[cfg(test)]
    CHUNKED_COPIES.with(|c| c.set(c.get() + 1));
    let mut out = io::BufWriter::with_capacity(COPY_CHUNK, to);
    let n = io::copy(from, &mut out)?;
    out.flush()?;
    Ok(n)
}

/// [`lightcraft_preview::hash_bytes`] of a file's content, read in chunks.
pub(crate) fn hash_file(path: &Path) -> io::Result<lightcraft_preview::Hash128> {
    let (mut f, _) = open_input(path)?;
    hash_open_file(&mut f)
}

pub(crate) fn hash_open_file(f: &mut File) -> io::Result<lightcraft_preview::Hash128> {
    hash_open_file_with(f, || Ok(()))
}

pub(crate) fn hash_open_file_with(f: &mut File, mut after_chunk: impl FnMut() -> io::Result<()>) -> io::Result<lightcraft_preview::Hash128> {
    let mut h = lightcraft_preview::Hasher128::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = fill(f, &mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.update(buf.get(..n).unwrap_or(&[]));
        after_chunk()?;
    }
}

/// A nonblocking open alone can give immediate EOF on a FIFO. Never accept
/// that as a verified empty copy when deciding whether to remove a source.
fn open_input(path: &Path) -> io::Result<(File, u64)> {
    let file = crate::read_file::open_for_read(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok((file, meta.len()))
}

/// [`open_input`] allowing an exact two-name Move hard-link pair when `paired_src` is given.
fn open_input_paired(path: &Path, paired_src: Option<&Path>) -> io::Result<(File, u64)> {
    let file = match paired_src {
        Some(src) => {
            crate::file_access::check_read_pair(src, path).map_err(io::Error::other)?;
            crate::read_file::open_for_read_unchecked(path)?
        }
        None => crate::read_file::open_for_read(path)?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok((file, meta.len()))
}

/// Do two files hold the same bytes? Compare lengths on the opened handles, then 1 MiB chunks.
pub(crate) fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    same_probed_bytes(a, b, None)
}

/// [`same_bytes`] allowing `a` to be read when it forms an exact two-name hard-link pair with `paired_src`.
fn same_bytes_paired(a: &Path, b: &Path, paired_src: Option<&Path>) -> io::Result<bool> {
    let (mut fa, len_a) = open_input_paired(a, paired_src)?;
    let (mut fb, len_b) = open_input(b)?;
    if len_a != len_b {
        return Ok(false);
    }
    same_open_bytes(&mut fa, &mut fb, None)
}

/// Compare two files after their paths have passed `check_write_pair`, which permits an exact two-name hard-link pair.
fn same_pair_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut fa, len_a) = lightcraft_catalog::safe_file::open_regular_max(a, u64::MAX)?;
    let (mut fb, len_b) = lightcraft_catalog::safe_file::open_regular_max(b, u64::MAX)?;
    if len_a != len_b {
        return Ok(false);
    }
    same_open_bytes(&mut fa, &mut fb, None)
}

/// When the probe supplied a hash, verify it in the same pass. Two matching
/// files alone cannot prove that the probe saw those bytes.
pub(crate) fn same_probed_bytes(a: &Path, b: &Path, expect: Option<lightcraft_preview::Hash128>) -> io::Result<bool> {
    let (mut fa, len_a) = open_input(a)?;
    let (mut fb, len_b) = open_input(b)?;
    if len_a != len_b {
        return Ok(false);
    }
    same_open_bytes(&mut fa, &mut fb, expect)
}

fn same_open_bytes(fa: &mut File, fb: &mut File, expect: Option<lightcraft_preview::Hash128>) -> io::Result<bool> {
    let mut digest = expect.map(|_| lightcraft_preview::Hasher128::new());
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let (na, nb) = (fill(fa, &mut ba)?, fill(fb, &mut bb)?);
        if na != nb || ba.get(..na) != bb.get(..nb) {
            return Ok(false);
        }
        if na == 0 {
            return Ok(digest.map(|h| h.finish()) == expect);
        }
        if let Some(hash) = &mut digest {
            hash.update(ba.get(..na).unwrap_or(&[]));
        }
    }
}

/// Read until `buf` is full or the file ends.
fn fill(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while let Some(rest) = buf.get_mut(n..).filter(|r| !r.is_empty()) {
        match f.read(rest) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
