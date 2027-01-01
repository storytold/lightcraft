use super::fs::{ListedSources, MoveFs, RealFs, folded_path, has_temp_name, is_respelling, left_at, move_one, sidecars};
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
    /// The file ended up at neither path: a change of letter case left it under its temporary name (issue #5848).
    pub(crate) stranded: Option<Box<StrandedFile>>,
}

impl MoveError {
    fn stranded(message: String, file: StrandedFile) -> MoveError {
        MoveError { message, moved: false, pending_sidecars: Vec::new(), stranded: Some(Box::new(file)) }
    }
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

/// The sidecar on disk, keeping its extension's spelling for recovery messages.
fn packet_path(fs: &dyn MoveFs, path: &str, naming: SidecarNaming) -> Option<PathBuf> {
    sidecars(path).into_iter().find(|(sc, n, upper)| *n == naming && fs.is_file(sc) && (!*upper || fs.listed(sc))).map(|(sc, _, _)| sc)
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

/// The sidecar names a move of `from` decided as `share` looks for, whether or not they are there ([`is_present`]).
fn own_sidecars(fs: &dyn MoveFs, from: &str, share: StemShare, delivered: &HashMap<String, Vec<PathBuf>>) -> Vec<(PathBuf, SidecarNaming, bool)> {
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
    if Path::new(from).extension().is_none() {
        all.retain(|(_, naming, _)| *naming == SidecarNaming::Stem);
    }
    let leaves_stem = matches!(share, StemShare::Sibling | StemShare::Promoted | StemShare::UncopiedAlone);
    let stem_paths: Vec<PathBuf> = all.iter().filter(|(_, naming, _)| *naming == SidecarNaming::Stem).map(|(sc, _, _)| sc.clone()).collect();
    all.into_iter().filter(|(sc, naming, _)| !leaves_stem || (*naming != SidecarNaming::Stem && !stem_paths.contains(sc))).collect()
}

/// An upper-case `.XMP` spelling that only answers through a case-insensitive volume is the
/// lower-case sidecar: track and move it under its own name, so `a.xmp` doesn't become `b.XMP`.
fn is_present(fs: &dyn MoveFs, (sc, _, upper): &(PathBuf, SidecarNaming, bool)) -> bool {
    fs.is_file(sc) && (!*upper || fs.listed(sc))
}

/// Where a move to `to` decided as `share` takes the sidecar named `naming` (`upper`: spelled `.XMP`), and how it is
/// named there.
fn sidecar_destination(to: &str, share: StemShare, naming: SidecarNaming, upper: bool) -> (SidecarNaming, PathBuf) {
    // (a demoted file's stem packet is named for the file, and a promoted file's own packet for the stem)
    let dst_naming = match (share, naming) {
        (StemShare::Demoted | StemShare::DemotedAlone, SidecarNaming::Stem) => SidecarNaming::Full,
        (StemShare::Promoted | StemShare::UncopiedAlone, SidecarNaming::Full) => SidecarNaming::Stem,
        _ => naming,
    };
    let mut dst = crate::sidecar::sidecar_path(to, dst_naming);
    if upper {
        dst = dst.with_extension("XMP");
    }
    (dst_naming, dst)
}

/// Why the sidecars `own` of `from` can't be demoted at `to`, if they can't.
fn demotion_refusal(fs: &dyn MoveFs, from: &str, to: &str, share: StemShare, own: &[(PathBuf, SidecarNaming, bool)]) -> Option<String> {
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

impl PacketGuard {
    fn check(
        &mut self,
        fs: &ListedSources<'_>,
        (from, to): &(String, String),
        share: StemShare,
        delivered: &HashMap<String, Vec<PathBuf>>,
        occupied: OccupiedPackets,
        leaving: &HashSet<&Path>,
    ) -> Option<(PathBuf, PathBuf)> {
        let naming = match occupied {
            #[cfg(test)]
            OccupiedPackets::Leave => return None,
            OccupiedPackets::Refuse(n) | OccupiedPackets::RefuseUnlessCopied(n) => n,
        };
        let own = own_sidecars(fs, from, share, delivered);
        if destination_taken(fs, from, to) || demotion_refusal(fs, from, to, share, &own).is_some() {
            return None; // move_recorded reports the more specific refusal.
        }
        let identical =
            |a: &Path, b: &Path| a == b || fs.same_file(a, b) || matches!((fs.packet_version(a), fs.packet_version(b)), (Ok(x), Ok(y)) if x == y);
        for (index, (sc, kind, upper)) in present_packets(fs, &own, naming).into_iter().enumerate() {
            let (target, dst) = sidecar_destination(to, share, *kind, *upper);
            // A higher-priority spelling can hide the packet even when its exact destination is free.
            if index == 0
                && let Some(earlier) = lookup_at_destination(naming, share, self.owns_stem_at_destination)
                    .candidates(to)
                    .take_while(|p| p != &dst)
                    .find(|p| fs.is_file(p))
                && !identical(sc, &earlier)
            {
                return Some((sc.clone(), earlier));
            }
            if !fs.exists(&dst) {
                continue;
            }
            let shared = matches!(occupied, OccupiedPackets::RefuseUnlessCopied(_))
                && matches!(share, StemShare::Alone | StemShare::DemotedAlone | StemShare::UncopiedAlone)
                && ((target == SidecarNaming::Stem && fs.staying_photo(Path::new(to), leaving))
                    || (*kind == SidecarNaming::Stem && fs.staying_photo(Path::new(from), leaving)));
            if !shared && !identical(sc, &dst) {
                return Some((sc.clone(), dst));
            }
            self.allowed.push(dst);
        }
        None
    }
}

/// The sidecars `own` that are on `fs`, in the order [`PacketGuard::check`] looks at them: those named as the library names
/// them first, an upper-case spelling after the lower-case one.
fn present_packets<'a>(fs: &dyn MoveFs, own: &'a [(PathBuf, SidecarNaming, bool)], naming: SidecarNaming) -> Vec<&'a (PathBuf, SidecarNaming, bool)> {
    let mut present: Vec<_> = own.iter().filter(|sc| is_present(fs, sc)).collect();
    present.sort_by_key(|(_, kind, upper)| (*kind != naming, *upper));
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
    for (index, (_, kind, upper)) in present_packets(fs, &own, naming).into_iter().enumerate() {
        let (_, dst) = sidecar_destination(to, share, *kind, *upper);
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
    let fail = |message: String| MoveError { message, moved: false, pending_sidecars: Vec::new(), stranded: None };
    let (f, t) = (Path::new(from), Path::new(to));
    // `to` may be this very file spelled differently (case-insensitive volume); any other file
    // there — e.g. `img.jpg` next to `IMG.JPG` on a case-sensitive volume — is never replaced
    if destination_taken(fs, from, to) {
        return Err(fail(format!("{to} already exists")));
    }
    let present = |sc: &(PathBuf, SidecarNaming, bool)| is_present(fs, sc);
    let mut own = own_sidecars(fs, from, share, delivered);
    // Undoing a copy: the file's own packet that is still the stem sidecar it was copied from is not moved over it
    // (that would be skipped and leave the copy behind) but removed once the rest has moved. Each is kept with the stem
    // sidecar it copies, which can make it again if the move has to be taken back after it went.
    let mut uncopy: Vec<(PathBuf, RetainedPacket)> = Vec::new();
    if share == StemShare::UncopiedAlone {
        own.retain(|sc| {
            let (path, naming, upper) = sc;
            let mut stem = crate::sidecar::sidecar_path(to, SidecarNaming::Stem);
            if *upper {
                stem = stem.with_extension("XMP");
            }
            if *naming == SidecarNaming::Full
                && fs.is_file(path)
                && (!*upper || fs.listed(path))
                && *path != stem
                && !fs.same_file(path, &stem)
                && fs.is_file(&stem)
                && let (Ok(copy), Ok(version)) = (fs.packet_version(path), fs.packet_version(&stem))
                && copy == version
            {
                uncopy.push((path.clone(), RetainedPacket { path: stem, version: Some(version) }));
                return false;
            }
            true
        });
    }
    if let Some(message) = demotion_refusal(fs, from, to, share, &own) {
        return Err(fail(message));
    }
    let mut packets: Vec<RetainedPacket> = own
        .iter()
        .filter(|sc| present(sc))
        .map(|(path, _, _)| RetainedPacket { version: fs.packet_version(path).ok(), path: path.clone() })
        .collect();
    let moved = move_one(fs, f, t);
    let mut done: Vec<SidecarMove> = Vec::new();
    let mut remaining = own.into_iter().filter(present).map(|(sc, naming, upper)| {
        let (_, dst) = sidecar_destination(to, share, naming, upper);
        // A stem sidecar another photo still uses is copied, not taken away (issue #92), unless
        // the library says it is this file's (issue #4713).
        let owned_stem = naming == SidecarNaming::Stem && matches!(share, StemShare::Owner | StemShare::Demoted);
        let copied = naming == SidecarNaming::Stem && !owned_stem && fs.stem_sibling(&sc).is_some();
        SidecarMove { from: sc, to: dst, copied, owned_stem, companions: Vec::new() }
    });
    if let Err(e) = moved {
        let message = format!("rename {from}: {e}");
        let Some(at) = left_at(&e) else { return Err(fail(message)) };
        // (also one with nothing to do at the new name: it isn't beside the temporary one)
        let completed = CompletedSidecars { packets, ..Default::default() };
        return Err(MoveError::stranded(message, StrandedFile { at: at.to_path_buf(), completed, waiting: remaining.collect() }));
    }
    // what went wrong, and the sidecar move that failed (none when removing a copy failed)
    let mut failure: Option<(String, Option<SidecarMove>)> = None;
    // that move as far as it got, when it left the sidecar under a temporary name
    let mut partway: Option<SidecarMove> = None;
    let mut skipped: Vec<SidecarMove> = Vec::new();
    for m in remaining.by_ref() {
        // (where `.XMP` answers to `.xmp` too, one that just moved is there under both names: one file, which moves once)
        if done.iter().any(|d| is_respelling(fs, &m.from, &d.to)) && !fs.listed(&m.from) {
            continue;
        }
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
            if let Some(original) = original_of_spare_copy(fs, &m) {
                packets.retain(|p| p.path != m.from);
                // (on a case-insensitive volume one copy can be present under both spellings: it is removed once)
                if !uncopy.iter().any(|(copy, _)| fs.same_file(copy, &m.from)) {
                    uncopy.push((m.from, original));
                }
            } else {
                skipped.push(m);
            }
            continue;
        }
        let aliases = packet_aliases(&packets, fs, &m.from);
        if let Err(e) = m.apply(fs) {
            let message = format!("rename {}: {e}", m.from.display());
            let (got, rest) = m.stopped_at(left_at(&e));
            if let Some(got) = &got {
                advance_packets(&mut packets, &aliases, &got.to, false, fs);
            }
            partway = got;
            failure = Some((message, Some(rest)));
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
        return Ok(CompletedSidecars::new(done, packets, uncopy, skipped));
    };
    // The file first: if it can't go back, sidecars that moved stay with it.
    let back = move_one(fs, t, f);
    if let Err(e) = &back
        && left_at(e).is_none()
    {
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
                    && fs.same_file(&p.from, &m.from)
            });
            if !alias {
                pending_sidecars.push(m);
            }
        }
        note_companions(&mut pending_sidecars, packets);
        return Err(MoveError { message, moved: true, pending_sidecars, stranded: None });
    }
    // (a sidecar left under a temporary name is taken back from there, not moved again)
    let failed = failed.filter(|_| partway.is_none());
    done.extend(partway);
    let completed = CompletedSidecars::new(done, packets, removed.into_iter().cloned().collect(), skipped);
    if let Err(e) = &back
        && let Some(at) = left_at(e)
    {
        message.push_str(&format!("; {from} could not be moved back: {e}"));
        let waiting = failed.into_iter().chain(remaining).collect();
        return Err(MoveError::stranded(message, StrandedFile { at: at.to_path_buf(), completed, waiting }));
    }
    let pending_sidecars = completed.roll_back(fs, &mut message);
    Err(MoveError { message, moved: false, pending_sidecars, stranded: None })
}

