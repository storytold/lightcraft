use super::early::{EarlyImport, Running};
use super::files::{
    BrowsedFile, Expansion, Seen, browsed_files_changed, expand_report, expand_report_finding, is_supported, probe_all, reusable_probes,
};
use super::types::ImportCandidate;
use super::{HashMap, ListedFolders, Path, PathBuf, Photo, PhotoId, ProbeInfo, Session, Source};

/// What a [`scan`] needs from the session, so it can run on another thread (a folder on a network
/// share can take minutes to read).
pub struct ScanInput {
    probe: Option<crate::media::FileProbe>,
    skip: Option<PathBuf>,
    /// The library as it is now (photos are shared with the session, not copied): looked up for
    /// the files the scan finds ([`library_files`]) and the contents it probes
    /// ([`library_hashes`]), on the scan's thread.
    library: std::sync::Arc<lightcraft_catalog::Catalog>,
    cache: HashMap<String, ProbeInfo>,
    /// The folders the scan listed, for the import that follows.
    listed: ListedFolders,
}

/// The photo that `p` is a virtual copy of, while the library has it (not in Recently Deleted, nor only browsed in
/// Local). A file that matches both is that photo's: the lookup by path passes over the copy (even one that was itself
/// only browsed in Local), and the lookup by content names the original in the copy's place ([`content_owner`]).
pub(super) fn library_original<'a>(library: &'a lightcraft_catalog::Catalog, p: &Photo) -> Option<&'a Photo> {
    p.copy_of.and_then(|id| library.photo(id)).map(|o| &**o).filter(|o| !o.deleted && !o.local)
}

/// The photo a lookup by the content of `p` names: `p`, or its original when the library has that with the same
/// content, so that an older photo with this content cannot win over the virtual copy's original.
pub(super) fn content_owner(library: &lightcraft_catalog::Catalog, p: &Photo) -> PhotoId {
    library_original(library, p).filter(|o| o.content_hash == p.content_hash).map_or(p.id, |o| o.id)
}

/// Which photo a lookup names for a content that several have: one in use before one in Recently Deleted (a file whose
/// content the library has in use brings nothing back), and before a virtual copy in use whose original is there.
fn standing(library: &lightcraft_catalog::Catalog, id: PhotoId) -> u8 {
    let deleted = |id: PhotoId| library.photo(id).is_some_and(|p| p.deleted);
    match library.photo(id) {
        Some(p) if p.deleted => 0,
        Some(p) if p.copy_of.is_some_and(deleted) => 1,
        _ => 2,
    }
}

/// Whether the lookup by content names `photo` instead of `named`, which it named so far: of two that stand alike
/// ([`standing`]) the later one.
pub(super) fn named_instead(library: &lightcraft_catalog::Catalog, photo: PhotoId, named: Option<PhotoId>) -> bool {
    named.is_none_or(|named| standing(library, photo) >= standing(library, named))
}

/// [`named_instead`] for a photo that was converted from a raw with this content: of two that stand alike the one named
/// already.
pub(super) fn conversion_named_instead(library: &lightcraft_catalog::Catalog, photo: PhotoId, named: Option<PhotoId>) -> bool {
    named.is_none_or(|named| standing(library, photo) > standing(library, named))
}

/// The library's photos of `files`: path → (photo, its summary as a candidate that is there
/// already). One pass over the library, and a record only for a file that was found: a folder of
/// a hundred files in a library of millions costs a hundred records.
pub(super) fn library_files(library: &lightcraft_catalog::Catalog, files: &[String]) -> HashMap<PathBuf, (PhotoId, ImportCandidate, Option<String>)> {
    let found: std::collections::HashSet<&Path> = files.iter().map(Path::new).collect();
    let mut by_path = HashMap::new();
    if found.is_empty() {
        return by_path;
    }
    for p in library.photos() {
        if let Source::File { path } = &p.source
            && found.contains(Path::new(path))
            && library_original(library, p).is_none_or(|o| o.source != p.source)
        {
            let c = ImportCandidate {
                path: path.clone(),
                format: p.format.clone(),
                kind: p.kind,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                captured: p.captured.clone(),
                // a file that was only browsed (Local) is not in the library: importing it promotes it
                // (a trashed browse record still counts as the path's)
                duplicate: (!p.local || p.deleted).then(|| "path".into()),
                existing: Some(p.id.0),
                local: p.local && !p.deleted,
                ..Default::default()
            };
            by_path.insert(PathBuf::from(path), (p.id, c, p.content_hash.clone()));
        }
    }
    by_path
}

