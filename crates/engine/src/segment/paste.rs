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

pub(crate) fn check_selection_count(count: usize) -> Result<()> {
    if count > MAX_SELECTIONS {
        return Err(crate::EngineError::Other(TOO_MANY.into()));
    }
    Ok(())
}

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
    /// Paste `partial` onto `ids`. `source` is the profile of the photo the settings come from, when known
    /// ([`Session::carried_onto`]). The reply is `{changed}` with the photos a conversion could not be measured on
    /// (`notMeasured`).
    pub(crate) fn paste_settings(&mut self, ids: &[PhotoId], source: Option<&str>, mut partial: Value, label: &str) -> Result<Value> {
        if ids.is_empty() {
            return Ok(json!({"changed": 0}));
        }
        // A build without the AI model (the web build, the CLI and MCP) cannot recompute selections: its paste keeps
        // the copied shapes, which render without the model, and applies everything immediately.
        let copied_ai = if super::Segmenter::AVAILABLE { prepare_paste_partial(&mut partial)? } else { 0 };
        // Bound inference work before expanding the settings to every target.
        let selections = copied_ai.saturating_mul(ids.len());
        check_selection_count(selections)?;
        #[cfg(feature = "sam")]
        if copied_ai > 0 {
            self.check_paste_queue(ids, selections)?;
        }
        let paste = crate::cmd::paste_items(self, ids, source, &partial);
        let keep = crate::LensBlurKeep::of_partial(&partial);
        // Settings that did not include Masking must not recompute or discard existing masks.
        if copied_ai == 0 || paste.settings.is_empty() {
            // (a photo the camera rule leaves as it was, its own profile kept, gets no History entry)
            let ops: Vec<_> = paste
                .settings
                .into_iter()
                .filter_map(|(id, d)| self.develop_op_carried(id, d, label, keep, paste.kept_profiles.contains(&id)))
                .collect();
            let changed = ops.len();
            // nothing to change: no empty undo step, which would clear the redo history
            if changed > 0 {
                self.commit(label, Op::Batch { ops })?;
            }
            paste.failed.remember(self);
            return Ok(crate::cmd::pasted(changed, &paste.failed.listed));
        }
        self.segmenter.require_model()?;
        #[cfg(feature = "sam")]
        {
            let mut pending = Pending::new(self, paste.settings, label).map_err(crate::EngineError::Other)?;
            pending.keep = keep;
            pending.kept_profiles = paste.kept_profiles;
            pending.failed = paste.failed;
            self.start_recompute(pending)
        }
        #[cfg(not(feature = "sam"))]
        Err(crate::EngineError::Other("AI masks are not available in this build".into()))
    }

    #[cfg(feature = "sam")]
    pub(crate) fn recompute_preset(
        &mut self,
        batch: crate::cmd::PasteItems,
        label: &str,
        keep: crate::LensBlurKeep,
        numbers: Vec<PhotoId>,
        preset: lightcraft_develop::Preset,
        selections: usize,
    ) -> Result<Value> {
        let ids: Vec<_> = batch.settings.iter().map(|(id, _)| *id).collect();
        self.check_paste_queue(&ids, selections)?;
        self.segmenter.require_model()?;
        let mut pending = Pending::build(self, batch.settings, label, true).map_err(crate::EngineError::Other)?;
        pending.keep = keep;
        pending.kept_profiles = batch.kept_profiles;
        pending.numbers = numbers;
        pending.preset = Some((preset, ids));
        self.start_recompute(pending)
    }

    #[cfg(feature = "sam")]
    fn start_recompute(&mut self, mut pending: Pending) -> Result<Value> {
        let listed = pending.failed.listed.clone();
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

    #[cfg(feature = "sam")]
    fn check_paste_queue(&mut self, ids: &[PhotoId], selections: usize) -> Result<()> {
        // Pastes of a closed library will only be thrown away: they must not count against the limits.
        self.drop_stale_pastes();
        let pending = || self.segmenter.paste.iter().chain(&self.segmenter.paste_queue);
        if pending().count() >= MAX_PASTES {
            return Err(crate::EngineError::Other("At most 64 AI mask pastes can be pending. Wait or cancel a paste in Activity first.".into()));
        }
        // Bound all captured settings and inference work, not just each individual click.
        let selections = pending().fold(selections as u64, |n, p| n.saturating_add(p.total));
        if selections > MAX_SELECTIONS as u64 {
            return Err(crate::EngineError::Other(TOO_MANY.into()));
        }
        if pending().any(|p| Arc::ptr_eq(&p.library, &self.library_identity) && p.targets.iter().any(|t| ids.contains(&t.id))) {
            return Err(crate::EngineError::Other(
                "A destination photo already has a pending AI mask paste. No new paste was queued; wait or cancel its paste in Activity first."
                    .into(),
            ));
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

impl super::Segmenter {
    /// Let a connected caller wait for its own batch without blocking the UI. Returns
    /// false if the task is no longer pending or already has a waiting caller.
    pub fn on_paste_finished(&mut self, task: u64, reply: impl FnOnce(Result<Value>) + Send + 'static) -> bool {
        #[cfg(feature = "sam")]
        if let Some(p) = self.paste.iter_mut().chain(&mut self.paste_queue).find(|p| p.task.id() == task && p.reply.is_none()) {
            p.reply = Some(Box::new(reply));
            return true;
        }
        #[cfg(not(feature = "sam"))]
        let _ = (task, reply);
        false
    }
}

#[cfg(feature = "sam")]
pub(super) struct Pending {
    targets: Vec<Target>,
    queue: VecDeque<Selection>,
    flight: Option<Flight>,
    label: String,
    preset: Option<(lightcraft_develop::Preset, Vec<PhotoId>)>,
    /// Explicit preset numbers and destination Auto balances already used by the model.
    numbers: Vec<PhotoId>,
    /// Auto reads that fell back to the destination's prior white balance.
    wb_kept: Vec<PhotoId>,
    task: TaskGuard,
    reply: Option<Box<dyn FnOnce(Result<Value>) + Send>>,
    total: u64,
    done: u64,
    library: Arc<()>,
    validated_revision: Option<u64>,
    /// The Lens Blur fields the paste supplied ([`Session::develop_op_carried`]).
    keep: crate::LensBlurKeep,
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
        Self::build(s, proposed, label, false)
    }

    fn build(s: &Session, proposed: Vec<(PhotoId, DevelopSettings)>, label: &str, appended_only: bool) -> std::result::Result<Self, String> {
        let mut targets = Vec::new();
        let mut queue = VecDeque::new();
        for (id, mut settings) in proposed {
            let photo = s.catalog.photo(id).ok_or("no such photo")?;
            let start = if appended_only { photo.develop.masks.len() } else { 0 };
            for (mask, m) in settings.masks.iter_mut().enumerate().skip(start) {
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
            // Kept masks still belong to the old frame. develop_op_with attaches those at commit.
            if settings.masks.iter().skip(start).any(|mask| !mask.on_photo)
                && let Some(frame) = s.mask_frame(id, &settings)
            {
                for mask in settings.masks.iter_mut().skip(start) {
                    lightcraft_pipeline::mask_space::attach(mask, &frame);
                }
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
            numbers: Vec::new(),
            wb_kept: Vec::new(),
            preset: None,
            task,
            reply: None,
            total,
            done: 0,
            library: s.library_identity.clone(),
            validated_revision: None,
            keep: crate::LensBlurKeep::default(),
            kept_profiles: HashSet::new(),
            failed: Default::default(),
            #[cfg(test)]
            targets_checked: std::cell::Cell::new(0),
        })
    }

    fn fail(&mut self, reason: &str) {
        if let Some(reply) = self.reply.take() {
            reply(Err(crate::EngineError::Other(reason.into())));
        }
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
                // Resolve only the destination about to render. Queued and cancelled photos
                // need no eager decode, and the model key and commit use the same numbers.
                if crate::needs_own_auto(&target.before, &target.settings) && !self.numbers.contains(&id) {
                    if let Err(e) = s.refresh_auto_wb(id, &target.before, &mut target.settings) {
                        log::warn!("Auto white balance on photo {}: {e}", id.0);
                        self.wb_kept.push(id);
                    }
                    self.numbers.push(id);
                }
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
        let result = outcome.result?.unwrap_or_else(|| lightcraft_develop::SegMask::no_match().clone());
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
            .filter_map(|t| s.develop_op_carried(t.id, t.settings, &self.label, self.keep, self.kept_profiles.contains(&t.id)))
            .collect();
        let changed = ops.len();
        // nothing to change: no empty undo step, which would clear the redo history
        if changed > 0 {
            s.commit_keeping_wb_of(&self.label, Op::Batch { ops }, &self.numbers)?;
        }
        s.auto_wb_kept.extend(self.wb_kept);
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
        let current = |p: &mut Pending| {
            let open = Arc::ptr_eq(&p.library, identity);
            if !open {
                p.fail("The library was closed before the AI masks could be applied.");
            }
            open
        };
        if self.segmenter.paste.as_mut().is_some_and(|p| !current(p)) {
            self.segmenter.paste = None;
        }
        self.segmenter.paste_queue.retain_mut(current);
        before - self.segmenter.paste_queue.len() - usize::from(self.segmenter.paste.is_some())
    }

    pub(super) fn poll_mask_paste(&mut self, polled: &mut Polled) {
        if self.drop_stale_pastes() > 0 {
            polled.messages.push("Dropped AI mask pastes from a closed library; no settings were changed.".into());
        }
        let mut cancelled = false;
        self.segmenter.paste_queue.retain_mut(|pending| {
            if pending.task.is_cancelled() {
                pending.fail("Cancelled a queued AI mask paste.");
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
            let reason = "AI mask paste cancelled; no settings were changed.";
            pending.fail(reason);
            polled.messages.push(reason.into());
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
            pending.fail(&e);
            polled.messages.push(e);
            return;
        }
        if pending.flight.is_some() {
            self.segmenter.paste = Some(pending);
        } else {
            let reply = pending.reply.take();
            let preset = pending.preset.take();
            let mut changed = false;
            // Use the ordinary command's save gate, sidecar handling and partial-result
            // reporting. An unsaved edit still needs a repaint, but no success marker.
            let result = self.execute_fn("AI mask batch", |s| {
                for &id in &pending.kept_profiles {
                    s.note_kept_own_profile(id);
                }
                let listed = std::mem::take(&mut pending.failed.listed);
                let count = pending.finish(s)?;
                changed = count > 0;
                Ok(if preset.is_some() { Value::Null } else { crate::cmd::pasted(count, &listed) })
            });
            polled.changed |= changed;
            match &result {
                Err(e) => polled.messages.push(e.to_string()),
                Ok(value) => {
                    polled.auto_wb_kept = value.get("autoWbKept").and_then(Value::as_array).map_or(0, Vec::len);
                    if changed {
                        // The recipe can change under the same id while the worker is running.
                        polled.applied_preset = preset.and_then(|(submitted, photos)| {
                            let mut current = self.presets.iter().find(|p| p.id == submitted.id)?.clone();
                            current.clear_ai_selections();
                            (current.name == submitted.name && current.settings == submitted.settings).then_some((submitted.id, photos))
                        });
                    }
                }
            }
            if let Some(reply) = reply {
                reply(result);
            }
        }
    }
}