/// What `m`, whose destination exists, would leave a copy of under a temporary name: a photo left under one was given a
/// copy of the stem sidecar it shares, and now it is beside that sidecar again (issue #5848). `None` for a copy that was
/// changed since: it is no copy any more, and stays.
fn original_of_spare_copy(fs: &dyn MoveFs, m: &SidecarMove) -> Option<RetainedPacket> {
    if !has_temp_name(&m.from) || fs.same_file(&m.from, &m.to) || fs.stem_sibling(&m.from).is_some() {
        return None;
    }
    let (copy, original) = (fs.packet_version(&m.from).ok()?, fs.packet_version(&m.to).ok()?);
    (copy == original).then(|| RetainedPacket { path: m.to.clone(), version: Some(original) })
}

/// Why a file or sidecar could not be moved back.
struct NotMovedBack {
    message: String,
    /// The temporary name it is under now, when that is what the failure left ([`left_at`]).
    at: Option<PathBuf>,
}

impl From<String> for NotMovedBack {
    fn from(message: String) -> Self {
        NotMovedBack { message, at: None }
    }
}

/// Sidecar operations that actually succeeded for one physical move.
#[derive(Clone, Default, Debug, PartialEq)]
struct CompletedSidecars {
    done: Vec<PacketOp>,
    packets: Vec<RetainedPacket>,
    /// Those not done because their destination exists. In a change of letter case that is the sidecar itself: another file
    /// shares it (issue #92), or only the photo's extension changed. A photo left under a temporary name still needs it there.
    skipped: Vec<SidecarMove>,
}

