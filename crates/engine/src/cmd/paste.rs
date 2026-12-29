//! Paste, Paste from Previous and Sync. A conversion pasted without its measurement onto photos that have none is
//! measured on each photo's own scan, which reads a raw per photo. So the commands are split as Convert Negative's is
//! ([`super::negative::ConvertPlan`]), for the app to read the scans on a worker thread: [`PastePlan::new`] (the session:
//! the parameters and the settings each photo will have), [`PastePlan::run`] (no session: reads and measures, stoppable,
//! with progress) and [`PasteRun::apply`] (the session: refuses when the targets, the library or the history moved
//! meanwhile, else writes one undo step). The commands do the three at once. A paste that stops or is refused writes
//! nothing; a photo that can't be measured (its scan doesn't read, or has no tonal range) converts from the preset's
//! levels, as in place, and is listed in `notMeasured`.
//!
//! A paste written later than it was asked for (its scans measured on a worker, or its AI masks computed in the
//! background) is journaled when it is written, in the order of the undo steps, as the call [`PasteRun::call`]: the asked call with its photos (`ids`) and the photo its settings come from (`from`) named,
//! so that a replay pastes onto the same photos from the same one. The write is refused unless that call, planned
//! against the session at the write, plans the same paste ([`What`]): a replay of the journal then writes what the
//! paste wrote.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, SettingsGroup};
use serde_json::{Value, json};

use super::develop::{active, groups_param};
use super::negative::{MeasurePlan, Measured, Unchanged};
use super::{PasteItems, bad};
use crate::{EngineError, Result, Session};

/// A paste or sync ready to measure and write.
pub struct PastePlan {
    command: &'static str,
    label: String,
    partial: Value,
    copied_ai: usize,
    /// The photo Paste from Previous takes the settings from.
    from: Option<PhotoId>,
    items: PasteItems,
    measure: MeasurePlan,
    unchanged: Unchanged,
    /// What the plan was made from, and the call that makes it again ([`PasteRun::call`]); `None` for a plan made
    /// without a call.
    call: Option<(What, Value)>,
}

/// What [`PastePlan::run`] found.
pub struct PasteRun {
    plan: PastePlan,
    measured: Measured,
}

/// What a paste or sync puts on which photos, read from the session and the call: cheap, nothing is built yet.
#[derive(Clone)]
struct What {
    command: &'static str,
    ids: Vec<PhotoId>,
    /// The profile of the photo the settings come from, when known.
    source: Option<String>,
    partial: Value,
    label: &'static str,
    /// Copied AI selections are recomputed on each photo (a paste; a sync copies them as they are).
    ai: bool,
    /// The photo the settings come from: Paste from Previous's previous photo, Sync's active one.
    from: Option<PhotoId>,
    /// The photo the settings come from, for its Upright correction ([`crate::upright_transfer::settle`]).
    upright: Option<crate::upright_transfer::UprightSource>,
}

