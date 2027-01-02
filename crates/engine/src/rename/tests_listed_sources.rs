//! Moving photos out of a folder asks the disk for their sidecars only where a listing of the
//! folder leaves room for one: on a network share each name asked about is a round trip.
use super::*;
use std::cell::Cell;

/// The disk, counting the questions about `.xmp` names and the listings.
struct Counting {
    can_list: bool,
    /// `list_dir` returns every name whatever the budget (an override that breaks the contract).
    ignores_budget: bool,
    xmp_asked: Cell<usize>,
    listings: Cell<usize>,
}

impl Counting {
    fn new(can_list: bool) -> Self {
        Counting { can_list, ignores_budget: false, xmp_asked: Cell::new(0), listings: Cell::new(0) }
    }

    fn ignoring_the_budget() -> Self {
        Counting { ignores_budget: true, ..Counting::new(true) }
    }
}

impl MoveFs for Counting {
    fn exists(&self, p: &Path) -> bool {
        RealFs.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp")) {
            self.xmp_asked.set(self.xmp_asked.get() + 1);
        }
        RealFs.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        RealFs.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        RealFs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        RealFs.respell(a, b)
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        RealFs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        RealFs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        RealFs.stem_sibling(sidecar)
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        self.listings.set(self.listings.get() + 1);
        let budget = if self.ignores_budget { usize::MAX } else { budget };
        if self.can_list { RealFs.list_dir(dir, budget) } else { None }
    }
}

fn scratch(tag: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("lc-listed-sources-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    (from, to)
}

/// `n` photos `p00.jpg`… in `from`, moved to `to` under the same names.
fn moves(from: &Path, to: &Path, n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            let name = format!("p{i:02}.jpg");
            (from.join(&name).to_string_lossy().to_string(), to.join(name).to_string_lossy().to_string())
        })
        .collect()
}

fn names_lower(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_lowercase()).collect();
    v.sort();
    v
}

/// A photo enters through one path, then leaves through another. The sidecars were
/// absent from the source listing when it was made, but are there by the second move.
fn through_alias(from: &Path, to: &Path, alias: &Path, also_leave_alias: bool) {
    let path = |p: PathBuf| p.to_string_lossy().into_owned();
    let mut batch = vec![(path(to.join("start.jpg")), path(alias.join("p00.jpg")))];
    std::fs::write(to.join("start.jpg"), b"picture").unwrap();
    std::fs::write(to.join("start.xmp"), b"stem").unwrap();
    std::fs::write(to.join("start.jpg.XMP"), b"full").unwrap();
    let mut leaving = moves(from, to, LIST_FOLDER_AT);
    if also_leave_alias {
        leaving.extend(moves(alias, to, LIST_FOLDER_AT * 2).into_iter().skip(LIST_FOLDER_AT));
    }
    for (src, _) in leaving.iter().skip(1) {
        std::fs::write(src, b"other").unwrap();
    }
    batch.extend(leaving);
    move_all(&RealFs, &batch).unwrap();
    assert_eq!(std::fs::read(to.join("p00.jpg")).unwrap(), b"picture");
    assert!(names_lower(from).is_empty(), "left behind: {:?}", names_lower(from));
    assert_eq!(std::fs::read(to.join("p00.xmp")).unwrap(), b"stem");
    assert_eq!(std::fs::read(to.join("p00.jpg.XMP")).unwrap(), b"full");
}