#[derive(Clone, Debug, PartialEq)]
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

    /// While this operation isn't done: what takes its packet along with the photo when that goes somewhere else. A copy
    /// made for the photo goes with it.
    fn taking_along(self) -> SidecarMove {
        match self {
            Self::Transfer(m) => m,
            Self::RemoveCopy(m) => SidecarMove { from: m.to, to: m.from, copied: false, ..m },
        }
    }

    fn apply(&self, fs: &dyn MoveFs, packets: &mut Vec<RetainedPacket>) -> std::result::Result<(), NotMovedBack> {
        match self {
            Self::Transfer(m) => {
                let aliases = packet_aliases(packets, fs, &m.from);
                let moved = m.apply(fs);
                let now = match &moved {
                    Ok(()) => Some(m.to.as_path()),
                    Err(e) => left_at(e),
                };
                if let Some(now) = now {
                    advance_packets(packets, &aliases, now, m.copied, fs);
                }
                moved.map_err(|e| NotMovedBack {
                    message: format!("sidecar {} could not be moved back to {} ({e})", m.from.display(), m.to.display()),
                    at: left_at(&e).map(Path::to_path_buf),
                })?;
            }
            Self::RemoveCopy(m) => {
                let original = packets
                    .iter()
                    .find(|p| p.path == m.from)
                    .ok_or_else(|| format!("no recorded content version for retained XMP {}", m.from.display()))?;
                if !packets.iter().any(|p| p.path == m.to && p.version == original.version) {
                    return Err(format!("cannot verify recorded XMP copy {}", m.to.display()).into());
                }
                remove_copy(fs, original, &m.to)?;
                packets.retain(|p| p.path != m.to);
            }
        }
        Ok(())
    }
}

