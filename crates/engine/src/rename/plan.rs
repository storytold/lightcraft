use super::fs::{ListedSources, MoveFs, RealFs, folded_path, one_entry_respelled};
use super::moves::{
    BatchMoveError, OccupiedPackets, SidecarDestinations, StemShare, StemShares, completed_destinations, has_stem_packet, move_all_guarded,
    other_file_of_stem, rest_after_move_back, reverse_completed, set_file_ops_to, share_key,
};
use super::sidecar::{PacketRead, PacketVersion, SidecarMove, retry_sidecars, retry_sidecars_for_paths};
use super::tokens::{expand, split_ext};
use super::{
    CatalogError, CompletedMove, EngineError, HashMap, HashSet, Op, Path, PathBuf, Photo, PhotoId, RenamePlan, Result, Session, SidecarNaming, Source,
};

pub(crate) struct MovingSidecarRead<'a> {
    photo: std::sync::Arc<Photo>,
    known: KnownBy,
    ending: crate::sidecar::SidecarEnding,
    source: PathBuf,
    destination: &'a str,
}

/// Which of a photo's sidecars one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KnownBy {
    /// The one that the photo's record names as last read.
    Read,
    /// The other one that the record names, as read before that.
    Before,
    /// One that a search saw ([`crate::sidecar::FoundSidecar`]). The catalog can record a read or save of the
    /// photo's other sidecar while this observation is pending.
    Found,
    /// The other one that the record names, as saved.
    Saved,
}

/// The read record ([`Photo::sidecar_read_profile`]) that an op gives each photo it gives one.
pub(crate) type SidecarRecords = HashMap<PhotoId, Option<String>>;

pub(crate) fn sidecar_records(op: &Op) -> SidecarRecords {
    let mut records = HashMap::new();
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::Batch { ops } => pending.extend(ops.iter().rev()),
            Op::SetSidecarReadProfile { id, profile } => {
                records.insert(*id, profile.clone());
            }
            _ => {}
        }
    }
    records
}

/// The photos among `ids` a rename handles, in order: photos sharing one file (virtual copies)
/// rename once. No file-system calls.
pub fn rename_photos(cat: &lightcraft_catalog::Catalog, ids: &[PhotoId]) -> Vec<std::sync::Arc<Photo>> {
    let mut seen_paths: HashSet<String> = HashSet::new();
    ids.iter()
        .filter_map(|id| cat.photo(*id))
        .filter(|p| match &p.source {
            Source::File { path } => seen_paths.insert(path.clone()),
            _ => true,
        })
        .cloned()
        .collect()
}

/// [`Session::plan_rename`] for [`rename_photos`], with the "is this name taken on disk?" check
/// supplied: the Rename dialog plans its preview on a worker thread (a check can block on a slow
/// drive). Whether a case-only change names this very file is decided on the disk.
pub fn plan_rename_photos(photos: &[std::sync::Arc<Photo>], template: &str, start: usize, exists: &dyn Fn(&str) -> bool) -> Vec<RenamePlan> {
    plan_rename_core(photos, template, start, &|p| exists(&p.to_string_lossy()), &|a, b| RealFs.same_file(a, b))
}

/// Plan renaming `photos`: `exists` says whether something answers to a path, `same_file` whether
/// two spellings name one file (see [`MoveFs`]).
pub(super) fn plan_rename_core(
    photos: &[std::sync::Arc<Photo>],
    template: &str,
    start: usize,
    exists: &dyn Fn(&Path) -> bool,
    same_file: &dyn Fn(&Path, &Path) -> bool,
) -> Vec<RenamePlan> {
    let mut taken: HashSet<String> = HashSet::new(); // lower-case target paths/names claimed in this batch
    // Per first-choice target: how many leading suffixes are all claimed in this batch (`taken` only grows), so the
    // next photo with the same first choice starts after them instead of rebuilding each one.
    let mut claimed_prefix: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for (i, p) in photos.iter().enumerate() {
        let seq = start.saturating_add(i);
        let want = expand(template, p, seq);
        let (stem, ext) = split_ext(&want);
        let (stem, ext) = (stem.to_string(), ext.to_string());
        let candidate = |k: usize| {
            if k == 0 {
                want.clone()
            } else if ext.is_empty() {
                format!("{stem}-{k}")
            } else {
                format!("{stem}-{k}.{ext}")
            }
        };
        let (to, to_path) = match &p.source {
            Source::File { path } => {
                let dir = Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default();
                let base = folded_path(&dir.join(&want).to_string_lossy());
                let mut k = claimed_prefix.get(&base).copied().unwrap_or(0);
                let mut all_taken = true;
                loop {
                    let name = candidate(k);
                    let tp = dir.join(&name).to_string_lossy().to_string();
                    let key = folded_path(&tp);
                    // this very file, maybe spelled differently (case-insensitive volume)? By
                    // identity: on a case-sensitive volume `img_1.jpg` may be another photo
                    let (from, to) = (Path::new(path), Path::new(&tp));
                    let same = from == to || (key == folded_path(path) && exists(to) && same_file(from, to));
                    // free: not claimed in this batch and not on disk (unless it is this very file).
                    // A file this batch moves away still counts as taken: simple and safe.
                    let claimed = taken.contains(&key);
                    if !claimed && (same || !exists(to)) {
                        taken.insert(key);
                        if all_taken {
                            claimed_prefix.insert(base, k + 1);
                        }
                        break (name, Some(tp));
                    }
                    all_taken &= claimed;
                    k += 1;
                }
            }
            Source::Demo { .. } => {
                let base = format!("demo:{}", want.to_lowercase());
                let mut k = claimed_prefix.get(&base).copied().unwrap_or(0);
                loop {
                    let name = candidate(k);
                    if taken.insert(format!("demo:{}", name.to_lowercase())) {
                        claimed_prefix.insert(base, k + 1); // (every candidate before it was claimed: nothing but `taken` rejects a demo name)
                        break (name, None);
                    }
                    k += 1;
                }
            }
        };
        let from_path = match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        };
        out.push(RenamePlan { id: p.id.0, from: p.file_name.clone(), to, from_path, to_path });
    }
    out
}

