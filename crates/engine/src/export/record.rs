//! What the library's exports wrote (issue #7309): each file's place, the hash of its content, and what it was made from.
//! [`Conflict::Update`](super::Conflict::Update) replaces a file only when this record says that LightCraft wrote it for
//! the same photo, and the file still has the content written then.
//!
//! The record is `exports.jsonl` in the library: one line per export, the last one of a path counts. Losing it costs
//! nothing but that Update leaves the files it named alone. Without a library on disk it lasts as long as the session.

use std::collections::HashMap;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use lightcraft_catalog::PhotoId;
use lightcraft_preview::{Hash128, hash_bytes};
use serde::{Deserialize, Serialize};

use super::place::{Disk, fold_key};

/// The record's file in the library.
pub const FILE: &str = "exports.jsonl";
/// The most exports remembered; the oldest go first.
const KEPT: usize = 50_000;
/// A record longer than this, some 200,000 exports, is shortened to what still counts before more is added.
const SHORTEN_AT: u64 = 64 << 20;
/// The most of a record that is read.
const MAX_READ: u64 = 256 << 20;

/// What an export was made from.
#[derive(Clone, Copy, Debug)]
pub(super) struct MadeFrom {
    /// A hash of everything the files depend on: the edit, the options, the metadata, the original.
    pub hash: Hash128,
    /// The pixels came from the photo's Smart Preview, so the original makes other files.
    pub proxy: bool,
}

impl MadeFrom {
    fn name(self) -> String {
        format!("{}{}", hex(self.hash), if self.proxy { "-smart" } else { "" })
    }
}

/// One export: a file and its sidecars.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Written {
    /// The image, as [`key`] spells it.
    path: String,
    photo: PhotoId,
    /// [`MadeFrom::name`].
    made_from: String,
    /// Each file's name and the hash of its content, the image first.
    files: Vec<(String, String)>,
}

fn hex(hash: Hash128) -> String {
    hash.to_string()
}

fn name_of(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// One spelling for a file's path: its folder as the disk names it, so another way to write the folder finds it too.
fn key(path: &str) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let folder = path.parent().and_then(|dir| std::fs::canonicalize(dir).ok());
    match (folder, path.file_name()) {
        (Some(folder), Some(name)) => folder.join(name),
        _ => path,
    }
    .to_string_lossy()
    .into_owned()
}

impl Written {
    /// The record of `files` (path and content, the image first), written for `photo`.
    pub(super) fn new(photo: PhotoId, made_from: MadeFrom, files: &[(&str, &[u8])]) -> Option<Self> {
        let (path, _) = files.first()?;
        let files = files.iter().map(|(path, bytes)| (name_of(path), hex(hash_bytes(bytes)))).collect();
        Some(Self { path: key(path), photo, made_from: made_from.name(), files })
    }

    /// The record of an export that failed between its files: `written` are there now, the others as the export `before`
    /// left them. It is of nothing the photo could be made from, so it is out of date.
    pub(super) fn unfinished(photo: PhotoId, written: &[(&str, &[u8])], before: Option<&Self>) -> Option<Self> {
        let mut now = Self::new(photo, MadeFrom { hash: Hash128(0), proxy: false }, written)?;
        now.made_from.clear();
        let others = before.into_iter().flat_map(|before| &before.files).filter(|(name, _)| now.files.iter().all(|(new, _)| new != name));
        let others: Vec<_> = others.cloned().collect();
        now.files.extend(others);
        Some(now)
    }

    pub(super) fn is_of(&self, photo: PhotoId) -> bool {
        self.photo == photo
    }

    pub(super) fn made_from(&self, made_from: MadeFrom) -> bool {
        self.made_from == made_from.name()
    }

