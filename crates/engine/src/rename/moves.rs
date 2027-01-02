use super::fs::{
    ListedSources, MoveFs, PhotoExtCase, RealFs, SidecarSpelling, XmpExt, folded_path, is_respelling, move_one, sidecar_path_with_spelling, sidecars,
};
use super::sidecar::{RetainedPacket, SidecarMove, advance_packets, note_companions, packet_aliases};
use super::{HashMap, HashSet, Op, Path, PathBuf, PhotoId, SidecarNaming, Source};

/// Why [`move_file`] failed, and what it left behind.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveError {
    /// What went wrong, including every step that could not be undone and where that file is now.
    pub message: String,
    /// The file itself ended up at the new path: it moved, a sidecar didn't, and moving the file
    /// back failed too. Its sidecars that did move stay with it.
    pub moved: bool,
    pub(crate) pending_sidecars: Vec<SidecarMove>,
    sidecar_destinations: Vec<(PathBuf, PathBuf)>,
}

impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// How a moving file stands to the stem-named sidecar (`IMG_1.xmp`) of its stem, as the library
/// decides it ([`crate::sidecar::StemOwners`]: a raw first, then the file name).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StemShare {
    /// No other catalogued file has this stem: a stem sidecar that another file on disk still
    /// shares is copied, not taken away (issue #92).
    #[default]
    Alone,
    /// Another catalogued file has this stem, and this file owns the stem sidecar: it moves with
    /// this file, so the file left behind doesn't read a copy of it (issue #4713).
    Owner,
    /// Another catalogued file has this stem and owns the stem sidecar (or, at the new name, another
    /// catalogued file will own it and there is no packet to demote): it stays, and no copy of it goes
    /// along under the new name (issue #4713).
    Sibling,
    /// This file owns the stem sidecar of its stem, and at the new name another catalogued file ranks
    /// first and will own the stem sidecar there (a raw of that name, or a file whose name sorts
    /// first): the packet goes along under this file's own `<file>.xmp` name, so it neither lands in
    /// that file's sidecar nor loses its file the next time this one moves (issue #4713).
    Demoted,
    /// [`StemShare::Alone`] at the old name and [`StemShare::Demoted`] at the new one: no other
    /// catalogued file has this file's stem, and at the new name another catalogued file ranks first and
    /// will own the stem sidecar. The packet goes along under this file's own `<file>.xmp` name, but it
    /// is not this file's alone: a stem sidecar that another file on disk still shares is copied, not
    /// taken away (issue #92).
    DemotedAlone,
    /// The move back of a [`StemShare::Demoted`] or [`StemShare::DemotedAlone`] one: the stem sidecar
    /// at the old name is another file's and stays, and the file's own `<file>.xmp` becomes the stem
    /// sidecar again.
    Promoted,
    /// The move back of a [`StemShare::DemotedAlone`] one, which may have copied the stem sidecar: a
    /// [`StemShare::Promoted`] move, except that a `<file>.xmp` that still has the bytes of the stem sidecar
    /// at the old name is that copy and is removed. One that differs (the photo's metadata was written to
    /// it since) is kept, and so is the stem sidecar.
    UncopiedAlone,
}

impl StemShare {
    /// The share of the move from `b` to `a`, given the share of the move from `a` to `b`.
    pub(crate) fn reversed(self) -> StemShare {
        match self {
            StemShare::Demoted => StemShare::Promoted,
            StemShare::DemotedAlone => StemShare::UncopiedAlone,
            StemShare::Promoted => StemShare::Demoted,
            StemShare::UncopiedAlone => StemShare::DemotedAlone,
            other => other,
        }
    }
}

/// What [`move_all_guarded`] does about a packet of a moving photo that it would leave behind: one whose destination holds
/// a different file, which is never replaced, so the photo would read that file instead of its own (issue #4718).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OccupiedPackets {
    /// Refuse the move: a forward Rename Photos or Move to Folder.
    Refuse(SidecarNaming),
    /// Refuse, except where the packet involved is a stem packet that another file on disk shares: the source's, where
    /// another photo has the source's stem, or the destination's, where a file there has its stem. The move copies it,
    /// and its undo and redo leave both packets.
    RefuseUnlessCopied(SidecarNaming),
    /// Exercise the unguarded mover in isolation.
    #[cfg(test)]
    Leave,
}

/// [`StemShare`] of each move, by its paths in the direction it was decided ([`share_key`]); the
/// move back after a failure, and the undo or redo of the move, treat the stem sidecar as the
/// move did ([`share_of`]). Keyed by both paths, so a move whose destination is another move's
/// source keeps its own share. A move that isn't listed is [`StemShare::Alone`].
pub(crate) type StemShares = HashMap<(String, String), StemShare>;

/// Recased full-name sidecars (such as `a.JPG.xmp` beside `a.jpg`) that a completed move actually
/// transferred, keyed by the photo move's `(from, to)` pair ([`share_key`]).
///
/// Undo and Redo consult this map in either direction: if a transferred packet is still on disk
/// beside the moving photo and a distinct newcomer photo now occupies that exact name (`a.JPG`),
/// the move refuses before touching any files instead of silently reassigning the packet.
pub(crate) type SidecarTransfers = HashMap<(String, String), Vec<(PathBuf, PathBuf)>>;

/// Whether `packet` is a full-name sidecar of `photo` whose photo extension differs in case from
/// `photo`'s own extension (e.g. `a.JPG.xmp` beside `a.jpg`), so a distinct photo at
/// `packet.with_extension("")` could claim that exact name on a case-sensitive volume.
fn is_recased_full_packet(photo: &Path, packet: &Path) -> bool {
    let candidate_photo = packet.with_extension("");
    candidate_photo != photo && folded_path(&candidate_photo.to_string_lossy()) == folded_path(&photo.to_string_lossy())
}

/// Extract actual recased full-name sidecar transfers from a completed batch for history tracking.
pub(crate) fn completed_sidecar_transfers(completed: &[CompletedMove<'_>]) -> SidecarTransfers {
    let mut transfers = SidecarTransfers::new();
    for m in completed {
        let (from_path, to_path) = (Path::new(m.from), Path::new(m.to));
        let moved: Vec<(PathBuf, PathBuf)> = m
            .sidecars
            .done
            .iter()
            .filter_map(|op| match op {
                PacketOp::Transfer(sc) if !sc.copied && (is_recased_full_packet(from_path, &sc.from) || is_recased_full_packet(to_path, &sc.to)) => {
                    Some((sc.from.clone(), sc.to.clone()))
                }
                _ => None,
            })
            .collect();
        if !moved.is_empty() {
            transfers.insert(share_key(m.from, m.to), moved);
        }
    }
    transfers
}

/// Keep only the transfers whose photos stayed at their forward destination after a catalog
/// rejection rollback.
pub(crate) fn remaining_transfers_after_rejection(
    mut transfers: SidecarTransfers,
    moved_back: &std::result::Result<(), BatchMoveError>,
) -> SidecarTransfers {
    match moved_back {
        Ok(()) => SidecarTransfers::new(),
        Err(e) if e.files_back => SidecarTransfers::new(),
        Err(e) => {
            let returned: HashSet<&str> = e.stuck.iter().map(|(to, _)| to.as_str()).collect();
            transfers.retain(|(_, to), _| !returned.contains(to.as_str()));
            transfers
        }
    }
}

fn transferred_sources_of<'a>(transfers: &'a SidecarTransfers, from: &str, to: &str) -> Vec<&'a PathBuf> {
    if let Some(list) = transfers.get(&share_key(from, to)) {
        list.iter().map(|(src, _)| src).collect()
    } else if let Some(list) = transfers.get(&share_key(to, from)) {
        list.iter().map(|(_, dst)| dst).collect()
    } else {
        Vec::new()
    }
}

/// Check whether any recased full-name sidecar recorded as transferred for `from -> to` still sits
/// beside `from` while a distinct photo now occupies that sidecar's exact photo name.
fn transferred_source_owner_conflict(fs: &dyn MoveFs, from: &str, to: &str, transfers: &SidecarTransfers) -> Option<(PathBuf, PathBuf)> {
    let from_path = Path::new(from);
    for packet in transferred_sources_of(transfers, from, to) {
        if !is_recased_full_packet(from_path, packet) || !fs.is_file(packet) || !fs.listed(packet) {
            continue;
        }
        let owner = packet.with_extension("");
        if owner != from_path && fs.is_file(&owner) && !fs.same_entry(&owner, from_path) {
            return Some((packet.clone(), owner));
        }
    }
    None
}

