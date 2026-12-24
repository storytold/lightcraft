//! Assisted culling: score photos for focus and clipping, group similar shots taken close
//! together (bursts) and mark the sharpest of each group; optionally reject blurry ones and pick
//! each group's best, and stack each burst with its best photo on top. Scores are kept on the
//! photos (rules / smart albums: `sharpness`, `bestOfGroup`).
//!
//! Culling reads every photo it is given, so it is split for the app to do that on worker threads
//! (issue #1251: it froze the window until the last photo was read): [`plan`] checks the parameters
//! and lists the photos (no file-system calls), [`measure`] reads them without the session
//! (cancellable, with progress) and [`apply`] groups, flags and saves in one undo step. The command
//! itself (the CLI, MCP without an app) does all of them at once.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use lightcraft_catalog::{Analysis, Flag, Op, PhotoId};
use serde_json::{Value, json};

use super::{CommandSpec, always, cmd};
use crate::media::{SourceLevel, SourceRef, content_key};
use crate::{Result, Session};

/// The kind of the row in the activity stack that culling on worker threads holds.
pub const KIND: &str = "cull";

/// Whether culling can start (the command's `enabled`): one at a time.
pub fn no_cull_running(s: &Session) -> std::result::Result<(), String> {
    if s.activity.list().iter().any(|r| r.kind == KIND) { Err("Assisted Culling is already running".to_string()) } else { Ok(()) }
}

/// What culling is asked to do with what it measures.
#[derive(Debug)]
pub struct Cull {
    reject_below: Option<f32>,
    pick_best: bool,
    gap: f64,
    same: f32,
    stack_groups: bool,
    reset: bool,
}

/// A photo to read, and the content it had when culling started.
struct Shot {
    id: PhotoId,
    key: String,
    source: SourceRef,
}

/// The photos culling has to read.
pub struct Reads(Vec<Shot>);

impl Reads {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

struct Scores {
    sharpness: f32,
    clipped: f32,
    signature: [f32; 64],
}

/// What reading one photo gave.
pub struct Measured {
    id: PhotoId,
    key: String,
    scores: std::result::Result<Scores, String>,
}

/// Seconds between shots of the same burst at most (default of `burstGap`).
const BURST_GAP: f64 = 10.0;
/// Signature similarity for "the same scene" (default of `similarity`).
const SAME: f64 = 0.93;
/// The longest `burstGap` accepted: a day.
const MAX_GAP: f64 = 86_400.0;

fn secs(iso: &str) -> Option<i64> {
    let d = lightcraft_meta::DateTime::parse_iso(iso)?;
    Some(d.unix_seconds())
}

/// A measured photo: id, capture second, sharpness, clipping, signature.
type Row = (PhotoId, Option<i64>, f32, f32, [f32; 64]);

/// The burst of each of `rows` (in capture order): neighbours among `auto` that look alike and are at most `gap`
/// seconds apart, numbered from `next`. A photo and its virtual copies are one `shot`, which is in one burst: they are
/// no look-alikes of each other, bursts that share a shot are one, and a copy (whose capture time can be edited) parts
/// nothing: only a photo of another shot parts the rows before it from the rows after it.
fn group_bursts(rows: &[Row], auto: &[usize], shot: impl Fn(usize) -> PhotoId, mut next: u32, gap: f64, same: f32) -> Vec<Option<u32>> {
    let near = |a: &Row, b: &Row| matches!((a.1, b.1), (Some(x), Some(y)) if (y.saturating_sub(x)).unsigned_abs() as f64 <= gap);
    let shots: Vec<PhotoId> = (0..rows.len()).map(shot).collect();
    // each shot in a burst, and another shot of it that leads to the one standing for the burst (which leads to itself)
    let mut leads: std::collections::HashMap<PhotoId, PhotoId> = Default::default();
    // (the way there is halved each time, so a long burst takes no longer per shot)
    let end = |leads: &mut std::collections::HashMap<PhotoId, PhotoId>, mut shot: PhotoId| {
        while let Some(to) = leads.get(&shot).copied().filter(|to| *to != shot) {
            let further = leads.get(&to).copied().unwrap_or(to);
            leads.insert(shot, further);
            shot = further;
        }
        shot
    };
    for (n, &i) in auto.iter().enumerate() {
        for &j in auto.iter().skip(n + 1) {
            // in capture order, so every later row is further away still
            if !near(&rows[i], &rows[j]) {
                break;
            }
            let (a, b) = (shots[i], shots[j]);
            if a == b {
                continue;
            }
            if lightcraft_pipeline::cull::similarity(&rows[i].4, &rows[j].4) >= same {
                let (a, b) = (end(&mut leads, a), end(&mut leads, b));
                leads.insert(a, a);
                leads.insert(b, a);
            }
            // a photo (not a copy) of another shot
            if rows[j].0 == b {
                break;
            }
        }
    }
    let mut numbers: std::collections::HashMap<PhotoId, u32> = Default::default();
    let mut group_of: Vec<Option<u32>> = vec![None; rows.len()];
    for i in auto {
        if !leads.contains_key(&shots[*i]) {
            continue;
        }
        group_of[*i] = Some(*numbers.entry(end(&mut leads, shots[*i])).or_insert_with(|| {
            next += 1;
            next - 1
        }));
    }
    group_of
}

/// What `p` asks for and the photos it is about, each once. No file-system calls.
pub fn plan(s: &mut Session, p: &Value) -> Result<(Cull, Reads)> {
    let ids: Vec<PhotoId> = if p.get("ids").is_some() || s.selection.ids.len() > 1 { s.targets(p)? } else { s.visible_cloned() };
    // a photo listed twice is one photo, not a burst of two look-alikes (first occurrence kept)
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<PhotoId> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
    let reject_below = p.get("rejectBelow").and_then(Value::as_f64).map(|v| v as f32);
    let pick_best = p.get("pickBest").and_then(Value::as_bool).unwrap_or(false);
    let (gap, same) = burst_params(p)?;
    let flag_param = |key: &str| -> Result<bool> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(v) => v.as_bool().ok_or_else(|| super::bad("photo.analyze", format!("`{key}` must be true or false"))),
        }
    };
    let stack_groups = flag_param("stackGroups")?;
    let reset = flag_param("resetBursts")?;
    let reads = ids
        .into_iter()
        .filter_map(|id| s.catalog.photo(id).map(|p| Shot { id, key: content_key(p), source: s.media.source_ref(p, SourceLevel::Thumb) }))
        .collect();
    Ok((Cull { reject_below, pick_best, gap, same, stack_groups, reset }, Reads(reads)))
}