impl What {
    fn of(s: &Session, command: &str, p: &Value) -> Result<What> {
        let spec = super::find_command(command).ok_or_else(|| EngineError::UnknownCommand(command.to_string()))?;
        // (as the dispatcher checks it: the app runs the plan without it)
        if !(spec.explicit_targets && super::names_photos(command, p)) {
            (spec.enabled)(s).map_err(|why| EngineError::Disabled(command.to_string(), why))?;
        }
        let what = |ids, source, partial, label, ai, from, upright| What { command: spec.id, ids, source, partial, label, ai, from, upright };
        match command {
            "develop.paste" => {
                // (checked here too: a call that names its photos skips the command's own check)
                let Some(mut clip) = s.clipboard.clone() else {
                    return Err(EngineError::Disabled(command.to_string(), "no settings copied".into()));
                };
                if let Some(only) = groups_param(p, command)? {
                    // the clipboard holds whole groups: rebuild it with just the chosen (copied) ones
                    let only: Vec<_> = only.into_iter().filter(|g| s.copy_groups.contains(g)).collect();
                    let full = lightcraft_develop::apply_partial(&DevelopSettings::default(), &clip, 1.0);
                    clip = lightcraft_develop::extract_groups(&full, &only);
                }
                // copied in another library: its photo ids say nothing about this one's
                let upright = s.clipboard_source.clone().filter(|from| from.taken_in(&s.library_identity));
                Ok(what(s.targets(p)?, None, clip, "Paste Settings", true, None, upright))
            }
            "develop.pastePrevious" => {
                let prev = match from_param(s, p, command)? {
                    Some(id) => id,
                    None => s
                        .previous_active
                        .filter(|id| s.catalog.photo(*id).is_some_and(|ph| !ph.deleted))
                        .ok_or_else(|| bad(command, "no previous photo"))?,
                };
                let groups = groups_param(p, command)?.unwrap_or_else(|| s.copy_groups.clone());
                let prev_settings = s.develop_of(prev).unwrap_or_default();
                let partial = lightcraft_develop::extract_groups(&prev_settings, &groups);
                let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| *id != prev).collect();
                let upright = s.catalog.photo(prev).map(|ph| crate::upright_transfer::source_of(ph, &prev_settings, &s.library_identity));
                Ok(what(ids, Some(prev_settings.profile.id.clone()), partial, "Paste from Previous", true, Some(prev), upright))
            }
            "develop.sync" => {
                let id = match from_param(s, p, command)? {
                    Some(id) => id,
                    None => active(s, command)?,
                };
                let groups = groups_param(p, command)?.unwrap_or_else(SettingsGroup::default_copy);
                let d = s.develop_of(id).unwrap_or_default();
                let partial = lightcraft_develop::extract_groups(&d, &groups);
                let ids = if super::names_photo_ids(p) { s.targets(p)? } else { s.selection.ids.clone() };
                let ids: Vec<PhotoId> = ids.into_iter().filter(|x| *x != id).collect();
                let upright = s.catalog.photo(id).map(|ph| crate::upright_transfer::source_of(ph, &d, &s.library_identity));
                Ok(what(ids, Some(d.profile.id.clone()), partial, "Sync Settings", false, Some(id), upright))
            }
            _ => Err(bad(command, "not a paste")),
        }
    }

    /// Whether `other` pastes the same settings from the same source onto the same photos.
    fn same(&self, other: &What) -> bool {
        let upright = match (&self.upright, &other.upright) {
            (Some(a), Some(b)) => a.same(b),
            (a, b) => a.is_none() && b.is_none(),
        };
        self.command == other.command
            && self.ids == other.ids
            && self.source == other.source
            && self.partial == other.partial
            && self.from == other.from
            && upright
    }

    /// The call `p` with its photos and the photo its settings come from named, run in place (`wait`): planned at any
    /// later moment, it pastes onto the same photos from the same one, whatever the selection then.
    fn call(&self, p: &Value) -> Value {
        let mut call = match p {
            Value::Object(o) => o.clone(),
            _ => Default::default(),
        };
        call.remove("interaction");
        call.remove("id");
        call.insert("ids".into(), json!(self.ids.iter().map(|id| id.0).collect::<Vec<_>>()));
        if let Some(from) = self.from {
            call.insert("from".into(), json!(from.0));
        }
        call.insert("wait".into(), json!(true));
        Value::Object(call)
    }
}

/// The photo a call names in `from` to take the settings from, when it names one.
fn from_param(s: &Session, p: &Value, command: &str) -> Result<Option<PhotoId>> {
    match p.get("from") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let id = v.as_u64().map(PhotoId).ok_or_else(|| bad(command, "`from` must be a photo id"))?;
            if !s.catalog.photo(id).is_some_and(|ph| !ph.deleted) {
                return Err(bad(command, format!("no photo {}", id.0)));
            }
            Ok(Some(id))
        }
    }
}

impl PastePlan {
    /// The plan of `develop.paste`, `develop.pastePrevious` or `develop.sync` (`command`) called with `p`.
    pub fn new(s: &mut Session, command: &str, p: &Value) -> Result<PastePlan> {
        let what = What::of(s, command, p)?;
        let call = what.call(p);
        let What { command, ids, source, partial, label, ai, from, upright } = what.clone();
        let mut plan = Self::of(s, command, ids, source.as_deref(), partial, label, ai, upright.as_ref())?;
        // (the answer names the photo Paste from Previous took the settings from)
        plan.from = from.filter(|_| command == "develop.pastePrevious");
        plan.call = Some((what, call));
        Ok(plan)
    }

    /// Whether `command` called with `p` may read scans: it brings a conversion without its measurement. Cheap (no
    /// plan is built), so a frontend can leave every other paste to the command. `false` too when the call is refused:
    /// the command says why.
    pub fn may_measure(s: &Session, command: &str, p: &Value) -> bool {
        What::of(s, command, p).is_ok_and(|what| !what.ids.is_empty() && MeasurePlan::may_measure(&what.partial))
    }