fn source_owner_message(from: &str, to: &str, packet: &Path, owner: &Path) -> String {
    let (packet, owner) = (packet.display(), owner.display());
    format!(
        "Moving {from} to {to} would leave XMP sidecar {packet} behind because another photo ({owner}) now uses that name. Move {owner} or {packet} to a safe place outside this folder without replacing any file, then try Undo or Redo again."
    )
}

/// Preflight Undo and Redo moves against previously recorded recased full-name sidecar transfers.
/// Uses [`ListedSources`] for large batches and returns an error message before any file moves if
/// a distinct newcomer photo now owns a transferred packet's exact name.
pub(crate) fn preflight_transferred_owners(disk: &dyn MoveFs, moves: &[(String, String)], transfers: &SidecarTransfers) -> Option<String> {
    if transfers.is_empty() {
        return None;
    }
    let listed = ListedSources::new(disk, moves);
    let fs: &dyn MoveFs = &listed;
    for (from, to) in moves {
        if let Some((packet, owner)) = transferred_source_owner_conflict(fs, from, to, transfers) {
            return Some(source_owner_message(from, to, &packet, &owner));
        }
    }
    None
}

/// The key of the move from `a` to `b` in [`StemShares`].
pub(crate) fn share_key(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

/// The share of the move from `a` to `b`: the one decided for it, else the reverse of the one
/// decided for the move from `b` to `a`.
pub(crate) fn share_of(shares: &StemShares, a: &str, b: &str) -> Option<StemShare> {
    shares.get(&share_key(a, b)).copied().or_else(|| shares.get(&share_key(b, a)).map(|s| s.reversed()))
}

/// Put the decisions `decided` into `shares`, replacing what `shares` has for those moves in either direction.
pub(crate) fn overlay_shares(shares: &mut StemShares, decided: &StemShares) {
    for (key, share) in decided {
        // (a merged chain can decide both a → b and b → a: each keeps its own, neither drops the other)
        let reverse = (key.1.clone(), key.0.clone());
        if !decided.contains_key(&reverse) {
            shares.remove(&reverse);
        }
        shares.insert(key.clone(), *share);
    }
}

/// Whether `from` has a stem-named sidecar on `fs`.
pub(crate) fn has_stem_packet(fs: &dyn MoveFs, from: &str) -> bool {
    packet_path(fs, from, SidecarNaming::Stem).is_some()
}

/// The spelling a move will see for the sidecar that was read. Resolve aliases while the source
/// is still on disk, without conflating separately listed entries (even hard links).
pub(super) fn sidecar_move_source(fs: &dyn MoveFs, from: &str, beside: PathBuf) -> PathBuf {
    if fs.listed(&beside) {
        return beside;
    }
    sidecars(from)
        .into_iter()
        .map(|(sc, _, _)| sc)
        .find(|sc| folded_path(&sc.to_string_lossy()) == folded_path(&beside.to_string_lossy()) && fs.listed(sc) && fs.same_file(sc, &beside))
        .unwrap_or(beside)
}

/// The sidecar on disk, keeping its extension's spelling for recovery messages.
fn packet_path(fs: &dyn MoveFs, path: &str, naming: SidecarNaming) -> Option<PathBuf> {
    let owner = Path::new(path);
    sidecars(path).into_iter().find(|sc| sc.1 == naming && is_present(fs, sc) && !owned_by_other_photo(fs, owner, sc)).map(|(sc, _, _)| sc)
}

/// Whether a file other than `path` shares its stem in its folder on `fs` (sidecars aside); `true` when the folder can't
/// be listed.
pub(super) fn other_file_of_stem(fs: &dyn MoveFs, path: &str) -> bool {
    let p = Path::new(path);
    let (Some(dir), Some(name), Some(stem)) = (p.parent(), p.file_name(), p.file_stem()) else { return true };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let Some(names) = fs.list_dir(dir, crate::walk::MAX_ENTRIES) else { return true };
    names.iter().any(|n| {
        let other = Path::new(n);
        n.as_os_str() != name
            && other.file_stem().is_some_and(|s| s.eq_ignore_ascii_case(stem))
            && !other.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
    })
}

/// Whether a move decided as `share` treats the stem packet as the file's own (moved, never copied, when it takes it),
/// in the direction it was decided and in the move back.
fn owns_stem(share: StemShare) -> bool {
    matches!(share, StemShare::Owner | StemShare::Demoted | StemShare::Promoted)
}

/// The one move from `start` to the last path of `chain` that treats the file's sidecars as the moves of `chain` did
/// one after the other, for an undo step merged from several (issue #4713). Each entry of `chain` is where a move took the
/// file and the decision that move took. `Some(None)` when the file is back at `start` and no sidecar of it changed
/// place for good; `None` when no single move does what the chain did, so the steps must stay apart:
/// - a sidecar the chain took from one path and left at a path in between, or one it picked up at a path in between and
///   carried along, is still on `fs` (undoing the steps one by one moves it back to where it was; one move can't);
/// - the chain carried the sidecars in a way no [`StemShare`] does (e.g. a stem packet taken under the file's own name
///   and back again);
/// - the chain decided the stem packet was the file's where it started and not where it is now (or the other way
///   round), and that packet is there: one decision can't move it on redo and copy it on undo.
pub(crate) fn chain_share(fs: &dyn MoveFs, start: &str, chain: &[(String, StemShare)]) -> Option<Option<StemShare>> {
    use SidecarNaming::{Full, Stem};
    let (Some((_, first)), Some((end, last))) = (chain.first(), chain.last()) else { return Some(None) };
    let path = |k: usize| k.checked_sub(1).and_then(|i| chain.get(i)).map_or(start, |(p, _)| p.as_str());
    // What the stem slot and the own slot at the file's current path hold: the packet that was in that slot at path
    // number `.0` of the chain (0 is where the file started).
    let mut at: [(usize, SidecarNaming); 2] = [(0, Stem), (0, Full)];
    for (k, (_, share)) in chain.iter().enumerate() {
        let [stem, own] = at;
        let fresh = |naming| (k + 1, naming);
        let (next, left) = match share {
            StemShare::Alone | StemShare::Owner => ([stem, own], None),
            StemShare::Sibling => ([fresh(Stem), own], Some(stem)),
            // (a demotion is refused when the file has a packet under its own name as well: that slot was empty)
            StemShare::Demoted | StemShare::DemotedAlone => ([fresh(Stem), stem], None),
            StemShare::Promoted | StemShare::UncopiedAlone => ([own, fresh(Full)], Some(stem)),
        };
        // (the stem slot of the path the move leaves stays there: a packet that came from elsewhere is stranded)
        if left.is_some_and(|(j, _)| j != k) && has_stem_packet(fs, path(k)) {
            return None;
        }
        at = next;
    }
    let n = chain.len();
    let mut carried: Vec<(SidecarNaming, SidecarNaming)> = Vec::new();
    for (slot, (j, from)) in [Stem, Full].into_iter().zip(at) {
        if j == 0 {
            carried.push((from, slot));
        } else if j < n && packet_path(fs, end, slot).is_some() {
            // picked up at a path in between
            return None;
        }
    }
    if Path::new(end) == Path::new(start) {
        // (back where it started: a slot that holds what it held then is no move)
        return carried.iter().all(|(from, to)| from == to).then_some(None);
    }
    let has = |pair: (SidecarNaming, SidecarNaming)| carried.contains(&pair);
    let share = match (has((Stem, Stem)), has((Full, Full)), has((Stem, Full)), has((Full, Stem))) {
        (true, true, false, false) => {
            // The stem packet leaves where the file started on redo, by the first move's decision, and where it is now on
            // undo, by the last move's: they differ only where another file still shares the packet (moved or copied).
            if owns_stem(*first) != owns_stem(*last) && has_stem_packet(fs, end) && other_file_of_stem(fs, end) {
                return None;
            }
            if owns_stem(*first) { StemShare::Owner } else { StemShare::Alone }
        }
        (false, true, false, false) => StemShare::Sibling,
        // (whether the packet was the file's alone where it left the stem name decides a copy, and undoing it)
        (false, false, true, false) => {
            if owns_stem(*first) {
                StemShare::Demoted
            } else {
                StemShare::DemotedAlone
            }
        }
        (false, false, false, true) => {
            if owns_stem(*last) {
                StemShare::Promoted
            } else {
                StemShare::UncopiedAlone
            }
        }
        _ => return None,
    };
    Some(Some(share))
}

/// Move `from` to `to` (never over an existing file) together with its sidecars. On error the
/// moves are undone; whatever can't be undone is named in the error (see [`MoveError`]).
pub fn move_file(from: &str, to: &str) -> std::result::Result<(), MoveError> {
    move_file_with(&RealFs, from, to)
}

/// [`move_file`] on the file system `fs`.
pub(crate) fn move_file_with(fs: &dyn MoveFs, from: &str, to: &str) -> std::result::Result<(), MoveError> {
    move_file_shared(fs, from, to, StemShare::Alone)
}

/// [`move_file_with`] for a file that stands to the sidecar of its stem as `share` says.
pub(crate) fn move_file_shared(fs: &dyn MoveFs, from: &str, to: &str, share: StemShare) -> std::result::Result<(), MoveError> {
    move_recorded(fs, from, to, share, &HashMap::new(), None).map(|_| ())
}

/// Whether another file than `from` is at `to`.
fn destination_taken(fs: &dyn MoveFs, from: &str, to: &str) -> bool {
    let (f, t) = (Path::new(from), Path::new(to));
    fs.exists(t) && !is_respelling(fs, f, t)
}

/// The present sidecars belonging to `from` for a move decided as `share`, deduplicating
/// case-insensitive aliases of the same directory entry while retaining distinct entries (such as
/// hard links on a case-sensitive volume). Because [`sidecars`] yields recognized case variants
/// before the default spelling, keeping the first entry preserves the listed on-disk spelling.
fn own_sidecars(
    fs: &dyn MoveFs,
    from: &str,
    share: StemShare,
    delivered: &HashMap<String, Vec<PathBuf>>,
) -> Vec<(PathBuf, SidecarNaming, SidecarSpelling)> {
    // A stem sidecar another catalogued file owns isn't this file's: not moved, copied or tracked.
    // (an extensionless file's own sidecar path is its stem sidecar path: that one packet is the owner's too)
    // A previous photo in this batch may just have installed a packet at this
    // stem. It stays with that photo; another case spelling may name it too.
    let mut all = sidecars(from);
    if !delivered.is_empty() {
        all.retain(|(sc, _, _)| {
            !delivered.get(&folded_path(&sc.to_string_lossy())).is_some_and(|paths| paths.iter().any(|p| p == sc || fs.same_file(p, sc)))
        });
    }
    // An extensionless photo has just one pair of names. Keep the stem classification.
    let from_path = Path::new(from);
    if from_path.extension().is_none() {
        all.retain(|(_, naming, _)| *naming == SidecarNaming::Stem);
    }
    let leaves_stem = matches!(share, StemShare::Sibling | StemShare::Promoted | StemShare::UncopiedAlone);
    if leaves_stem {
        let stem_paths: Vec<PathBuf> = all.iter().filter(|(_, naming, _)| *naming == SidecarNaming::Stem).map(|(sc, _, _)| sc.clone()).collect();
        all.retain(|(sc, naming, _)| *naming != SidecarNaming::Stem && !stem_paths.contains(sc));
    }
    // On a case-sensitive volume, another photo whose extension differs only in case (e.g.
    // `a.JPG` beside `a.jpg`) owns its exact-name sidecar (`a.JPG.xmp`); on a case-insensitive
    // volume `same_entry` shows both names are the moving photo itself, so its sidecar still moves.
    // Deduplicating aliases of the same directory entry prevents a case-only rename (`a.jpg` ->
    // `A.jpg`) from processing `a.JPG.xmp` and its default alias `a.jpg.xmp` twice, while keeping
    // distinct hard links (`same_entry == false`) intact.
    let mut kept: Vec<(PathBuf, SidecarNaming, SidecarSpelling)> = Vec::new();
    for sc in all {
        if !is_present(fs, &sc) {
            continue;
        }
        if sc.1 == SidecarNaming::Full && sc.2.photo_ext != PhotoExtCase::Exact && owned_by_other_photo(fs, from_path, &sc) {
            continue;
        }
        if kept.iter().any(|prev| fs.same_entry(&prev.0, &sc.0)) {
            continue;
        }
        kept.push(sc);
    }
    kept
}

/// A non-default case spelling that only answers through a case-insensitive volume is the
/// default sidecar: track and move it under its own name, so `a.xmp` doesn't become `b.XMP`
/// or `b.Xmp`, and `a.CR3.xmp` doesn't become `b.cr3.xmp`.
fn is_present(fs: &dyn MoveFs, (sc, _, spelling): &(PathBuf, SidecarNaming, SidecarSpelling)) -> bool {
    fs.is_file(sc) && (!spelling.is_case_variant() || fs.listed(sc))
}

/// Whether a recased full-name candidate (such as `a.JPG.xmp` beside `a.jpg`) belongs to another
/// distinct photo file on disk (`a.JPG`). On a case-insensitive volume `a.JPG` resolves to `from`
/// itself (`same_entry`), so the candidate still belongs to `from`.
fn owned_by_other_photo(fs: &dyn MoveFs, from: &Path, (sc, naming, spelling): &(PathBuf, SidecarNaming, SidecarSpelling)) -> bool {
    if *naming != SidecarNaming::Full || spelling.photo_ext == PhotoExtCase::Exact {
        return false;
    }
    let other = sc.with_extension("");
    fs.is_file(&other) && !fs.same_entry(&other, from)
}

/// Whether placing a recased full-name sidecar `dst` (such as `/dst/a.JPG.xmp` for `/dst/a.jpg`)
/// would land under another distinct photo's exact-name sidecar path (`/dst/a.JPG`). Returns that
/// other photo's path when it exists on disk (not a case alias of `from`) or is another move's
/// destination in the same batch.
fn destination_sidecar_owner(
    fs: &dyn MoveFs,
    (from, to): (&Path, &Path),
    (target, spelling, dst): (SidecarNaming, SidecarSpelling, &Path),
    arriving: &HashSet<&Path>,
) -> Option<PathBuf> {
    if target != SidecarNaming::Full || spelling.photo_ext == PhotoExtCase::Exact {
        return None;
    }
    let other = dst.with_extension("");
    if other == to {
        return None;
    }
    if arriving.contains(other.as_path()) || (fs.is_file(&other) && !fs.same_entry(&other, from)) {
        return Some(other);
    }
    None
}

/// Whether `to` has an existing exact-name full sidecar (such as `/p/a.JPG.xmp` for `/p/a.JPG`)
/// recognized by a different staying photo through a recased extension (such as `/p/a.jpg` or
/// `/p/a.Jpg`). Continues to allow the moving photo itself (`from`) to change case.
fn staying_recased_owner(fs: &ListedSources<'_>, from: &str, to: &str) -> Option<(PathBuf, PathBuf)> {
    let (from_path, to_path) = (Path::new(from), Path::new(to));
    if from_path == to_path || destination_taken(fs, from, to) {
        return None;
    }
    let to_ext = to_path.extension().map(|e| e.to_string_lossy())?;
    if to_ext != to_ext.to_lowercase() && to_ext != to_ext.to_uppercase() {
        return None;
    }
    let packet = [XmpExt::Upper, XmpExt::Title, XmpExt::Lower]
        .into_iter()
        .map(|xmp| {
            let spelling = SidecarSpelling { photo_ext: PhotoExtCase::Exact, xmp };
            (sidecar_path_with_spelling(to, SidecarNaming::Full, spelling), SidecarNaming::Full, spelling)
        })
        .find(|sc| is_present(fs, sc))
        .map(|(p, _, _)| p)?;
    let owner = fs.staying_recased_photo(from_path, to_path, &to_ext)?;
    Some((packet, owner))
}

/// Where a move to `to` decided as `share` takes the sidecar named `naming` with `spelling`,
/// and how it is named there.
fn sidecar_destination(to: &str, share: StemShare, naming: SidecarNaming, spelling: SidecarSpelling) -> (SidecarNaming, SidecarSpelling, PathBuf) {
    // (a demoted file's stem packet is named for the file, and a promoted file's own packet for the stem)
    let (dst_naming, dst_spelling) = match (share, naming) {
        (StemShare::Demoted | StemShare::DemotedAlone, SidecarNaming::Stem) => {
            (SidecarNaming::Full, SidecarSpelling { photo_ext: PhotoExtCase::Exact, xmp: spelling.xmp })
        }
        (StemShare::Promoted | StemShare::UncopiedAlone, SidecarNaming::Full) => {
            (SidecarNaming::Stem, SidecarSpelling { photo_ext: PhotoExtCase::Exact, xmp: spelling.xmp })
        }
        _ => (naming, spelling),
    };
    (dst_naming, dst_spelling, sidecar_path_with_spelling(to, dst_naming, dst_spelling))
}

/// Why the sidecars `own` of `from` can't be demoted at `to`, if they can't.
fn demotion_refusal(fs: &dyn MoveFs, from: &str, to: &str, share: StemShare, own: &[(PathBuf, SidecarNaming, SidecarSpelling)]) -> Option<String> {
    // A demoted file's stem packet and its own packet would both become `<file>.xmp`: one of them would
    // stay behind unmoved, so refuse before anything moves.
    // (an extensionless file's two namings are one path: that is one packet, not two)
    let present_paths =
        |wanted: SidecarNaming| own.iter().filter(|sc| sc.1 == wanted && is_present(fs, sc)).map(|sc| sc.0.clone()).collect::<HashSet<PathBuf>>();
    let (stem_packets, own_packets) = (present_paths(SidecarNaming::Stem), present_paths(SidecarNaming::Full));
    // (on a case-insensitive volume one packet can be present under both spellings: that is still one packet)
    let demoted = matches!(share, StemShare::Demoted | StemShare::DemotedAlone);
    if demoted && stem_packets.iter().any(|s| own_packets.iter().any(|o| o != s && !fs.same_file(o, s))) {
        return Some(format!(
            "rename {from}: its stem sidecar and its own sidecar would both become the sidecar of {to}; move one of them aside first"
        ));
    }
    // An extensionless destination's own sidecar name is its stem sidecar name, which the file owning that stem reads.
    if demoted
        && !stem_packets.is_empty()
        && crate::sidecar::sidecar_path(to, SidecarNaming::Full) == crate::sidecar::sidecar_path(to, SidecarNaming::Stem)
    {
        return Some(format!("rename {from}: its sidecar would become the stem sidecar of another file at {to}; move it aside first"));
    }
    None
}

/// Destinations that may already exist when placing a packet. A new collision after
/// preflight must fail the move, even though placement never overwrites a file.
#[derive(Default)]
struct PacketGuard {
    allowed: Vec<PathBuf>,
    /// The photo, a sibling of its stem at its old name, will own the stem sidecar at the new one
    /// ([`StemShare::Sibling`] only decides the old name): a stray packet there hides its own.
    owns_stem_at_destination: bool,
    /// The destination can't be changed (undo and redo), so a refusal can't ask for another one.
    fixed_destination: bool,
}

struct BatchState<'a> {
    delivered: &'a HashMap<String, Vec<PathBuf>>,
    leaving: &'a HashSet<&'a Path>,
    arriving: &'a HashSet<&'a Path>,
}

