//! Pasted AI masks are computed on the destination's proposed look before the batch is committed.
//! Keep the old settings until every selection succeeds: never display another photo's cached
//! shape, never leave half a paste behind, and keep the whole operation one undo step.

use lightcraft_catalog::{Op, PhotoId};
use lightcraft_develop::{DevelopSettings, MaskShape};
use serde_json::{Value, json};

use crate::{Result, Session};

const MAX_SELECTIONS: usize = 10_000;
const TOO_MANY: &str = "AI mask pastes can queue at most 10,000 selections. Paste to fewer photos at once, or wait for queued pastes to finish.";
#[cfg(feature = "sam")]
const MAX_PASTES: usize = 64;

fn prepare_paste_partial(partial: &mut Value) -> Result<usize> {
    if partial.get("masks").is_none() {
        return Ok(0);
    }
    let Ok(mut copied) = DevelopSettings::default().merged(partial) else { return Ok(0) };
    let mut count = 0;
    for component in copied.masks.iter_mut().flat_map(|mask| &mut mask.components) {
        if let MaskShape::Object { seg, detail, .. } | MaskShape::Prompt { seg, detail, .. } = &mut component.shape {
            *seg = None;
            detail.clear();
            count += 1;
        }
    }
    // Keep the prompts and mask structure, without copying discarded grids and patches to every photo.
    if count > 0
        && let Some(masks) = partial.get_mut("masks")
    {
        *masks = serde_json::to_value(copied.masks).map_err(|e| crate::EngineError::Other(format!("could not prepare pasted masks: {e}")))?;
    }
    Ok(count)
}

impl Session {
    /// Validate the AI work and strip cached shapes before rendering or submitting any jobs.
    pub(crate) fn prepare_ai_paste(&mut self, ids: &[PhotoId], partial: &mut Value) -> Result<usize> {
        // A build without the AI model (the web build, the CLI and MCP) cannot recompute selections: its paste keeps
        // the copied shapes, which render without the model, and applies everything immediately.
        let copied_ai = if super::Segmenter::AVAILABLE { prepare_paste_partial(partial)? } else { 0 };
        // Bound inference work before expanding the settings to every target.
        if copied_ai.saturating_mul(ids.len()) > MAX_SELECTIONS {
            return Err(crate::EngineError::AiPasteLimit(TOO_MANY));
        }
        #[cfg(feature = "sam")]
        if copied_ai > 0 {
            self.check_paste_queue(ids, copied_ai)?;
        }
        Ok(copied_ai)
    }

