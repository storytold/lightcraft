//! The loupe's look-ahead: stand-ins and thumbnails for the photos it is likely to be stepped to
//! next (PERF-CULL-2).

use lightcraft_engine::{
    memory::{NeighbourMemory, neighbour_room},
    prep::{MAX_AHEAD, NeighbourCost, NeighbourPlan, Scope, marked},
};

use super::{LightcraftApp, PhotoId};
use crate::render::AHEAD_SLOTS;

/// The look-ahead follows all foreground loupe requests, including Before (90).
const AHEAD_PRIORITY: u32 = 86;
const AHEAD_THUMB_EDGE: usize = 256;
const BEHIND: usize = 1;
/// How many times one update plans again after letting go of running jobs (each pass must have let
/// go of one more, and there are few that run at once).
const PLAN_PASSES: usize = 12;
/// How many photos on either side of the open one keep their thumbnails when the loupe trims them
/// (what the filmstrip can show): the nearest of them, as many as the thumbnails' share of the
/// memory budget holds ([`keep_window`]). It trims once the thumbnails are over what the grid keeps
/// them to, see [`crate::render::Renderer::thumbs_over_limit`].
const KEEP_AROUND: usize = 64;

/// The last neighbour plan and the loupe's direction of travel.
#[derive(Debug, Default)]
pub struct LookAhead {
    /// The last photo the loupe showed, for the direction of travel.
    last: Option<PhotoId>,
    /// +1 forward (the default), -1 backward.
    dir: i8,
    made_for: Option<PlanKey>,
    targets: Vec<(usize, PhotoId)>,
    costs: Vec<NeighbourCost>,
    plan: NeighbourPlan,
    room: u64,
    /// What the renderer's look-ahead jobs held when the plan was made ([`crate::render::Renderer::ahead_held`]).
    held: u64,
    /// The renderer's record of attempts as the plan last asked from it
    /// ([`crate::render::Renderer::ahead_revision`]): when its unfinished entries were dropped since
    /// (Detail was left), the plan stands and what has no entry is asked for again.
    asked_at: u64,
    /// Planned neighbours whose thumbnail was left to the view that has a request in flight for it:
    /// asked for here once that view lets go of it.
    held_back: Vec<PhotoId>,
    memory: NeighbourMemory,
    /// Where a photo was last found in the visible list, and in which generation of it: a frame
    /// asks again for the same photo of the same list (the filmstrip, the look-ahead, the
    /// prefetch), and a scan of the whole view each time is what a big library can't afford.
    found: Option<(u64, PhotoId, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlanKey {
    photo: PhotoId,
    direction: i8,
    revision: u64,
    visible_gen: u64,
    edge: usize,
    crop: bool,
    prepare: Prepare,
    epoch: u64,
}

/// Which photos the look-ahead may prepare, from Settings ▸ Performance for what the user is doing
/// ([`lightcraft_engine::prep::Mode`]): none when its "Photos ahead" is 0 or it prepares only the photo
/// on screen, else the photos of its "which photos".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prepare {
    Nothing,
    Photos { ahead: usize, scope: Scope },
}

impl Prepare {
    /// For `ahead` photos ahead (the mode's count, 0 for the photo on screen only) of `scope`.
    pub(crate) const fn of(ahead: usize, scope: Scope) -> Self {
        if ahead == 0 || matches!(scope, Scope::OnScreen) { Self::Nothing } else { Self::Photos { ahead, scope } }
    }
}

impl LookAhead {
    /// The position of `id` in `ids` (the visible list of generation `generation`). Asked again
    /// for the same photo of the same list it answers from memory; for a list that changed it looks
    /// near the last place found first, then everywhere.
    pub fn position(&mut self, ids: &[PhotoId], generation: u64, id: PhotoId) -> Option<usize> {
        const NEAR: usize = 256;
        let hint = match self.found {
            Some((g, p, at)) if p == id && g == generation => return Some(at),
            // (the photo asked for is near the last one found: a step moves one place)
            Some((_, _, at)) => Some(at),
            None => None,
        };
        let near = hint.and_then(|at| {
            let from = at.saturating_sub(NEAR);
            let to = at.saturating_add(NEAR).min(ids.len());
            ids.get(from..to)?.iter().position(|q| *q == id).map(|k| from + k)
        });
        let at = near.or_else(|| ids.iter().position(|q| *q == id))?;
        self.found = Some((generation, id, at));
        Some(at)
    }

