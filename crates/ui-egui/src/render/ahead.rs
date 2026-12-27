//! The loupe look-ahead's record of its attempts: every job it asked for (a stand-in, a prepared
//! decode, a thumbnail), by the job's key (the photo and its look), with how it went and what it
//! holds (its request and estimated working memory). It is the one place that says what the
//! look-ahead has asked for: the planner asks for what has no entry, leaving Detail drops the
//! unfinished entries as a whole, and a finished outcome stays until its key changes or its photo
//! leaves the plan.
//!
//! Whether an unfinished job is still queued or already running is the job queue's to say
//! ([`super::Renderer::is_queued`]): a copy here would go stale the moment a worker takes the job.

use lightcraft_catalog::PhotoId;

use super::Slot;

/// What the look-ahead asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    /// A loupe stand-in made ahead ([`Slot::QuickAhead`]).
    StandIn,
    /// A neighbour prepared ahead ([`Slot::Prefetch`]): source decoded, view render cached.
    Decode,
    /// A neighbour's thumbnail ([`Slot::Thumb`], [`Slot::ThumbQuick`]), slots the grid shares.
    Thumbnail,
}

/// How an attempt stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Queued or running. `wanted`: the plan still wants it, so its memory is the plan's to count;
    /// not wanted, it holds that memory until its worker ends (a running job can't be stopped).
    /// `ours`: the look-ahead may cancel it; a view that asked for the same thumbnail took it over.
    Pending { wanted: bool, ours: bool },
    /// Made (a stand-in's texture, a decode in the caches).
    Done,
    /// The job failed: not asked again while its key stays.
    Failed,
    /// A thumbnail asked for without the render to fall back to: the camera preview could not be
    /// read. The look-ahead doesn't ask that again while the key stays; a view that shows the photo
    /// asks with the render, which this doesn't block.
    Unreadable,
}

/// One job the look-ahead asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub work: Work,
    pub photo: PhotoId,
    /// The job's key: a stand-in's or decode's, a thumbnail's render key.
    pub key: u64,
    /// Where it runs.
    pub slot: Slot,
    /// The request id it was asked under (0: none yet).
    pub request: u64,
    /// Its estimated working memory (bytes), held while it is pending.
    pub cost: u64,
    pub outcome: Outcome,
}

impl Attempt {
    pub(crate) const fn pending(&self) -> bool {
        matches!(self.outcome, Outcome::Pending { .. })
    }

    const fn ours(&self) -> bool {
        matches!(self.outcome, Outcome::Pending { ours: true, .. })
    }

    /// Whether it stands for its slot: what the slot was asked for. A thumbnail's finished outcome
    /// is the photo's, not the slot's (the grid asks in the same slots).
    fn in_slot(&self, slot: Slot) -> bool {
        self.slot == slot && (self.work != Work::Thumbnail || self.pending())
    }
}

/// The record (see the module).
#[derive(Debug, Default)]
pub(crate) struct Attempts {
    list: Vec<Attempt>,
    /// Running jobs nobody waits for any more (their result is thrown away when it arrives):
    /// request id → estimated memory, held until the worker is done.
    let_go: Vec<(u64, u64)>,
    /// Bumped when unfinished entries are dropped as a whole (Detail left, the renderer reset): the
    /// planner then asks again for what has no entry, though its plan is the same.
    revision: u64,
}

impl Attempts {
    /// The entry that stands for `slot` (see [`Attempt::in_slot`]).
    pub(crate) fn at(&self, slot: Slot) -> Option<&Attempt> {
        self.list.iter().find(|a| a.in_slot(slot))
    }

    fn at_mut(&mut self, slot: Slot) -> Option<&mut Attempt> {
        self.list.iter_mut().find(|a| a.in_slot(slot))
    }

    /// Record a new request in `slot` (whatever stood for the slot goes; see [`Self::supersede`]).
    pub(crate) fn ask(&mut self, work: Work, photo: PhotoId, key: u64, slot: Slot, request: u64, cost: u64) {
        self.remove(slot);
        self.list.push(Attempt { work, photo, key, slot, request, cost, outcome: Outcome::Pending { wanted: true, ours: true } });
    }

    /// The pending entry of `slot` takes `cost` as its estimate.
    pub(crate) fn set_cost(&mut self, slot: Slot, cost: u64) {
        if let Some(a) = self.at_mut(slot).filter(|a| a.pending()) {
            a.cost = cost;
        }
    }

    /// Remove what stands for `slot`.
    pub(crate) fn remove(&mut self, slot: Slot) -> Option<Attempt> {
        let at = self.list.iter().position(|a| a.in_slot(slot))?;
        Some(self.list.swap_remove(at))
    }