    /// Paste `partial` onto `ids`. `source` is the profile of the photo the settings come from, when known
    /// ([`Session::carried_onto`]). The reply is `{changed}` with the photos a conversion could not be measured on
    /// (`notMeasured`).
    pub(crate) fn paste_settings(
        &mut self,
        ids: &[PhotoId],
        source: Option<&str>,
        mut partial: Value,
        label: &str,
        discard: &[u64],
    ) -> Result<Value> {
        // A selected paste can have no groups in common with the clipboard. An empty
        // patch must not add history, clear redo or report a successful edit.
        if ids.is_empty() || partial.as_object().is_some_and(serde_json::Map::is_empty) {
            return Ok(json!({"changed": 0}));
        }
        let copied_ai = self.prepare_ai_paste(ids, &mut partial)?;
        let mut paste = crate::cmd::paste_items(self, ids, source, &partial);
        let supplied = crate::Supplied::of_partial(&partial);
        // Settings that did not include Masking must not recompute or discard existing masks.
        if copied_ai == 0 || paste.settings.is_empty() {
            let (changed_ids, ops): (Vec<_>, Vec<_>) = paste.edits(self, label, supplied).unzip();
            let changed = ops.len();
            // nothing to change: no empty undo step, which would clear the redo history
            if changed > 0 {
                // Committing even one destination invalidates its whole pending batch.
                // Compare only photos that will get a History entry, after the camera rule.
                if !self.overlapping_ai_pastes(&changed_ids).eq(discard.iter().copied()) {
                    return Err(crate::EngineError::AiPasteOverlap);
                }
                self.commit(label, Op::Batch { ops })?;
                // Undo can restore the original settings before the worker replies. Cancel
                // the approved tasks now, while they are still pending and cancellable.
                for &task in discard {
                    let _ = self.activity.cancel(task);
                }
            }
            paste.failed.remember(self);
            let mut out = crate::cmd::pasted(changed, &paste.failed.listed);
            if changed > 0 && !discard.is_empty() {
                out["discardedAiPastes"] = json!(discard);
            }
            return Ok(out);
        }
        self.segmenter.require_model()?;
        #[cfg(feature = "sam")]
        {
            let listed = paste.failed.listed.clone();
            let mut pending = Pending::new(self, paste.settings, label).map_err(crate::EngineError::Other)?;
            pending.supplied = supplied;
            pending.kept_profiles = paste.kept_profiles;
            pending.failed = paste.failed;
            let targets = pending.targets.len();
            if self.segmenter.background {
                let task = pending.task.id();
                // Do not jump ahead of jobs waiting between the previous completion and the next poll.
                let queued = self.segmenter.paste.is_some() || !self.segmenter.paste_queue.is_empty();
                if queued {
                    pending.task.label("Queued AI mask paste");
                    self.segmenter.paste_queue.push_back(pending);
                } else {
                    pending.submit_next(self).map_err(crate::EngineError::Other)?;
                    self.segmenter.paste = Some(pending);
                }
                let mut out = json!({"pending": true, "changed": 0, "targets": targets, "queued": queued, "task": task});
                if !listed.is_empty() {
                    out["notMeasured"] = crate::cmd::negative::not_measured_json(&listed);
                }
                return Ok(out);
            }
            pending.submit_next(self).map_err(crate::EngineError::Other)?;
            while let Some(flight) = pending.flight.take() {
                let outcome =
                    flight.rx.recv_timeout(super::WAIT).map_err(|_| crate::EngineError::Other("the AI model took too long; try again".into()))?;
                self.segmenter.messages.extend(outcome.notice.clone());
                pending.answer(self, flight, outcome).map_err(crate::EngineError::Other)?;
                pending.submit_next(self).map_err(crate::EngineError::Other)?;
            }
            let changed = pending.finish(self)?;
            Ok(crate::cmd::pasted(changed, &listed))
        }
        #[cfg(not(feature = "sam"))]
        Err(crate::EngineError::Other("AI masks are not available in this build".into()))
    }

    /// The edit and the approved cancellations already took effect in memory. Report
    /// both, and retire just these tasks now so their next poll cannot hide the save error
    /// with a second "no settings were changed" notice or leave the retry dialog live.
    pub(crate) fn paste_save_failure(&mut self, result: &Value, reason: String) -> String {
        let Some(discarded) = result.get("discardedAiPastes").and_then(Value::as_array) else { return reason };
        let tasks: Vec<_> = discarded.iter().filter_map(Value::as_u64).collect();
        #[cfg(feature = "sam")]
        {
            let reported = |p: &Pending| p.task.is_cancelled() && tasks.contains(&p.task.id());
            let _ = self.segmenter.paste.take_if(|p| reported(p));
            self.segmenter.paste_queue.retain(|p| !reported(p));
        }
        format!("the paste was applied. Pending AI mask pastes {tasks:?} were permanently discarded. Saving failed ({reason})")
    }