#[test]
fn an_alias_used_only_as_a_destination_cannot_hide_arriving_sidecars() {
    let (from, to) = scratch("incoming");
    through_alias(&from, &to, &from.join("..").join("from"), false);
    std::fs::remove_dir_all(from.parent().unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn two_listings_of_a_symlinked_folder_cannot_disagree_on_new_sidecars() {
    let (from, to) = scratch("linked");
    let alias = from.with_file_name("link");
    std::os::unix::fs::symlink(&from, &alias).unwrap();
    through_alias(&from, &to, &alias, true);
    std::fs::remove_dir_all(from.parent().unwrap()).unwrap();
}

/// Given 50 photos in a folder without sidecars, when they are moved, then no sidecar name is
/// asked of the disk (it was eight questions for each photo), and the folder is listed once.
#[test]
fn photos_leaving_a_listed_folder_without_sidecars_ask_the_disk_nothing() {
    let (from, to) = scratch("none");
    for (src, _) in moves(&from, &to, 50) {
        std::fs::write(src, b"x").unwrap();
    }
    let fs = Counting::new(true);
    move_all(&fs, &moves(&from, &to, 50)).unwrap();
    assert_eq!((fs.xmp_asked.get(), fs.listings.get()), (0, 1));
    assert_eq!(names_lower(&to).len(), 50);
    assert!(names_lower(&from).is_empty());
    let _ = std::fs::remove_dir_all(from.parent().unwrap());
}

/// Given sidecars in every case and naming among the photos, when they are moved and moved back
/// (undo), then each goes with its photo each way, and only the photos that have one are asked
/// about.
#[test]
fn sidecars_in_the_listing_move_with_their_photos_and_back() {
    let (from, to) = scratch("cases");
    let all = moves(&from, &to, 12);
    for (src, _) in &all {
        std::fs::write(src, b"x").unwrap();
    }
    // stem and full names, in lower and upper case (the spellings a move looks for)
    for sc in ["p00.xmp", "p01.XMP", "p02.jpg.xmp", "p03.jpg.XMP"] {
        std::fs::write(from.join(sc), b"<x/>").unwrap();
    }
    let before = names_lower(&from);
    let fs = Counting::new(true);
    move_all(&fs, &all).unwrap();
    assert!(names_lower(&from).is_empty(), "everything left, sidecars with their photos: {:?}", names_lower(&from));
    assert_eq!(names_lower(&to), before);
    // (the four photos with a sidecar are asked about; the eight others are not)
    assert!(fs.xmp_asked.get() > 0 && fs.xmp_asked.get() < 12 * 8, "{}", fs.xmp_asked.get());

    let back: Vec<(String, String)> = all.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
    move_all(&fs, &back).unwrap();
    assert_eq!(names_lower(&from), before);
    assert!(names_lower(&to).is_empty());
    let _ = std::fs::remove_dir_all(from.parent().unwrap());
}

/// A folder that can't be listed, and one with too few photos to list, keep the probes: a
/// sidecar there is still moved with its photo.
#[test]
fn a_folder_that_cannot_be_listed_or_is_too_small_is_probed_photo_by_photo() {
    for (can_list, photos) in [(false, 12), (true, LIST_FOLDER_AT - 1)] {
        let (from, to) = scratch("probed");
        let all = moves(&from, &to, photos);
        for (src, _) in &all {
            std::fs::write(src, b"x").unwrap();
        }
        std::fs::write(from.join("p00.XMP"), b"<x/>").unwrap();
        let fs = Counting::new(can_list);
        move_all(&fs, &all).unwrap();
        assert!(names_lower(&to).contains(&"p00.xmp".to_string()), "{can_list} {photos}");
        assert!(fs.xmp_asked.get() >= photos * 4, "each photo is probed: {}", fs.xmp_asked.get());
        assert_eq!(fs.listings.get(), usize::from(can_list && photos >= LIST_FOLDER_AT) + usize::from(!can_list), "{can_list} {photos}");
        let _ = std::fs::remove_dir_all(from.parent().unwrap());
    }
}

/// Given a folder that holds more entries than the listing budget, when its photos are moved,
/// then the folder is not collected (the read stops at the budget) and each photo's sidecar is
/// still probed and moved with it.
#[test]
fn a_folder_past_the_listing_budget_is_not_listed_and_is_probed_photo_by_photo() {
    let (from, to) = scratch("budget");
    let all = moves(&from, &to, 12);
    for (src, _) in &all {
        std::fs::write(src, b"x").unwrap();
    }
    std::fs::write(from.join("p00.XMP"), b"<x/>").unwrap();
    // 13 entries: 12 photos and a sidecar
    assert!(RealFs.list_dir(&from, 12).is_none(), "one entry past the budget");
    assert_eq!(RealFs.list_dir(&from, 13).map(|n| n.len()), Some(13), "a budget of exactly its size lists it");

    let fs = Counting::new(true);
    let listed = ListedSources::with_budget(&fs, &all, 12);
    assert!(listed.folders.borrow().is_empty(), "the folder is past the budget");
    let listed = ListedSources::with_budget(&fs, &all, 13);
    assert_eq!(listed.folders.borrow().len(), 1, "and within it, listed");

    // the move itself goes photo by photo: every photo asks the disk, the sidecar still follows
    let probing = Counting::new(true);
    let listed = ListedSources::with_budget(&probing, &all, 12);
    for (a, b) in &all {
        move_file_with(&listed, a, b).unwrap();
    }
    assert!(probing.xmp_asked.get() >= 12 * 4, "each photo is probed: {}", probing.xmp_asked.get());
    assert!(names_lower(&to).contains(&"p00.xmp".to_string()));
    let _ = std::fs::remove_dir_all(from.parent().unwrap());
}

/// Given a `list_dir` override that returns more names than the budget it was given (the trait
/// documents `None` then), when the listing is collected, then the folder is skipped: the budget
/// neither underflows nor wraps, and the photos' sidecars are probed one by one as before.
#[test]
fn a_listing_larger_than_its_budget_is_skipped_not_counted_below_zero() {
    let (from, to) = scratch("overlist");
    let all = moves(&from, &to, 12);
    for (src, _) in &all {
        std::fs::write(src, b"x").unwrap();
    }
    std::fs::write(from.join("p00.XMP"), b"<x/>").unwrap();

    let fs = Counting::ignoring_the_budget();
    let listed = ListedSources::with_budget(&fs, &all, 5);
    assert_eq!(fs.listings.get(), 1, "the folder was asked for");
    assert!(listed.folders.borrow().is_empty(), "13 names against a budget of 5: not trusted");

    for (a, b) in &all {
        move_file_with(&listed, a, b).unwrap();
    }
    assert!(names_lower(&to).contains(&"p00.xmp".to_string()), "the sidecar still follows its photo");
    let _ = std::fs::remove_dir_all(from.parent().unwrap());
}

/// A case-insensitive model volume that counts folder reads (`listed` and `list_dir`). With `keeps_spelling`, a
/// one-step respelling answers "done" and changes nothing, as Linux does on a FAT or exFAT volume. The first
/// reading of the folder that asks about `unreadable_once` fails.
struct CountingModel {
    fs: super::tests::FakeFs,
    keeps_spelling: bool,
    reads: Cell<usize>,
    unreadable_once: std::cell::RefCell<Option<String>>,
}

impl MoveFs for CountingModel {
    fn exists(&self, p: &Path) -> bool {
        self.fs.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.fs.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.fs.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.rename_no_replace(a, b)
    }
    fn respell(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.respell(a, b)
    }
    fn respell_unchecked(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.keeps_spelling { Ok(()) } else { self.fs.respell(a, b) }
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.fs.copy_no_replace(a, b)
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.fs.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        self.reads.set(self.reads.get() + 1);
        self.fs.stem_sibling(sidecar)
    }
    fn listed(&self, p: &Path) -> bool {
        self.reads.set(self.reads.get() + 1);
        self.fs.listed(p)
    }
    fn listed_seen(&self, p: &Path) -> Option<bool> {
        let mut unreadable = self.unreadable_once.borrow_mut();
        if unreadable.as_deref() == Some(&*p.to_string_lossy().replace('\\', "/")) {
            *unreadable = None;
            self.reads.set(self.reads.get() + 1);
            return None;
        }
        Some(self.listed(p))
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        self.reads.set(self.reads.get() + 1);
        let dir = format!("{}/", dir.to_string_lossy().replace('\\', "/"));
        let names: Vec<_> =
            self.fs.listing().into_iter().filter_map(|(p, _)| p.strip_prefix(&dir).filter(|n| !n.contains('/')).map(Into::into)).collect();
        (names.len() <= budget).then_some(names)
    }
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        self.fs.packet_version(path)
    }
}

/// 24 photos `/m/IMG_00.JPG`… with their sidecars `IMG_00.xmp`…, each renamed to its lower-case spelling.
fn case_only_batch(keeps_spelling: bool) -> (CountingModel, Vec<(String, String)>) {
    let names: Vec<String> = (0..24).map(|i| format!("IMG_{i:02}")).collect();
    let files: Vec<(String, &str)> = names.iter().flat_map(|n| [(format!("/m/{n}.JPG"), "photo"), (format!("/m/{n}.xmp"), "<x/>")]).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), *c)).collect();
    let fs = super::tests::FakeFs::new(true, &files);
    let moves = names.iter().map(|n| (format!("/m/{n}.JPG"), format!("/m/{}.jpg", n.to_lowercase()))).collect();
    (CountingModel { fs, keeps_spelling, reads: Cell::new(0), unreadable_once: Default::default() }, moves)
}