    /// Whether the file at `path` has the content written then. An export writes files: a link someone put in its place is
    /// theirs, whatever it leads to.
    fn holds(&self, path: &Path) -> bool {
        if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
            return false;
        }
        let name = path.file_name().map(|n| n.to_string_lossy());
        self.files
            .iter()
            .find(|(file, _)| name.as_deref() == Some(file.as_str()))
            .is_some_and(|(_, hash)| crate::import_move::hash_file(path).is_ok_and(|now| hex(now) == *hash))
    }

    /// Whether the file at `path` was written with the content `bytes` and still has it.
    pub(super) fn has(&self, path: &str, bytes: &[u8]) -> bool {
        let (name, hash) = (name_of(path), hex(hash_bytes(bytes)));
        self.files.iter().any(|(file, written)| *file == name && *written == hash) && self.holds(Path::new(path))
    }

    /// Whether nothing else has written any of `files` that are there.
    pub(super) fn untouched(&self, files: &[String]) -> bool {
        files.iter().map(Path::new).all(|path| std::fs::symlink_metadata(path).is_err() || self.holds(path))
    }

    /// Whether every file beside `main` is there as it was written.
    pub(super) fn complete(&self, main: &str) -> bool {
        let folder = Path::new(main).parent().unwrap_or(Path::new(""));
        self.files.iter().all(|(name, _)| self.holds(&folder.join(name)))
    }

    /// Whether `files` (path and content) are what was written then.
    pub(super) fn same_content(&self, files: &[(&str, &[u8])]) -> bool {
        self.files.len() == files.len()
            && self.files.iter().zip(files).all(|((name, hash), (path, bytes))| *name == name_of(path) && *hash == hex(hash_bytes(bytes)))
    }
}

/// Where a library's exports are recorded.
#[derive(Clone, Debug)]
enum Store {
    /// [`FILE`].
    File(PathBuf),
    /// A library that isn't on disk has this for as long as it is open.
    Memory(Arc<Mutex<HashMap<String, Written>>>),
}

impl Default for Store {
    fn default() -> Self {
        Self::Memory(Arc::default())
    }
}

/// The library's exports, as [`Self::read`] found them, and where to record new ones.
#[derive(Clone, Debug, Default)]
pub struct KnownExports {
    store: Store,
    known: Arc<HashMap<String, Written>>,
    /// How much of [`FILE`] that is.
    read_to: u64,
    /// Every file of [`Self::known`] and the photo it is of, by [`fold_key`]. Built when it is first asked for.
    names: Arc<OnceLock<Names>>,
}

type Names = HashMap<String, Vec<(String, PhotoId)>>;

impl KnownExports {
    /// Read the library's record, on the export's own thread: a long one takes a moment.
    pub(super) fn read(mut self) -> Self {
        self.known = Arc::new(match &self.store {
            Store::File(file) => {
                let (all, read_to) = read_and_shorten(file).unwrap_or_else(|e| {
                    log::warn!("{}: {e}; Update leaves the files exported before alone", file.display());
                    Default::default()
                });
                self.read_to = read_to;
                all.into_iter().map(|written| (written.path.clone(), written)).collect()
            }
            Store::Memory(exports) => exports.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        });
        self.names = Arc::default();
        self
    }

    pub(super) fn get(&self, path: &str) -> Option<&Written> {
        self.known.get(&key(path))
    }

    /// The last export of `path`, also one recorded since [`Self::read`]. Only what was added is read, so this is quick.
    pub(super) fn latest(&self, path: &str) -> Option<Written> {
        let path = key(path);
        let newer = match &self.store {
            Store::File(file) => {
                let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
                let added = read(file, self.read_to).map(|(added, _)| added).unwrap_or_else(|e| {
                    log::warn!("{}: {e}; an export made just now may not be seen", file.display());
                    Vec::new()
                });
                added.into_iter().rfind(|written| written.path == path)
            }
            Store::Memory(exports) => exports.lock().unwrap_or_else(PoisonError::into_inner).get(&path).cloned(),
        };
        newer.or_else(|| self.known.get(&path).cloned())
    }