    /// Which pending batches the selected clipboard groups would actually displace.
    /// Preview only photos in pending batches. The commit rechecks the exact task IDs.
    pub fn paste_discard_tasks(&mut self, groups: &[lightcraft_develop::SettingsGroup]) -> Vec<u64> {
        let ids = self.selected();
        let tasks: Vec<_> = self.overlapping_ai_pastes(&ids).collect();
        if tasks.is_empty() || groups.is_empty() {
            return Vec::new();
        }
        let mut partial = self.clipboard_for_paste(Some(groups));
        // A new AI job cannot displace another one, even with consent.
        if partial.as_object().is_none_or(serde_json::Map::is_empty) || !matches!(prepare_paste_partial(&mut partial), Ok(0)) {
            return Vec::new();
        }
        // Only a carried camera profile can make a nonempty paste skip a photo.
        let Some(profile) = partial["profile"]["id"].as_str() else { return tasks };
        let (mut changed, mut candidates): (Vec<_>, Vec<_>) = ids.into_iter().partition(|&id| self.profile_fits_photo(profile, id));
        candidates.retain(|id| self.overlapping_ai_pastes(std::slice::from_ref(id)).next().is_some());
        if candidates.is_empty() {
            return tasks;
        }
        // Keep the preview's profile decisions out of command results.
        let previous = self.take_kept_own_profile();
        let mut paste = crate::cmd::paste_items(self, &candidates, None, &partial);
        let supplied = crate::Supplied::of_partial(&partial);
        changed.extend(paste.edits(self, "Paste Settings", supplied).map(|(id, _)| id));
        *self.kept_own_profile.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = previous;
        self.overlapping_ai_pastes(&changed).collect()
    }

    /// Activity IDs of running or queued AI mask pastes that an edit to these photos
    /// could invalidate. A task keeps its ID when it moves to the front of the queue.
    pub fn overlapping_ai_pastes(&self, ids: &[PhotoId]) -> impl Iterator<Item = u64> {
        #[cfg(feature = "sam")]
        {
            self.segmenter
                .paste
                .iter()
                .chain(&self.segmenter.paste_queue)
                .filter(move |p| Arc::ptr_eq(&p.library, &self.library_identity) && p.targets.iter().any(|t| ids.contains(&t.id)))
                .map(|p| p.task.id())
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = ids;
            std::iter::empty()
        }
    }

    #[cfg(feature = "sam")]
    fn check_paste_queue(&mut self, ids: &[PhotoId], copied_ai: usize) -> Result<()> {
        // Pastes of a closed library will only be thrown away: they must not count against the limits.
        self.drop_stale_pastes();
        let pending = || self.segmenter.paste.iter().chain(&self.segmenter.paste_queue);
        if pending().count() >= MAX_PASTES {
            return Err(crate::EngineError::AiPasteLimit("At most 64 AI mask pastes can be pending. Wait or cancel a paste in Activity first."));
        }
        // Bound all captured settings and inference work, not just each individual click.
        let selections = pending().fold(copied_ai.saturating_mul(ids.len()) as u64, |n, p| n.saturating_add(p.total));
        if selections > MAX_SELECTIONS as u64 {
            return Err(crate::EngineError::AiPasteLimit(TOO_MANY));
        }
        if self.overlapping_ai_pastes(ids).next().is_some() {
            return Err(crate::EngineError::AiPasteOverlap);
        }
        if !self.segmenter.background && pending().next().is_some() {
            return Err(crate::EngineError::Other("Wait or cancel the pending AI mask pastes in Activity before a waiting-mode paste.".into()));
        }
        Ok(())
    }
}

#[cfg(feature = "sam")]
use {
    super::{Polled, RunOn, Tag, worker},
    crate::activity::{Cancel, TaskGuard},
    std::{
        collections::{HashSet, VecDeque},
        sync::Arc,
        sync::mpsc,
        time::Instant,
    },
};

#[cfg(feature = "sam")]
struct Target {
    id: PhotoId,
    before: Arc<DevelopSettings>,
    content: String,
    settings: DevelopSettings,
    /// The model input's key and settings ([`Session::segment_key_for`]), built at this target's
    /// first selection. Selections change only masks, which the model input leaves out.
    model: Option<(u64, DevelopSettings)>,
}