/// Respell the model file at `from` as `to`, as the volume had it before the batch.
fn spelled_on_disk(fs: &CountingModel, from: &str, to: &str) {
    let mut files = fs.fs.files.borrow_mut();
    let Some(entry) = files.iter_mut().find(|(p, _)| p == from) else { panic!("no {from}") };
    entry.0 = to.to_string();
}

/// Given a batch that only changes the letter case of photos (and their sidecars) in one folder of a
/// case-insensitive volume, when it runs, then the folder is read a few times in all, not once or more for
/// each photo: the uppercase sidecar checks are answered from the batch's listing, and the check that the
/// host took a new spelling stops once it has seen it take in that folder (issue #5849).
#[test]
fn a_case_only_batch_reads_its_folder_a_bounded_number_of_times() {
    let (fs, moves) = case_only_batch(false);
    move_all(&fs, &moves).unwrap();
    let listing = fs.fs.listing();
    assert!(listing.iter().all(|(p, _)| p == &p.to_lowercase()), "every photo and sidecar took the new spelling: {listing:?}");
    assert_eq!(listing.len(), 2 * moves.len());
    assert!(fs.reads.get() < moves.len() / 4, "{} folder reads for {} photos", fs.reads.get(), moves.len());
}

/// Given a volume that keeps the old spelling after a one-step respelling (FAT or exFAT on Linux), when a
/// case-only batch runs, then every file still takes the new spelling in two steps, and each respelling is
/// checked: the folder never counts as one that changes case in place.
#[test]
fn a_volume_that_keeps_the_old_spelling_is_checked_at_every_respelling() {
    let (fs, moves) = case_only_batch(true);
    move_all(&fs, &moves).unwrap();
    let listing = fs.fs.listing();
    assert!(listing.iter().all(|(p, _)| p == &p.to_lowercase()), "{listing:?}");
    assert!(!listing.iter().any(|(p, _)| p.contains("lc-respell")), "no temporary name stays: {listing:?}");
    assert!(fs.reads.get() >= 2 * moves.len(), "each photo's and sidecar's respelling is checked: {} reads", fs.reads.get());
}