impl Session {
    /// Plan renaming `ids` with `template` (sequence numbers from `start`), resolving collisions.
    pub fn plan_rename(&self, ids: &[PhotoId], template: &str, start: usize) -> Vec<RenamePlan> {
        self.plan_rename_with(&RealFs, ids, template, start)
    }

    /// [`Session::plan_rename`] on the file system `fs`.
    pub(crate) fn plan_rename_with(&self, fs: &dyn MoveFs, ids: &[PhotoId], template: &str, start: usize) -> Vec<RenamePlan> {
        plan_rename_core(&rename_photos(&self.catalog, ids), template, start, &|p| fs.exists(p), &|a, b| fs.same_file(a, b))
    }

    /// Carry out `plans`: move the files (rolled back on failure), then commit one undoable op
    /// that updates the photos (and their virtual copies).
    ///
    /// When a failure can't be fully rolled back, the files that kept their new names are
    /// committed as a smaller undoable rename, so the library points at them (nothing goes
    /// missing), and the error lists them (old → new).
    pub fn apply_rename(&mut self, plans: &[RenamePlan]) -> Result<usize> {
        self.apply_rename_with(&RealFs, plans)
    }

    /// Complete retained repairs before a file or folder change can stale their exact paths.
    pub(crate) fn repair_sidecars_with(&mut self, fs: &dyn MoveFs) -> Result<()> {
        for repair in self.pending_sidecar_repairs.iter().chain(self.undo.iter().chain(&self.redo).flat_map(|e| &e.retry_sidecars)) {
            repair.validate_repair(fs).map_err(EngineError::Other)?;
        }
        self.retry_queued_sidecars(|pending, landed| retry_sidecars(fs, pending, landed))
    }

    /// Run `retry` on each queue of repairs until one fails, and record the packets it brought back to their photos.
    fn retry_queued_sidecars(
        &mut self,
        mut retry: impl FnMut(&mut Vec<SidecarMove>, &mut Vec<SidecarMove>) -> std::result::Result<(), String>,
    ) -> Result<()> {
        let mut landed = Vec::new();
        let history = self.undo.iter_mut().chain(self.redo.iter_mut()).map(|entry| &mut entry.retry_sidecars);
        let result = std::iter::once(&mut self.pending_sidecar_repairs).chain(history).try_for_each(|pending| retry(pending, &mut landed));
        self.restore_packet_reads(&landed);
        result.map_err(EngineError::Other)
    }

    /// Restore provenance for the packets in the completed repairs `landed` when the photo still matches the library
    /// and path in [`PacketRead`]. A search observation follows the repaired packet in the session. A catalog entry is
    /// restored if the record has room for it ([`crate::sidecar::sidecar_returned`]).
    pub(crate) fn restore_packet_reads(&mut self, landed: &[SidecarMove]) {
        for (repair, read) in landed.iter().flat_map(|repair| repair.reads.iter().map(move |read| (repair, read))) {
            let photo = self.catalog.photo(read.photo).filter(|_| read.library == self.library_generation());
            if read.known == KnownBy::Found {
                let at_path = photo.is_some_and(|p| p.library_file() == Some(read.path.as_str()));
                if let Some(now) = crate::sidecar::SidecarEnding::of(&repair.to, &read.path).filter(|_| at_path) {
                    self.found_sidecar_moved(read.photo, &read.ending, &now);
                }
                continue;
            }
            let Some(op) = photo.and_then(|p| crate::sidecar::sidecar_returned(p, &read.path, &repair.to, read.known == KnownBy::Saved)) else {
                continue;
            };
            if let Err(e) = self.apply_system(op) {
                log::warn!("{}: the sidecar counts as unread: {e}", repair.to.display());
            }
        }
    }