enum PacketConflict {
    Leaves(PathBuf, PathBuf),
    OwnedDestination { packet: PathBuf, dst: PathBuf, owner: PathBuf },
}

impl PacketGuard {
    fn check(
        &mut self,
        fs: &ListedSources<'_>,
        (from, to): &(String, String),
        share: StemShare,
        batch: &BatchState<'_>,
        occupied: OccupiedPackets,
    ) -> Option<PacketConflict> {
        let naming = match occupied {
            #[cfg(test)]
            OccupiedPackets::Leave => return None,
            OccupiedPackets::Refuse(n) | OccupiedPackets::RefuseUnlessCopied(n) => n,
        };
        let own = own_sidecars(fs, from, share, batch.delivered);
        if destination_taken(fs, from, to) || demotion_refusal(fs, from, to, share, &own).is_some() {
            return None; // move_recorded reports the more specific refusal.
        }
        let identical =
            |a: &Path, b: &Path| a == b || fs.same_file(a, b) || matches!((fs.packet_version(a), fs.packet_version(b)), (Ok(x), Ok(y)) if x == y);
        let mut planned: Vec<(&Path, PathBuf)> = Vec::new();
        for (index, (sc, kind, spelling)) in present_packets(fs, &own, naming).into_iter().enumerate() {
            let (target, dst_spelling, dst) = sidecar_destination(to, share, *kind, *spelling);
            if let Some(owner) = destination_sidecar_owner(fs, (Path::new(from), Path::new(to)), (target, dst_spelling, &dst), batch.arriving) {
                return Some(PacketConflict::OwnedDestination { packet: sc.clone(), dst, owner });
            }
            if let Some((prev, _)) = planned.iter().find(|(_, p)| p == &dst)
                && !identical(sc, prev)
            {
                return Some(PacketConflict::Leaves(sc.clone(), dst));
            }
            planned.push((sc.as_path(), dst.clone()));
            // A higher-priority spelling can hide the packet even when its exact destination is free.
            if index == 0
                && let Some(earlier) = lookup_at_destination(naming, share, self.owns_stem_at_destination)
                    .candidates(to)
                    .take_while(|p| p != &dst)
                    .find(|p| fs.is_file(p))
                && !identical(sc, &earlier)
            {
                return Some(PacketConflict::Leaves(sc.clone(), earlier));
            }
            if !fs.exists(&dst) {
                continue;
            }
            let shared = matches!(occupied, OccupiedPackets::RefuseUnlessCopied(_))
                && matches!(share, StemShare::Alone | StemShare::DemotedAlone | StemShare::UncopiedAlone)
                && ((target == SidecarNaming::Stem && fs.staying_photo(Path::new(to), batch.leaving))
                    || (*kind == SidecarNaming::Stem && fs.staying_photo(Path::new(from), batch.leaving)));
            if !shared && !identical(sc, &dst) {
                return Some(PacketConflict::Leaves(sc.clone(), dst));
            }
            self.allowed.push(dst);
        }
        None
    }
}