    /// The plan that puts `partial` on `ids`, as `command` with the undo step `label`. `source` is the profile of the
    /// photo the settings come from, when known ([`Session::carried_onto`]); `ai`: copied AI selections are recomputed
    /// on each photo (a paste; a sync copies them as they are); `upright` is the photo the settings come from, for its
    /// Upright correction ([`crate::upright_transfer::settle`]). The correction is settled here, against each target's
    /// settings now: [`Unchanged`] refuses the write when a target's settings or file moved since.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn of(
        s: &mut Session,
        command: &'static str,
        ids: Vec<PhotoId>,
        source: Option<&str>,
        mut partial: Value,
        label: &str,
        ai: bool,
        upright: Option<&crate::upright_transfer::UprightSource>,
    ) -> Result<PastePlan> {
        let copied_ai = if ai { s.paste_prepare(&ids, &mut partial)? } else { 0 };
        let items = super::paste_items(s, &ids, source, &partial, upright);
        let measure = MeasurePlan::new(s, &items.settings, &partial);
        let targets = items.settings.iter().filter_map(|(id, _)| Some((*id, s.develop_of(*id)?))).collect();
        let unchanged = Unchanged::of(s, targets);
        Ok(PastePlan { command, label: label.to_string(), partial, copied_ai, from: None, items, measure, unchanged, call: None })
    }

    /// How many scans the paste reads to measure a conversion it brings: none for most pastes.
    pub fn frames(&self) -> usize {
        self.measure.frames()
    }

    /// Reads and measures the scans, `progress(done, total)` after each. `None` when `cancel` was set: nothing is left to
    /// apply.
    pub fn run(mut self, cancel: &std::sync::atomic::AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Option<PasteRun> {
        let measure = std::mem::replace(&mut self.measure, MeasurePlan::none());
        let measured = measure.run(cancel, progress)?;
        Some(PasteRun { plan: self, measured })
    }

    /// The command in place: [`Self::run`] on this thread, then [`PasteRun::apply`].
    pub(crate) fn run_here(self, s: &mut Session) -> Result<Value> {
        let c = self.command;
        let never = std::sync::atomic::AtomicBool::new(false);
        self.run(&never, &|_, _| {}).ok_or_else(|| bad(c, "stopped"))?.apply(s)
    }
}

#[cfg(test)]
impl PastePlan {
    /// This plan as if the camera profiles changed after it was made, before its reads load.
    pub(crate) fn with_profiles_moved(mut self) -> PastePlan {
        self.measure = std::mem::replace(&mut self.measure, MeasurePlan::none()).with_profiles_moved();
        self.unchanged = self.unchanged.with_other_profiles();
        self
    }
}

#[cfg(test)]
impl PasteRun {
    /// This run as if the camera profiles changed after its plan.
    pub(crate) fn with_other_profiles(mut self) -> PasteRun {
        self.plan.unchanged = self.plan.unchanged.with_other_profiles();
        self
    }
}

impl PasteRun {
    /// The call to journal when the paste is written ([`Session::execute_call`]): the asked one with its photos and
    /// the photo its settings come from named, run in place. `Null` for a plan made without a call.
    pub fn call(&self) -> Value {
        self.plan.call.as_ref().map_or(Value::Null, |(_, call)| call.clone())
    }

    /// Writes the paste, or changes nothing and says so when the library, the history or a target's settings moved
    /// since the plan, or when [`Self::call`] would now plan another paste (the selection does not count: the call
    /// names the photos).
    pub fn apply(self, s: &mut Session) -> Result<Value> {
        let PasteRun { plan, measured } = self;
        let PastePlan { command, label, partial, copied_ai, from, mut items, unchanged, call, .. } = plan;
        unchanged.check(s, command, measured.profiled())?;
        if let Some((what, call)) = &call
            && !What::of(s, command, call).is_ok_and(|now| now.same(what))
        {
            return Err(EngineError::Other(format!(
                "{label}: the settings it pastes changed while the frames were read, so nothing was changed; try again"
            )));
        }
        // (noted when the plan was made, which in the app is outside the command that writes the paste: a note made
        // there is dropped by the next command. The session keeps them in a set, so the in-place command counts each once)
        items.kept_profiles.iter().for_each(|id| s.note_kept_own_profile(*id));
        // (an AI-mask paste writes later: it checks the profiles again then)
        items.profiles = measured.profiled().then(|| unchanged.profiles());
        measured.fill(s, &mut items);
        let mut out = s.paste_commit(items, &partial, copied_ai, &label, call.map(|(_, call)| (command, call)))?;
        if let Some(prev) = from {
            out["from"] = json!(prev.0);
        }
        Ok(out)
    }
}