impl CompletedSidecars {
    fn new(done: Vec<SidecarMove>, mut packets: Vec<RetainedPacket>, removed: Vec<(PathBuf, RetainedPacket)>, skipped: Vec<SidecarMove>) -> Self {
        let done = done
            .into_iter()
            .map(PacketOp::Transfer)
            .chain(removed.into_iter().map(|(to, stem)| {
                let from = stem.path.clone();
                if !packets.iter().any(|p| p.path == from) {
                    packets.push(stem);
                }
                PacketOp::RemoveCopy(SidecarMove { from, to, copied: true, owned_stem: false, companions: Vec::new() })
            }))
            .collect();
        Self { done, packets, skipped }
    }

    fn roll_back(mut self, fs: &dyn MoveFs, message: &mut String) -> Vec<SidecarMove> {
        let mut pending_sidecars = Vec::new();
        for op in self.done.into_iter().rev().map(PacketOp::reversed) {
            let applied = op.apply(fs, &mut self.packets);
            if let Err(e) = &applied {
                message.push_str(&format!("; {}", e.message));
            }
            let PacketOp::Transfer(m) = op else { continue };
            match applied {
                Err(e) => pending_sidecars.push(m.stopped_at(e.at.as_deref()).1),
                Ok(()) if has_temp_name(&m.from) => message.push_str(&format!("; sidecar {} was moved back after all", m.to.display())),
                Ok(()) => {}
            }
        }
        note_companions(&mut pending_sidecars, self.packets);
        pending_sidecars
    }
}

