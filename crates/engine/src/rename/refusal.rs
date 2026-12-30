//! Whether a photo's move would be refused, asked without moving anything.

use std::cell::Cell;
use std::ffi::OsString;

use super::fs::{ListedSources, folded_path, is_respelling};
use super::moves::{
    OccupiedPackets, StemShare, StemShares, WantedName, left_behind_message, move_all_guarded, own_sidecars, present_packets, share_key, share_of,
    sidecar_destination, wanted_destinations,
};
use super::{HashMap, HashSet, MoveFs, Path, PathBuf, PhotoId, RenamePlan, Session, SidecarNaming};

/// Sidecars that leave, by [`folded_path`], each with its photo. (Two that differ in case can be two files.)
type Departing<'m> = HashMap<String, Vec<(PathBuf, &'m str)>>;

/// The files as they are, on which no change goes through.
struct Unchanged<'a> {
    files: &'a dyn MoveFs,
    /// The photo asked about, and the sidecars that go with other photos of the batch: its move waits until they are gone.
    photo: &'a str,
    departing: &'a Departing<'a>,
    /// A change was asked for: nothing had refused the move until then.
    tried: Cell<bool>,
}

impl Unchanged<'_> {
    fn stop(&self) -> std::io::Result<()> {
        self.tried.set(true);
        Err(std::io::Error::other("nothing is moved"))
    }

    fn departs(&self, p: &Path) -> bool {
        departs_before(self.files, self.departing, p, self.photo)
    }
}

/// Whether the file `p` leaves with another photo than `photo`.
fn departs_before(files: &dyn MoveFs, departing: &Departing<'_>, p: &Path, photo: &str) -> bool {
    if departing.is_empty() {
        return false;
    }
    let alike = departing.get(&folded_path(&p.to_string_lossy()));
    alike.is_some_and(|all| all.iter().any(|(sidecar, of)| *of != photo && files.same_file(sidecar, p)))
}

/// The sidecars that `moves` take out of a folder that some of them lead to, each with its photo.
fn departing_sidecars<'m>(files: &ListedSources<'_>, moves: &'m [(String, String)], shares: &StemShares) -> Departing<'m> {
    let into: HashSet<&Path> = moves.iter().filter_map(|(_, to)| Path::new(to).parent()).collect();
    let leaving: HashSet<&Path> = moves.iter().map(|(from, _)| Path::new(from)).collect();
    let mut asked = Vec::new();
    for (from, to) in moves.iter().filter(|(from, _)| Path::new(from).parent().is_some_and(|dir| into.contains(dir))) {
        let share = share_of(shares, from, to).unwrap_or_default();
        for (sidecar, naming, upper) in own_sidecars(files, from, share, &HashMap::new()) {
            // (one that another photo there still uses is copied, unless the library says that it is this photo's)
            let copied = naming == SidecarNaming::Stem
                && !matches!(share, StemShare::Owner | StemShare::Demoted)
                && files.staying_photo(Path::new(from), &leaving);
            if !copied {
                asked.push((sidecar, sidecar_destination(to, share, naming, upper).1, from.as_str()));
            }
        }
    }
    // One whose place is taken stays, unless what is there leaves first: that can be the next one of a chain.
    let mut departing = Departing::new();
    loop {
        let before = asked.len();
        asked.retain(|(sidecar, there, photo)| {
            let goes = !files.exists(there) || is_respelling(files, sidecar, there) || departs_before(files, &departing, there, photo);
            if goes {
                departing.entry(folded_path(&sidecar.to_string_lossy())).or_default().push((sidecar.clone(), *photo));
            }
            !goes
        });
        if asked.len() == before {
            return departing;
        }
    }
}

/// Where folders are, whatever links lead to them.
#[derive(Default)]
pub(crate) struct Folders(HashMap<PathBuf, PathBuf>);

impl Folders {
    /// `path` in the folder it is really in. As spelled when that can't be told.
    pub(crate) fn place(&mut self, path: &Path) -> PathBuf {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return path.to_owned() };
        if !self.0.contains_key(dir) {
            // (a folder still to be made is in one that is there)
            let to_make = || Some(dir.parent()?.canonicalize().ok()?.join(dir.file_name()?));
            let real = dir.canonicalize().ok().or_else(to_make).unwrap_or_else(|| dir.to_owned());
            self.0.insert(dir.to_owned(), real);
        }
        self.0.get(dir).map_or_else(|| path.to_owned(), |real| real.join(name))
    }
}