/// The sidecars `own` that are on `fs`, in the order [`PacketGuard::check`] looks at them: those named as the library names
/// them first, then in [`crate::sidecar::sidecar_candidates`] spelling priority order.
fn present_packets<'a>(
    fs: &dyn MoveFs,
    own: &'a [(PathBuf, SidecarNaming, SidecarSpelling)],
    naming: SidecarNaming,
) -> Vec<&'a (PathBuf, SidecarNaming, SidecarSpelling)> {
    let mut present: Vec<_> = own.iter().filter(|sc| is_present(fs, sc)).collect();
    present.sort_by_key(|(_, kind, spelling)| (*kind != naming, *spelling));
    present
}

/// How the photo looks for its sidecar at the new name, whatever share it had at the old one: `owns_stem_there` says whether
/// it will own the stem sidecar there where it didn't at the old name ([`StemShare::Sibling`]).
fn lookup_at_destination(naming: SidecarNaming, share: StemShare, owns_stem_there: bool) -> crate::sidecar::SidecarLookup {
    let owns_stem = match share {
        StemShare::Sibling => owns_stem_there,
        StemShare::Demoted | StemShare::DemotedAlone => false,
        _ => true,
    };
    crate::sidecar::SidecarLookup { naming, owns_stem, region_frame: Default::default() }
}

/// The names that must be free of another photo's packet before the move `(from, to)` places its own: where each of its
/// packets goes, and the names its photo would look at first at the new name. Another spelling of the destination that no
/// packet of the move goes to or hides isn't wanted.
fn wanted_destinations(
    fs: &dyn MoveFs,
    (from, to): &(String, String),
    share: StemShare,
    naming: SidecarNaming,
    owns_stem_there: bool,
) -> Vec<PathBuf> {
    let own = own_sidecars(fs, from, share, &HashMap::new());
    let mut wanted = Vec::new();
    for (index, (_, kind, spelling)) in present_packets(fs, &own, naming).into_iter().enumerate() {
        let (_, _, dst) = sidecar_destination(to, share, *kind, *spelling);
        if index == 0 {
            wanted.extend(lookup_at_destination(naming, share, owns_stem_there).candidates(to).take_while(|p| p != &dst));
        }
        wanted.push(dst);
    }
    wanted
}