/// A file that a change of letter case left under its temporary name (issue #5848), and how far its sidecars got.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StrandedFile {
    at: PathBuf,
    /// The sidecar operations done before that, to take back if the file still goes back.
    completed: CompletedSidecars,
    /// The sidecar operations not done: these sidecars are at their old names.
    waiting: Vec<SidecarMove>,
}

impl StrandedFile {
    /// Try once more to move the file of the move `from` → `to` back, now that the rest of its batch is. If it goes, its
    /// sidecars go too. If not, `out` gets where it is, as a move that ended there: its sidecars are still to follow it
    /// to that name, so whatever moves it on (Undo, another rename) takes them along, and no other photo of its old
    /// stem takes them for its own until then.
    fn settle(self, fs: &dyn MoveFs, from: &str, to: &str, out: &mut BatchMoveError) {
        let Err(e) = fs.rename_no_replace(&self.at, Path::new(from)) else {
            out.message.push_str(&format!("; {from} was moved back after all"));
            let pending = self.completed.roll_back(fs, &mut out.message);
            out.pending_sidecars.extend(pending);
            return;
        };
        out.message.push_str(&format!("; {} could not be moved back to {from}: {e}", self.at.display()));
        let CompletedSidecars { done, packets, skipped } = self.completed;
        // (the name each had beside the file's old one, and what takes it along from where it is now)
        let moved = done.into_iter().map(|op| op.reversed().taking_along()).map(|op| (op.to.clone(), op));
        // (a photo whose stem didn't change was itself taken for the other file that shares its stem sidecar; that other
        // file's stem can have the spelling of either name)
        let shared = |op: &SidecarMove| [&op.from, &op.to].into_iter().any(|sc| fs.stem_sibling(sc).is_some());
        let skipped = skipped.into_iter().map(|op| SidecarMove { copied: op.copied && shared(&op), ..op });
        let waiting = self.waiting.into_iter().chain(skipped).map(|op| (op.from.clone(), op));
        let mut pending: Vec<SidecarMove> = Vec::new();
        for (name, op) in moved.chain(waiting) {
            // (two spellings of one sidecar are one operation)
            let known = pending
                .iter()
                .any(|p| folded_path(&p.from.to_string_lossy()) == folded_path(&op.from.to_string_lossy()) && fs.same_file(&p.from, &op.from));
            if !known && let Some(to) = sidecar_beside(&self.at, from, &name) {
                pending.push(SidecarMove { to, ..op });
            }
        }
        if !pending.is_empty() {
            let names: Vec<String> = pending.iter().map(|op| op.from.display().to_string()).collect();
            out.message.push_str(&format!("; its sidecars are still at {}", names.join(", ")));
        }
        note_companions(&mut pending, packets);
        out.pending_sidecars.extend(pending);
        out.stranded.push(StrandedMove { from: from.to_owned(), to: to.to_owned(), at: self.at.to_string_lossy().into_owned() });
    }
}

/// The name beside the file `at` for `sidecar`, a sidecar of the file `photo`: the same convention, the same spelling
/// of `.xmp`. `None` when `sidecar` has none of the names a sidecar of `photo` can have ([`sidecars`]).
fn sidecar_beside(at: &Path, photo: &str, sidecar: &Path) -> Option<PathBuf> {
    let beside = sidecars(&at.to_string_lossy());
    sidecars(photo).into_iter().zip(beside).find(|((name, _, _), _)| name == sidecar).map(|(_, (name, _, _))| name)
}

