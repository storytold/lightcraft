//! Preview-only raws rechecked after an update (issue #662): a raw imported while its format or
//! variant couldn't be decoded keeps [`lightcraft_catalog::Photo::preview_only`] until something re-reads its file.
//! Each flag is stamped with the app or decoder version that set it ([`lightcraft_catalog::Photo::preview_checked`]);
//! when a library opens with another version, its stale preview-only photos are probed again and get
//! the source facts Reload from Disk would give them: a file that decodes now loses the flag, one that
//! still doesn't gets the new reason and a fresh stamp, so it isn't probed again.
//! ORF records are rechecked even when previously sensor-decodable: compressed sensor support
//! was withdrawn after #3775. Their decoder identity also invalidates app-only stamps when shared
//! sensor decoding is adopted in a build with the same app version. Supported ORFs keep a stamp too.
//!
//! The work is split so the app can probe on a worker thread: [`stale`] lists what to probe (no
//! file-system calls), [`probe_job`] reads the files and upgrades existing offline previews, and [`apply`] applies the
//! results as LightCraft's own bookkeeping (journaled, not an undo step). Agents and tests use
//! `library.recheckPreviewOnly`, which does all three at once.

use lightcraft_catalog::{Op, PhotoId};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::media::{FileProbe, ProbeInfo};
use crate::{Result, Session};

/// A grouped source read, with Reload's membership and freshness checks.
pub use super::reload::Item as Stale;

/// The library's preview-only photos and ORFs whose support another app or decoder version checked (or
/// every such photo, with `all`), grouped by family and path under a new source-read ticket. Every
/// same-file member retains its ticket so a copy can use the result if its representative relinks.
/// Automatic checks cover library photos. An explicit `all` also covers Local ORFs. No file-system calls.
pub fn stale(s: &mut Session, all: bool) -> Vec<Stale> {
    let ids = s
        .catalog
        .photos()
        .filter(|p| p.library_file().is_some() || (all && p.local && !p.deleted && p.format.eq_ignore_ascii_case("orf")))
        .filter(|p| p.preview_only_stale() || (all && (p.preview_only.is_some() || p.format.eq_ignore_ascii_case("orf"))))
        .map(|p| p.id)
        .collect();
    plan(s, ids)
}

/// Local skips imports for known files. Only check stale ORFs on the current listing,
/// without opening unrelated folders or waking drives the user browsed in the past.
pub fn browsed_orfs(s: &mut Session, files: &[String]) -> Vec<Stale> {
    let listed: std::collections::HashSet<_> = files.iter().map(std::path::Path::new).collect();
    let ids = s
        .catalog
        .photos()
        .filter(|p| {
            p.local
                && !p.deleted
                && p.format.eq_ignore_ascii_case("orf")
                && p.preview_only_stale()
                && matches!(&p.source, lightcraft_catalog::Source::File { path } if listed.contains(std::path::Path::new(path)))
        })
        .map(|p| p.id)
        .collect();
    plan(s, ids)
}

fn plan(s: &mut Session, ids: Vec<PhotoId>) -> Vec<Stale> {
    let mut items = super::reload::plan_ids(s, ids);
    for item in &mut items {
        // Copies can recover their pixels, but their independent metadata may have been cleared.
        item.metadata_targets.retain(|id| s.catalog.photo(*id).is_some_and(|p| p.copy_of.is_none()));
    }
    items
}

/// The session's file probe, to [`probe`] with on a worker thread; `None` when the session has no
/// file access (a demo or browser session), where nothing can be rechecked.
pub fn file_probe(s: &Session) -> Option<FileProbe> {
    // (the older hash is taken with the SHA-256 while the library has photos known by it alone)
    s.older_hash_wanted();
    s.media.file_probe.clone()
}

/// Probe each listed photo's file as Reload would. Doesn't touch the session.
pub fn probe(probe: &FileProbe, stale: Vec<Stale>) -> Vec<(Stale, std::result::Result<ProbeInfo, String>)> {
    let paths: Vec<String> = stale.iter().map(|x| x.path.clone()).collect();
    stale.into_iter().zip(crate::import::probe_with(probe, &paths)).collect()
}

/// The worker leaves a photo on its previous interpretation if its offline preview could not be upgraded.
pub struct Checked {
    pub results: Vec<(Stale, std::result::Result<ProbeInfo, String>)>,
    pub deferred: Vec<(PhotoId, String)>,
}