/// The original and its copy must still have the content observed when they matched.
/// Never schedule an unchecked deletion for later, when another photo may use this name.
fn remove_copy(fs: &dyn MoveFs, original: &RetainedPacket, copy: &Path) -> std::result::Result<(), String> {
    original.validate(fs)?;
    RetainedPacket { path: copy.to_owned(), version: original.version }.validate(fs)?;
    fs.remove_file(copy).map_err(|e| format!("could not remove sidecar copy {} ({e})", copy.display()))
}

fn move_recorded(
    fs: &dyn MoveFs,
    from: &str,
    to: &str,
    share: StemShare,
    delivered: &HashMap<String, Vec<PathBuf>>,
    guard: Option<&PacketGuard>,
) -> std::result::Result<CompletedSidecars, MoveError> {
    if Path::new(from) == Path::new(to) {
        return Ok(CompletedSidecars::default());
    }
    let fail = |message: String| MoveError { message, moved: false, pending_sidecars: Vec::new(), sidecar_destinations: Vec::new() };
    let (f, t) = (Path::new(from), Path::new(to));
    // `to` may be this very file spelled differently (case-insensitive volume); any other file
    // there — e.g. `img.jpg` next to `IMG.JPG` on a case-sensitive volume — is never replaced
    if destination_taken(fs, from, to) {
        return Err(fail(format!("{to} already exists")));
    }
    let present = |sc: &(PathBuf, SidecarNaming, SidecarSpelling)| is_present(fs, sc);
    let mut own = own_sidecars(fs, from, share, delivered);
    // Undoing a copy: the file's own packet that is still the stem sidecar it was copied from is not moved over it
    // (that would be skipped and leave the copy behind) but removed once the rest has moved. Each is kept with the stem
    // sidecar it copies, which can make it again if the move has to be taken back after it went.
    let mut uncopy: Vec<(PathBuf, RetainedPacket)> = Vec::new();
    if share == StemShare::UncopiedAlone {
        own.retain(|sc| {
            let (path, naming, spelling) = sc;
            let (_, _, stem) = sidecar_destination(to, share, *naming, *spelling);
            if *naming == SidecarNaming::Full
                && is_present(fs, sc)
                && *path != stem
                && !fs.same_file(path, &stem)
                && fs.is_file(&stem)
                && let (Ok(copy), Ok(version)) = (fs.packet_version(path), fs.packet_version(&stem))
                && copy == version
            {
                if !uncopy.iter().any(|(prev, _)| fs.same_entry(prev, path)) {
                    uncopy.push((path.clone(), RetainedPacket { path: stem, version: Some(version) }));
                }
                return false;
            }
            true
        });
    }
    if let Some(message) = demotion_refusal(fs, from, to, share, &own) {
        return Err(fail(message));
    }
    let no_arriving = HashSet::new();
    for sc in own.iter().filter(|sc| present(sc)) {
        let (target, dst_spelling, dst) = sidecar_destination(to, share, sc.1, sc.2);
        if let Some(owner) = destination_sidecar_owner(fs, (f, t), (target, dst_spelling, &dst), &no_arriving) {
            let fixed = guard.is_some_and(|g| g.fixed_destination);
            return Err(fail(destination_owner_message(to, &sc.0, &dst, &owner, fixed)));
        }
    }
    let mut packets: Vec<RetainedPacket> = own
        .iter()
        .filter(|sc| present(sc))
        .map(|(path, _, _)| RetainedPacket { version: fs.packet_version(path).ok(), path: path.clone() })
        .collect();
    move_one(fs, f, t).map_err(|e| fail(format!("rename {from}: {e}")))?;
    let mut done: Vec<SidecarMove> = Vec::new();
    let mut remaining = own.into_iter().filter(present).map(|(sc, naming, spelling)| {
        let (_, _, dst) = sidecar_destination(to, share, naming, spelling);
        // A stem sidecar another photo still uses is copied, not taken away (issue #92), unless
        // the library says it is this file's (issue #4713).
        let owned_stem = naming == SidecarNaming::Stem && matches!(share, StemShare::Owner | StemShare::Demoted);
        let copied = naming == SidecarNaming::Stem && !owned_stem && fs.stem_sibling(&sc).is_some();
        SidecarMove { from: sc, to: dst, copied, owned_stem, companions: Vec::new(), reads: Vec::new() }
    });
    // what went wrong, and the sidecar move that failed (none when removing a copy failed)
    let mut failure: Option<(String, Option<SidecarMove>)> = None;
    for m in remaining.by_ref() {
        if !m.needed(fs) {
            if let Some(g) = guard.filter(|g| !g.allowed.contains(&m.to))
                && fs.is_file(&m.from)
                && fs.exists(&m.to)
                && !fs.same_file(&m.from, &m.to)
                && !matches!((fs.packet_version(&m.from), fs.packet_version(&m.to)), (Ok(a), Ok(b)) if a == b)
            {
                failure = Some((left_behind_message(to, &m.from, &m.to, false, g.fixed_destination), None));
                break;
            }
            continue;
        }
        let aliases = packet_aliases(&packets, fs, &m.from);
        if let Err(e) = m.apply(fs) {
            failure = Some((format!("rename {}: {e}", m.from.display()), Some(m)));
            break;
        }
        advance_packets(&mut packets, &aliases, &m.to, m.copied, fs);
        done.push(m);
    }
    // The copies go last. One that can't be removed fails the move as a sidecar that can't move does: the move is taken
    // back, so nothing reports a copy gone that is still there.
    let mut removed = Vec::new();
    let mut refused: Option<&PathBuf> = None;
    if failure.is_none() {
        for copy in &uncopy {
            if let Err(e) = remove_copy(fs, &copy.1, &copy.0) {
                failure = Some((format!("rename {from}: the copy {} of the stem sidecar could not be removed ({e})", copy.0.display()), None));
                refused = Some(&copy.0);
                break;
            }
            removed.push(copy);
        }
    }
    let Some((mut message, failed)) = failure else {
        return Ok(CompletedSidecars::new(done, packets, uncopy));
    };
    // The file first: if it can't go back, sidecars that moved stay with it.
    if let Err(e) = move_one(fs, t, f) {
        message.push_str(&format!("; {from} could not be moved back ({e}): it is now {to}"));
        if !done.is_empty() {
            let names: Vec<String> = done.iter().map(|m| m.to.display().to_string()).collect();
            message.push_str(&format!(" with its sidecar {}", names.join(", ")));
        }
        // The file stays at the new name, beside the stem sidecar its copies at the old name have the bytes of: they go
        // now, and one that can't is named.
        for (copy, stem) in uncopy.iter().filter(|c| !removed.contains(c) && refused != Some(&c.0)) {
            if let Err(e) = remove_copy(fs, stem, copy) {
                message.push_str(&format!("; the copy {} of the stem sidecar could not be removed ({e})", copy.display()));
            }
        }
        let mut pending_sidecars: Vec<SidecarMove> = failed.into_iter().collect();
        for m in remaining.filter(|m| m.needed(fs)) {
            // The two case spellings can name one file. Keep one operation for
            // those aliases, while retaining distinct sidecars on sensitive volumes.
            let alias = pending_sidecars.iter().any(|p| {
                folded_path(&p.from.to_string_lossy()) == folded_path(&m.from.to_string_lossy())
                    && folded_path(&p.to.to_string_lossy()) == folded_path(&m.to.to_string_lossy())
                    && fs.same_entry(&p.from, &m.from)
            });
            if !alias {
                pending_sidecars.push(m);
            }
        }
        note_companions(&mut pending_sidecars, packets);
        let removed = removed.into_iter().map(|(copy, stem)| (copy.clone(), stem.path.clone()));
        let sidecar_destinations = done.into_iter().map(|m| (m.from, m.to)).chain(removed).collect();
        return Err(MoveError { message, moved: true, pending_sidecars, sidecar_destinations });
    }
    let pending_sidecars = CompletedSidecars::new(done, packets, removed.into_iter().cloned().collect()).roll_back(fs, &mut message);
    Err(MoveError { message, moved: false, pending_sidecars, sidecar_destinations: Vec::new() })
}

/// Sidecar operations that actually succeeded for one physical move.
#[derive(Default, Debug)]
struct CompletedSidecars {
    done: Vec<PacketOp>,
    packets: Vec<RetainedPacket>,
}

#[derive(Debug)]
enum PacketOp {
    Transfer(SidecarMove),
    RemoveCopy(SidecarMove),
}