    /// Test seam: the state a plan that did not settle within [`PLAN_PASSES`] leaves (no plan, while
    /// the work its passes asked for stays).
    #[cfg(test)]
    pub(crate) fn unsettle(&mut self) {
        self.made_for = None;
    }

    #[cfg(test)]
    fn targets_n(&self, ids: &[PhotoId], i: usize, ahead: usize, behind: usize) -> Vec<PhotoId> {
        self.targets_at(ids, i, ahead, behind).into_iter().map(|(_, id)| id).collect()
    }

    /// Nearest first in the direction of travel, then one step back.
    fn targets_at(&self, ids: &[PhotoId], i: usize, ahead: usize, behind: usize) -> Vec<(usize, PhotoId)> {
        let dir: isize = if self.dir < 0 { -1 } else { 1 };
        let at = |k: isize| {
            let j = i.checked_add_signed(k)?;
            Some((j, *ids.get(j)?))
        };
        let cap = |n: usize| n.min(ids.len()) as isize;
        let ahead = (1..=cap(ahead)).filter_map(|k| at(dir * k));
        let behind = (1..=cap(behind)).filter_map(|k| at(-dir * k));
        ahead.chain(behind).collect()
    }

    /// Whether the user is stepping backwards.
    pub fn backward(&self) -> bool {
        self.dir < 0
    }

    /// The photos to prepare ahead: (place in the view, photo, estimated decode memory).
    pub(super) fn decode_targets(&self) -> impl Iterator<Item = (usize, PhotoId, u64)> + '_ {
        self.plan.decode.iter().map(|&i| (self.targets[i].0, self.targets[i].1, self.costs[i].decode()))
    }
}