    /// Keep each packet's catalog provenance or session observation with its queued repair when a stuck move leaves
    /// that packet behind ([`Self::follow_stuck`]).
    pub(crate) fn keep_packet_reads(&self, reads: &[MovingSidecarRead<'_>], e: &mut BatchMoveError) {
        for read in reads.iter().filter(|read| e.stuck.iter().any(|(_, to)| to == read.destination)) {
            for repair in e.pending_sidecars.iter_mut().filter(|repair| repair.from == read.source) {
                repair.reads.push(PacketRead {
                    library: self.library_generation(),
                    photo: read.photo.id,
                    path: read.destination.to_owned(),
                    known: read.known,
                    ending: read.ending.clone(),
                });
            }
        }
    }

    pub(crate) fn repair_sidecars_for_paths(&mut self, paths: &[PathBuf], fs: &dyn MoveFs) -> Result<()> {
        self.validate_sidecar_packets_for_paths(paths, fs)?;
        self.retry_queued_sidecars(|pending, landed| retry_sidecars_for_paths(fs, pending, paths, landed))
    }

    /// A healthy shared packet may be saved while another photo's repair is unavailable.
    /// Check its retained content too, without forcing that unrelated physical operation.
    pub(crate) fn validate_sidecar_packets_for_paths(&self, paths: &[PathBuf], fs: &dyn MoveFs) -> Result<()> {
        for repair in self.pending_sidecar_repairs.iter().chain(self.undo.iter().chain(&self.redo).flat_map(|e| &e.retry_sidecars)) {
            if paths.iter().any(|path| repair.touches(fs, path)) {
                repair.validate_repair(fs).map_err(EngineError::Other)?;
            } else {
                for packet in &repair.companions {
                    if paths.iter().any(|path| fs.same_file(path, &packet.path)) {
                        packet.validate(fs).map_err(EngineError::Other)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Only a successful application write updates a retained content version. Atomic writes
    /// replace inodes; aliases that now resolve to the written path observe the new content.
    pub(crate) fn note_sidecar_write(&mut self, path: &Path, bytes: &[u8]) {
        let version = PacketVersion::of(bytes);
        for repair in self.pending_sidecar_repairs.iter_mut().chain(self.undo.iter_mut().chain(&mut self.redo).flat_map(|e| &mut e.retry_sidecars)) {
            for packet in &mut repair.companions {
                if RealFs.same_file(path, &packet.path) {
                    packet.version = Some(version);
                }
            }
        }
    }

    /// [`Session::apply_rename`] on the file system `fs`.
    pub(crate) fn apply_rename_with(&mut self, fs: &dyn MoveFs, plans: &[RenamePlan]) -> Result<usize> {
        self.apply_file_plans(fs, plans, &|n| format!("Rename {n} Photo{}", if n == 1 { "" } else { "s" }))
    }

    /// Carry out `plans` (renames or moves to another folder): move the files with their sidecars
    /// (all or nothing), then commit one undoable op, labelled `label(count)`, that points the
    /// photos (and their virtual copies) at the new paths. Undo moves the files back.
    pub(crate) fn apply_file_plans(&mut self, fs: &dyn MoveFs, plans: &[RenamePlan], label: &dyn Fn(usize) -> String) -> Result<usize> {
        self.apply_file_plans_after(fs, plans, Vec::new(), label)
    }

    /// [`Session::apply_file_plans`] with the catalog changes `first` in the same undo step, ahead
    /// of the photos' new paths. Each comes with the path now of the moving file it is made for, so
    /// a move that fails partway records those of the files that stayed moved.
    pub(crate) fn apply_file_plans_after(
        &mut self,
        fs: &dyn MoveFs,
        plans: &[RenamePlan],
        first: Vec<(Op, String)>,
        label: &dyn Fn(usize) -> String,
    ) -> Result<usize> {
        // Never move a path from an obsolete preview. It may already belong to another photo.
        let mut sources = HashSet::new();
        for plan in plans {
            if let Some(from) = &plan.from_path
                && (!sources.insert(Path::new(from))
                    || plan.to_path.is_none()
                    || !matches!(self.catalog.photo(PhotoId(plan.id)).map(|p| &p.source), Some(Source::File { path }) if path == from))
            {
                return Err(EngineError::Other(format!("The rename plan for {from} is no longer valid. Plan the rename again.")));
            }
        }
        // A partly completed rename can already have the requested photo name. Repair
        // its sidecars before treating that empty move list as a successful retry.
        self.repair_sidecars_with(fs)?;
        let ahead = first.len();
        let mut ops: Vec<Op> = first.iter().map(|(op, _)| op.clone()).collect();
        // The catalog consumes the batch. Keep only ids and borrowed targets
        // for compensation, including any copies that share a physical move.
        let mut targets = Vec::new();
        let by_path: HashMap<&str, &RenamePlan> = plans.iter().filter_map(|p| p.from_path.as_deref().map(|f| (f, p))).collect();
        for p in self.catalog.photos() {
            let plan = match &p.source {
                Source::File { path } => by_path.get(path.as_str()).copied(),
                Source::Demo { .. } => plans.iter().find(|x| x.id == p.id.0 && x.from_path.is_none()),
            };
            let Some(plan) = plan else { continue };
            let source = match &plan.to_path {
                Some(t) if matches!(&p.source, Source::File { path } if Path::new(path) == Path::new(t)) => p.source.clone(),
                Some(t) => Source::File { path: t.clone() },
                None => p.source.clone(),
            };
            if plan.to != p.file_name || source != p.source {
                if let Some(to) = plan.to_path.as_deref() {
                    targets.push((p.id, to, plan.to.clone()));
                }
                ops.push(Op::SetFile { id: p.id, file_name: plan.to.clone(), source });
            }
        }
        let n = ops.len() - ahead;
        let moves: Vec<(String, String)> = plans
            .iter()
            .filter_map(|pl| match (&pl.from_path, &pl.to_path) {
                (Some(a), Some(b)) if Path::new(a) != Path::new(b) => Some((a.clone(), b.clone())),
                _ => None,
            })
            .collect();
        let (shares, displaces, arrives_owning) = self.stem_shares(fs, &moves, &self.removed_files(first.iter().map(|(op, _)| op)));
        let reads = self.sidecar_reads_for_moves(fs, &moves);
        let steps = self.commits();
        let completed = match move_all_guarded(fs, &moves, &shares, &displaces, &arrives_owning, OccupiedPackets::Refuse(self.xmp.naming)) {
            Ok(completed) => completed,
            Err(mut e) => {
                self.keep_packet_reads(&reads, &mut e);
                let stayed = first.iter().filter(|(_, from)| e.stuck.iter().any(|(moved, _)| moved == from));
                let also = stayed.map(|(op, _)| op.clone()).collect();
                let message = self.follow_stuck(&Op::Batch { ops }, e, true, also, reads).0;
                self.keep_stem_shares(steps, shares);
                return Err(EngineError::Other(message));
            }
        };
        ops.extend(self.moved_sidecar_records(reads, &completed_destinations(&completed), None));
        let op = Op::Batch { ops };
        let records = sidecar_records(&op);
        if n > 0
            && let Err(err) = self.commit(&label(n), op)
        {
            let partial = matches!(err, EngineError::Catalog(CatalogError::PartlyApplied { .. }));
            let (moved_back, corrections) = self.move_back_after_rejection(fs, completed, targets, &records, !partial);
            // (a step left by a partly applied batch finishes its rollback on undo: the moves it makes follow these
            // decisions; a step that was not committed is not there to take them)
            if partial && let Some(rest) = self.undo.last().map(|step| step.op.clone()) {
                // (what is left of the rollback must follow the files as far as they went back, not move them again)
                let rest = rest_after_move_back(rest, &moved_back, corrections);
                if let Some(step) = self.undo.last_mut() {
                    step.op = rest;
                }
            }
            self.keep_stem_shares(steps, shares);
            if let Err(e) = moved_back {
                // sidecars left apart from their photo are repaired later: with the partial step (undo retries them) or,
                // when the catalog changed nothing, with the next rename
                if partial && let Some(step) = self.undo.last_mut() {
                    step.retry_sidecars.extend(e.pending_sidecars);
                } else {
                    self.pending_sidecar_repairs.extend(e.pending_sidecars);
                }
                let moved = if e.files_back { e.message } else { format!("the renamed files could not all be moved back: {}", e.message) };
                return Err(EngineError::Other(format!("{err}; {moved}")));
            }
            return Err(err);
        }
        self.keep_stem_shares(steps, shares);
        Ok(n)
    }

    /// Resolve the source spelling before moving, when case aliases can still be checked.
    pub(crate) fn sidecar_reads_for_moves<'a>(&self, fs: &dyn MoveFs, moves: &'a [(String, String)]) -> Vec<MovingSidecarRead<'a>> {
        if moves.is_empty() {
            return Vec::new();
        }
        let to: HashMap<&str, &str> = moves.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        // (a folder that many of them leave is listed once, not for each)
        let listed = std::cell::LazyCell::new(|| ListedSources::new(fs, moves));
        let found = self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut reads = Vec::new();
        for photo in self.catalog.photos() {
            let Source::File { path: from } = &photo.source else { continue };
            let Some(&destination) = to.get(from.as_str()) else { continue };
            let read = crate::sidecar::sidecar_read(photo).and_then(|(_, ending)| ending);
            let mut packets: Vec<_> = read.into_iter().map(|ending| (KnownBy::Read, ending)).collect();
            packets.extend(crate::sidecar::sidecar_read_before(photo).map(|ending| (KnownBy::Before, ending)));
            packets.extend(crate::sidecar::sidecar_saved(photo).map(|ending| (KnownBy::Saved, ending)));
            // A search can still know the other packet after a read or save records this one.
            let observed = found.get(&photo.id).into_iter().flatten().flat_map(|found| &found.endings);
            packets.extend(observed.map(|ending| (KnownBy::Found, ending.clone())));
            for (known, ending) in packets {
                let Some(beside) = ending.beside(from) else { continue };
                let source = super::moves::sidecar_move_source(&*listed, from, beside);
                reads.push(MovingSidecarRead { photo: photo.clone(), known, ending, source, destination });
            }
        }
        reads
    }

    /// Follow the packet the move actually delivered, including copies and renamed packets.
    /// What a search saw of it goes along, as it was seen then.
    pub(crate) fn moved_sidecar_records(&self, reads: Vec<MovingSidecarRead<'_>>, sidecars: &SidecarDestinations, history: Option<&Op>) -> Vec<Op> {
        if reads.is_empty() {
            return Vec::new();
        }
        let planned = history.map(sidecar_records).unwrap_or_default();
        // (each photo with where the sidecar it had last read, the one before that, and the other one it had saved, are now)
        let mut moved: Vec<(std::sync::Arc<Photo>, [Option<crate::sidecar::SidecarEnding>; 3])> = Vec::new();
        for read in reads {
            let there = match sidecars.get(&read.source) {
                Some(there) if there.parent() == Path::new(read.destination).parent() => Some(there),
                None if read.ending.beside(read.destination).as_ref() == Some(&read.source) => Some(&read.source),
                _ => None,
            };
            let ending = there.and_then(|there| crate::sidecar::SidecarEnding::of(there, read.destination));
            if read.known == KnownBy::Found {
                if let Some(ending) = &ending {
                    self.found_sidecar_moved(read.photo.id, &read.ending, ending);
                }
                continue;
            }
            // (a photo's sidecars follow one another)
            let same = moved.pop_if(|(photo, _)| photo.id == read.photo.id);
            let (photo, [was_read, before, was_saved]) = same.unwrap_or((read.photo, [None, None, None]));
            let endings = match read.known {
                KnownBy::Read | KnownBy::Found => [ending, before, was_saved],
                KnownBy::Before => [was_read, ending, was_saved],
                KnownBy::Saved => [was_read, before, ending],
            };
            moved.push((photo, endings));
        }
        moved
            .iter()
            .filter_map(|(photo, [read, before, saved])| {
                crate::sidecar::sidecar_moved(photo, planned.get(&photo.id), read.as_ref(), before.as_ref(), saved.as_ref())
            })
            .collect()
    }

    /// Keep `shares` with the undo step committed since `steps` commits, if one was, so its undo
    /// and redo move each stem sidecar as these moves did: the library at the destination can
    /// rank the stem differently (another file there ranks first), and must not decide it again.
    fn keep_stem_shares(&mut self, steps: u64, shares: StemShares) {
        if self.commits() != steps
            && let Some(entry) = self.undo.last_mut()
        {
            super::moves::repair_inverse_names(&mut entry.op);
            entry.stem_shares = shares;
        }
    }

    /// The catalog rejected a batch after all forward moves succeeded. In a
    /// failed *reverse* batch, `stuck` means successfully restored originals.
    /// The complement is still at the forward destination, including moves
    /// never attempted. Compare both outcomes with the actual catalog paths.
    /// A new command with no partial step needs its own undo entry. Otherwise
    /// the existing recovery step takes the inverses of the logged corrections.
    /// `records` are the rejected op's read records: a file that stays at its
    /// destination has its sidecar there too.
    pub(crate) fn move_back_after_rejection(
        &mut self,
        fs: &dyn MoveFs,
        completed: Vec<CompletedMove<'_>>,
        targets: Vec<(PhotoId, impl AsRef<str>, impl AsRef<str>)>,
        records: &SidecarRecords,
        undoable: bool,
    ) -> (std::result::Result<(), BatchMoveError>, Vec<Op>) {
        let origins: HashMap<_, _> = completed.iter().map(|m| (m.to, m.from)).collect();
        let mut result = reverse_completed(fs, completed);
        let returned = result.as_ref().err().map(|e| e.stuck.iter().map(|(to, _)| to.as_str()).collect::<HashSet<_>>());
        let (mut fixes, mut read) = (Vec::new(), Vec::new());
        for (id, to, planned_name) in targets {
            let to = to.as_ref();
            let Some(&from) = origins.get(to) else { continue };
            let Some(photo) = self.catalog.photo(id) else { continue };
            let Source::File { path } = &photo.source else { continue };
            let back = returned.as_ref().is_none_or(|paths| paths.contains(to));
            let actual = if back { from } else { to };
            if !back && let Some(profile) = records.get(&id).filter(|profile| **profile != photo.sidecar_read_profile) {
                read.push(Op::SetSidecarReadProfile { id, profile: profile.clone() });
            }
            if path == actual {
                continue;
            }
            // A file that stays at its destination keeps the display name the plan gave the photo (a
            // Move to Folder plan leaves it as it was, and it can differ from the file's name). A
            // file that went back, or a blank name (which the catalog rejects), takes the spelling
            // from the physical move.
            let planned_name = planned_name.as_ref();
            let file_name = if back || planned_name.trim().is_empty() {
                let Some(name) = Path::new(actual).file_name() else { continue };
                name.to_string_lossy().into_owned()
            } else {
                planned_name.to_owned()
            };
            let source = Source::File { path: actual.to_owned() };
            fixes.push(if back { Op::Relink { id, file_name, source, format: None, kind: None } } else { Op::SetFile { id, file_name, source } });
        }
        if fixes.is_empty() && read.is_empty() {
            return (result, Vec::new());
        }
        let n = fixes.len().max(1);
        let label = format!("Rename {n} Photo{} (partly)", if n == 1 { "" } else { "s" });
        fixes.append(&mut read);
        let corrections = match self.record_file_correction(Op::Batch { ops: fixes }, undoable.then_some(&label)) {
            Ok(mut ops) => {
                // A returned file already has its catalog-only restoration
                // in the remaining rollback. Never point it back at a path
                // it has left. Only stranded files need extra physical moves,
                // and the read records of their sidecars go back with them.
                ops.retain(|op| matches!(op, Op::SetFile { .. } | Op::SetSidecarReadProfile { .. }));
                ops
            }
            Err(err) => {
                let reason = format!("the library could not follow the files ({err})");
                match &mut result {
                    Err(failure) => failure.message.push_str(&format!("; {reason}")),
                    Ok(()) => {
                        let stuck = origins.into_iter().map(|(to, from)| (to.to_owned(), from.to_owned())).collect();
                        result = Err(BatchMoveError {
                            message: reason,
                            stuck,
                            pending_sidecars: Vec::new(),
                            files_back: true,
                            sidecar_destinations: Vec::new(),
                        });
                    }
                }
                Vec::new()
            }
        };
        (result, corrections)
    }

    fn record_file_correction(&mut self, fix: Op, label: Option<&str>) -> Result<Vec<Op>> {
        if let Some(label) = label {
            self.commit(label, fix)?;
            return Ok(Vec::new());
        }
        let copied = self.copied_file_moved_by(&fix);
        let applied = self.apply_catalog(fix.clone());
        self.follow_copied_file(copied);
        let mut inverse = match applied {
            Ok(inverse) => inverse,
            Err(err) => {
                if matches!(err, EngineError::Catalog(CatalogError::PartlyApplied { .. })) {
                    // the correction changed the catalog in part: the journal has to say so
                    self.pending_log.push(fix);
                }
                return Err(err);
            }
        };
        super::moves::repair_inverse_names(&mut inverse);
        self.pending_log.push(fix);
        Ok(match inverse {
            Op::Batch { ops } => ops,
            op => vec![op],
        })
    }

    /// After a failed batch of moves for `op`: point the photos whose files stayed moved at
    /// their new paths (an undoable "partly" rename when `undoable`, otherwise a plain logged
    /// change), so the library matches the disk. Returns the message and, for a history retry,
    /// the correction's inverse file ops (so a retry doesn't lose the original paths).
    /// `also` are catalog changes of `op` to record with them; `reads`, the sidecar records of the files moved.
    pub(crate) fn follow_stuck(
        &mut self,
        op: &Op,
        e: BatchMoveError,
        undoable: bool,
        also: Vec<Op>,
        mut reads: Vec<MovingSidecarRead<'_>>,
    ) -> (String, Vec<Op>) {
        let mut msg = e.message;
        let pending_sidecars = e.pending_sidecars;
        if e.stuck.is_empty() && (!undoable || pending_sidecars.is_empty()) {
            return (msg, Vec::new());
        }
        let to: HashSet<&str> = e.stuck.iter().map(|m| m.1.as_str()).collect();
        let mut keep = also;
        set_file_ops_to(op, &to, &mut keep);
        reads.retain(|read| to.contains(read.destination));
        let sidecars = e.sidecar_destinations.into_iter().collect();
        keep.extend(self.moved_sidecar_records(reads, &sidecars, None));
        for op in &mut keep {
            super::moves::repair_inverse_names(op);
        }
        let list: Vec<String> = e.stuck.iter().map(|(a, b)| format!("{a} → {b}")).collect();
        let n = e.stuck.len();
        let s = if n == 1 { "" } else { "s" };
        let fix = Op::Batch { ops: keep };
        let label = if n == 0 { "Repair Rename Sidecars".to_string() } else { format!("Rename {n} Photo{s} (partly)") };
        let mut inverses = Vec::new();
        let applied = self.record_file_correction(fix, undoable.then_some(&label)).map(|ops| {
            inverses = ops;
            if undoable && let Some(entry) = self.undo.last_mut() {
                entry.retry_sidecars.extend(pending_sidecars);
            }
        });
        match applied {
            Ok(()) if n > 0 => msg
                .push_str(&format!(". {n} file{s} could not be moved back and kept the new name; the library now points there: {}", list.join(", "))),
            Ok(()) => {}
            Err(err) => msg.push_str(&format!(
                ". {n} file{s} could not be moved back and the library could not follow ({err}); relink with Find Missing Photos: {}",
                list.join(", ")
            )),
        }
        (msg, inverses)
    }

    /// The paths of the photos that `ops` remove from the library.
    pub(crate) fn removed_files<'a>(&self, ops: impl Iterator<Item = &'a Op>) -> HashSet<String> {
        ops.filter_map(|op| match op {
            Op::RemovePhoto { id } => match &self.catalog.photo(*id)?.source {
                Source::File { path } => Some(path.clone()),
                Source::Demo { .. } => None,
            },
            _ => None,
        })
        .collect()
    }

    /// How each file `moves` takes from the library stands to the stem sidecar of its stem
    /// ([`StemShare`]), worked out while the library still has the files at their old paths. A record at a path in
    /// `gone` is removed with the move ([`Session::removed_files`]): it owns no sidecar, here or where the files go.
    ///
    /// Also the moves (by [`share_key`]) whose photo will own the stem sidecar at its new name, whatever its share at the
    /// old one: where it is a sibling of its stem there and not at the new name, a stray stem packet at the new name hides
    /// its own packet.
    pub(crate) fn stem_shares(
        &self,
        fs: &dyn MoveFs,
        moves: &[(String, String)],
        gone: &HashSet<String>,
    ) -> (StemShares, HashMap<String, String>, HashSet<(String, String)>) {
        if moves.is_empty() {
            return (StemShares::new(), HashMap::new(), HashSet::new());
        }
        let from: HashSet<&str> = moves.iter().map(|(a, _)| a.as_str()).collect();
        let moving: Vec<&std::sync::Arc<Photo>> = self
            .catalog
            .photos()
            .filter(|p| p.copy_of.is_none() && matches!(&p.source, Source::File { path } if from.contains(path.as_str())))
            .collect();
        let ids: Vec<PhotoId> = moving.iter().map(|p| p.id).collect();
        // another spelling of a moving file is that file, not one more of its stem
        let spelled: HashMap<String, &str> = from.iter().map(|f| (folded_path(f), *f)).collect();
        let another = |path: &str| spelled.get(&folded_path(path)).is_some_and(|f| one_entry_respelled(fs, Path::new(f), Path::new(path)));
        let present = |path: &str| from.contains(path) || (!gone.contains(path) && fs.exists(Path::new(path)) && !another(path));
        let owners = crate::sidecar::StemOwners::among_present(&self.catalog, &ids, present);
        let mut by_path: HashMap<&str, StemShare> = HashMap::new();
        let mut kinds: HashMap<&str, lightcraft_catalog::MediaKind> = HashMap::new();
        for p in moving {
            let Source::File { path } = &p.source else { continue };
            kinds.entry(path.as_str()).or_insert(p.kind);
            let share = match owners.owns_shared(p) {
                None => StemShare::Alone,
                Some(true) => StemShare::Owner,
                Some(false) => StemShare::Sibling,
            };
            // Two records of one file (virtual copies) rank as two files of the stem: the file
            // owns the stem sidecar when either of them does.
            let entry = by_path.entry(path.as_str()).or_insert(share);
            if share == StemShare::Owner {
                *entry = StemShare::Owner;
            }
        }
        // In a library that names stem sidecars after the stem, a file that owns one or has no catalogued file of
        // its stem, and moves to a name whose stem another catalogued file will own (one that ranks first there: a
        // raw, or a file whose name sorts first), takes its packet under its own file's name instead: the stem
        // sidecar there is that file's (the library as it is now stands for the library after the move, but for
        // the files that move).
        let arriving: Vec<(&str, lightcraft_catalog::MediaKind)> =
            moves.iter().filter_map(|(a, b)| kinds.get(a.as_str()).map(|k| (b.as_str(), *k))).collect();
        let leaving: HashSet<&str> = from.iter().copied().chain(gone.iter().map(String::as_str)).collect();
        let at_destination = (self.xmp.naming == SidecarNaming::Stem)
            .then(|| crate::sidecar::ImportStems::for_moves(Some(&self.catalog), arriving.iter().copied(), &leaving));
        let mut shares = StemShares::new();
        let mut arrives_owning = HashSet::new();
        for (a, b) in moves {
            let Some(mut share) = by_path.get(a.as_str()).copied() else { continue };
            if at_destination.as_ref().is_some_and(|stems| stems.owns(b)) {
                arrives_owning.insert(share_key(a, b));
            }
            if matches!(share, StemShare::Owner | StemShare::Alone)
                && !crate::sidecar::same_stem(a, b)
                && at_destination.as_ref().is_some_and(|stems| !stems.owns(b))
            {
                // (with no stem packet to carry along there is nothing to demote, and nothing for undo to promote)
                share = match (has_stem_packet(fs, a), share) {
                    (false, _) => StemShare::Sibling,
                    (true, StemShare::Owner) => StemShare::Demoted,
                    (true, _) => StemShare::DemotedAlone,
                };
            }
            // The lone file owns the stem sidecar of a shared destination. Remember that for undo and repairs
            // even when it has no packet yet: one it saves there later is its own, and undo takes it back
            // instead of leaving it to block redo. Not when a file on disk shares the stem at home.
            if share == StemShare::Alone
                && at_destination.as_ref().is_some_and(|stems| stems.displaces.contains_key(b))
                && !crate::sidecar::same_stem(a, b)
                && !other_file_of_stem(fs, a)
            {
                share = StemShare::Owner;
            }
            shares.insert(share_key(a, b), share);
        }
        (shares, at_destination.map(|s| s.displaces).unwrap_or_default(), arrives_owning)
    }

    /// Physical moves to the final `SetFile` destination of each photo. A merged history
    /// batch can rename the same photo repeatedly; intermediate catalog paths need no file.
    pub(crate) fn file_moves(&self, op: &Op) -> Vec<(String, String)> {
        let mut pending = vec![op];
        let mut order = Vec::new();
        let mut targets = HashMap::new();
        while let Some(op) = pending.pop() {
            match op {
                Op::Batch { ops } => pending.extend(ops.iter().rev()),
                Op::SetFile { id, source, .. } if targets.insert(*id, source).is_none() => {
                    order.push(*id);
                }
                _ => {}
            }
        }
        // Virtual copies share one physical move, keeping the original batch order.
        let mut seen = HashSet::new();
        order
            .into_iter()
            .filter_map(|id| {
                let Source::File { path: to } = targets.get(&id).copied()? else { return None };
                let Source::File { path: from } = &self.catalog.photo(id)?.source else { return None };
                (Path::new(from) != Path::new(to) && seen.insert(from)).then(|| (from.clone(), to.clone()))
            })
            .collect()
    }
}

/// The `RemovePhoto` ops of `op`, nested batches included.
pub(crate) fn removals(op: &Op) -> Vec<&Op> {
    match op {
        Op::Batch { ops } => ops.iter().flat_map(removals).collect(),
        Op::RemovePhoto { .. } => vec![op],
        _ => Vec::new(),
    }
}

/// Take the removals of the photos `done` out of `op`, nested batches included.
pub(crate) fn drop_removals(op: &mut Op, done: &HashSet<PhotoId>) {
    let Op::Batch { ops } = op else { return };
    ops.retain(|op| !matches!(op, Op::RemovePhoto { id } if done.contains(id)));
    for op in ops {
        drop_removals(op, done);
    }
}

/// The file path each photo ends at after `op` (nested batches included: the last `SetFile` of a
/// photo), in the order photos first appear: what [`Session::file_moves`] moves them to, with the
/// display name that `SetFile` gives.
pub(crate) fn file_sources(op: &Op) -> Vec<(PhotoId, String, String)> {
    let mut pending = vec![op];
    let mut order = Vec::new();
    let mut last: HashMap<PhotoId, (&Source, &str)> = HashMap::new();
    while let Some(op) = pending.pop() {
        match op {
            Op::Batch { ops } => pending.extend(ops.iter().rev()),
            // (the insert runs for every `SetFile`: the last one stays)
            Op::SetFile { id, source, file_name } if last.insert(*id, (source, file_name.as_str())).is_none() => order.push(*id),
            _ => {}
        }
    }
    order
        .into_iter()
        .filter_map(|id| match last.get(&id) {
            Some((Source::File { path }, name)) => Some((id, path.clone(), (*name).to_owned())),
            _ => None,
        })
        .collect()
}