    /// Whether `files` (the image and its sidecars) have a name that an export of another photo than `photo` took: the
    /// image's, or that of a sidecar where there is no image.
    pub(super) fn of_another(&self, files: &[String], disk: Disk<'_>, photo: PhotoId) -> bool {
        let Some((image, sidecars)) = files.split_first() else { return false };
        match self.get(image) {
            Some(written) => !written.is_of(photo),
            None if (disk.exists)(image) => self.took(image, disk, photo),
            None => sidecars.iter().any(|sidecar| self.took(sidecar, disk, photo)),
        }
    }

    /// Whether an export of another photo than `photo` wrote the file at `path`, also under a name in another letter case
    /// or Unicode form that the disk takes for the same.
    fn took(&self, path: &str, disk: Disk<'_>, photo: PhotoId) -> bool {
        let path = key(path);
        let names = self.names.get_or_init(|| {
            let mut names = Names::new();
            for written in self.known.values() {
                let folder = Path::new(&written.path).parent().unwrap_or(Path::new(""));
                for (name, _) in &written.files {
                    let file = folder.join(name).to_string_lossy().into_owned();
                    names.entry(fold_key(&file)).or_default().push((file, written.photo));
                }
            }
            names
        });
        let is = |file: &str| file == path || (disk.same_file)(file, &path);
        names.get(&fold_key(&path)).is_some_and(|files| files.iter().any(|(file, of)| *of != photo && is(file)))
    }

    /// Record `export` in its library as soon as its files are there: another export may write the same ones next, and the
    /// last of a path counts. That is the library the batch was prepared in, whichever is open by now. Not being able to is
    /// no failure of the export: a later Update then leaves these files alone, and says so.
    pub(super) fn save(&self, export: Written) {
        match &self.store {
            Store::File(file) => {
                if let Err(e) = append(file, &[export]) {
                    log::warn!("{}: {e}; Update will leave the files just exported alone", file.display());
                }
            }
            Store::Memory(exports) => {
                exports.lock().unwrap_or_else(PoisonError::into_inner).insert(export.path.clone(), export);
            }
        }
    }
}

/// The exports of a library that isn't on disk, so has no [`FILE`].
#[derive(Debug, Default)]
pub(crate) struct ExportRecord {
    /// The library ([`crate::Session::library_generation`]).
    library: u64,
    exports: Arc<Mutex<HashMap<String, Written>>>,
}

/// The exports in the record at `file` after its first `from` bytes, in the order they were made, and how many lines those
/// are. All of them when it is shorter: it was written again since. A line that can't be read (cut off by a crash) is passed
/// over.
fn read(file: &Path, from: u64) -> std::io::Result<(Vec<Written>, usize)> {
    let mut opened = match std::fs::File::open(file) {
        Ok(opened) => opened,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e),
    };
    if from > 0 && from <= opened.metadata()?.len() {
        opened.seek(SeekFrom::Start(from))?;
    }
    let mut reader = std::io::BufReader::new(opened.take(MAX_READ));
    let (mut order, mut lines, mut line) = (HashMap::new(), 0usize, Vec::new());
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        lines += 1;
        if let Ok(written) = serde_json::from_slice::<Written>(&line) {
            order.insert(written.path.clone(), (lines, written));
        }
    }
    let mut all: Vec<_> = order.into_values().collect();
    all.sort_unstable_by_key(|(line, _)| *line);
    let extra = all.len().saturating_sub(KEPT);
    Ok((all.into_iter().skip(extra).map(|(_, written)| written).collect(), lines))
}

fn to_lines<'a>(exports: impl IntoIterator<Item = &'a Written>) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for written in exports {
        serde_json::to_writer(&mut out, written)?;
        out.push(b'\n');
    }
    Ok(out)
}

/// Held while the record is changed: an export's thread may shorten it as another export is added.
static CHANGING: Mutex<()> = Mutex::new(());

/// [`read`] all of it, and write the record again without what no longer counts when that is most of it. Also returns how
/// long it is.
fn read_and_shorten(file: &Path) -> std::io::Result<(Vec<Written>, u64)> {
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    // (before it is read: what another process adds meanwhile is then read twice, not missed)
    let mut length = std::fs::metadata(file).map_or(0, |m| m.len());
    let (all, lines) = read(file, 0)?;
    if lines > 2 * all.len() + 1000 {
        let short = to_lines(&all)?;
        lightcraft_catalog::safe_file::write_atomic(file, &short)?;
        length = short.len() as u64;
    }
    Ok((all, length))
}