/// Culling: make the loupe's stand-ins (the camera JPEG of an unedited raw, or a cached render) of
/// the next photos in the direction of travel, so that a step shows the next one at once instead
/// of after reading and decoding it (see [`Slot::QuickAhead`]).
/// Only the photos `prepare` allows (Settings ▸ Performance): none at all asks for nothing, and drops the
/// stand-ins still queued.
pub(crate) fn update(app: &mut LightcraftApp, id: PhotoId, edge: usize, crop: bool, prepare: Prepare, room: u64) {
    let rev = app.session.catalog.revision;
    let (visible_gen, ids) = app.session.visible_shared();
    if app.look_ahead.last != Some(id) {
        // (the old photo first: the answer is remembered, and the new one is found near it)
        let prev = app.look_ahead.last;
        let j = prev.and_then(|prev| app.look_ahead.position(&ids, visible_gen, prev));
        if let (Some(i), Some(j)) = (app.look_ahead.position(&ids, visible_gen, id), j) {
            app.look_ahead.dir = if j > i { -1 } else { 1 };
        }
        app.look_ahead.last = Some(id);
    }
    // before the early return below: the limit moves with the memory budget, and thumbnails arrive
    // while the loupe rests on a photo, so being over it is not a matter of a step
    if app.renderer.thumbs_over_limit() {
        let keep = app.look_ahead.position(&ids, visible_gen, id).map_or_else(|| [id].into(), |i| keep_window(&app.renderer, &ids, i));
        app.renderer.evict_thumbs(&keep);
    }
    // (the renderer's epoch: a reset drops the stand-ins made, which are then asked for again)
    let want = PlanKey { photo: id, direction: app.look_ahead.dir, revision: rev, visible_gen, edge, crop, prepare, epoch: app.renderer.epoch() };
    let changed = app.look_ahead.made_for != Some(want);
    if changed {
        app.look_ahead.made_for = Some(want);
        app.look_ahead.targets.clear();
        app.look_ahead.costs.clear();
        if let Prepare::Photos { ahead, scope } = prepare
            && let Some(i) = app.look_ahead.position(&ids, visible_gen, id)
        {
            for (at, nid) in app.look_ahead.targets_at(&ids, i, ahead.min(usize::from(MAX_AHEAD)), BEHIND) {
                if let Some(photo) = app.session.catalog.photo(nid)
                    && !photo.is_video()
                    && (scope != Scope::Marked || marked(&app.session, nid))
                {
                    app.look_ahead.targets.push((at, nid));
                    let behind = (at < i) != app.look_ahead.backward();
                    let quick = behind || i.abs_diff(at) < usize::from(AHEAD_SLOTS);
                    let cost = NeighbourCost::of(photo, app.session.embedded_thumb_is_final(photo), quick.then_some(edge));
                    // (without the crop applied the stand-in job has no small render to fall back to)
                    app.look_ahead.costs.push(if crop { cost } else { cost.cached_only() });
                }
            }
        }
    }
    // (a view that held a neighbour's thumbnail request no longer does: the plan stands, the request is made now)
    let released = app.look_ahead.held_back.iter().any(|&nid| !app.renderer.thumbnail_held_by_view(nid));
    // (the record of attempts lost its unfinished entries: they are asked for again)
    let dropped = app.look_ahead.asked_at != app.renderer.ahead_revision();
    // what the look-ahead's jobs hold changes when one is done: that frees room for new work
    if !changed && !released && !dropped && app.look_ahead.room == room && app.look_ahead.held == app.renderer.ahead_held() {
        return;
    }
    // Settle the obsolete work of all three queues first: queued jobs are dropped, and running ones
    // (which can't be stopped) go on holding their memory, as do kept ones that were asked for
    // with more than the plan now charges. Only with that memory off the room is anything asked for.
    let mut reserved = app.renderer.ahead_orphaned();
    let mut plan = NeighbourPlan::default();
    let mut jobs = Vec::new();
    let mut settled = false;
    // (each pass that finds more held plans again with less room, and there is little that runs at once)
    for _ in 0..PLAN_PASSES {
        plan = NeighbourPlan::new(&app.look_ahead.costs, room.saturating_sub(reserved));
        jobs = plan
            .quick
            .iter()
            .filter_map(|&(i, fallback)| {
                let mut job = app.session.quick_view_job(app.look_ahead.targets[i].1, edge, crop)?;
                if !fallback {
                    // An embedded preview is budgeted as a JPEG, so don't fall back to a raw decode.
                    job.small = None;
                }
                Some((job, app.look_ahead.costs[i].quick(fallback)))
            })
            .collect();
        let mut excess = app.renderer.settle_ahead(&jobs);
        let thumbnails: Vec<_> = plan
            .thumbnails
            .iter()
            .map(|&i| (app.look_ahead.targets[i].1, app.look_ahead.costs[i].thumbnail_held(plan.thumbnail_fallback.contains(&i))))
            .collect();
        let photos: Vec<_> = thumbnails.iter().map(|&(id, _)| id).collect();
        app.renderer.retain_ahead_thumbnails(&photos);
        excess = excess.saturating_add(app.renderer.ahead_thumbnail_excess(&thumbnails));
        let decodes: Vec<_> = plan.decode.iter().map(|&i| (super::prefetch_slot(app.look_ahead.targets[i].0), app.look_ahead.targets[i].1)).collect();
        app.renderer.retain_prefetches(&decodes);
        let held = app.renderer.ahead_orphaned().saturating_add(excess);
        if held == reserved {
            settled = true;
            break;
        }
        reserved = held;
    }
    if !settled {
        // (what is held is still growing: the next frame plans from the start, nothing is asked for now)
        app.look_ahead.made_for = None;
        return;
    }
    // (the renderer's record says what was asked for: only what has no entry is asked for now)
    if changed || dropped || plan.quick != app.look_ahead.plan.quick {
        app.renderer.submit_ahead(jobs, AHEAD_PRIORITY);
    }
    if changed
        || released
        || dropped
        || plan.thumbnails != app.look_ahead.plan.thumbnails
        || plan.thumbnail_fallback != app.look_ahead.plan.thumbnail_fallback
    {
        app.look_ahead.held_back.clear();
        for &i in &plan.thumbnails {
            let nid = app.look_ahead.targets[i].1;
            // (a view's request for this photo stays in flight: taking it over would make it ours to cancel)
            if app.renderer.thumbnail_held_by_view(nid) {
                app.look_ahead.held_back.push(nid);
                continue;
            }
            let existing = app.renderer.existing_thumbnails(nid);
            // (the render behind an unreadable camera preview only where the plan set its room aside;
            // without it, a camera preview found unreadable under the same key isn't read again)
            let fallback = plan.thumbnail_fallback.contains(&i);
            let skip = |r: &crate::render::Renderer, key: u64| !fallback && r.ahead_unreadable(nid, key);
            let key = crate::panels::grid::request_thumb_unless(app, nid, AHEAD_THUMB_EDGE, AHEAD_PRIORITY + 2, fallback, skip);
            app.renderer.remember_ahead_thumbnails(nid, existing, app.look_ahead.costs[i].thumbnail_held(fallback), key);
        }
    }
    app.look_ahead.plan = plan;
    app.look_ahead.room = room;
    app.look_ahead.held = app.renderer.ahead_held();
    app.look_ahead.asked_at = app.renderer.ahead_revision();
}