impl PacketOp {
    fn reversed(self) -> Self {
        match self {
            Self::Transfer(m) if m.copied => Self::RemoveCopy(m),
            Self::Transfer(mut m) => {
                std::mem::swap(&mut m.from, &mut m.to);
                Self::Transfer(m)
            }
            Self::RemoveCopy(m) => Self::Transfer(m),
        }
    }

    fn apply(&self, fs: &dyn MoveFs, packets: &mut Vec<RetainedPacket>) -> std::result::Result<(), String> {
        match self {
            Self::Transfer(m) => {
                let aliases = packet_aliases(packets, fs, &m.from);
                m.apply(fs).map_err(|e| format!("sidecar {} could not be moved back to {} ({e})", m.from.display(), m.to.display()))?;
                advance_packets(packets, &aliases, &m.to, m.copied, fs);
            }
            Self::RemoveCopy(m) => {
                let original = packets
                    .iter()
                    .find(|p| p.path == m.from)
                    .ok_or_else(|| format!("no recorded content version for retained XMP {}", m.from.display()))?;
                if !packets.iter().any(|p| p.path == m.to && p.version == original.version) {
                    return Err(format!("cannot verify recorded XMP copy {}", m.to.display()));
                }
                remove_copy(fs, original, &m.to)?;
                packets.retain(|p| p.path != m.to);
            }
        }
        Ok(())
    }
}

impl CompletedSidecars {
    fn new(done: Vec<SidecarMove>, mut packets: Vec<RetainedPacket>, removed: Vec<(PathBuf, RetainedPacket)>) -> Self {
        let done = done
            .into_iter()
            .map(PacketOp::Transfer)
            .chain(removed.into_iter().map(|(to, stem)| {
                let from = stem.path.clone();
                if !packets.iter().any(|p| p.path == from) {
                    packets.push(stem);
                }
                PacketOp::RemoveCopy(SidecarMove { from, to, copied: true, owned_stem: false, companions: Vec::new(), reads: Vec::new() })
            }))
            .collect();
        Self { done, packets }
    }

    /// Where these operations took each packet ([`SidecarDestinations`]).
    fn destinations(&self) -> impl Iterator<Item = (PathBuf, PathBuf)> + '_ {
        self.done.iter().map(|op| match op {
            PacketOp::Transfer(m) => (m.from.clone(), m.to.clone()),
            PacketOp::RemoveCopy(m) => (m.to.clone(), m.from.clone()),
        })
    }

    fn roll_back(mut self, fs: &dyn MoveFs, message: &mut String) -> Vec<SidecarMove> {
        let mut pending_sidecars = Vec::new();
        for op in self.done.into_iter().rev().map(PacketOp::reversed) {
            if let Err(e) = op.apply(fs, &mut self.packets) {
                message.push_str(&format!("; {e}"));
                if let PacketOp::Transfer(m) = op {
                    pending_sidecars.push(m);
                }
            }
        }
        note_companions(&mut pending_sidecars, self.packets);
        pending_sidecars
    }
}

/// Where successful moves or copies took each packet. A removed copy points back to the packet
/// it was copied from. A packet skipped because its destination was occupied has no entry.
pub(crate) type SidecarDestinations = HashMap<PathBuf, PathBuf>;

/// [`SidecarDestinations`] of a batch that succeeded.
pub(crate) fn completed_destinations(completed: &[CompletedMove<'_>]) -> SidecarDestinations {
    completed.iter().flat_map(|m| m.sidecars.destinations()).collect()
}

/// A completed photo move and the sidecar operations that went with it.
#[derive(Debug)]
pub(crate) struct CompletedMove<'a> {
    pub(super) from: &'a str,
    pub(super) to: &'a str,
    sidecars: CompletedSidecars,
}

impl<'a> CompletedMove<'a> {
    fn reverse(self, fs: &dyn MoveFs) -> std::result::Result<Self, MoveError> {
        let Self { from, to, sidecars: CompletedSidecars { done, packets } } = self;
        let fail = |message| MoveError { message, moved: false, pending_sidecars: Vec::new(), sidecar_destinations: Vec::new() };
        move_photo_back(fs, from, to).map_err(fail)?;
        let mut reversed = CompletedSidecars { done: Vec::new(), packets };
        let mut remaining = done.into_iter().rev().map(PacketOp::reversed);
        while let Some(op) = remaining.next() {
            if let Err(mut message) = op.apply(fs, &mut reversed.packets) {
                // As for a forward move, put the photo back first. Its completed packet operations
                // follow it only if it moved. Otherwise, retain the unfinished packet transfers.
                let (moved, pending_sidecars, sidecar_destinations) = match move_photo_back(fs, to, from) {
                    Ok(()) => (false, reversed.roll_back(fs, &mut message), Vec::new()),
                    Err(e) => {
                        message.push_str(&format!("; {e}"));
                        let mut pending = Vec::new();
                        if let PacketOp::Transfer(m) = op {
                            pending.push(m);
                        }
                        for op in remaining {
                            match op {
                                PacketOp::Transfer(m) => pending.push(m),
                                PacketOp::RemoveCopy(_) => {
                                    if let Err(e) = op.apply(fs, &mut reversed.packets) {
                                        message.push_str(&format!("; {e}"));
                                    }
                                }
                            }
                        }
                        let destinations = reversed.destinations().collect();
                        note_companions(&mut pending, reversed.packets);
                        (true, pending, destinations)
                    }
                };
                return Err(MoveError { message, moved, pending_sidecars, sidecar_destinations });
            }
            reversed.done.push(op);
        }
        Ok(Self { from: to, to: from, sidecars: reversed })
    }
}

fn move_photo_back(fs: &dyn MoveFs, from: &str, to: &str) -> std::result::Result<(), String> {
    if Path::new(from) == Path::new(to) {
        return Ok(());
    }
    move_one(fs, Path::new(to), Path::new(from)).map_err(|e| format!("{to} could not be moved back to {from}: {e}"))
}

/// What a failed batch of photo moves left behind.
#[derive(Debug)]
pub(crate) struct BatchMoveError {
    /// The first failure and every move that could not be undone.
    pub message: String,
    /// Moves that stayed done, (from, to): those files are at `to` now.
    pub stuck: Vec<(String, String)>,
    /// Sidecars still separated from the path where their photo ended up, in either direction.
    pub pending_sidecars: Vec<SidecarMove>,
    /// Every file did go back: the failure is another one (the library could not follow them).
    pub files_back: bool,
    /// Packet destinations for moves that stayed done.
    pub sidecar_destinations: Vec<(PathBuf, PathBuf)>,
}

/// [`move_all_shared`] with every file [`StemShare::Alone`].
#[cfg(test)]
pub(crate) fn move_all(fs: &dyn MoveFs, moves: &[(String, String)]) -> std::result::Result<(), BatchMoveError> {
    move_all_shared(fs, moves, &StemShares::new())
}

/// Move files in tests without checking for packets they would leave behind.
#[cfg(test)]
pub(crate) fn move_all_shared(fs: &dyn MoveFs, moves: &[(String, String)], shares: &StemShares) -> std::result::Result<(), BatchMoveError> {
    move_all_guarded(fs, moves, shares, &HashMap::new(), &HashSet::new(), OccupiedPackets::Leave).map(|_| ())
}

/// The message for a move that would take another photo's XMP sidecar at its destination. Rename and Move to Folder can
/// be asked for another name; Undo and redo have fixed destinations. Either way, offer a way to keep the other photo's
/// edits there.
fn sidecar_conflict(fs: &dyn MoveFs, moves: &[(String, String)], to: &str, packet: &Path, owner: &str) -> String {
    let packet = packet.file_name().unwrap_or_default().to_string_lossy();
    let message = format!("Moving to {to} would take another photo's XMP sidecar, {packet}.");
    // A departing file may have left its packet behind. After rollback it can be the owner
    // again, so don't tell the user to give that packet to the remaining sibling.
    let own = crate::sidecar::SidecarLookup { naming: SidecarNaming::Full, owns_stem: false, region_frame: Default::default() };
    if moves.iter().any(|(from, _)| crate::sidecar::same_stem(from, to))
        || Path::new(owner).extension().is_none()
        || own.candidates(owner).any(|p| fs.exists(&p))
    {
        return format!("{message} Move {packet} to a safe place outside this folder without replacing any file, then try again.");
    }
    let name = Path::new(owner).file_name().unwrap_or_default().to_string_lossy();
    format!("{message} It belongs to {name}. Rename {packet} to {name}.xmp without replacing any file, then try again.")
}