    /// A newer request replaces the one in `slot`: the old entry goes. Returned when it was
    /// pending (the caller knows whether its job had started, see [`Self::let_go`]).
    pub(crate) fn supersede(&mut self, slot: Slot) -> Option<Attempt> {
        self.remove(slot).filter(Attempt::pending)
    }

    /// `attempt`'s job runs on though nobody waits for it: its memory counts until it ends.
    pub(crate) fn let_go(&mut self, attempt: &Attempt) {
        if attempt.cost > 0 {
            self.let_go.push((attempt.request, attempt.cost));
        }
    }

    /// The job of `slot`, queued or running, is detached from its slot (its result will be thrown
    /// away): the entry goes, and a running job's memory still counts until it ends.
    pub(crate) fn detach(&mut self, slot: Slot, running: bool) {
        if let Some(a) = self.remove(slot)
            && a.pending()
            && running
        {
            self.let_go(&a);
        }
    }

    /// The pending entry of `slot` is no longer wanted by the plan (it stays ours, still running).
    pub(crate) fn unwant(&mut self, slot: Slot) {
        if let Some(a) = self.at_mut(slot)
            && let Outcome::Pending { ours, .. } = a.outcome
        {
            a.outcome = Outcome::Pending { wanted: false, ours };
        }
    }

    /// The pending entry of `slot`, asked under `request`, is wanted again (and ours).
    pub(crate) fn reclaim(&mut self, slot: Slot, request: u64) {
        if let Some(a) = self.at_mut(slot).filter(|a| a.pending() && a.request == request) {
            a.outcome = Outcome::Pending { wanted: true, ours: true };
        }
    }

    /// A view asked for `slot`'s thumbnail too: its request is no longer the look-ahead's to cancel
    /// (what it holds still counts).
    pub(crate) fn adopt(&mut self, slot: Slot) {
        if let Some(a) = self.at_mut(slot)
            && let Outcome::Pending { wanted, .. } = a.outcome
        {
            a.outcome = Outcome::Pending { wanted, ours: false };
        }
    }

    /// The look-ahead asked for the thumbnail request `request` in `slot` (just made, or one it had
    /// that a view's ask took over in between): it is ours, wanted, and holds at least `cost`.
    pub(crate) fn own_thumbnail(&mut self, photo: PhotoId, key: Option<u64>, slot: Slot, request: u64, cost: u64) {
        match self.at_mut(slot).filter(|a| a.pending() && a.request == request) {
            Some(a) => {
                a.outcome = Outcome::Pending { wanted: true, ours: true };
                a.cost = a.cost.max(cost);
                if let Some(key) = key {
                    a.key = key;
                }
            }
            None => self.ask(Work::Thumbnail, photo, key.unwrap_or(0), slot, request, cost),
        }
    }

    /// The result of `request` in `slot` arrived (the slot's request): how it went. A stand-in's or
    /// decode's outcome stays; a thumbnail's is the photo's thumbnail itself, or its failure, which
    /// the renderer keeps for every view, except a camera preview that couldn't be read. `None`:
    /// forgotten (an answer that is stale already: asked again).
    pub(crate) fn finished(&mut self, slot: Slot, request: u64, outcome: Option<Outcome>) {
        let Some(at) = self.list.iter().position(|a| a.in_slot(slot) && a.request == request) else { return };
        let Some(a) = self.list.get_mut(at) else { return };
        match (a.work, outcome) {
            (_, None) | (Work::Thumbnail, Some(Outcome::Done | Outcome::Failed)) => {
                self.list.swap_remove(at);
            }
            (_, Some(o)) => {
                a.outcome = o;
                a.cost = 0;
            }
        }
    }

    /// The worker of `request` is done: memory held for it only because it ran is free.
    pub(crate) fn ended(&mut self, request: u64) {
        self.let_go.retain(|&(r, _)| r != request);
    }

    /// The queued job of `slot` was dropped before it started: its entry goes, and held nothing.
    pub(crate) fn dropped(&mut self, slot: Slot) {
        if self.at(slot).is_some_and(Attempt::pending) {
            self.remove(slot);
        }
    }

    /// The stand-in key `slot` holds: asked for (queued, running or failed) or made.
    pub(crate) fn stand_in_key(&self, slot: Slot) -> Option<u64> {
        self.at(slot).filter(|a| a.work == Work::StandIn).map(|a| a.key)
    }

    /// The estimate of `slot`'s pending job that the plan counts as its own.
    pub(crate) fn wanted_cost(&self, slot: Slot) -> Option<u64> {
        self.at(slot).filter(|a| matches!(a.outcome, Outcome::Pending { wanted: true, .. })).map(|a| a.cost)
    }

    /// The estimate of `slot`'s pending job, wanted or not.
    pub(crate) fn pending_cost(&self, slot: Slot) -> Option<u64> {
        self.at(slot).filter(|a| a.pending()).map(|a| a.cost)
    }