/// A move of a failed batch whose file is under a temporary name now, at neither end of the move.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StrandedMove {
    pub from: String,
    pub to: String,
    pub at: String,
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
        let Self { from, to, sidecars: CompletedSidecars { done, packets, skipped } } = self;
        let skipped = skipped.into_iter().map(|m| SidecarMove { from: m.to, to: m.from, ..m }).collect();
        let mut reversed = CompletedSidecars { done: Vec::new(), packets, skipped };
        let mut remaining = done.into_iter().rev().map(PacketOp::reversed);
        if let Err(NotMovedBack { message, at }) = move_photo_back(fs, from, to) {
            let Some(at) = at else { return Err(MoveError { message, moved: false, pending_sidecars: Vec::new(), stranded: None }) };
            let waiting = remaining.map(PacketOp::taking_along).collect();
            return Err(MoveError::stranded(message, StrandedFile { at, completed: reversed, waiting }));
        }
        while let Some(op) = remaining.next() {
            if let Err(NotMovedBack { mut message, at }) = op.apply(fs, &mut reversed.packets) {
                // As for a forward move, put the photo back first. Its completed packet operations
                // follow it only if it moved. Otherwise, retain the unfinished packet transfers.
                // (a packet left under a temporary name is taken back, or goes on, from there)
                let (partway, op) = match op {
                    PacketOp::Transfer(m) => {
                        let (got, rest) = m.stopped_at(at.as_deref());
                        (got.map(PacketOp::Transfer), PacketOp::Transfer(rest))
                    }
                    op => (None, op),
                };
                let (moved, pending_sidecars) = match move_photo_back(fs, to, from) {
                    Ok(()) => {
                        reversed.done.extend(partway);
                        (false, reversed.roll_back(fs, &mut message))
                    }
                    Err(NotMovedBack { message: e, at: Some(at) }) => {
                        message.push_str(&format!("; {e}"));
                        let failed = partway.is_none().then_some(op);
                        reversed.done.extend(partway);
                        let waiting = failed.into_iter().chain(remaining).map(PacketOp::taking_along).collect();
                        return Err(MoveError::stranded(message, StrandedFile { at, completed: reversed, waiting }));
                    }
                    Err(e) => {
                        message.push_str(&format!("; {}", e.message));
                        let mut pending = Vec::new();
                        if let PacketOp::Transfer(m) = op {
                            pending.push(m);
                        }
                        for op in remaining {
                            match op {
                                PacketOp::Transfer(m) => pending.push(m),
                                PacketOp::RemoveCopy(_) => {
                                    if let Err(e) = op.apply(fs, &mut reversed.packets) {
                                        message.push_str(&format!("; {}", e.message));
                                    }
                                }
                            }
                        }
                        note_companions(&mut pending, reversed.packets);
                        (true, pending)
                    }
                };
                return Err(MoveError { message, moved, pending_sidecars, stranded: None });
            }
            reversed.done.push(op);
        }
        Ok(Self { from: to, to: from, sidecars: reversed })
    }
}

fn move_photo_back(fs: &dyn MoveFs, from: &str, to: &str) -> std::result::Result<(), NotMovedBack> {
    if Path::new(from) == Path::new(to) {
        return Ok(());
    }
    move_one(fs, Path::new(to), Path::new(from))
        .map_err(|e| NotMovedBack { message: format!("{to} could not be moved back to {from}: {e}"), at: left_at(&e).map(Path::to_path_buf) })
}