/// Read and score what [`plan`] listed, several photos at once (thumbnail-level sources: fast, and
/// enough for focus at 512 px). Doesn't touch the session. `progress(done)` is called from the
/// threads doing the reading; once `cancel` is set no further file is started. In the order of
/// `reads`. A decoder's panic is that photo's failure, not the run's.
pub fn measure(reads: Reads, cancel: &AtomicBool, progress: &(dyn Fn(usize) + Sync)) -> Vec<Measured> {
    use lightcraft_pipeline::cull;
    let found = Mutex::new(Vec::with_capacity(reads.len()));
    let done = AtomicUsize::new(0);
    let lanes = crate::export::export_parallelism(reads.len());
    let queue = Mutex::new(reads.0.into_iter().enumerate());
    let work = || {
        while !cancel.load(Ordering::Relaxed) {
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((at, shot)) = next else { break };
            let scores = crate::guard::catch("Assisted Culling", || {
                crate::memory::in_background(|| shot.source.load_source()).map(|r| Scores {
                    sharpness: cull::sharpness(&r.image),
                    clipped: cull::clipped(&r.image),
                    signature: cull::signature(&r.image),
                })
            })
            .unwrap_or_else(Err);
            found.lock().unwrap_or_else(PoisonError::into_inner).push((at, Measured { id: shot.id, key: shot.key, scores }));
            progress(done.fetch_add(1, Ordering::Relaxed).saturating_add(1));
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::scope(|sc| {
        for k in 1..lanes.max(1) {
            // a lane that can't start leaves its photos to the others (and to this thread)
            if std::thread::Builder::new().name(format!("cull-{k}")).spawn_scoped(sc, work).is_err() {
                break;
            }
        }
        work();
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = lanes;
        work();
    }
    let mut found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, m)| m).collect()
}

/// Group, flag and save what [`measure`] found, in one undo step. A photo that was removed or whose
/// file changed since the [`plan`] is left out; flags set meanwhile are respected as they are now.
pub fn apply(s: &mut Session, cull: &Cull, measured: Vec<Measured>) -> Result<Value> {
    let Cull { reject_below, pick_best, gap, same, stack_groups, reset } = *cull;
    let mut rows: Vec<Row> = Vec::new();
    let mut failed = Vec::new();
    for m in measured {
        let Some(photo) = s.catalog.photo(m.id).filter(|p| content_key(p) == m.key) else { continue };
        match m.scores {
            Ok(v) => rows.push((m.id, photo.captured.as_deref().and_then(secs), v.sharpness, v.clipped, v.signature)),
            Err(e) => failed.push(json!([m.id.0, e])),
        }
    }
    // bursts: consecutive (by capture time) look-alike shots
    rows.sort_by_key(|r| (r.1.unwrap_or(i64::MAX), r.0));
    // A photo whose burst was arranged by hand keeps it (burst, place, pick): only its scores
    // are measured again. The others are grouped among themselves, in bursts numbered after
    // every burst that stays (earlier runs on other photos, the ones arranged by hand).
    let by_hand = |id: PhotoId| -> Option<Analysis> { s.catalog.photo(id).and_then(|p| p.analysis).filter(|a| !reset && a.by_hand()) };
    let kept: Vec<Option<Analysis>> = rows.iter().map(|r| by_hand(r.0)).collect();
    let auto: Vec<usize> = (0..rows.len()).filter(|i| kept[*i].is_none()).collect();
    let regrouped: std::collections::HashSet<PhotoId> = auto.iter().map(|i| rows[*i].0).collect();
    let next = s.catalog.photos().filter(|p| !regrouped.contains(&p.id)).filter_map(|p| p.analysis.and_then(|a| a.group)).max().unwrap_or(0) + 1;
    let shot = |i: usize| s.catalog.photo(rows[i].0).and_then(|p| p.copy_of).unwrap_or(rows[i].0);
    let group_of = group_bursts(&rows, &auto, shot, next, gap, same);
    let mut best: std::collections::HashMap<u32, (usize, f32)> = Default::default();
    for (i, g) in group_of.iter().enumerate() {
        if let Some(g) = g {
            let e = best.entry(*g).or_insert((i, -1.0));
            if rows[i].2 > e.1 {
                *e = (i, rows[i].2);
            }
        }
    }
    let mut ops = Vec::new();
    let (mut rejected, mut picked) = (0, 0);
    let mut out = Vec::new();
    for (i, (id, _, sharp, clip, _)) in rows.iter().enumerate() {
        let analysis = match kept[i] {
            Some(k) => Analysis { sharpness: *sharp, clipped: *clip, ..k },
            None => {
                let g = group_of[i];
                let is_best = g.is_some_and(|g| best.get(&g).is_some_and(|b| b.0 == i));
                Analysis { sharpness: *sharp, clipped: *clip, group: g, best: is_best, rank: None }
            }
        };
        let (g, is_best) = (analysis.group, analysis.best);
        ops.push(Op::SetAnalysis { id: *id, analysis: Some(analysis) });
        let flag = s.catalog.photo(*id).map(|p| p.flag).unwrap_or_default();
        if reject_below.is_some_and(|t| *sharp < t) && flag != Flag::Reject {
            ops.push(Op::SetFlag { id: *id, flag: Flag::Reject });
            rejected += 1;
        } else if pick_best && is_best && flag == Flag::None {
            ops.push(Op::SetFlag { id: *id, flag: Flag::Pick });
            picked += 1;
        }
        out.push(json!({"id": id.0, "sharpness": (sharp * 10.0).round() / 10.0, "clipped": clip, "group": g, "best": is_best, "byHand": kept[i].is_some()}));
    }
    let mut stacks = 0;
    if stack_groups {
        // Photos already in a stack stay where they are (like `stack.auto`): a burst is stacked
        // from its other photos when two or more remain. A burst culling grouped has the sharpest
        // of those on top; a burst arranged by hand keeps its order, its pick (place 0) on top.
        let index = s.catalog.stack_index();
        let mut members: std::collections::BTreeMap<u32, Vec<(PhotoId, f32)>> = Default::default();
        let mut arranged: std::collections::BTreeMap<u32, Vec<(u32, PhotoId)>> = Default::default();
        for (i, r) in rows.iter().enumerate() {
            if index.contains_key(&r.0) || s.catalog.photo(r.0).is_none_or(|ph| ph.deleted) {
                continue;
            }
            match kept[i] {
                Some(k) => {
                    if let Some(g) = k.group {
                        arranged.entry(g).or_default().push((k.rank.unwrap_or(u32::MAX), r.0));
                    }
                }
                None => {
                    if let Some(g) = group_of[i] {
                        members.entry(g).or_default().push((r.0, r.2));
                    }
                }
            }
        }
        let mut orders: Vec<Vec<PhotoId>> = Vec::new();
        for group in members.values() {
            let Some(top) = group.iter().fold(None::<(PhotoId, f32)>, |b, m| if b.is_none_or(|b| m.1 > b.1) { Some(*m) } else { b }) else {
                continue;
            };
            let mut photos = vec![top.0];
            photos.extend(group.iter().map(|m| m.0).filter(|p| *p != top.0));
            orders.push(photos);
        }
        for group in arranged.values_mut() {
            group.sort();
            orders.push(group.iter().map(|m| m.1).collect());
        }
        for photos in orders {
            if photos.len() >= 2
                && let Some(op) = s.catalog.group_ops(photos[0], &photos, true)
            {
                ops.push(op);
                stacks += 1;
            }
        }
    }
    if !ops.is_empty() {
        s.commit("Assisted Culling", Op::Batch { ops })?;
    }
    if stacks > 0 {
        keep_active_shown(s);
    }
    let kept = kept.iter().filter(|k| k.is_some()).count();
    Ok(json!({"photos": out, "groups": best.len(), "kept": kept, "stacks": stacks, "rejected": rejected, "picked": picked, "failed": failed}))
}

/// Assisted Culling in one go, on the calling thread.
fn analyze(s: &mut Session, p: &Value) -> Result<Value> {
    let (cull, reads) = plan(s, p)?;
    let measured = measure(reads, &AtomicBool::new(false), &|_| {});
    apply(s, &cull, measured)
}

/// A photo now hidden inside a collapsed stack must not stay the active one: its stack's top
/// takes over, and the rest of the selection stays selected.
fn keep_active_shown(s: &mut Session) {
    let vis = s.visible_cloned();
    let vis_set: std::collections::HashSet<PhotoId> = vis.iter().copied().collect();
    if let Some(a) = s.selection.active
        && !vis_set.contains(&a)
        && let Some(st) = s.catalog.stack_of(a)
    {
        let top = vis.iter().copied().find(|p| st.photos.contains(p)).unwrap_or(st.top());
        s.selection.ids.retain(|id| vis_set.contains(id));
        if !s.selection.ids.contains(&top) {
            s.selection.ids.push(top);
        }
        s.selection.active = Some(top);
    }
}

/// Where `photo.moveToBurst` puts the photos.
#[derive(Clone, Copy, PartialEq)]
enum Dest {
    Burst(u32),
    New,
    Nowhere,
}

/// Arrange bursts by hand: `ids` go into a burst at `index` (0 = the pick), into a new burst, or
/// out of every burst. Every burst touched is then arranged by hand ([`Analysis::rank`]), so
/// culling run again keeps it. What marks a burst's pick follows its first photo: `best` (the
/// Best of Similar Shots rule), the Pick flag when culling's pick had it, and the top of the
/// burst's stack when the burst is stacked. One undo step.
fn move_to_burst(s: &mut Session, p: &Value) -> Result<Value> {
    use std::collections::{BTreeMap, HashMap};
    const C: &str = "photo.moveToBurst";
    let mut ids = s.targets(p)?;
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
    if ids.is_empty() {
        return Err(super::bad(C, "no photos"));
    }
    for id in &ids {
        match s.catalog.photo(*id) {
            Some(ph) if ph.deleted => return Err(super::bad(C, format!("“{}” is deleted", ph.file_name))),
            Some(ph) if ph.analysis.is_none() => {
                return Err(super::bad(C, format!("“{}” has no culling scores yet: run Assisted Culling on it first", ph.file_name)));
            }
            Some(_) => {}
            None => return Err(super::bad(C, format!("no photo {}", id.0))),
        }
    }
    let group = |s: &Session, id: PhotoId| s.catalog.photo(id).and_then(|p| p.analysis).and_then(|a| a.group);
    let index = s.catalog.burst_index();
    let into = match p.get("burst") {
        None => Dest::Burst(group(s, ids[0]).ok_or_else(|| super::bad(C, "the photo isn't in a burst: say which `burst` it goes to"))?),
        Some(Value::Null) => Dest::Nowhere,
        Some(Value::String(n)) if n == "new" => Dest::New,
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) if index.contains_key(&n) => Dest::Burst(n),
            Some(n) => return Err(super::bad(C, format!("there is no burst {n}"))),
            None => return Err(super::bad(C, "`burst` must be a burst number, \"new\" or null")),
        },
    };
    let at = match p.get("index") {
        None | Some(Value::Null) => usize::MAX,
        Some(v) => v.as_u64().map(|n| n as usize).ok_or_else(|| super::bad(C, "`index` must be a place in the burst: 0 (the pick), 1, …"))?,
    };
    // the bursts touched, before and after
    let target = match into {
        Dest::Burst(g) => Some(g),
        Dest::New => Some(s.catalog.next_burst_id()),
        Dest::Nowhere => None,
    };
    let mut old: BTreeMap<u32, Vec<PhotoId>> = BTreeMap::new();
    for g in ids.iter().filter_map(|id| group(s, *id)).chain(target) {
        old.entry(g).or_insert_with(|| index.get(&g).cloned().unwrap_or_default());
    }
    let mut new = old.clone();
    let moved: std::collections::HashSet<PhotoId> = ids.iter().copied().collect();
    for members in new.values_mut() {
        members.retain(|m| !moved.contains(m));
    }
    if let Some(g) = target {
        let members = new.entry(g).or_default();
        let at = at.min(members.len());
        members.splice(at..at, ids.iter().copied());
    }
    // each photo's burst, place and pick: a burst a move leaves with one photo is no burst (the
    // burst moved into stays one, so a new burst may start with one photo for more to join)
    let remains = |g: u32, members: &Vec<PhotoId>| members.len() >= 2 || (target == Some(g) && !members.is_empty());
    let mut placed: HashMap<PhotoId, (Option<u32>, u32, bool)> = ids.iter().map(|id| (*id, (None, 0, false))).collect();
    for (g, members) in &new {
        let stays = remains(*g, members);
        for (i, m) in members.iter().enumerate() {
            placed.insert(*m, if stays { (Some(*g), i as u32, i == 0) } else { (None, 0, false) });
        }
    }
    let mut ops = Vec::new();
    let mut by_id: Vec<_> = placed.iter().collect();
    by_id.sort_by_key(|(id, _)| **id);
    for (id, (g, rank, best)) in by_id {
        let Some(was) = s.catalog.photo(*id).and_then(|p| p.analysis) else { continue };
        let now = Analysis { group: *g, rank: Some(*rank), best: *best, ..was };
        if now != was {
            ops.push(Op::SetAnalysis { id: *id, analysis: Some(now) });
        }
    }
    // what the target burst holds now
    let members: Option<Vec<u64>> = target.and_then(|g| new.get(&g).filter(|m| remains(g, m))).map(|m| m.iter().map(|p| p.0).collect());
    let report = |changed: bool| json!({"burst": members.as_ref().and(target), "pick": members.as_ref().and_then(|m| m.first()), "photos": members, "changed": changed});
    if ops.is_empty() {
        return Ok(report(false));
    }
    // the Pick culling gave a burst's pick goes to its new pick
    let is_pick = |id: PhotoId| placed.get(&id).is_some_and(|p| p.2);
    let flag = |s: &Session, id: PhotoId| s.catalog.photo(id).map(|p| p.flag).unwrap_or_default();
    let mut flags: BTreeMap<PhotoId, Flag> = BTreeMap::new();
    for (g, before) in &old {
        let Some(old_pick) = before.iter().copied().find(|m| s.catalog.photo(*m).and_then(|p| p.analysis).is_some_and(|a| a.best)) else { continue };
        let new_pick = new.get(g).filter(|m| remains(*g, m)).and_then(|m| m.first()).copied();
        if flag(s, old_pick) != Flag::Pick || new_pick == Some(old_pick) {
            continue;
        }
        if !is_pick(old_pick) {
            flags.insert(old_pick, Flag::None);
        }
        // the new pick was chosen by hand: it takes the Pick even over a Reject
        if let Some(n) = new_pick {
            flags.insert(n, Flag::Pick);
        }
    }
    ops.extend(flags.into_iter().map(|(id, flag)| Op::SetFlag { id, flag }));
    // a stacked burst (a stack of exactly its photos, as culling stacks them) follows it: its stack
    // shrinks, grows or goes, in the burst's order. Shrinking first: a photo is in one stack at a time.
    let (mut shrink, mut grow) = (Vec::new(), Vec::new());
    let mut grows_target = false;
    let mut followed = std::collections::HashSet::new();
    for (g, before) in old.iter().filter(|(_, m)| m.len() >= 2) {
        let Some(st) = s.catalog.stack_of(before[0]).filter(|st| st.photos.len() == before.len() && before.iter().all(|m| st.photos.contains(m)))
        else {
            continue;
        };
        followed.insert(st.id);
        let after = new.get(g).filter(|m| m.len() >= 2);
        match after {
            None => shrink.push(Op::RemoveStack { id: st.id }),
            Some(after) if after == &st.photos => {}
            Some(after) => {
                let op = Op::SetStack { id: st.id, photos: after.clone(), collapsed: st.collapsed };
                if after.iter().all(|m| st.photos.contains(m)) {
                    shrink.push(op)
                } else {
                    grows_target = true;
                    grow.push(op)
                }
            }
        }
    }
    if grows_target {
        // photos joining a stacked burst leave any other stack they are in
        let strays: Vec<PhotoId> = ids.iter().copied().filter(|id| s.catalog.stack_of(*id).is_some_and(|st| !followed.contains(&st.id))).collect();
        shrink.extend(s.catalog.remove_from_stacks_ops(&strays));
    }
    let restacked = !shrink.is_empty() || !grow.is_empty();
    ops.extend(shrink);
    ops.extend(grow);
    let same = matches!(into, Dest::Burst(g) if ids.iter().all(|id| group(s, *id) == Some(g)));
    let label = match into {
        Dest::Burst(_) if same && at == 0 => "Choose Burst Pick",
        Dest::Burst(_) if same => "Rearrange Burst",
        Dest::Burst(_) => "Move to Burst",
        Dest::New => "New Burst",
        Dest::Nowhere => "Remove from Burst",
    };
    s.commit(label, Op::Batch { ops })?;
    if restacked {
        keep_active_shown(s);
    }
    Ok(report(true))
}