/// Which photo of the library has each of the contents `hashes` (where several have it, one in use and then the later
/// one: [`named_instead`]; a virtual copy counts as its original: [`content_owner`]). One pass over the library, and an
/// entry only for a content that was asked about.
pub(super) fn library_hashes<'a>(
    library: &lightcraft_catalog::Catalog,
    photos: impl Iterator<Item = &'a std::sync::Arc<Photo>>,
    hashes: impl Iterator<Item = &'a str>,
) -> HashMap<String, PhotoId> {
    let wanted: std::collections::HashSet<&str> = hashes.collect();
    let mut by_hash = HashMap::new();
    if wanted.is_empty() {
        return by_hash;
    }
    for p in photos {
        if let Some(raw) = p.imported_raw_hash()
            && wanted.contains(raw)
            && conversion_named_instead(library, p.id, by_hash.get(raw).copied())
        {
            by_hash.insert(raw.to_owned(), p.id);
        }
        if let Some(h) = &p.content_hash
            && wanted.contains(h.as_str())
        {
            let owner = content_owner(library, p);
            if named_instead(library, owner, by_hash.get(h).copied()) {
                by_hash.insert(h.clone(), owner);
            }
        }
    }
    by_hash
}

/// Progress and cancellation of a running [`scan_with`].
#[derive(Default)]
pub struct ScanProgress {
    /// Files to probe, set once the folders are expanded.
    pub total: std::sync::atomic::AtomicUsize,
    pub done: std::sync::atomic::AtomicUsize,
    /// Folders, and files of any kind in them, that the walk has listed so far.
    pub folders_listed: std::sync::atomic::AtomicUsize,
    pub files_listed: std::sync::atomic::AtomicUsize,
    /// Shared with the scan's row in the activity stack (its ✕ sets it).
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// An import the scan turned into ([`scan_or_import`]) ended in a panic: not every file was looked at.
    pub failed: std::sync::atomic::AtomicBool,
}

/// The result of [`scan_with`]: the candidates, and the probes to keep for the import that follows.
pub struct ScanOutput {
    /// The scan became an import part-way ([`scan_or_import`]): there are no candidates to review.
    pub imported: bool,
    pub candidates: Vec<ImportCandidate>,
    pub probes: HashMap<String, ProbeInfo>,
    /// A folder walk stopped at a depth or entry bound: there may be more photos ([`Expansion`]).
    pub truncated: bool,
    /// Folders whose contents couldn't be listed.
    pub unreadable: usize,
    /// Links whose target metadata could not be read (an error other than `NotFound`).
    pub inaccessible: usize,
    /// Files inside the folders that are not a supported photo type (XMP sidecars not counted).
    pub unsupported: usize,
    /// The folders the scan listed (kept with the probes, for the import that follows).
    pub listed: ListedFolders,
}

impl ScanInput {
    pub fn new(s: &mut Session, paths: &[String]) -> (Self, Vec<String>) {
        let skip = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        // (no table of the library here: this is the session's thread, and the library may hold
        // millions of photos. The scan looks up what it finds)
        let library = std::sync::Arc::new(s.catalog.clone());
        let input = ScanInput {
            probe: s.media.file_probe.clone(),
            skip,
            library,
            cache: std::mem::take(&mut s.import_probes),
            listed: ListedFolders::default(),
        };
        (input, paths.to_vec())
    }

    /// The library's folder, whose data folders a scan never enters ([`crate::walk::keeps_out`]).
    pub(crate) fn skip(&self) -> Option<&Path> {
        self.skip.as_deref()
    }

    /// The library as the scan sees it (shared, for [`crate::sync`], which looks at the same one).
    pub(crate) fn library(&self) -> std::sync::Arc<lightcraft_catalog::Catalog> {
        std::sync::Arc::clone(&self.library)
    }

    /// The probes of earlier scans this input took from the session ([`ScanInput::new`]), to hand back with a
    /// scan's output that probes nothing itself (browsing), so a later import doesn't read those files again.
    pub fn take_probes(&mut self) -> HashMap<String, ProbeInfo> {
        std::mem::take(&mut self.cache)
    }
}

