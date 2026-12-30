//! Whether a photo's move would be refused, asked without moving anything.

use std::cell::Cell;
use std::ffi::OsString;

use super::moves::{OccupiedPackets, move_all_guarded};
use super::{HashSet, MoveFs, Path, RenamePlan, Session};

/// The files as they are, on which no change goes through.
struct Unchanged<'a> {
    files: &'a dyn MoveFs,
    /// A change was asked for: nothing had refused the move until then.
    tried: Cell<bool>,
}

impl Unchanged<'_> {
    fn stop(&self) -> std::io::Result<()> {
        self.tried.set(true);
        Err(std::io::Error::other("nothing is moved"))
    }
}

impl MoveFs for Unchanged<'_> {
    fn exists(&self, p: &Path) -> bool {
        self.files.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.files.is_file(p)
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
        loop {
            // (which photo owns a sidecar that several share depends on which of them move)
            let (shares, displaces, arrives_owning) = self.stem_shares(fs, &moves);
            let before = refused.len();
            for m in &moves {
                let files = Unchanged { files: fs, tried: Cell::new(false) };
                let occupied = OccupiedPackets::Refuse(self.xmp.naming);
                if let Err(e) = move_all_guarded(&files, std::slice::from_ref(m), &shares, &displaces, &arrives_owning, occupied)
                    && !files.tried.get()
                {
                    refused.push((m.0.clone(), e.message));
                }
            }
            if refused.len() == before {
                return refused;
            }
            let stay: HashSet<&str> = refused.iter().map(|(from, _)| from.as_str()).collect();
            moves.retain(|(from, _)| !stay.contains(from.as_str()));
        }
    }
}
