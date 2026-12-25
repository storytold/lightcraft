use super::fs::{ListedSources, MoveFs, RealFs, folded_path, is_respelling, move_one, sidecars};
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
    Refuse,
    /// Refuse, except where the packet involved is a stem packet that another file on disk shares: the source's, where
    /// another photo has the source's stem, or the destination's, where a file there has its stem. The move copies it,
    /// and its undo and redo leave both packets.
    RefuseUnlessCopied,
    /// Move the photo and leave the packet where it is: moving files back after a rejection.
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

/// Whether a photo other than `path` shares its stem in its folder on `fs`; `false` when the folder can't be listed.
fn other_photo_of_stem(fs: &dyn MoveFs, path: &str) -> bool {
    let p = Path::new(path);
    let (Some(dir), Some(name), Some(stem)) = (p.parent(), p.file_name(), p.file_stem()) else { return false };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let Some(names) = fs.list_dir(dir, crate::walk::MAX_ENTRIES) else { return false };
    names.iter().any(|n| {
        let other = Path::new(n);
        n.as_os_str() != name && other.file_stem() == Some(stem) && crate::import::is_supported(other)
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
    move_recorded(fs, from, to, share, &HashMap::new()).map(|_| ())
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

/// A sidecar of `from` that the move to `to` would leave behind, with the different file that is where it would go
/// (issue #4718). `None` as well when the move is refused anyway, so that refusal is the one reported. `departing` says
/// whether a later move of the batch takes the stem packet at `to` away.
fn left_behind(
    fs: &dyn MoveFs,
    from: &str,
    to: &str,
    share: StemShare,
    delivered: &HashMap<String, Vec<PathBuf>>,
    occupied: OccupiedPackets,
    departing: &dyn Fn() -> bool,
) -> Option<(PathBuf, PathBuf)> {
    if occupied == OccupiedPackets::Leave || Path::new(from) == Path::new(to) {
        return None;
    }
    let own = own_sidecars(fs, from, share, delivered);
    let found = own.iter().filter(|sc| is_present(fs, sc)).find_map(|(sc, naming, upper)| {
        let (dst_naming, dst) = sidecar_destination(to, share, *naming, *upper);
        if !fs.exists(&dst) || *sc == dst || fs.same_file(sc, &dst) {
            return None;
        }
        // (the same bytes: the photo reads what it had)
        if matches!((fs.packet_version(sc), fs.packet_version(&dst)), (Ok(a), Ok(b)) if a == b) {
            return None;
        }
        let copied = matches!(share, StemShare::Alone | StemShare::DemotedAlone | StemShare::UncopiedAlone)
            && (*naming == SidecarNaming::Stem || dst_naming == SidecarNaming::Stem);
        if occupied == OccupiedPackets::RefuseUnlessCopied
            && copied
            && ((*naming == SidecarNaming::Stem && other_photo_of_stem(fs, from))
                || (dst_naming == SidecarNaming::Stem && fs.stem_sibling(&dst).is_some() && !departing()))
        {
            return None;
        }
        Some((sc.clone(), dst))
    })?;
    (!destination_taken(fs, from, to) && demotion_refusal(fs, from, to, share, &own).is_none()).then_some(found)
}

fn move_recorded(
    fs: &dyn MoveFs,
    from: &str,
    to: &str,
    share: StemShare,
    delivered: &HashMap<String, Vec<PathBuf>>,
) -> std::result::Result<CompletedSidecars, MoveError> {
    if Path::new(from) == Path::new(to) {
        return Ok(CompletedSidecars::default());
    }
    let fail = |message: String| MoveError { message, moved: false, pending_sidecars: Vec::new() };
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
    let mut uncopy: Vec<(PathBuf, PathBuf)> = Vec::new();
    if share == StemShare::UncopiedAlone {
        own.retain(|sc| {
            let (path, naming, upper) = sc;
            let mut stem = crate::sidecar::sidecar_path(to, SidecarNaming::Stem);
            if *upper {
                stem = stem.with_extension("XMP");
            }
            let copy = *naming == SidecarNaming::Full
                && fs.is_file(path)
                && (!*upper || fs.listed(path))
                && *path != stem
                && !fs.same_file(path, &stem)
                && fs.is_file(&stem)
                && matches!((fs.packet_version(path), fs.packet_version(&stem)), (Ok(a), Ok(b)) if a == b);
            if copy {
                uncopy.push((path.clone(), stem));
            }
            !copy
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
    move_one(fs, f, t).map_err(|e| fail(format!("rename {from}: {e}")))?;
    let mut done: Vec<SidecarMove> = Vec::new();
    let mut remaining = own.into_iter().filter(present).map(|(sc, naming, upper)| {
        let (_, dst) = sidecar_destination(to, share, naming, upper);
        // A stem sidecar another photo still uses is copied, not taken away (issue #92), unless
        // the library says it is this file's (issue #4713).
        let owned_stem = naming == SidecarNaming::Stem && matches!(share, StemShare::Owner | StemShare::Demoted);
        let copied = naming == SidecarNaming::Stem && !owned_stem && fs.stem_sibling(&sc).is_some();
        SidecarMove { from: sc, to: dst, copied, owned_stem, companions: Vec::new() }
    });
    // what went wrong, and the sidecar move that failed (none when removing a copy failed)
    let mut failure: Option<(String, Option<SidecarMove>)> = None;
    for m in remaining.by_ref() {
        if !m.needed(fs) {
            continue; // never overwrite: the old sidecar stays where it was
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
    let mut removed: Vec<&(PathBuf, PathBuf)> = Vec::new();
    let mut refused: Option<&PathBuf> = None;
    if failure.is_none() {
        for copy in &uncopy {
            if let Err(e) = fs.remove_file(&copy.0) {
                failure = Some((format!("rename {from}: the copy {} of the stem sidecar could not be removed ({e})", copy.0.display()), None));
                refused = Some(&copy.0);
                break;
            }
            removed.push(copy);
        }
    }
    let Some((mut message, failed)) = failure else {
        return Ok(CompletedSidecars { done, packets, removed: uncopy });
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
        for (copy, _) in uncopy.iter().filter(|c| !removed.contains(c) && refused != Some(&c.0)) {
            if let Err(e) = fs.remove_file(copy) {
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
        return Err(MoveError { message, moved: true, pending_sidecars });
    }
    let pending_sidecars = CompletedSidecars { done, packets, removed: removed.into_iter().cloned().collect() }.roll_back(fs, &mut message);
    Err(MoveError { message, moved: false, pending_sidecars })
}

/// Sidecar operations that actually succeeded for one physical move.
#[derive(Default, Debug)]
struct CompletedSidecars {
    done: Vec<SidecarMove>,
    packets: Vec<RetainedPacket>,
    removed: Vec<(PathBuf, PathBuf)>,
}

impl CompletedSidecars {
    fn roll_back(mut self, fs: &dyn MoveFs, message: &mut String) -> Vec<SidecarMove> {
        let mut pending_sidecars = Vec::new();
        for m in self.done.iter().rev() {
            if m.copied {
                // The original is still there: a leftover copy loses nothing.
                if let Err(e) = fs.remove_file(&m.to) {
                    message.push_str(&format!("; could not remove sidecar copy {} ({e})", m.to.display()));
                } else {
                    self.packets.retain(|p| p.path != m.to);
                }
            } else {
                let aliases = packet_aliases(&self.packets, fs, &m.to);
                if let Err(e) = move_one(fs, &m.to, &m.from) {
                    message.push_str(&format!("; sidecar {} could not be moved back ({e}): it is now {}", m.from.display(), m.to.display()));
                    pending_sidecars.push(SidecarMove {
                        from: m.to.clone(),
                        to: m.from.clone(),
                        copied: false,
                        owned_stem: m.owned_stem,
                        companions: Vec::new(),
                    });
                } else {
                    advance_packets(&mut self.packets, &aliases, &m.from, false, fs);
                }
            }
        }
        // The file is back beside where its copies were: the ones already removed are made again from the stem sidecar they
        // copied, which is still there.
        for (copy, stem) in &self.removed {
            if let Err(e) = fs.copy_no_replace(stem, copy) {
                message.push_str(&format!("; the copy {} of the stem sidecar {} could not be made again ({e})", copy.display(), stem.display()));
            }
        }
        note_companions(&mut pending_sidecars, self.packets);
        pending_sidecars
    }
}

/// What a failed batch of moves ([`move_all_shared`]) left behind.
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
}

/// [`move_all_shared`] with every file [`StemShare::Alone`].
#[cfg(test)]
pub(crate) fn move_all(fs: &dyn MoveFs, moves: &[(String, String)]) -> std::result::Result<(), BatchMoveError> {
    move_all_shared(fs, moves, &StemShares::new())
}

/// Move the files `moves` names, all or nothing: after a failure the earlier moves are undone.
/// Moves that can't be undone (e.g. the network share went away) are reported, not ignored. Each
/// file stands to the sidecar of its stem as `shares` says.
pub(crate) fn move_all_shared(fs: &dyn MoveFs, moves: &[(String, String)], shares: &StemShares) -> std::result::Result<(), BatchMoveError> {
    move_all_guarded(fs, moves, shares, &HashMap::new(), OccupiedPackets::Leave).map(|_| ())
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

/// The message for a move that would leave `packet`, the photo's own sidecar, behind because `there` is a different file.
fn left_behind_message(to: &str, packet: &Path, there: &Path) -> String {
    let (packet, there) = (packet.file_name().unwrap_or_default().to_string_lossy(), there.file_name().unwrap_or_default().to_string_lossy());
    format!(
        "Moving to {to} would leave its XMP sidecar {packet} behind, because a different {there} is already there. \
         Move {there} to a safe place outside this folder without replacing any file, then try again."
    )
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
pub(crate) fn move_all_guarded(
    disk: &dyn MoveFs,
    moves: &[(String, String)],
    shares: &StemShares,
    displaces: &HashMap<String, String>,
    occupied: OccupiedPackets,
) -> std::result::Result<Vec<(String, String)>, BatchMoveError> {
    let listed = ListedSources::new(disk, moves);
    let fs: &dyn MoveFs = &listed;
    let share = |a: &str, b: &str| share_of(shares, a, b).unwrap_or_default();
    let mut done = Vec::new();
    let mut delivered: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut remaining: std::collections::VecDeque<_> = moves.iter().collect();
    let mut deferred = 0;
    while let Some(m) = remaining.pop_front() {
        // A later move of the batch takes the stem packet at this destination with it.
        let departing = || {
            remaining.iter().any(|(from, to)| {
                crate::sidecar::same_stem(from, &m.1)
                    && !crate::sidecar::same_stem(from, to)
                    && matches!(share(from, to), StemShare::Owner | StemShare::Alone | StemShare::Demoted | StemShare::DemotedAlone)
            })
        };
        let conflict = if let Some(owner) = displaces.get(&m.1)
            && !crate::sidecar::same_stem(&m.0, &m.1)
            && let Some(packet) = packet_path(disk, &m.1, SidecarNaming::Stem)
            && !is_copy_of_own_packet(disk, &m.0, &packet)
        {
            Some(Conflict::Takes(packet, owner))
        } else {
            left_behind(fs, &m.0, &m.1, share(&m.0, &m.1), &delivered, occupied, &departing).map(|(packet, there)| Conflict::Leaves(packet, there))
        };
        let result = if let Some(conflict) = conflict {
            // History can list moves in a different order than the original batch.
            // Let the departing owner take its packet first, then recheck the disk.
            // (Only the arriving move is deferred, so that the owner's own move runs first; ordering a chain such as `p → b.dng, q → p` so each destination is
            // freed before it is used is not attempted: the rename planner never emits one, and such a batch rolls back whole.)
            if deferred < remaining.len() && departing() {
                remaining.push_back(m);
                deferred += 1;
                continue;
            }
            let message = match conflict {
                Conflict::Takes(packet, owner) => sidecar_conflict(disk, moves, &m.1, &packet, owner),
                Conflict::Leaves(packet, there) => left_behind_message(&m.1, &packet, &there),
            };
            Err(MoveError { message, moved: false, pending_sidecars: Vec::new() })
        } else {
            move_recorded(fs, &m.0, &m.1, share(&m.0, &m.1), &delivered)
        };
        let e = match result {
            Ok(sidecars) => {
                deferred = 0;
                for op in &sidecars.done {
                    delivered.entry(folded_path(&op.to.to_string_lossy())).or_default().push(op.to.clone());
                }
                done.push((m, sidecars));
                continue;
            }
            Err(e) => e,
        };
        let mut message = e.message;
        let mut pending_sidecars = e.pending_sidecars;
        let mut stuck = Vec::new();
        if e.moved {
            stuck.push(m.clone());
        }
        for (d, sidecars) in done.into_iter().rev() {
            // (a move whose paths are the same file moved nothing, so there is nothing to take back)
            let back = if Path::new(&d.0) == Path::new(&d.1) { Ok(()) } else { move_one(fs, Path::new(&d.1), Path::new(&d.0)) };
            if let Err(e) = back {
                message.push_str(&format!("; {} could not be moved back to {}: {e}", d.1, d.0));
                // This move completed before rollback. Its packets stay with the photo at its destination.
                stuck.push(d.clone());
            } else {
                pending_sidecars.extend(sidecars.roll_back(fs, &mut message));
            }
        }
        return Err(BatchMoveError { message, stuck, pending_sidecars, files_back: false });
    }
    Ok(done.into_iter().map(|(m, _)| m.clone()).collect())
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
/// [`move_all_shared`] on the moves back): the `SetFile`s of a photo whose file did go back become `Relink`s, the same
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