/// What browsing a folder (Local) has to read: the files of `files` the library has no photo at,
/// in the order the view will show them (see [`browse_order`]). Unlike [`scan_with`] nothing is
/// read, so the import that follows adds the photos batch by batch as it reads them, and the first
/// screen of a 3,000-raw wedding shows within a second instead of after every file was read
/// (measured on 2,933 EOS R5 C CR3s: 30.6 s to the first photo before).
pub fn browse_queue(input: &ScanInput, files: Vec<String>, sort: &lightcraft_catalog::Sort) -> Vec<String> {
    browse_queue_until(input, files, sort, &std::sync::atomic::AtomicBool::new(false)).unwrap_or_default()
}

/// [`browse_queue`] that stops reading the files' times or sizes once `cancel` is set (another folder was
/// chosen): `None` then.
pub fn browse_queue_until(
    input: &ScanInput,
    files: Vec<String>,
    sort: &lightcraft_catalog::Sort,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<Vec<String>> {
    let known = library_files(&input.library, &files);
    let mut files: Vec<String> = files.into_iter().filter(|f| !known.contains_key(Path::new(f))).collect();
    browse_order_until(&mut files, sort, cancel).then_some(files)
}

/// The supported files that [`browse_report`] found, without the listing diagnostics.
pub fn browse_files(input: &ScanInput, root: &str, subfolders: bool) -> std::io::Result<Vec<String>> {
    browse_report(input, root, subfolders).map(|report| report.files)
}

/// List the supported, non-hidden files in `root` (Local), including descendants when `subfolders`
/// is set. The library's managed data folders are excluded, as in [`scan_with`]. The report carries
/// skipped links and recursive walk diagnostics. Shallow listings do not count unsupported files.
/// Failure to open `root` is an error.
pub fn browse_report(input: &ScanInput, root: &str, subfolders: bool) -> std::io::Result<Expansion> {
    // one spelling for the folder, and so for its files: `lib/../outside` lists `outside`'s files as
    // the catalog stores them, not as new photos under another name
    let root_path = browse_path(Path::new(root))?;
    let root = root_path.to_string_lossy().to_string();
    // one of the library's data folders, or the library under another name: nothing to browse
    // (the library compared in the root's spelling; a folder that is not there is an error)
    if input.skip.as_deref().is_some_and(|lib| crate::walk::keeps_out(&root_path, &browse_path(lib).unwrap_or_else(|_| lib.to_path_buf()))) {
        std::fs::metadata(&root_path)?;
        return Ok(Expansion::default());
    }
    if subfolders {
        // (the root itself must be there to be walked)
        std::fs::read_dir(&root)?;
        let report = expand_report(std::slice::from_ref(&root), input.skip.as_deref(), crate::walk::Limits::default());
        // If the root vanished before expansion checked it, it was treated as an explicit file.
        if report.files.first() == Some(&root) {
            return Err(std::io::Error::other("folder could not be listed"));
        }
        return Ok(report);
    }
    let mut report = Expansion::default();
    let library = input.skip.as_deref().map(crate::walk::LibraryFolder::new);
    for entry in std::fs::read_dir(&root)? {
        let entry = entry?;
        if crate::walk::is_hidden_entry(&entry) {
            continue;
        }
        let f = entry.path();
        let kind = entry.file_type()?;
        let is_file = if kind.is_symlink() {
            if library.as_ref().is_some_and(|l| l.keeps_file_out(&f)) {
                continue;
            }
            match std::fs::metadata(&f) {
                Ok(target) => target.is_file(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => {
                    report.inaccessible = report.inaccessible.saturating_add(1);
                    false
                }
            }
        } else {
            kind.is_file()
        };
        if is_file && is_supported(&f) {
            report.files.push(f.to_string_lossy().to_string());
        }
    }
    report.files.sort();
    Ok(report)
}

/// The folder `path` names, as one spelling for the view, its listing and the catalog's records:
/// absolute (`.` is the current folder), with `.` and `..` taken out the way the system reads them.
/// Windows takes `..` out by name; elsewhere `link/..` is the folder above where the link points,
/// so a link before a `..` is resolved first. Everything else keeps its spelling (a mapped drive
/// stays a drive letter, a link not followed by `..` stays the link), as the records were made.
///
/// It may read the disk (a link on a stalled network mount can block it): call it off the UI thread.
/// [`browse_spelling`] is the UI's spelling meanwhile.
pub fn browse_path(path: &Path) -> std::io::Result<PathBuf> {
    normalized(path, true)
}

/// [`browse_path`] without reading the disk: `.` and `..` taken out by name. What the view shows
/// until the worker has resolved the folder; the same folder unless a link comes before a `..`
/// (not on Windows, which takes `..` out by name too).
pub fn browse_spelling(path: &Path) -> std::io::Result<PathBuf> {
    normalized(path, false)
}

fn normalized(path: &Path, resolve_links: bool) -> std::io::Result<PathBuf> {
    use std::path::Component;
    // (no disk access: the current folder is the process's)
    let path = std::path::absolute(path)?;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // a link before `..` is left through where it points; a broken one is an error, not
                // its parent folder by name (CodeRabbit on #3577)
                #[cfg(not(windows))]
                if resolve_links && std::fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_symlink()) {
                    out = std::fs::canonicalize(&out)?;
                }
                #[cfg(windows)]
                let _ = resolve_links;
                // (above the root: still the root)
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            c => out.push(c.as_os_str()),
        }
    }
    Ok(out)
}