/// What a failed batch of photo moves left behind.
#[derive(Debug)]
pub(crate) struct BatchMoveError {
    /// The first failure and every move that could not be undone.
    pub message: String,
    /// Moves that stayed done, (from, to): those files are at `to` now.
    pub stuck: Vec<(String, String)>,
    /// Moves whose file is under a temporary name now.
    pub stranded: Vec<StrandedMove>,
    /// Sidecars still separated from the path where their photo ended up, in either direction.
    pub pending_sidecars: Vec<SidecarMove>,
    /// Every file did go back: the failure is another one (the library could not follow them).
    pub files_back: bool,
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
    Takes(PathBuf, &'a str),
    /// It would leave the photo's first packet behind, as the second is where it would go.
    Leaves(PathBuf, PathBuf),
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
    let guarded = match occupied {
        #[cfg(test)]
        OccupiedPackets::Leave => false,
        OccupiedPackets::Refuse(_) | OccupiedPackets::RefuseUnlessCopied(_) => true,
    };
    // A full name for one photo can be the stem of another (b.jpg and b.jpg.dng).
    // Index actual packets, so either spelling waits for a move that vacates it.
    let mut departing = HashMap::<String, Vec<&Path>>::new();
    let mut departing_stems = HashSet::new();
    // The names each move needs free, by its source path: it waits only for a move that vacates one of those.
    let mut wanted = HashMap::<&str, Vec<PathBuf>>::new();
    if guarded && moves.len() > 1 {
        for (from, to) in moves {
            let decision = share(from, to);
            for (packet, naming, upper) in own_sidecars(fs, from, decision, &delivered).into_iter().filter(|sc| is_present(fs, sc)) {
                let (_, dst) = sidecar_destination(to, decision, naming, upper);
                let key = folded_path(&packet.to_string_lossy());
                if key != folded_path(&dst.to_string_lossy()) {
                    if naming == SidecarNaming::Stem {
                        departing_stems.insert(key.clone());
                    }
                    departing.entry(key).or_default().push(Path::new(from));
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
        let waits = || {
            wanted.get(m.0.as_str()).is_some_and(|names| {
                names.iter().any(|dst| {
                    departing
                        .get(&folded_path(&dst.to_string_lossy()))
                        .is_some_and(|owners| owners.iter().any(|owner| *owner != Path::new(&m.0) && leaving.contains(owner)))
                })
            })
        };
        if deferred < remaining.len() && !departing.is_empty() && waits() {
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
            Some(Conflict::Takes(packet, owner))
        } else {
            guard.check(&listed, m, share(&m.0, &m.1), &delivered, occupied, &leaving).map(|(packet, there)| Conflict::Leaves(packet, there))
        };
        let result = if let Some(conflict) = conflict {
            let message = match conflict {
                Conflict::Takes(packet, owner) => sidecar_conflict(disk, moves, &m.1, &packet, owner),
                Conflict::Leaves(packet, there) => {
                    let installed = delivered.contains_key(&folded_path(&there.to_string_lossy()));
                    left_behind_message(&m.1, &packet, &there, installed, guard.fixed_destination)
                }
            };
            Err(MoveError { message, moved: false, pending_sidecars: Vec::new(), stranded: None })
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

/// Undo the moves `done` after the move `from` → `to` of their batch failed with `e`, last first. A file under a temporary
/// name (that move's, or one that stopped there on its way back) gets one more try at the end ([`StrandedFile::settle`]).
fn roll_back_batch(fs: &dyn MoveFs, from: &str, to: &str, e: MoveError, done: Vec<CompletedMove<'_>>) -> BatchMoveError {
    let mut message = e.message;
    let mut pending_sidecars = e.pending_sidecars;
    let mut stuck = Vec::new();
    if e.moved {
        stuck.push((from.to_owned(), to.to_owned()));
    }
    let mut stranded: Vec<_> = e.stranded.map(|file| (from, to, *file)).into_iter().collect();
    for CompletedMove { from, to, sidecars } in done.into_iter().rev() {
        if let Err(e) = move_photo_back(fs, from, to) {
            message.push_str(&format!("; {}", e.message));
            match e.at {
                Some(at) => stranded.push((from, to, StrandedFile { at, completed: sidecars, waiting: Vec::new() })),
                // Its packets stay with the photo at its destination.
                None => stuck.push((from.to_owned(), to.to_owned())),
            }
        } else {
            pending_sidecars.extend(sidecars.roll_back(fs, &mut message));
        }
    }
    let mut out = BatchMoveError { message, stuck, stranded: Vec::new(), pending_sidecars, files_back: false };
    for (from, to, file) in stranded {
        file.settle(fs, from, to, &mut out);
    }
    out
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

/// Point each `SetFile` of `ops` whose file is under a temporary name there (`at`: the path the op has → that name).
/// Returns those ops as they were: a redo of the step takes the file on to the name it was meant to get, never back to
/// the temporary one.
pub(super) fn point_at_temporary(ops: &mut [Op], at: &HashMap<&str, &str>) -> Vec<Op> {
    let mut meant = Vec::new();
    if at.is_empty() {
        return meant;
    }
    for op in ops {
        let before = op.clone();
        if let Op::SetFile { source: Source::File { path }, .. } = op
            && let Some(at) = at.get(path.as_str())
        {
            *path = (*at).to_string();
            meant.push(before);
        }
    }
    meant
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