/// Given a volume that keeps the old spelling after a one-step respelling, and a first photo whose file already has
/// its new spelling on disk, when a case-only batch runs, then that rename (which changes nothing) doesn't count as
/// a respelling seen to take: every later photo still takes its new spelling.
#[test]
fn a_destination_already_spelled_so_does_not_count_as_a_respelling_that_took() {
    let (fs, moves) = case_only_batch(true);
    spelled_on_disk(&fs, "/m/IMG_00.JPG", "/m/img_00.jpg");
    move_all(&fs, &moves).unwrap();
    let listing = fs.fs.listing();
    assert!(listing.iter().all(|(p, _)| p == &p.to_lowercase()), "{listing:?}");
}

/// Given a volume that keeps the old spelling after a one-step respelling, when the folder can't be read just after
/// the first photo's rename, then that unknown answer doesn't count as a respelling seen to take: every later photo
/// still takes its new spelling.
#[test]
fn a_folder_that_could_not_be_read_does_not_count_as_a_respelling_that_took() {
    let (fs, moves) = case_only_batch(true);
    *fs.unreadable_once.borrow_mut() = Some("/m/img_00.jpg".into());
    move_all(&fs, &moves).unwrap();
    let listing = fs.fs.listing();
    let later: Vec<_> = listing.iter().filter(|(p, _)| !p.to_lowercase().starts_with("/m/img_00.")).collect();
    assert!(later.iter().all(|(p, _)| p == &p.to_lowercase()), "{later:?}");
}

