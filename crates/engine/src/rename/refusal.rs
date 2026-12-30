//! Whether a photo's move would be refused, asked without moving anything.

use std::cell::Cell;
use std::ffi::OsString;

use super::fs::{ListedSources, folded_path, is_respelling};
use super::moves::{
    OccupiedPackets, StemShare, StemShares, WantedName, left_behind_message, move_all_guarded, own_sidecars, share_key, share_of,
    sidecar_destination, wanted_destinations,
};
use super::{HashMap, HashSet, MoveFs, Path, PathBuf, RenamePlan, Session, SidecarNaming};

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

/// The photos of `moves` that can't go with the ones before them, each with why: an XMP sidecar of one of the two takes a
/// name that the other needs for a different one, to put it there or to find it.
/// Such photos come from different folders: the paths compare as spelled, as one folder has no two files of one name.
fn sidecar_clashes(moves: &[(String, String)], files: &dyn MoveFs, wanted: impl Fn(&(String, String)) -> Vec<WantedName>) -> Vec<(String, String)> {
    let same = |a: &Path, b: &Path| a == b || matches!((files.packet_version(a), files.packet_version(b)), (Ok(a), Ok(b)) if a == b);
    let mut going = HashMap::<PathBuf, Vec<WantedName>>::new();
    let mut clashes = Vec::new();
    for m in moves {
        let names = wanted(m);
        if let Some(w) =
            names.iter().find(|w| going.get(&w.name).is_some_and(|all| all.iter().any(|o| (o.taken || w.taken) && !same(&o.packet, &w.packet))))
        {
            clashes.push((m.0.clone(), left_behind_message(&m.1, &w.packet, &w.name, true, false)));
        } else {
            for w in names {
                going.entry(w.name.clone()).or_default().push(w);
            }
        }
    }
    clashes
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
    /// each with why: it moves all of them or none, so a command that lets such a photo stay leaves it out first.
    pub(crate) fn refused_file_plans(&self, fs: &dyn MoveFs, plans: &[RenamePlan]) -> Vec<(String, String)> {
        let mut moves: Vec<(String, String)> = plans.iter().filter_map(|plan| Some((plan.from_path.clone()?, plan.to_path.clone()?))).collect();
        let mut refused = Vec::new();
        // (each folder is read once, not for every photo in it)
        let listed = ListedSources::new(fs, &moves);
        loop {
            // (which photo owns a sidecar that several share depends on which of them move)
            let (shares, displaces, arrives_owning) = self.stem_shares(fs, &moves);
            let departing = departing_sidecars(&listed, &moves, &shares);
            let before = refused.len();
            for m in &moves {
                let files = Unchanged { files: &listed, photo: &m.0, departing: &departing, tried: Cell::new(false) };
                let occupied = OccupiedPackets::Refuse(self.xmp.naming);
                if let Err(e) = move_all_guarded(&files, std::slice::from_ref(m), &shares, &displaces, &arrives_owning, occupied)
                    && !files.tried.get()
                {
                    refused.push((m.0.clone(), e.message));
                }
            }
            // (only among the photos that can go: one that stays takes no name)
            if refused.len() == before {
                refused.extend(sidecar_clashes(&moves, &listed, |m| {
                    let share = share_of(&shares, &m.0, &m.1).unwrap_or_default();
                    wanted_destinations(&listed, m, share, self.xmp.naming, arrives_owning.contains(&share_key(&m.0, &m.1)))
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