fn append(file: &Path, exports: &[Written]) -> std::io::Result<()> {
    if std::fs::metadata(file).is_ok_and(|m| m.len() > SHORTEN_AT) {
        read_and_shorten(file)?;
    }
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut opened = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    // (a line cut off by a crash ends here, so it spoils no other)
    let mut lines = vec![b'\n'];
    lines.extend(to_lines(exports)?);
    opened.write_all(&lines)
}

impl crate::Session {
    /// The record of the open library's exports.
    pub(super) fn known_exports(&mut self) -> KnownExports {
        let library = self.library_generation();
        if self.export_record.library != library {
            self.export_record = ExportRecord { library, exports: Arc::default() };
        }
        let store = match self.library.as_ref().filter(|l| l.on_disk) {
            Some(l) => Store::File(l.dir.join(FILE)),
            None => Store::Memory(self.export_record.exports.clone()),
        };
        KnownExports { store, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(path: &str, made_from: u128) -> Written {
        Written::new(PhotoId(1), MadeFrom { hash: Hash128(made_from), proxy: false }, &[(path, b"x")]).unwrap()
    }

    /// On a disk that takes `SHOT.xmp` for `shot.xmp`, the names of another photo's export are taken in either spelling.
    #[test]
    fn a_name_in_another_letter_case_is_taken_when_the_disk_says_so() {
        let made_from = MadeFrom { hash: Hash128(1), proxy: false };
        let ours = Written::new(PhotoId(1), made_from, &[("shot.jpg", b"x"), ("shot.xmp", b"y")]).unwrap();
        let known = KnownExports { known: Arc::new([(ours.path.clone(), ours)].into()), ..Default::default() };
        let (one, other): (&dyn Fn(&str, &str) -> bool, &dyn Fn(&str, &str) -> bool) = (&|_, _| true, &|_, _| false);
        let taken = |image: &str, exists: bool, same_file, photo| {
            let files = [image.to_owned(), "SHOT.xmp".to_owned()];
            known.of_another(&files, Disk { publish_new: None, exists: &|_| exists, same_file }, PhotoId(photo))
        };
        assert!(taken("SHOT.png", false, one, 2), "the sidecar's name");
        assert!(taken("SHOT.jpg", true, one, 2), "the image's name");
        assert!(!taken("SHOT.png", false, other, 2), "two files on this disk");
        assert!(!taken("SHOT.png", false, one, 1), "the same photo's");
        assert!(!taken("SHOT.png", true, one, 2), "an image nobody is known to have written");
    }

    #[test]
    fn the_last_export_of_a_path_counts_and_a_cut_line_spoils_no_other() {
        let dir = std::env::temp_dir().join(format!("lc-export-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let _ = std::fs::remove_file(&file);
        append(&file, &[written("a.jpg", 1), written("b.jpg", 1)]).unwrap();
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"{\"path\":\"c").unwrap();
        append(&file, &[written("a.jpg", 2)]).unwrap();
        let (all, lines) = read(&file, 0).unwrap();
        assert_eq!(all, [written("b.jpg", 1), written("a.jpg", 2)]);

        // most of a long record no longer counting, it is written again without that
        append(&file, &vec![written("a.jpg", 3); 1100]).unwrap();
        let (shortened, length) = read_and_shorten(&file).unwrap();
        assert_eq!(shortened, [written("b.jpg", 1), written("a.jpg", 3)]);
        assert!(read(&file, 0).unwrap().1 < lines);
        assert_eq!(read(&file, 0).unwrap().0, shortened);

        // what is added after a read is found from there on
        append(&file, &[written("b.jpg", 4)]).unwrap();
        assert_eq!(read(&file, length).unwrap().0, [written("b.jpg", 4)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