/// Order `files` the way a view sorted by `sort` will show them, as far as the file system can
/// tell before the files are read: by modification time for the capture date (a camera's file
/// time is its capture time, near enough to fill the first screen first), by name, or by size.
/// New photos share one import time and have no edit time, so the import- and edit-date sorts
/// show them by name. Ties go by name in the view's direction, as the catalog breaks them
/// ([`lightcraft_catalog::Sort::order`]); new photos tie on rating too. Random keeps the given order. Files whose
/// time or size can't be read go last.
pub fn browse_order(files: &mut [String], sort: &lightcraft_catalog::Sort) {
    browse_order_until(files, sort, &std::sync::atomic::AtomicBool::new(false));
}

/// [`browse_order`] that stops reading the files' times or sizes once `cancel` is set: `false` then, and
/// `files` is left as it was.
fn browse_order_until(files: &mut [String], sort: &lightcraft_catalog::Sort, cancel: &std::sync::atomic::AtomicBool) -> bool {
    use lightcraft_catalog::SortKey;
    use lightcraft_catalog::query::cmp_name;
    use std::cmp::Ordering;
    use std::sync::atomic::Ordering::Relaxed;
    let asc = sort.ascending;
    let name = |f: &str| Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let directed = |o: Ordering| if asc { o } else { o.reverse() };
    // `key` per file (`None`: unreadable, last in either direction), then the name, in the view's direction
    let by_key = |files: &mut [String], key: &dyn Fn(&str) -> Option<u64>| {
        let mut keyed: Vec<(Option<u64>, String, String)> = Vec::with_capacity(files.len());
        for f in files.iter() {
            if cancel.load(Relaxed) {
                return false;
            }
            keyed.push((key(f), name(f), f.clone()));
        }
        keyed.sort_by(|a, b| match (a.0, b.0) {
            (Some(x), Some(y)) => directed(x.cmp(&y).then_with(|| cmp_name(&a.1, &b.1))),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => directed(cmp_name(&a.1, &b.1)),
        });
        for (slot, (_, _, f)) in files.iter_mut().zip(keyed) {
            *slot = f;
        }
        true
    };
    match sort.key {
        // files on disk have no Custom Order: like the catalog, it falls back to capture date
        SortKey::CaptureDate | SortKey::Custom => by_key(files, &|f| {
            let t = std::fs::metadata(f).and_then(|m| m.modified()).ok()?;
            // (nanoseconds since the epoch fit a u64 until 2554; earlier times count as the epoch)
            Some(t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)))
        }),
        SortKey::ImportDate | SortKey::EditDate | SortKey::Rating | SortKey::Flag | SortKey::FileName => {
            files.sort_by(|a, b| directed(cmp_name(&name(a), &name(b))));
            !cancel.load(Relaxed)
        }
        SortKey::FileSize => by_key(files, &|f| std::fs::metadata(f).ok().map(|m| m.len())),
        // nothing on disk has been deleted from the library
        SortKey::Random | SortKey::DeleteDate => !cancel.load(Relaxed),
    }
}