/// `burstGap` (seconds, 0..=a day) and `similarity` (0..=1) of `photo.analyze`, refused before
/// anything is measured when they are not numbers in range.
fn burst_params(p: &Value) -> Result<(f64, f32)> {
    const C: &str = "photo.analyze";
    let num = |key: &str, d: f64, max: f64| -> Result<f64> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(d),
            Some(v) => match v.as_f64() {
                Some(x) if x.is_finite() && (0.0..=max).contains(&x) => Ok(x),
                _ => Err(super::bad(C, format!("`{key}` must be a number from 0 to {max}"))),
            },
        }
    };
    Ok((num("burstGap", BURST_GAP, MAX_GAP)?, num("similarity", SAME, 1.0)? as f32))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "library.findSimilar",
            "Find Similar Photos",
            ["Photo"],
            None,
            "{id?, similarity?: 0..1 (0.8), filter?: bool (true)} — photos that look like the active one (composition and tones), most similar first; filters the view to them (Clear Filters to go back) → {photos: [{id, similarity}]}. In the app the photos are read on a worker thread under an activity row: a control request is answered with this when the search ends, and from a menu the answer is {background: true, count}",
            super::similar::no_search_running,
            super::similar::run
        ),
        cmd!(
            "photo.analyze",
            "Assisted Culling",
            [],
            None,
            "{ids?, rejectBelow?: sharpness 0..100, pickBest?: bool, stackGroups?: bool (false), burstGap?: seconds 0..86400 (10), similarity?: 0..1 (0.93), resetBursts?: bool (false)} — score the selected photos (else all in view) for focus (0..100) and clipping, group look-alike shots (signature similarity at least `similarity`) taken at most `burstGap` seconds apart and mark the sharpest of each; optionally reject blurry photos, pick each group's best and, with `stackGroups`, stack each burst collapsed with its sharpest photo on top (photos already in a stack stay put: the rest of a burst is stacked when two or more remain). Photos whose burst was arranged by hand (`photo.moveToBurst`) keep their burst, place and pick and are only scored again, unless `resetBursts`; one undo step → {photos: [{id, sharpness, clipped, group, best, byHand}], groups, kept, stacks, rejected, picked, failed}",
            no_cull_running,
            analyze
        ),
        cmd!(
            "photo.moveToBurst",
            "Move to Burst",
            [],
            None,
            "{ids?, burst?: number | \"new\" | null (default: the first photo's burst), index?: place (0 = the pick; default last)} — arrange Assisted Culling's bursts by hand (Window → Bursts): the photos go into that burst at `index`, into a new burst, or (null) out of every burst; reordering within a burst is the same call. A burst left with one photo is no burst. The pick follows the first place: Best of Similar Shots, the Pick flag culling gave the old pick, and the top of the burst's stack. Every burst touched is kept as arranged when culling runs again (`photo.analyze` `resetBursts` forgets it). Photos must have been culled; one undo step → {burst, photos, pick, changed}",
            always,
            move_to_burst
        ),
    ]
}