/// Given a case-insensitive volume where a photo's sidecar is spelled `IMG_00.XMP`, when the photo's letter case
/// changes (its sidecar moves under one spelling, then again under the other), then the batch's listing still
/// agrees with the folder about which spellings are there.
#[test]
fn the_listing_follows_a_sidecar_that_moves_under_its_other_spelling() {
    let (fs, moves) = case_only_batch(false);
    spelled_on_disk(&fs, "/m/IMG_00.xmp", "/m/IMG_00.XMP");
    let listed = ListedSources::new(&fs, &moves);
    move_file_with(&listed, &moves[0].0, &moves[0].1).unwrap();
    for name in ["IMG_00.XMP", "IMG_00.xmp", "img_00.XMP", "img_00.xmp"] {
        let p = Path::new("/m").join(name);
        assert_eq!(listed.listed(&p), fs.fs.listed(&p), "{name}: {:?}", fs.fs.listing());
    }
}

/// Given a case-insensitive volume where every photo's sidecar is spelled `.XMP`, when a case-only batch runs (each
/// sidecar moving under one spelling, then again under the other), then the folder is still read a few times in
/// all: a sidecar moving under its alias drops only that name's spellings from the listing.
#[test]
fn uppercase_sidecars_moving_under_their_alias_keep_the_folder_reads_bounded() {
    let (fs, moves) = case_only_batch(false);
    for i in 0..moves.len() {
        spelled_on_disk(&fs, &format!("/m/IMG_{i:02}.xmp"), &format!("/m/IMG_{i:02}.XMP"));
    }
    move_all(&fs, &moves).unwrap();
    let listing = fs.fs.listing();
    assert!(listing.iter().all(|(p, _)| p.starts_with("/m/img_")), "every photo and sidecar took the new spelling: {listing:?}");
    assert!(fs.reads.get() < moves.len() / 4, "{} folder reads for {} photos", fs.reads.get(), moves.len());
}

/// Issue #7550: in a listed folder (>= `LIST_FOLDER_AT` photos), `.Xmp` and recased full-name
/// sidecars move with their photos and return on undo while photos without sidecars still skip
/// per-file disk probes.
#[test]
fn listed_folder_carries_titlecase_and_recased_extension_sidecars() {
    let (from, to) = scratch("7550-listed");
    let all = moves(&from, &to, 12);
    for (src, _) in &all {
        std::fs::write(src, b"x").unwrap();
    }
    for sc in ["p00.Xmp", "p01.JPG.xmp", "p02.JPG.Xmp"] {
        std::fs::write(from.join(sc), b"<x/>").unwrap();
    }
    let before = names_lower(&from);
    let fs = Counting::new(true);
    move_all(&fs, &all).unwrap();
    assert!(names_lower(&from).is_empty(), "left behind: {:?}", names_lower(&from));
    assert_eq!(names_lower(&to), before);
    for sc in ["p00.Xmp", "p01.JPG.xmp", "p02.JPG.Xmp"] {
        assert!(RealFs.listed(&to.join(sc)), "expected exact spelling {sc} in {to:?}");
    }
    assert_eq!(fs.listings.get(), 1);
    let back: Vec<(String, String)> = all.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
    move_all(&fs, &back).unwrap();
    assert!(names_lower(&to).is_empty());
    for sc in ["p00.Xmp", "p01.JPG.xmp", "p02.JPG.Xmp"] {
        assert!(RealFs.listed(&from.join(sc)), "undo restores exact spelling {sc}");
    }
    let _ = std::fs::remove_dir_all(from.parent().unwrap());
}