/// Find and probe what importing `paths` would add, marking duplicates (by path, or by content
/// against the library and earlier candidates). Nothing is added; the probes are kept for the
/// import that follows.
pub fn scan(s: &mut Session, paths: &[String]) -> Vec<ImportCandidate> {
    scan_report(s, paths).candidates
}

/// [`scan`] keeping what the walks left out. The probes are already kept in the session for the
/// import that follows, so `probes` of the output is empty.
pub fn scan_report(s: &mut Session, paths: &[String]) -> ScanOutput {
    let (input, paths) = ScanInput::new(s, paths);
    let mut out = scan_with(input, &paths, &ScanProgress::default());
    s.import_probes = std::mem::take(&mut out.probes);
    out
}

/// [`scan`] without the session, so it can run on a worker thread. Stops early (returning what it
/// has) when `progress.cancel` is set.
pub fn scan_with(input: ScanInput, paths: &[String], progress: &ScanProgress) -> ScanOutput {
    // (its Cancel leaves the walk to finish: every file is named, and those not read say so)
    walk_and_read(input, paths, progress, &EarlyImport::default(), false)
}

/// [`scan_with`] that turns into an import as soon as `early` is given one ([`EarlyImport::order`]), in the
/// middle of the walk or of the reading. The import goes on from there: the folders listed and the files
/// read so far are not listed or read again, and files are imported while the walk goes on. The output then
/// says `imported`, with what the walk left out. Cancel ends the walk too.
pub fn scan_or_import(input: ScanInput, paths: &[String], progress: &ScanProgress, early: &EarlyImport) -> ScanOutput {
    walk_and_read(input, paths, progress, early, true)
}

fn walk_and_read(mut input: ScanInput, paths: &[String], progress: &ScanProgress, early: &EarlyImport, cancel_ends_walk: bool) -> ScanOutput {
    use std::sync::atomic::Ordering::Relaxed;
    let skip = input.skip.clone();
    let mut running: Option<Running> = None;
    let found = std::cell::RefCell::new(Vec::new());
    let expansion = expand_report_finding(
        paths,
        skip.as_deref(),
        &mut |dir, names, complete, modified| {
            progress.folders_listed.fetch_add(1, Relaxed);
            progress.files_listed.fetch_add(names.iter().filter(|(_, kind)| matches!(kind, crate::walk::EntryKind::File(_))).count(), Relaxed);
            if running.is_none() && early.ordered() {
                running = early.close().map(|mut order| {
                    order.job.cache.extend(input.take_probes());
                    order.job.listed = std::mem::take(&mut input.listed);
                    Running::new(order, progress)
                });
            }
            let listed = running.as_mut().map_or(&mut input.listed, |r| &mut r.order.job.listed);
            listed.note(dir, names, complete, modified);
            running.as_mut().is_none_or(|r| r.add(found.take())) && !(cancel_ends_walk && progress.cancel.load(Relaxed))
        },
        &|f| found.borrow_mut().push(f.to_string_lossy().to_string()),
    );
    drop(found);
    let left_out = |out: ScanOutput| ScanOutput {
        truncated: expansion.truncated,
        unreadable: expansion.unreadable,
        inaccessible: expansion.inaccessible,
        unsupported: expansion.unsupported,
        ..out
    };
    let files = expansion.files;
    let import_rest = |running: Running, files: Vec<String>| {
        // (a total says that the listing is over)
        progress.total.store(files.len().max(1), Relaxed);
        running.finish(files);
        left_out(ScanOutput::of_import())
    };
    if let Some(running) = running {
        return import_rest(running, files);
    }
    // (an order ends the reading here: the import reads the rest as it goes)
    let mut out = scan_files_until(input, files.clone(), progress, Some(&|| early.ordered()));
    // (ordered while the files were read or compared with the library: the review is not needed any more)
    if let Some(mut order) = early.close() {
        order.job.cache.extend(std::mem::take(&mut out.probes));
        order.job.listed = std::mem::take(&mut out.listed);
        return import_rest(Running::new(order, progress), files);
    }
    left_out(out)
}

impl ScanOutput {
    fn of_import() -> Self {
        ScanOutput {
            imported: true,
            candidates: Vec::new(),
            probes: HashMap::new(),
            truncated: false,
            unreadable: 0,
            inaccessible: 0,
            unsupported: 0,
            listed: ListedFolders::default(),
        }
    }
}