#[cfg(feature = "sam")]
#[derive(Clone, Copy)]
struct Selection {
    target: usize,
    mask: usize,
    component: usize,
}

#[cfg(feature = "sam")]
struct Flight {
    selection: Selection,
    rx: mpsc::Receiver<worker::Outcome>,
    started: Instant,
    /// Where the result is remembered for later identical selections.
    memo: Option<MemoKey>,
}

/// What the model is asked for: the same request on the same model input gives the same selection.
#[cfg(feature = "sam")]
#[derive(Clone, PartialEq, Eq)]
enum Request {
    /// Object include/exclude points, by their exact coordinates.
    Clicks(Vec<(u64, u64, bool)>),
    Text(String),
}

/// A photo's model input ([`Session::segment_key_for`]: photo, file and look) and the request.
#[cfg(feature = "sam")]
type MemoKey = (u64, Request);

/// How many pasted selections are remembered (each holds a compressed 288² grid, ~10–30 KB).
#[cfg(feature = "sam")]
const MEMO_ENTRIES: usize = 256;

/// Selections recomputed by pastes, so a duplicated component (an inverted copy of a mask, the
/// same description in several masks) and pasting the same masks to a photo again with the same
/// look reuse them instead of running the model again. Results depend only on the key, never on
/// the settings around them, so a hit is exactly what the model would return.
#[cfg(feature = "sam")]
#[derive(Default)]
pub(super) struct Memo {
    entries: VecDeque<(MemoKey, lightcraft_develop::SegMask)>,
}

#[cfg(feature = "sam")]
impl Memo {
    fn get(&mut self, key: &MemoKey) -> Option<lightcraft_develop::SegMask> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        // Most recently used last, so it is the last to be evicted.
        let entry = self.entries.remove(at)?;
        let seg = entry.1.clone();
        self.entries.push_back(entry);
        Some(seg)
    }

    fn insert(&mut self, key: MemoKey, seg: lightcraft_develop::SegMask) {
        self.entries.retain(|(k, _)| *k != key);
        if self.entries.len() >= MEMO_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back((key, seg));
    }
}

#[cfg(feature = "sam")]
pub(super) struct Pending {
    targets: Vec<Target>,
    queue: VecDeque<Selection>,
    flight: Option<Flight>,
    label: String,
    task: TaskGuard,
    total: u64,
    done: u64,
    library: Arc<()>,
    validated_revision: Option<u64>,
    /// The corrections the paste supplied ([`Session::develop_op_carried`]).
    supplied: crate::Supplied,
    /// Photos that kept their own profile when this paste was prepared.
    kept_profiles: HashSet<PhotoId>,
    /// The photos a conversion could not be measured on, noted once the paste is committed.
    failed: crate::cmd::negative::NotMeasured,
    #[cfg(test)]
    targets_checked: std::cell::Cell<usize>,
}