/// The photos of `moves` that can't go with the ones before them, each with why: an XMP sidecar of one of the two takes a
/// name that the other needs for a different one, to put it there or to find it.
/// Such photos come from different folders, which can lead to one: the paths compare by where they are, with the names as
/// spelled, as one folder has no two files of one name.
fn sidecar_clashes(moves: &[(String, String)], files: &dyn MoveFs, wanted: impl Fn(&(String, String)) -> Vec<WantedName>) -> Vec<(String, String)> {
    let same = |a: &Path, b: &Path| a == b || matches!((files.packet_version(a), files.packet_version(b)), (Ok(a), Ok(b)) if a == b);
    let mut going = HashMap::<PathBuf, Vec<WantedName>>::new();
    let mut clashes = Vec::new();
    let mut folders = Folders::default();
    for m in moves {
        let names: Vec<(PathBuf, WantedName)> = wanted(m).into_iter().map(|w| (folders.place(&w.name), w)).collect();
        if let Some((_, w)) = names
            .iter()
            .find(|(place, w)| going.get(place).is_some_and(|all| all.iter().any(|o| (o.taken || w.taken) && !same(&o.packet, &w.packet))))
        {
            clashes.push((m.0.clone(), left_behind_message(&m.1, &w.packet, &w.name, true, false)));
        } else {
            for (place, w) in names {
                going.entry(place).or_default().push(w);
            }
        }
    }
    clashes
}

/// The `.xmp` names, lower-cased, in the folders that photos go to. `None` for a folder whose names don't tell: each file
/// there is asked for.
#[derive(Default)]
struct XmpNames(HashMap<PathBuf, Option<HashSet<String>>>);

impl XmpNames {
    /// Whether `p` may be there: false only when it surely isn't.
    fn may_hold(&mut self, files: &dyn MoveFs, p: &Path) -> bool {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|name| name.to_str())) else { return true };
        if !self.0.contains_key(dir) {
            let names = if files.exists(dir) {
                files.list_dir(dir, crate::walk::MAX_ENTRIES).and_then(|names| {
                    // (another name than ASCII can be spelled in more ways than its case)
                    let names = names.iter().map(|n| n.to_str().filter(|n| n.is_ascii()).map(str::to_ascii_lowercase));
                    names.collect::<Option<HashSet<String>>>()
                })
            } else {
                Some(HashSet::new())
            };
            self.0.insert(dir.to_owned(), names.map(|names| names.into_iter().filter(|n| n.ends_with(".xmp")).collect()));
        }
        self.0.get(dir).and_then(Option::as_ref).is_none_or(|names| names.contains(&name.to_ascii_lowercase()))
    }
}

/// Whether `path` is a link that leads to its file only from the folder it is in.
pub(crate) fn relative_link(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) && std::fs::read_link(path).is_ok_and(|target| target.is_relative())
}

/// Why the photo of the move `(from, to)` would not keep its metadata, though nothing is in the way of its files: it reads a
/// sidecar under a name the move doesn't take along, or would read one that is at the new place already, which undo would
/// then take back with it. `owns_stem_there`: it owns the stem sidecar of its stem at the new place.
fn sidecar_mixup(
    files: &Unchanged<'_>,
    there: &mut XmpNames,
    (from, to): &(String, String),
    share: StemShare,
    naming: SidecarNaming,
    owns_stem_there: bool,
) -> Option<String> {
    let own = own_sidecars(files, from, share, &HashMap::new());
    if let Some((link, ..)) = own.iter().find(|(sidecar, ..)| relative_link(sidecar)) {
        return Some(format!("its XMP sidecar {} is a link that would lead nowhere from another folder", link.display()));
    }
    let going = present_packets(files, &own, naming);
    let lookup = |owns_stem| crate::sidecar::SidecarLookup { naming, owns_stem, region_frame: Default::default() };
    let owns_stem = !matches!(share, StemShare::Sibling | StemShare::Promoted | StemShare::UncopiedAlone);
    // (one file answers to several spellings where case doesn't count)
    let stays = |p: &PathBuf| files.is_file(p) && !going.iter().any(|(sidecar, ..)| sidecar == p || files.same_file(sidecar, p));
    if let Some(left) = lookup(owns_stem).candidates(from).find(stays) {
        let name = crate::sidecar::sidecar_path(from, naming);
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        return Some(format!("its XMP sidecar {} would stay behind: only one named {name} moves with it", left.display()));
    }
    let placed: Vec<PathBuf> = going.iter().map(|(_, kind, upper)| sidecar_destination(to, share, *kind, *upper).1).collect();
    let owns_stem_there = owns_stem_there && !matches!(share, StemShare::Demoted | StemShare::DemotedAlone);
    let taken_for_its_own = lookup(owns_stem_there)
        .candidates(to)
        .find(|p| there.may_hold(files, p) && files.is_file(p) && !placed.iter().any(|sidecar| sidecar == p || files.same_file(sidecar, p)))?;
    Some(format!("{} is there already and would be taken for its XMP sidecar", taken_for_its_own.display()))
}