/// The message for a move that would leave `packet` behind, because `there` is taken. Undo and redo have fixed
/// destinations (`fixed_destination`): they can't be asked for another name or folder, only for the way out of the file
/// that is in the way.
fn left_behind_message(to: &str, packet: &Path, there: &Path, delivered: bool, fixed_destination: bool) -> String {
    let (packet, there) = (packet.display(), there.display());
    match (delivered, fixed_destination) {
        (true, false) => format!("Two selected photos need the same XMP sidecar name {there}. Choose different names or separate folders."),
        (true, true) => format!(
            "Two of these photos need the same XMP sidecar name {there}. Move {packet} to a safe place outside this folder without replacing any file, then try Undo or Redo again."
        ),
        (false, false) => {
            format!("Moving to {to} would conflict with a different XMP sidecar at {there}. To keep {packet}, choose a different name or folder.")
        }
        (false, true) => format!(
            "Moving to {to} would conflict with a different XMP sidecar at {there}. To keep {packet}, move {there} to a safe place outside this folder without replacing any file, then try Undo or Redo again."
        ),
    }
}

fn destination_owner_message(to: &str, packet: &Path, dst: &Path, owner: &Path, fixed_destination: bool) -> String {
    let (packet, dst, owner) = (packet.display(), dst.display(), owner.display());
    if fixed_destination {
        format!(
            "Moving to {to} would place XMP sidecar {dst} under another photo's name ({owner}). To keep {packet}, move {packet} or {owner} to a safe place outside this folder without replacing any file, then try Undo or Redo again."
        )
    } else {
        format!(
            "Moving to {to} would place XMP sidecar {dst} under another photo's name ({owner}). To keep {packet}, choose a different name or folder."
        )
    }
}

/// Whether `packet`, the stem sidecar at a destination, has the bytes of the stem sidecar `from` has now: what the move
/// would deliver is already there (a copy this file's own earlier move made and its undo left behind, as an undo skips
/// a copy back over a sidecar that exists), so the move takes nothing from another photo.
fn is_copy_of_own_packet(fs: &dyn MoveFs, from: &str, packet: &Path) -> bool {
    packet_path(fs, from, SidecarNaming::Stem)
        .is_some_and(|own| matches!((fs.packet_version(&own), fs.packet_version(packet)), (Ok(a), Ok(b)) if a == b))
}

/// Why a move of a batch can't go ahead yet.
enum Conflict<'a> {
    /// It would take this packet, which belongs to this other photo.
    Takes(PathBuf, std::borrow::Cow<'a, str>),
    /// It would leave the photo's first packet behind, as the second is where it would go.
    Leaves(PathBuf, PathBuf),
    /// Placing a recased full-name packet would land under another photo's exact-name sidecar path.
    OwnedDestination { packet: PathBuf, dst: PathBuf, owner: PathBuf },
}

/// Check the destination packet just before its move: an earlier owner in the batch may have taken it along.
/// `occupied` says what to do about the photo's own packet that the move would leave behind.
/// Returns the moves in the order they were completed, which can differ from the order of `moves` (an arriving move
/// waits for the departing one): moving them back has to reverse this order.
pub(crate) fn move_all_guarded<'a>(
    disk: &dyn MoveFs,
    moves: &'a [(String, String)],
    shares: &StemShares,
    displaces: &HashMap<String, String>,
    arrives_owning: &HashSet<(String, String)>,
    occupied: OccupiedPackets,
) -> std::result::Result<Vec<CompletedMove<'a>>, BatchMoveError> {
    let listed = ListedSources::new(disk, moves);
    let fs: &dyn MoveFs = &listed;
    let share = |a: &str, b: &str| share_of(shares, a, b).unwrap_or_default();
    let mut done = Vec::new();
    let mut delivered: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut remaining: std::collections::VecDeque<_> = moves.iter().collect();
    let mut leaving: HashSet<_> = moves.iter().map(|(from, _)| Path::new(from)).collect();
    let arriving: HashSet<_> = moves.iter().map(|(_, to)| Path::new(to)).collect();
    let guarded = match occupied {
        #[cfg(test)]
        OccupiedPackets::Leave => false,
        OccupiedPackets::Refuse(_) | OccupiedPackets::RefuseUnlessCopied(_) => true,
    };
    // A full name for one photo can be the stem of another (b.jpg and b.jpg.dng).
    // Index actual packets, so either spelling waits for a move that vacates it.
    let mut departing = HashMap::<String, Vec<&Path>>::new();
    let mut departing_stems = HashSet::new();
    // Exact photo paths currently claimed by a departing recased full-name sidecar
    // (e.g. `/p/a.JPG` for `/p/a.JPG.xmp` leaving with `/p/a.jpg`): a photo moving to `/p/a.JPG`
    // must wait for that sidecar to leave first so it doesn't adopt it.
    let mut departing_recased_owners = HashMap::<PathBuf, Vec<(&str, PathBuf)>>::new();
    // The names each move needs free, by its source path: it waits only for a move that vacates one of those.
    let mut wanted = HashMap::<&str, Vec<PathBuf>>::new();
    let mut wanted_owners = HashMap::<&str, Vec<PathBuf>>::new();
    if guarded && moves.len() > 1 {
        for (from, to) in moves {
            let decision = share(from, to);
            for (packet, naming, spelling) in own_sidecars(fs, from, decision, &delivered).into_iter().filter(|sc| is_present(fs, sc)) {
                let (target, dst_spelling, dst) = sidecar_destination(to, decision, naming, spelling);
                let key = folded_path(&packet.to_string_lossy());
                if key != folded_path(&dst.to_string_lossy()) {
                    if naming == SidecarNaming::Stem {
                        departing_stems.insert(key.clone());
                    }
                    departing.entry(key).or_default().push(Path::new(from));
                }
                if naming == SidecarNaming::Full && spelling.photo_ext != PhotoExtCase::Exact {
                    departing_recased_owners.entry(packet.with_extension("")).or_default().push((from.as_str(), packet.clone()));
                }
                if target == SidecarNaming::Full && dst_spelling.photo_ext != PhotoExtCase::Exact {
                    let other = dst.with_extension("");
                    if other != Path::new(to) && !arriving.contains(other.as_path()) {
                        wanted_owners.entry(from.as_str()).or_default().push(other);
                    }
                }
            }
        }
        let naming = match occupied {
            #[cfg(test)]
            OccupiedPackets::Leave => None,
            OccupiedPackets::Refuse(naming) | OccupiedPackets::RefuseUnlessCopied(naming) => Some(naming),
        };
        if let Some(naming) = naming {
            for m in moves {
                let mut names = wanted_destinations(fs, m, share(&m.0, &m.1), naming, arrives_owning.contains(&share_key(&m.0, &m.1)));
                // Arriving first can make a departing photo copy its stem packet for the new sibling. A packet
                // with the same path that the departing photo treats as its full-name packet still moves.
                let stem = crate::sidecar::sidecar_path(&m.1, SidecarNaming::Stem);
                if displaces.contains_key(&m.1) || departing_stems.contains(&folded_path(&stem.to_string_lossy())) {
                    names.push(stem);
                }
                wanted.insert(m.0.as_str(), names);
            }
        }
    }
    let mut deferred = 0;
    while let Some(m) = remaining.pop_front() {
        // Defer before comparing bytes. Even an identical packet may leave with
        // its owner. After a full pass allow identical packets to break a cycle.
        let recased_taker = || {
            departing_recased_owners
                .get(Path::new(&m.1))
                .and_then(|owners| owners.iter().find(|(owner, _)| *owner != m.0.as_str() && leaving.contains(Path::new(owner))))
        };
        let waits = || {
            wanted.get(m.0.as_str()).is_some_and(|names| {
                names.iter().any(|dst| {
                    departing
                        .get(&folded_path(&dst.to_string_lossy()))
                        .is_some_and(|owners| owners.iter().any(|owner| *owner != Path::new(&m.0) && leaving.contains(owner)))
                })
            }) || wanted_owners
                .get(m.0.as_str())
                .is_some_and(|owners| owners.iter().any(|other| other.as_path() != Path::new(&m.0) && leaving.contains(other.as_path())))
                || recased_taker().is_some()
        };
        if deferred < remaining.len() && (!departing.is_empty() || !wanted_owners.is_empty() || !departing_recased_owners.is_empty()) && waits() {
            remaining.push_back(m);
            deferred += 1;
            continue;
        }
        let mut guard = PacketGuard {
            owns_stem_at_destination: arrives_owning.contains(&share_key(&m.0, &m.1)),
            fixed_destination: matches!(occupied, OccupiedPackets::RefuseUnlessCopied(_)),
            ..Default::default()
        };
        let conflict = if let Some(owner) = displaces.get(&m.1)
            && !crate::sidecar::same_stem(&m.0, &m.1)
            && let Some(packet) = packet_path(fs, &m.1, SidecarNaming::Stem)
            && !is_copy_of_own_packet(disk, &m.0, &packet)
        {
            Some(Conflict::Takes(packet, std::borrow::Cow::Borrowed(owner.as_str())))
        } else if let Some((owner, packet)) = recased_taker() {
            Some(Conflict::Takes(packet.clone(), std::borrow::Cow::Borrowed(*owner)))
        } else if guarded && let Some((packet, owner)) = staying_recased_owner(&listed, &m.0, &m.1) {
            Some(Conflict::Takes(packet, std::borrow::Cow::Owned(owner.to_string_lossy().into_owned())))
        } else {
            let batch = BatchState { delivered: &delivered, leaving: &leaving, arriving: &arriving };
            guard.check(&listed, m, share(&m.0, &m.1), &batch, occupied).map(|conflict| match conflict {
                PacketConflict::Leaves(packet, there) => Conflict::Leaves(packet, there),
                PacketConflict::OwnedDestination { packet, dst, owner } => Conflict::OwnedDestination { packet, dst, owner },
            })
        };
        let result = if let Some(conflict) = conflict {
            let message = match conflict {
                Conflict::Takes(packet, owner) => sidecar_conflict(disk, moves, &m.1, &packet, &owner),
                Conflict::Leaves(packet, there) => {
                    let installed = delivered.contains_key(&folded_path(&there.to_string_lossy()));
                    left_behind_message(&m.1, &packet, &there, installed, guard.fixed_destination)
                }
                Conflict::OwnedDestination { packet, dst, owner } => destination_owner_message(&m.1, &packet, &dst, &owner, guard.fixed_destination),
            };
            Err(MoveError { message, moved: false, pending_sidecars: Vec::new(), sidecar_destinations: Vec::new() })
        } else {
            move_recorded(fs, &m.0, &m.1, share(&m.0, &m.1), &delivered, guarded.then_some(&guard))
        };
        let e = match result {
            Ok(sidecars) => {
                leaving.remove(Path::new(&m.0));
                deferred = 0;
                for op in sidecars.done.iter().filter_map(|op| match op {
                    PacketOp::Transfer(m) => Some(m),
                    PacketOp::RemoveCopy(_) => None,
                }) {
                    delivered.entry(folded_path(&op.to.to_string_lossy())).or_default().push(op.to.clone());
                }
                done.push(CompletedMove { from: &m.0, to: &m.1, sidecars });
                continue;
            }
            Err(e) => e,
        };
        return Err(roll_back_batch(fs, &m.0, &m.1, e, done));
    }
    Ok(done)
}