/// Prepare the recheck worker without touching the file system, including for unavailable preview drives.
pub fn probe_job(s: &mut Session, fp: FileProbe, stale: Vec<Stale>) -> impl FnOnce() -> Checked + Send + use<> {
    #[cfg(not(target_arch = "wasm32"))]
    let upgrades: Vec<_> = stale.iter().enumerate().filter_map(|(i, item)| super::previews::orf_upgrade(s, item.id).map(|job| (i, job))).collect();
    #[cfg(target_arch = "wasm32")]
    let _ = s;
    move || {
        let checked = Checked { results: probe(&fp, stale), deferred: Vec::new() };
        #[cfg(not(target_arch = "wasm32"))]
        let checked = {
            let mut checked = checked;
            for (i, upgrade) in upgrades {
                if let Some((item, result)) = checked.results.get_mut(i)
                    && let Ok(info) = result
                    && let Err(reason) = upgrade(info)
                {
                    checked.deferred.push((item.id, reason.clone()));
                    *result = Err(reason);
                }
            }
            checked
        };
        checked
    }
}

/// What a recheck changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rechecked {
    /// Photos brought up to date (virtual copies included).
    pub updated: Vec<PhotoId>,
    /// Of those, the ones that develop from their raw data now.
    pub cleared: Vec<PhotoId>,
}

impl Rechecked {
    pub fn to_json(&self) -> Value {
        json!({"updated": self.updated.iter().map(|i| i.0).collect::<Vec<_>>(), "cleared": self.cleared.iter().map(|i| i.0).collect::<Vec<_>>()})
    }
}

/// Apply [`probe`]'s results as Reload would, keeping copies' independent metadata, in one batch that is
/// journaled but isn't an undo step. A file that can't be read (missing, offline) changes nothing,
/// so it is tried again next time. Relinking and source history invalidate pending reads; removing a photo keeps
/// them, since a restored copy of the same file may still use the result. A completed older read leaves newer
/// pending reads usable.
pub fn apply(s: &mut Session, results: Vec<(Stale, std::result::Result<ProbeInfo, String>)>) -> Result<Rechecked> {
    let mut ops = Vec::new();
    let mut out = Rechecked::default();
    let mut results: Vec<_> = results.into_iter().filter_map(|(item, info)| info.ok().map(|info| (item, info))).collect();
    super::reload::include_same_file_copies(s, results.iter_mut().map(|(item, _)| item));
    let mut accepted = Vec::new();
    for (mut item, info) in results {
        let Some(id) = item.current_representative(s) else { continue };
        // source facts reach the whole family; metadata is filled only on library photos
        item.metadata_targets.retain(|id| s.catalog.photo(*id).is_some_and(|p| p.in_library()));
        let first = out.updated.len();
        if item.read_ops(s, id, &info, &mut ops, &mut out.updated) {
            // (not among `updated`: a photo that only gets its file's SHA-256 put on record did not change)
            crate::cmd::convert::digest_ops_of(&s.catalog, item.source_targets.iter().copied(), &info, &mut ops);
        }
        if info.preview_only.is_none() {
            out.cleared.extend(out.updated[first..].iter().copied().filter(|id| s.catalog.photo(*id).is_some_and(|p| p.preview_only.is_some())));
        }
        accepted.push(item);
    }
    let result = if ops.is_empty() { Ok(()) } else { s.apply_system(Op::Batch { ops }) };
    super::reload::finish_reads(&mut s.reload_tickets, accepted, result)?;
    out.cleared
        .retain(|id| s.catalog.photo(*id).is_some_and(|p| p.develops_raw() && !p.deleted && (!p.local || p.format.eq_ignore_ascii_case("orf"))));
    for id in &out.updated {
        s.media.forget(*id);
    }
    Ok(out)
}

fn recheck(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.recheckPreviewOnly";
    let all = p.get("all").and_then(Value::as_bool).unwrap_or(false);
    // without file access every probe "succeeds" with nothing known, which would clear every flag
    let fp = file_probe(s).ok_or_else(|| bad(C, "this session has no file access"))?;
    let listed = stale(s, all);
    let n = listed.len();
    let checked = probe_job(s, fp, listed)();
    let mut r = apply(s, checked.results)?.to_json();
    if !checked.deferred.is_empty() {
        r["deferred"] = json!(checked.deferred);
    }
    r["checked"] = json!(n);
    Ok(r)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "library.recheckPreviewOnly",
        "Recheck Preview-Only Raws",
        [],
        None,
        "{all?: bool} — probe again library preview-only raws and ORFs whose support another app or decoder version checked (the app checks the library on open and Local ORFs on a folder visit; `all` rechecks every library preview-only raw and ORF and includes Local ORFs), and journal their refreshed source facts without creating an undo step; virtual-copy metadata (except legacy shutter text, which is repaired), develop settings, and history are kept; files that cannot be read are left for next time → {checked, updated: [ids], cleared: [ids] (develop from their raw data now), deferred?: [[id, reason]] (existing offline preview could not be upgraded)}",
        always,
        recheck
    )]
}