impl MoveFs for Unchanged<'_> {
    fn exists(&self, p: &Path) -> bool {
        !self.departs(p) && self.files.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        !self.departs(p) && self.files.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.files.same_file(a, b)
    }
    fn rename_no_replace(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        self.stop()
    }
    fn respell(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        self.stop()
    }
    fn copy_no_replace(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        self.stop()
    }
    fn remove_file(&self, _: &Path) -> std::io::Result<()> {
        self.stop()
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        self.files.stem_sibling(sidecar)
    }
    fn listed(&self, p: &Path) -> bool {
        self.files.listed(p)
    }
    fn listed_seen(&self, p: &Path) -> Option<bool> {
        self.files.listed_seen(p)
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<OsString>> {
        self.files.list_dir(dir, budget)
    }
}

impl Session {
    /// The files of `plans` whose move [`Session::apply_file_plans`] would refuse for a file or an XMP sidecar in its way,
    /// each with why: it moves all of them or none, so a command that lets such a photo stay leaves it out first. Also the
    /// ones that would lose their sidecar or take on another ([`sidecar_mixup`]), which it doesn't refuse.
    pub(crate) fn refused_file_plans(&self, fs: &dyn MoveFs, plans: &[RenamePlan]) -> Vec<(String, String)> {
        let mut moves: Vec<(String, String)> = plans.iter().filter_map(|plan| Some((plan.from_path.clone()?, plan.to_path.clone()?))).collect();
        let mut refused = Vec::new();
        // (each folder is read once, not for every photo in it)
        let listed = ListedSources::new(fs, &moves);
        let mut there = XmpNames::default();
        let kinds: HashMap<&str, lightcraft_catalog::MediaKind> =
            plans.iter().filter_map(|plan| Some((plan.from_path.as_deref()?, self.catalog.photo(PhotoId(plan.id))?.kind))).collect();
        loop {
            // (which photo owns a sidecar that several share depends on which of them move)
            let (shares, displaces, arrives_owning) = self.stem_shares(fs, &moves);
            let departing = departing_sidecars(&listed, &moves, &shares);
            // (`arrives_owning` says it only for a library that names sidecars after the stem)
            let owners = (self.xmp.naming == SidecarNaming::Full).then(|| {
                let leaving: HashSet<&str> = moves.iter().map(|(from, _)| from.as_str()).collect();
                let arriving = moves.iter().filter_map(|(from, to)| Some((to.as_str(), *kinds.get(from.as_str())?)));
                crate::sidecar::ImportStems::for_moves(Some(&self.catalog), arriving, &leaving)
            });
            // (whether the photo of a move owns the stem sidecar of its stem at the new place)
            let owns_stem_there =
                |m: &(String, String)| owners.as_ref().map_or_else(|| arrives_owning.contains(&share_key(&m.0, &m.1)), |stems| stems.owns(&m.1));
            let before = refused.len();
            for m in &moves {
                let files = Unchanged { files: &listed, photo: &m.0, departing: &departing, tried: Cell::new(false) };
                let occupied = OccupiedPackets::Refuse(self.xmp.naming);
                if let Err(e) = move_all_guarded(&files, std::slice::from_ref(m), &shares, &displaces, &arrives_owning, occupied)
                    && !files.tried.get()
                {
                    refused.push((m.0.clone(), e.message));
                    continue;
                }
                let share = share_of(&shares, &m.0, &m.1).unwrap_or_default();
                if let Some(why) = sidecar_mixup(&files, &mut there, m, share, self.xmp.naming, owns_stem_there(m)) {
                    refused.push((m.0.clone(), why));
                }
            }
            // (only among the photos that can go: one that stays takes no name)
            if refused.len() == before {
                refused.extend(sidecar_clashes(&moves, &listed, |m| {
                    let share = share_of(&shares, &m.0, &m.1).unwrap_or_default();
                    let mut names = wanted_destinations(&listed, m, share, self.xmp.naming, arrives_owning.contains(&share_key(&m.0, &m.1)));
                    if names.is_empty() {
                        // (it has no sidecar, and would take one that gets a name it looks for as its own)
                        let lookup = crate::sidecar::SidecarLookup {
                            naming: self.xmp.naming,
                            owns_stem: owns_stem_there(m),
                            region_frame: Default::default(),
                        };
                        names.extend(lookup.candidates(&m.1).map(|name| WantedName { name, packet: PathBuf::new(), taken: false }));
                    }
                    names
                }));
            }
            if refused.len() == before {
                return refused;
            }
            let stay: HashSet<&str> = refused.iter().map(|(from, _)| from.as_str()).collect();
            moves.retain(|(from, _)| !stay.contains(from.as_str()));
        }
    }
}