/// Detail shows no photo: nothing is planned, and everything the look-ahead holds goes (its
/// stand-ins, its queued work and its outcomes), whatever the last plan did. Cheap once done (it
/// runs every frame while there is no photo).
pub(super) fn clear(app: &mut LightcraftApp) {
    app.look_ahead.made_for = None;
    app.renderer.look_ahead(Vec::new(), AHEAD_PRIORITY);
    app.renderer.retain_ahead_thumbnails(&[]);
    app.renderer.retain_prefetches(&[]);
}

/// The Detail view is no longer shown: the look-ahead's queued and running work goes and its finished
/// outcomes stay, see [`crate::render::Renderer::drop_ahead_work`]. The plan stays too: on return the
/// planner asks again for what the renderer's record has no entry for. Runs on every frame outside
/// Detail, whatever the last plan did (one that did not settle left work its passes asked for).
pub(super) fn leave(app: &mut LightcraftApp) {
    app.renderer.drop_ahead_work();
}

/// Speculation can resume on the same photo once headroom recovers. Finished plans need no tick.
pub(super) fn room(app: &mut LightcraftApp, ctx: &egui::Context, foreground: u64) -> u64 {
    let budget = lightcraft_engine::memory::budget() as u64;
    let sampling = app.look_ahead.memory.poll();
    let room = neighbour_room(budget, app.look_ahead.memory.available(), foreground);
    if sampling {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    } else if cfg!(target_os = "linux") && (room < lightcraft_engine::memory::neighbour_share(budget) || app.renderer.neighbours_pending()) {
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
    }
    room
}

#[cfg(test)]
pub(crate) fn look_ahead(app: &mut LightcraftApp, id: PhotoId, edge: usize, crop: bool, prepare: Prepare) {
    update(app, id, edge, crop, prepare, 384 << 20);
}

/// The photos around position `i` of `ids` whose thumbnails the loupe keeps: nearest first (the open
/// photo, then one each side of it, and so on outwards), up to [`KEEP_AROUND`] on either side and
/// no more than the thumbnails' share of the memory budget holds, so that a small budget isn't
/// held up by a window of large thumbnails the grid left. The open photo's own always stays.
fn keep_window(renderer: &crate::render::Renderer, ids: &[PhotoId], i: usize) -> std::collections::HashSet<PhotoId> {
    let budget = renderer.thumb_budget();
    let outwards = (1..=KEEP_AROUND).flat_map(|d| [i.checked_sub(d), i.checked_add(d)]);
    let mut keep = std::collections::HashSet::new();
    let mut held = 0usize;
    for at in std::iter::once(Some(i)).chain(outwards).flatten() {
        let Some(&id) = ids.get(at) else { continue };
        held = held.saturating_add(renderer.thumb_bytes_of(id));
        if held > budget && !keep.is_empty() {
            break;
        }
        keep.insert(id);
    }
    keep
}

/// The photos whose thumbnails the loupe keeps while `id` is open.
pub(crate) fn thumbs_around(app: &mut LightcraftApp, id: PhotoId) -> std::collections::HashSet<PhotoId> {
    let (generation, ids) = app.session.visible_shared();
    app.look_ahead.position(&ids, generation, id).map_or_else(|| [id].into(), |i| keep_window(&app.renderer, &ids, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_photo_asked_for_again_is_not_searched_for_again() {
        let ids: Vec<PhotoId> = (0..5000).map(PhotoId).collect();
        let mut la = LookAhead::default();
        assert_eq!(la.position(&ids, 7, PhotoId(4000)), Some(4000));
        // the same photo of the same list: answered from memory, even from a list that doesn't hold it
        assert_eq!(la.position(&[], 7, PhotoId(4000)), Some(4000));
        // a step: found near the old place
        assert_eq!(la.position(&ids, 7, PhotoId(4001)), Some(4001));
        // a list that changed (photos added before it): found again, wherever it moved to
        let moved: Vec<PhotoId> = (10_000..10_900).map(PhotoId).chain(ids.iter().copied()).collect();
        assert_eq!(la.position(&moved, 8, PhotoId(4001)), Some(4901));
        assert_eq!(la.position(&moved, 8, PhotoId(99_999)), None);
    }

    #[test]
    fn targets_say_where_they_are() {
        let ids: Vec<PhotoId> = (0..20).map(PhotoId).collect();
        let la = LookAhead::default();
        assert_eq!(la.targets_at(&ids, 10, 2, 1), vec![(11, PhotoId(11)), (12, PhotoId(12)), (9, PhotoId(9))]);
        assert_eq!(la.targets_n(&ids, 19, 2, 1), vec![PhotoId(18)], "the end of the view");
    }
}