#[cfg(feature = "sam")]
impl Pending {
    fn new(s: &Session, proposed: Vec<(PhotoId, DevelopSettings)>, label: &str) -> std::result::Result<Self, String> {
        let mut targets = Vec::new();
        let mut queue = VecDeque::new();
        for (id, mut settings) in proposed {
            let photo = s.catalog.photo(id).ok_or("no such photo")?;
            for (mask, m) in settings.masks.iter_mut().enumerate() {
                for (component, c) in m.components.iter_mut().enumerate() {
                    match &mut c.shape {
                        MaskShape::Object { hint, exclude, seg, detail, .. } => {
                            if hint.is_empty() {
                                return Err(format!(
                                    "Object mask “{}” needs an include point. Select the object on the source photo before copying it.",
                                    m.name
                                ));
                            }
                            if hint.len().saturating_add(exclude.len()) > super::MAX_CLICKS {
                                return Err(format!("an Object selection takes at most {} clicks", super::MAX_CLICKS));
                            }
                            *seg = None;
                            detail.clear();
                        }
                        MaskShape::Prompt { text, seg, detail, .. } => {
                            if text.trim().is_empty() {
                                return Err(format!("Describe mask “{}” needs a description before it can be pasted.", m.name));
                            }
                            *seg = None;
                            detail.clear();
                        }
                        _ => continue,
                    }
                    // Bound queued inference work even for a hostile clipboard.
                    if queue.len() >= MAX_SELECTIONS {
                        return Err(TOO_MANY.into());
                    }
                    queue.push_back(Selection { target: targets.len(), mask, component });
                }
            }
            // Move legacy click coordinates onto the photo after clearing any grids we would resample and discard.
            if settings.masks.iter().any(|mask| !mask.on_photo) {
                let drawn = settings.clone();
                s.attach_masks(id, &drawn, &mut settings);
            }
            targets.push(Target { id, before: photo.develop.clone(), content: crate::media::content_key(photo), settings, model: None });
        }
        let task = s.activity.start("segment", "Recomputing AI masks", Cancel::Yes);
        if let Some(photo) = targets.first().and_then(|t| s.catalog.photo(t.id)) {
            task.detail(&photo.file_name);
        }
        let total = queue.len() as u64;
        task.progress(0, total);
        Ok(Self {
            targets,
            queue,
            flight: None,
            label: label.into(),
            task,
            total,
            done: 0,
            library: s.library_identity.clone(),
            validated_revision: None,
            supplied: crate::Supplied::default(),
            kept_profiles: HashSet::new(),
            failed: Default::default(),
            #[cfg(test)]
            targets_checked: std::cell::Cell::new(0),
        })
    }

    fn submit_next(&mut self, s: &mut Session) -> std::result::Result<(), String> {
        // Selections the memo already holds are filled in without the worker; the first that
        // needs the model is submitted.
        loop {
            if self.task.is_cancelled() {
                return Err("AI mask paste cancelled; no settings were changed.".into());
            }
            let Some(selection) = self.queue.pop_front() else { return Ok(()) };
            let target = self.targets.get(selection.target).ok_or("no such paste target")?;
            // A queued paste keeps the snapshot from its click. Recheck the batch at activation
            // and after a catalog change. Between changes, only rebuild the next photo's key.
            let revision = s.catalog.revision;
            let targets = if self.validated_revision == Some(revision) { std::slice::from_ref(target) } else { &self.targets };
            self.check_current(s, targets).map_err(|e| e.to_string())?;
            self.validated_revision = Some(revision);
            if self.done == 0 {
                self.task.label("Recomputing AI masks");
            }
            let shape = target.settings.masks.get(selection.mask).and_then(|m| m.components.get(selection.component)).ok_or("no such mask")?;
            let (request, kind) = match &shape.shape {
                MaskShape::Object { hint, exclude, .. } => (
                    Request::Clicks(
                        hint.iter()
                            .map(|p| (p, true))
                            .chain(exclude.iter().map(|p| (p, false)))
                            .map(|(p, i)| (p.x.to_bits(), p.y.to_bits(), i))
                            .collect(),
                    ),
                    worker::Kind::Clicks(Session::model_clicks(&super::clicks_of(hint, exclude))),
                ),
                MaskShape::Prompt { text, .. } => (Request::Text(text.clone()), worker::Kind::Text(text.clone())),
                _ => return Err("not an AI selection".into()),
            };
            let id = target.id;
            let target = self.targets.get_mut(selection.target).ok_or("no such paste target")?;
            if target.model.is_none() {
                // Leave the masks out while building it: cloning every component per selection
                // would make a paste with many components quadratic.
                let masks = std::mem::take(&mut target.settings.masks);
                let model = s.segment_key_for(id, &target.settings);
                target.settings.masks = masks;
                target.model = Some(model.ok_or("no such photo")?);
            }
            let key = target.model.as_ref().map(|(key, _)| *key).ok_or("no such photo")?;
            let memo = (key, request);
            if let Some(seg) = s.segmenter.memo.get(&memo) {
                self.store(selection, seg)?;
                continue;
            }
            let settings = self.targets.get(selection.target).and_then(|t| t.model.as_ref()).map(|(_, d)| d).ok_or("no such photo")?;
            let render = s.preview_job(id, super::INPUT_EDGE, super::INPUT_EDGE, false, settings).ok_or("no such photo")?;
            let photo = s.catalog.photo(id).ok_or("no such photo")?;
            self.task.detail(&photo.file_name);
            let missing = match &photo.source {
                lightcraft_catalog::Source::File { path } if !std::path::Path::new(path).exists() => Some(path.clone()),
                _ => None,
            };
            let (tx, rx) = mpsc::channel();
            let cpu = s.segmenter.run_on == RunOn::Cpu;
            let job = worker::Job { dir: s.segmenter.model_dir()?, cpu, key, render: Some(render), missing, kind, tag: Tag::Wait, reply: tx };
            s.segmenter.worker.submit(job)?;
            self.flight = Some(Flight { selection, rx, started: Instant::now(), memo: Some(memo) });
            return Ok(());
        }
    }