/// [`scan_with`] for files that were found already (`paths` expanded, [`super::expand`]). The walks'
/// diagnostics ([`ScanOutput::truncated`] and friends) are left empty: who expanded the paths has
/// them ([`expand_report`](super::files::expand_report)).
pub(crate) fn scan_files(input: ScanInput, files: Vec<String>, progress: &ScanProgress) -> ScanOutput {
    scan_files_until(input, files, progress, None)
}

/// [`scan_files`] that, given `stop`, reads no further file once it says so, as when `progress.cancel` is set (the
/// files not reached count as not probed).
pub(crate) fn scan_files_until(
    mut input: ScanInput,
    files: Vec<String>,
    progress: &ScanProgress,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
) -> ScanOutput {
    use std::sync::atomic::Ordering::Relaxed;
    let mut by_path = library_files(&input.library, &files);
    // a browsed file that was replaced since is not the one its record describes: it is read again like a new file
    // (the record's stored content, kept from the browse, would give the wrong answer against the library), and
    // its candidate still names the record and says it was only browsed, unless the library has that content.
    // Their sizes are looked at together; ✕ while that goes on leaves the files not reached to be read (and so
    // reported as not probed) like the ones after them, never vouched for as the record's own.
    let mut replaced: HashMap<PathBuf, PhotoId> = HashMap::new();
    let browsed: Vec<(&str, u64)> =
        files.iter().filter_map(|f| by_path.get(Path::new(f)).filter(|(_, c, _)| c.local).map(|(_, c, _)| (f.as_str(), c.file_size))).collect();
    for ((f, _), checked) in browsed.iter().zip(browsed_files_changed(&browsed, &progress.cancel)) {
        match checked {
            BrowsedFile::Unchanged => {}
            BrowsedFile::Changed => {
                if let Some((id, ..)) = by_path.remove(Path::new(f)) {
                    replaced.insert(PathBuf::from(f), id);
                }
            }
            BrowsedFile::Unchecked => {
                by_path.remove(Path::new(f));
            }
        }
    }
    let mut todo = Vec::new();
    for file in &files {
        if let Some((id, ..)) = by_path.get(Path::new(file)) {
            if !input.library.photo(*id).is_some_and(|p| p.deleted) {
                continue;
            }
            // Import as new will use the current file, not the trashed record.
            input.cache.remove(file);
        }
        todo.push(file.clone());
    }
    progress.total.store(todo.len(), Relaxed);
    // probes from a preceding `scan` are reused when the file is unchanged (same size); a file that
    // can't be looked at counts as unchanged (✕ set while they are checked: no more round trips to the
    // disk; what is not reached counts as not probed, like the files after it)
    let cached = reusable_probes(&todo, &mut input.cache, &progress.cancel, |seen, info| match seen {
        Seen::At { len, .. } => len == info.file_size,
        Seen::Gone => true,
        Seen::Unchecked => false,
    });
    let missing: Vec<String> = todo.iter().zip(&cached).filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect();
    progress.done.store(todo.len() - missing.len(), Relaxed);
    let read = match stop {
        None => probe_all(input.probe.as_ref(), &missing, &progress.done, &progress.cancel),
        Some(stop) => super::files::probe_until(input.probe.as_ref(), &missing, &progress.done, &|| progress.cancel.load(Relaxed) || stop()),
    };
    let mut fresh = read.into_iter();
    let probed: Vec<Result<ProbeInfo, String>> =
        cached.into_iter().map(|c| c.map(Ok).unwrap_or_else(|| fresh.next().unwrap_or_else(|| Err("not probed".into())))).collect();
    crate::memory::release();
    let mut probes: HashMap<String, Result<ProbeInfo, String>> = todo.into_iter().zip(probed).collect();
    // (who in the library has a content that was probed: asked once the probes are in)
    let probed_hashes = probes
        .values()
        .filter_map(|r| r.as_ref().ok())
        .filter_map(|info| info.content_hash.as_deref())
        // (and the browsed files the library has by path: they are offered unless it has the content too)
        .chain(by_path.values().filter(|(_, c, _)| c.local).filter_map(|(_, _, h)| h.as_deref()));
    let mut seen_hash: HashMap<String, Option<u64>> = library_hashes(&input.library, input.library.photos().filter(|p| !p.local), probed_hashes)
        .into_iter()
        .map(|(h, id)| (h, Some(id.0)))
        .collect();
    let mut out = Vec::with_capacity(files.len());
    let mut kept = HashMap::new();
    // (a content's browsed first copy: its path, until the first file of its own with that content stands in for it)
    let mut browsed_first: HashMap<String, String> = HashMap::new();
    for f in files {
        if let Some((id, c, hash)) = by_path.get(Path::new(&f)) {
            let mut c = c.clone();
            c.name = Path::new(&f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
            if let Some(photo) = input.library.photo(*id)
                && photo.deleted
                && !photo.local
                && !c.local
                && let Some(recorded) = crate::cmd::missing::stored_hash(photo)
            {
                c.restore_refused = match probes.get(&f) {
                    Some(Ok(info)) if info.content_hash.as_deref() == Some(recorded) => None,
                    Some(Ok(info)) if photo.format.eq_ignore_ascii_case("DNG") && info.format.eq_ignore_ascii_case("DNG") => {
                        Some("this DNG could not be verified as the deleted photo's original".into())
                    }
                    Some(Err(e)) => Some(e.clone()),
                    _ => Some("the file at this deleted photo's path has changed".into()),
                };
                if c.restore_refused.is_some() {
                    c.duplicate = None;
                }
            }
            // A stored capture time can be the file date. Read its provenance
            // for the layout example, without preventing a restore on error.
            if let Some(Ok(info)) = probes.remove(&f) {
                c.date_from_file = info.captured.is_none() && info.file_modified.is_some();
                c.captured = info.captured.clone().or_else(|| info.file_modified.clone());
                kept.insert(f.clone(), info);
            }
            // a browsed file the library has the content of (or an earlier file here promotes) is a duplicate
            if c.local
                && let Some(h) = hash
            {
                match seen_hash.get(h) {
                    Some(existing) => {
                        c.duplicate = Some("content".into());
                        c.existing = *existing;
                    }
                    None => {
                        // (the library doesn't have it: a browsed record isn't a library photo, and
                        // the import looks the library up when it runs)
                        seen_hash.insert(h.clone(), None);
                        browsed_first.insert(h.clone(), f.clone());
                    }
                }
            }
            out.push(c);
            continue;
        }
        let name = Path::new(&f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
        let mut c = ImportCandidate { path: f.clone(), name, ..Default::default() };
        match probes.remove(&f) {
            Some(Ok(info)) => {
                (c.format, c.kind, c.width, c.height, c.file_size, c.captured) =
                    (info.format.clone(), info.kind, info.width, info.height, info.file_size, info.captured.clone());
                // as the import will date it (a sidecar's date, when there is one, still wins there)
                c.date_from_file = c.captured.is_none() && info.file_modified.is_some();
                c.captured = c.captured.or_else(|| info.file_modified.clone());
                c.preview_only = info.preview_only.clone();
                if let Some(h) = &info.content_hash {
                    match seen_hash.get(h) {
                        Some(existing) => {
                            c.duplicate = Some("content".into());
                            c.existing = *existing;
                            // (the first copy of a browsed photo that is a file of its own stands in for it when
                            // copying leaves the browsed one out: said once per content; a browsed file doesn't)
                            if existing.is_none() && !replaced.contains_key(Path::new(&f)) {
                                c.browsed_twin = browsed_first.remove(h);
                            }
                        }
                        None => {
                            seen_hash.insert(h.clone(), None);
                        }
                    }
                }
                if let Some(id) = replaced.get(Path::new(&f)) {
                    // still the browsed record's file, as for one that is as browsed: Copy and Move leave it out, and the
                    // first twin of its own stands in for it there
                    c.local = true;
                    if c.duplicate.is_none() {
                        c.existing = Some(id.0);
                        if let Some(h) = &info.content_hash {
                            browsed_first.insert(h.clone(), f.clone());
                        }
                    }
                }
                kept.insert(f, info);
            }
            Some(Err(e)) => c.error = Some(e),
            None => c.error = Some("not probed".into()),
        }
        out.push(c);
    }
    // (the walks' diagnostics are [`scan_with`]'s: these files were found already)
    ScanOutput {
        imported: false,
        candidates: out,
        probes: kept,
        truncated: false,
        unreadable: 0,
        inaccessible: 0,
        unsupported: 0,
        listed: input.listed,
    }
}