    /// Whether the look-ahead's own (cancellable) request `request` is the one in `slot`.
    pub(crate) fn owns(&self, slot: Slot, request: u64) -> bool {
        self.at(slot).is_some_and(|a| a.ours() && a.request == request)
    }

    /// Whether a thumbnail of `photo` under `key` was asked for without its render and its camera
    /// preview couldn't be read.
    pub(crate) fn unreadable(&self, photo: PhotoId, key: u64) -> bool {
        self.list.iter().any(|a| a.work == Work::Thumbnail && a.photo == photo && a.key == key && a.outcome == Outcome::Unreadable)
    }

    /// The entries of `work`.
    pub(crate) fn of(&self, work: Work) -> impl Iterator<Item = &Attempt> + '_ {
        self.list.iter().filter(move |a| a.work == work)
    }

    /// Keep only the entries `keep` says yes to.
    pub(crate) fn retain(&mut self, keep: impl FnMut(&Attempt) -> bool) {
        self.list.retain(keep);
    }

    /// What jobs no longer wanted still hold while their workers run (bytes).
    pub(crate) fn orphaned(&self) -> u64 {
        let attached = self.list.iter().filter(|a| matches!(a.outcome, Outcome::Pending { wanted: false, .. })).map(|a| a.cost);
        self.let_go.iter().map(|&(_, c)| c).chain(attached).fold(0, u64::saturating_add)
    }

    /// What every pending job holds, wanted or not (bytes).
    pub(crate) fn held(&self) -> u64 {
        let attached = self.list.iter().filter(|a| a.pending()).map(|a| a.cost);
        self.let_go.iter().map(|&(_, c)| c).chain(attached).fold(0, u64::saturating_add)
    }

    /// What the job of `request` holds while it runs, wanted or let go (bytes).
    #[cfg(test)]
    pub(crate) fn held_for(&self, request: u64) -> u64 {
        let attached = self.list.iter().filter(|a| a.pending() && a.request == request).map(|a| a.cost);
        self.let_go.iter().filter(|&&(r, _)| r == request).map(|&(_, c)| c).chain(attached).fold(0, u64::saturating_add)
    }

    /// Whether any job of the look-ahead is queued or running.
    pub(crate) fn any_pending(&self) -> bool {
        !self.let_go.is_empty() || self.list.iter().any(Attempt::pending)
    }

    /// Unfinished entries were dropped as a whole: see `revision`.
    pub(crate) fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) const fn revision(&self) -> u64 {
        self.revision
    }

    /// Forget every entry (the renderer starts over); jobs still running keep their memory counted.
    pub(crate) fn clear(&mut self, running: impl Fn(&Attempt) -> bool) {
        for a in std::mem::take(&mut self.list) {
            if a.pending() && running(&a) {
                self.let_go(&a);
            }
        }
        self.bump();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_thumbnail_keeps_only_an_unreadable_preview() {
        let mut r = Attempts::default();
        let (a, b) = (Slot::ThumbQuick(PhotoId(1)), Slot::ThumbQuick(PhotoId(2)));
        r.ask(Work::Thumbnail, PhotoId(1), 10, a, 5, 100);
        r.ask(Work::Thumbnail, PhotoId(2), 20, b, 6, 100);
        assert_eq!(r.held(), 200);
        r.finished(a, 5, Some(Outcome::Done));
        r.finished(b, 6, Some(Outcome::Unreadable));
        assert!(r.at(a).is_none() && r.at(b).is_none(), "a finished thumbnail holds no slot");
        assert!(r.unreadable(PhotoId(2), 20) && !r.unreadable(PhotoId(2), 21) && !r.unreadable(PhotoId(1), 10));
        assert_eq!(r.held(), 0);
    }

    #[test]
    fn a_job_let_go_holds_its_memory_until_its_worker_ends() {
        let mut r = Attempts::default();
        let s = Slot::QuickAhead(0);
        r.ask(Work::StandIn, PhotoId(1), 10, s, 5, 100);
        r.detach(s, true);
        assert!(r.at(s).is_none(), "the slot is free");
        assert_eq!((r.held(), r.orphaned()), (100, 100));
        r.ask(Work::StandIn, PhotoId(2), 11, s, 6, 40);
        assert_eq!((r.held(), r.orphaned()), (140, 100));
        r.ended(5);
        assert_eq!((r.held(), r.orphaned()), (40, 0));
        r.ask(Work::StandIn, PhotoId(3), 12, Slot::QuickAhead(1), 7, 30);
        r.detach(Slot::QuickAhead(1), false);
        assert_eq!(r.held(), 40, "a queued job dropped held nothing");
    }
}