    /// Fill in a worker's answer and remember it for identical selections.
    fn answer(&mut self, s: &mut Session, flight: Flight, outcome: worker::Outcome) -> std::result::Result<(), String> {
        let seg = self.accept(flight.selection, outcome)?;
        if let Some(key) = flight.memo {
            s.segmenter.memo.insert(key, seg);
        }
        Ok(())
    }

    fn accept(&mut self, selection: Selection, outcome: worker::Outcome) -> std::result::Result<lightcraft_develop::SegMask, String> {
        // No match is an empty selection, never the source photo's selection or Object's fallback.
        let result = outcome.result?.unwrap_or_else(|| lightcraft_develop::SegMask::from_logits(1, &[-16.0]));
        self.store(selection, result.clone())?;
        Ok(result)
    }

    fn store(&mut self, selection: Selection, result: lightcraft_develop::SegMask) -> std::result::Result<(), String> {
        let target = self.targets.get_mut(selection.target).ok_or("no such paste target")?;
        let c = target.settings.masks.get_mut(selection.mask).and_then(|m| m.components.get_mut(selection.component)).ok_or("no such mask")?;
        match &mut c.shape {
            MaskShape::Object { seg, .. } | MaskShape::Prompt { seg, .. } => *seg = Some(result),
            _ => return Err("not an AI selection".into()),
        }
        self.done = self.done.saturating_add(1);
        self.task.progress(self.done, self.total);
        Ok(())
    }

    /// Commit the batch: how many photos changed.
    fn finish(self, s: &mut Session) -> Result<usize> {
        // Once commit starts it cannot be interrupted; an already accepted cancel still wins.
        self.task.set_cancellable(false);
        if self.task.is_cancelled() {
            return Err(crate::EngineError::Other("AI mask paste cancelled; no settings were changed.".into()));
        }
        // Even an unchanged gesture holds a pre-paste snapshot: ending or cancelling it would
        // restore or re-commit pasted settings outside this batch's undo step.
        if s.interaction.as_ref().is_some_and(|i| self.targets.iter().any(|t| t.id == i.photo)) {
            return Err(crate::EngineError::Other(
                "A destination photo has an open edit interaction. No settings were pasted; finish or cancel the edit and try again.".into(),
            ));
        }
        // Always revalidate the whole batch just before changing any settings.
        self.check_current(s, &self.targets)?;
        let ops: Vec<_> = self
            .targets
            .into_iter()
            .filter_map(|t| s.develop_op_carried(t.id, t.settings, &self.label, self.supplied, self.kept_profiles.contains(&t.id)))
            .collect();
        let changed = ops.len();
        // nothing to change: no empty undo step, which would clear the redo history
        if changed > 0 {
            s.commit(&self.label, Op::Batch { ops })?;
        }
        self.failed.remember(s);
        Ok(changed)
    }