fn roll_back_batch(fs: &dyn MoveFs, from: &str, to: &str, e: MoveError, done: Vec<CompletedMove<'_>>) -> BatchMoveError {
    let mut message = e.message;
    let mut pending_sidecars = e.pending_sidecars;
    let mut sidecar_destinations = e.sidecar_destinations;
    let mut stuck = Vec::new();
    if e.moved {
        stuck.push((from.to_owned(), to.to_owned()));
    }
    for CompletedMove { from, to, sidecars } in done.into_iter().rev() {
        if let Err(e) = move_photo_back(fs, from, to) {
            message.push_str(&format!("; {e}"));
            // Its packets stay with the photo at its destination.
            stuck.push((from.to_owned(), to.to_owned()));
            sidecar_destinations.extend(sidecars.destinations());
        } else {
            pending_sidecars.extend(sidecars.roll_back(fs, &mut message));
        }
    }
    BatchMoveError { message, stuck, pending_sidecars, files_back: false, sidecar_destinations }
}

/// Reverse the recorded moves after a catalog rejection. A failed reverse move takes back
/// the earlier reversals, reporting those that stayed reversed and any packet repairs.
pub(super) fn reverse_completed(fs: &dyn MoveFs, completed: Vec<CompletedMove<'_>>) -> std::result::Result<(), BatchMoveError> {
    let mut done = Vec::new();
    for m in completed.into_iter().rev() {
        let (from, to) = (m.to, m.from);
        match m.reverse(fs) {
            Ok(reversed) => done.push(reversed),
            Err(e) => return Err(roll_back_batch(fs, from, to, e, done)),
        }
    }
    Ok(())
}

/// A pre-existing blank display name can come back in an inverse even though
/// SetFile rejects blank names. Use the file's own name for physical recovery.
/// Catalog-only Relink can restore the original metadata verbatim.
pub(crate) fn repair_inverse_names(op: &mut Op) {
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::Batch { ops } => pending.extend(ops),
            Op::SetFile { file_name, source: Source::File { path }, .. } if file_name.trim().is_empty() => {
                if let Some(name) = Path::new(path).file_name() {
                    *file_name = name.to_string_lossy().into_owned();
                }
            }
            _ => {}
        }
    }
}

/// `rest`, what is left of a rollback that failed part-way, once the files were moved back (`moved_back`, the result of
/// [`reverse_completed`]): the `SetFile`s of a photo whose file did go back become `Relink`s, the same
/// change to the catalog that moves no file; those of a photo whose file stayed where it went keep moving it. A photo is
/// judged by the path its last `SetFile` points to, as `Session::file_moves` plans its move. The result is a `Batch` of
/// `corrections` (the ops that undo the path corrections already made, which must run first) followed by the rewritten
/// rest; with no corrections it is the rewritten rest alone.
pub(crate) fn rest_after_move_back(rest: Op, moved_back: &std::result::Result<(), BatchMoveError>, mut corrections: Vec<Op>) -> Op {
    fn targets<'a>(op: &'a Op, out: &mut HashMap<PhotoId, &'a str>) {
        match op {
            Op::Batch { ops } => ops.iter().for_each(|op| targets(op, out)),
            Op::SetFile { id, source: Source::File { path }, .. } => {
                out.insert(*id, path);
            }
            _ => {}
        }
    }
    fn rewrite(op: Op, back: &HashSet<PhotoId>) -> Op {
        match op {
            Op::Batch { ops } => Op::Batch { ops: ops.into_iter().map(|op| rewrite(op, back)).collect() },
            Op::SetFile { id, file_name, source } if back.contains(&id) => Op::Relink { id, file_name, source, format: None, kind: None },
            op => op,
        }
    }
    let mut to = HashMap::new();
    targets(&rest, &mut to);
    // (on a failed move back, `stuck` holds the moves back that stayed done: those files are at their old path)
    let back: HashSet<PhotoId> = to
        .into_iter()
        .filter(|(_, path)| match moved_back {
            Ok(()) => true,
            Err(e) => e.stuck.iter().any(|m| Path::new(&m.1) == Path::new(path)),
        })
        .map(|(id, _)| id)
        .collect();
    let mut rest = rewrite(rest, &back);
    repair_inverse_names(&mut rest);
    // Undo the path corrections first. These files are still at the new
    // paths and must move, even though their original inverses succeeded.
    if corrections.is_empty() {
        return rest;
    }
    match rest {
        Op::Batch { ops } => corrections.extend(ops),
        op => corrections.push(op),
    }
    Op::Batch { ops: corrections }
}

/// Final `SetFile` per photo (nested batches included), filtered by destination only afterward.
pub(super) fn set_file_ops_to(op: &Op, to: &HashSet<&str>, out: &mut Vec<Op>) {
    let mut pending = vec![op];
    let mut order = Vec::new();
    let mut final_ops = HashMap::new();
    while let Some(op) = pending.pop() {
        match op {
            Op::Batch { ops } => pending.extend(ops.iter().rev()),
            Op::SetFile { id, .. } if final_ops.insert(*id, op).is_none() => order.push(*id),
            _ => {}
        }
    }
    out.extend(order.into_iter().filter_map(|id| {
        let op = final_ops.get(&id).copied()?;
        matches!(op, Op::SetFile { source: Source::File { path }, .. } if to.contains(path.as_str())).then(|| op.clone())
    }));
}