    fn check_current(&self, s: &Session, targets: &[Target]) -> Result<()> {
        // A user edit, deletion, file replacement or library switch while waiting or computing
        // must not be overwritten.
        if !Arc::ptr_eq(&self.library, &s.library_identity)
            || !targets.iter().all(|t| {
                #[cfg(test)]
                self.targets_checked.set(self.targets_checked.get() + 1);
                s.catalog.photo(t.id).is_some_and(|p| !p.deleted && Arc::ptr_eq(&p.develop, &t.before) && crate::media::content_key(p) == t.content)
            })
        {
            return Err(crate::EngineError::Other(
                "A destination photo changed while its AI masks were computed. No settings were pasted; try again.".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(feature = "sam")]
impl Session {
    /// Drop the pastes captured in another library than the open one (a library switch or close only
    /// replaces `library_identity`). Their destinations are gone, so they can never apply. Dropping
    /// a paste ends its Activity row and its queue slot. How many were dropped.
    pub(super) fn drop_stale_pastes(&mut self) -> usize {
        let identity = &self.library_identity;
        let before = self.segmenter.paste_queue.len() + usize::from(self.segmenter.paste.is_some());
        if self.segmenter.paste.as_ref().is_some_and(|p| !Arc::ptr_eq(&p.library, identity)) {
            self.segmenter.paste = None;
        }
        self.segmenter.paste_queue.retain(|p| Arc::ptr_eq(&p.library, identity));
        before - self.segmenter.paste_queue.len() - usize::from(self.segmenter.paste.is_some())
    }

    pub(super) fn poll_mask_paste(&mut self, polled: &mut Polled) {
        if self.drop_stale_pastes() > 0 {
            polled.messages.push("Dropped AI mask pastes from a closed library; no settings were changed.".into());
        }
        let mut cancelled = false;
        self.segmenter.paste_queue.retain(|pending| {
            if pending.task.is_cancelled() {
                cancelled = true;
                false
            } else {
                true
            }
        });
        if cancelled {
            polled.messages.push("Cancelled a queued AI mask paste.".into());
        }
        let Some(mut pending) = self.segmenter.paste.take().or_else(|| self.segmenter.paste_queue.pop_front()) else { return };
        // An unanswered worker must not keep a cancelled paste's row and queue slot alive.
        if pending.task.is_cancelled() {
            polled.messages.push("AI mask paste cancelled; no settings were changed.".into());
            return;
        }
        let result = if let Some(flight) = pending.flight.take() {
            match flight.rx.try_recv() {
                Ok(outcome) => {
                    polled.messages.extend(outcome.notice.clone());
                    pending.answer(self, flight, outcome)
                }
                Err(mpsc::TryRecvError::Empty) if flight.started.elapsed() < super::WAIT => {
                    pending.flight = Some(flight);
                    self.segmenter.paste = Some(pending);
                    return;
                }
                Err(_) => Err("The AI mask worker stopped or took too long. No settings were pasted; try again.".into()),
            }
        } else {
            Ok(())
        };
        if let Err(e) = result.and_then(|()| pending.submit_next(self)) {
            polled.messages.push(e);
            return;
        }
        if pending.flight.is_some() {
            self.segmenter.paste = Some(pending);
        } else {
            let log_start = self.pending_log.len();
            match pending.finish(self) {
                Ok(changed) => {
                    polled.changed |= changed > 0;
                    if self.xmp.auto_write {
                        self.auto_write_sidecars_since(log_start);
                    }
                    if let Err(e) = self.persist() {
                        polled.messages.push(e.to_string());
                    }
                }
                Err(e) => polled.messages.push(e.to_string()),
            }
        }
    }
}
