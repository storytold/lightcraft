//! Profiles named by imported presets (issue #1001).
//!
//! A Lightroom preset doesn't carry its profile's look: it names it (`crs:Look`: name, group,
//! UUID, amount), and many presets get most of their look from that profile. On import the
//! reference is kept in the preset's settings as `profile.look`, and resolved against the
//! profiles the user has imported (`.cube` LUTs and profiles read from XMP, see
//! [`crate::look_profiles`]: by UUID when both have one, else by name with the group breaking
//! ties), so the preset applies the
//! profile like the other app does. The six basic profiles of the other app map to our own basic
//! profiles; its other built-in profiles can't be used here and the import says so.
//!
//! References are resolved again whenever profiles are imported, deleted, renamed or moved (to
//! another group, or with their group renamed), and when a library opens, so a pack works in either order. Only the user's own files are read; no profile content ships with LightCraft.
//!
//! Once a reference resolves to an imported profile it also keeps the fingerprint of that profile's file (a digest of
//! its bytes, [`LutProfile::digest`]), and the fingerprint is tried first: a file can't change inside LightCraft and
//! its digest is the same in every library and version, so a profile renamed or moved to another group (issue #6264),
//! or the same file imported under another name in another library, is still found. The name in the reference stays as
//! the file wrote it. A profile that only shares the name, in another group than the reference names, stands in until
//! the one it does name is imported ([`PROVISIONAL`]). While the profile a reference keeps the fingerprint of is gone
//! and others fill in, it keeps theirs too ([`FILLS_IN`]).

use serde_json::{Value, json};

use lightcraft_preview::Hash128;

use crate::Session;
use crate::cmd::lut_profiles::LutProfile;
use crate::crs::Props;

/// The key of `profile.look` that keeps the fingerprint of the profile's file it resolved to, as 32 hex digits.
const FINGERPRINT: &str = "fingerprint";

/// The key of `profile.look` that says (`true`) its fingerprint is that of a stand-in: a profile of the same name in
/// another group than the reference names. The profile it does name takes its place.
/// For a profile without a fingerprint (its file can't be read, or isn't the library's own copy), which is found by its
/// id meanwhile, `false` says that it isn't a stand-in, so that it stays the reference's own when it is renamed.
const PROVISIONAL: &str = "provisional";

/// The key of `profile.look` that keeps the fingerprints of the profiles that filled in while none has the file of
/// [`FINGERPRINT`], so that they too are found by their files: not by their names, which can change, nor by their ids,
/// which are other profiles' in another library. The first that is there applies ([`APPLIES`]: the one that does now):
/// a namesake that fills in for now comes last, so it doesn't take the place of one from before, while another file of
/// the profile the reference names comes before all. (Empty: a profile whose file has no fingerprint.)
const FILLS_IN: &str = "fills_in";

/// The key of `profile.look` that says, beside [`FILLS_IN`], which of those applies: the fingerprint its file had when
/// the reference found it (absent: none). Without [`FILLS_IN`] it is the one of [`FINGERPRINT`].
const APPLIES: &str = "applies";

/// The most profiles [`FILLS_IN`] keeps: past it the last gives way, so that a list can't grow without end.
const MAX_FILL_INS: usize = 16;

/// The UUID a reference names (`None`: none).
fn ref_uuid(look: &Value) -> Option<&str> {
    look.get("uuid").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty())
}

/// The fingerprint a reference keeps (`None`: none, or not one).
fn kept_fingerprint(look: &Value) -> Option<u128> {
    look.get(FINGERPRINT).and_then(fingerprint)
}

fn fingerprint(v: &Value) -> Option<u128> {
    v.as_str().and_then(Hash128::parse).map(|h| h.0).filter(|f| *f != 0)
}

/// The profiles that filled in for a reference's own, the first that is there applies ([`FILLS_IN`]; `None`: one without
/// a fingerprint, which is found by its id).
struct FillIns(Vec<Option<u128>>);

impl FillIns {
    fn of(look: &Value) -> Self {
        let entries = look.get(FILLS_IN).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        Self(entries.iter().take(MAX_FILL_INS).map(fingerprint).collect())
    }

    /// The profile with the fingerprint `now` applies from now on. `named`: it is the one the reference names, so it
    /// comes before the others. One that is there already keeps its place, and all others stay: which applies can change
    /// again, when that profile is deleted.
    fn then(mut self, now: Option<u128>, named: bool) -> Self {
        if named {
            self.0.retain(|f| *f != now);
            self.0.insert(0, now);
            self.0.truncate(MAX_FILL_INS);
        } else if !self.0.contains(&now) {
            self.0.truncate(MAX_FILL_INS - 1);
            self.0.push(now);
        }
        self
    }

    fn to_value(&self) -> Value {
        self.0.iter().map(|f| f.map_or(String::new(), |f| Hash128(f).to_string())).collect()
    }
}

/// The files a preset's `settings` find their profile by (`None`: they name none, or keep no fingerprint).
pub(crate) fn kept_files(settings: &Value) -> Option<KeptFiles> {
    let look = settings.pointer("/profile/look")?;
    let fills_in = FillIns::of(look).0.into_iter().flatten().collect();
    kept_fingerprint(look).map(|fingerprint| KeptFiles { fingerprint, provisional: is_provisional(look), fills_in })
}

/// The files a reference finds its profile by, and how: two references with the same name, group and UUID find the
/// same profiles only if these are the same too.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct KeptFiles {
    /// [`FINGERPRINT`].
    fingerprint: u128,
    /// [`PROVISIONAL`].
    provisional: bool,
    /// [`FILLS_IN`].
    fills_in: Vec<u128>,
}

impl KeptFiles {
    /// These, and what the same reference kept before the last of the profiles that filled in did, and so on.
    pub(crate) fn and_earlier(self) -> impl Iterator<Item = Self> {
        std::iter::successors(Some(self), |files| {
            let mut files = files.clone();
            files.fills_in.pop().map(|_| files)
        })
    }
}

/// The id of the profile a preset's `settings` apply and the fingerprint its file had when they found it (`None`: it
/// had none; no pair: they apply no profile, or keep no fingerprint). Kept with the preset, so that a file changed
/// outside LightCraft is noticed whatever prefs.json says, which is written separately.
pub(crate) fn applied_file(settings: &Value) -> Option<(&str, Option<u128>)> {
    let look = settings.pointer("/profile/look")?;
    let kept = kept_fingerprint(look)?;
    let file = if look.get(FILLS_IN).is_none() { Some(kept) } else { look.get(APPLIES).and_then(fingerprint) };
    Some((settings.pointer("/profile/id")?.as_str()?, file))
}

/// Take what [`apply`] sets in a preset that names a profile out of its `settings`, leaving what the reference itself
/// says. Returns the files it kept (`None`: no fingerprint).
pub(crate) fn take_resolved(settings: &mut Value) -> Option<KeptFiles> {
    let kept = kept_files(settings);
    let profile = settings.get_mut("profile")?.as_object_mut()?;
    if let Some(look) = profile.get_mut("look")?.as_object_mut() {
        for key in [FINGERPRINT, PROVISIONAL, FILLS_IN, APPLIES] {
            look.remove(key);
        }
    }
    profile.remove("id");
    profile.remove("amount");
    kept
}

/// Presets that apply the imported profile `id` keep the fingerprint of its file instead of the one it had when they
/// found it ([`applied_file`]), and resolve against the new version (its Amount rule may have changed): the profile,
/// already in `s`'s list, was replaced by a new version of its file and kept its id. One whose UUID rules the new version
/// out keeps the file it used. (Resolving them alone would not do: the name still finds
/// the profile, but a name never replaces a kept fingerprint, and after a rename neither would find it.)
///
/// `old` is the fingerprint the list of profiles had for `id` before. Where a preset knows another file, `id` may have
/// gone to another profile since (one imported under the name of a deleted one gets its id). If the preset finds the
/// profile by name, resolving it is enough: the profile fills in, and the file the preset knows is still found when it is
/// back. (Of two with that name and group the name finds the first: a preset that applies the other follows it.)
pub(crate) fn follow_new_version(s: &mut Session, id: &str, old: Option<u128>) {
    let Some(profile) = s.lut_profiles.iter().find(|p| p.id == id) else { return };
    let Some(new) = profile.digest else { return };
    // what a preset that applies `id` keeps instead of the file it had: a fingerprint, or those that filled in
    let with_new = |p: &lightcraft_develop::Preset| {
        let (_, had) = applied_file(&p.settings).filter(|(applied, had)| *applied == id && *had != Some(new))?;
        let look = p.settings.pointer("/profile/look").filter(|look| !uuid_rules_out(look, &s.lut_profiles, profile))?;
        let other_file = had.is_some() && had != old;
        if other_file && names(look, profile) && named(look, s.lut_profiles.iter()).is_some_and(|p| p.id == id) {
            return None;
        }
        if look.get(FILLS_IN).is_none() {
            return Some((FINGERPRINT, json!(Hash128(new).to_string())));
        }
        let mut fill_ins = FillIns::of(look);
        *fill_ins.0.iter_mut().find(|f| **f == had)? = Some(new);
        Some((FILLS_IN, fill_ins.to_value()))
    };
    // (looked for first: `iter_mut` marks the list as changed)
    if !s.presets.iter().any(|p| with_new(p).is_some()) {
        return;
    }
    for p in s.presets.iter_mut() {
        let Some((key, kept)) = with_new(p) else { continue };
        if let Some(look) = p.settings.pointer_mut("/profile/look").and_then(Value::as_object_mut) {
            look.insert(key.into(), kept);
        }
        apply(&mut p.settings, &s.lut_profiles);
    }
}

/// The profile named by a preset's `crs:Look`, as kept in its settings (`profile.look`):
/// `{name, group?, uuid?, amount}` (amount in percent, like [`lightcraft_develop::Profile`]).
pub fn look_ref(props: &Props) -> Option<Value> {
    let field = |k: &str| props.get(&format!("crs:Look/crs:{k}")).and_then(|v| v.first()).map(|s| s.trim()).filter(|s| !s.is_empty());
    let name = field("Name")?;
    // stored as a fraction (1 = 100 %), 0–2
    let amount = field("Amount").and_then(|a| a.parse::<f64>().ok()).filter(|a| a.is_finite()).map_or(100.0, |a| (a * 100.0).clamp(0.0, 200.0));
    let mut look = json!({"name": name, "amount": amount});
    if let Some(g) = field("Group") {
        look["group"] = json!(g);
    }
    if let Some(u) = field("UUID") {
        look["uuid"] = json!(u.to_ascii_lowercase());
    }
    Some(look)
}

/// The reference a photo's sidecar writes for its profile (`crs:Look`), when the profile is one read
/// from an XMP file the user imported: `{name, group, uuid?, amount}` (amount in percent), the same
/// fields [`look_ref`] reads from presets, so the other app and LightCraft's own import (in another
/// library, where the profile may have another id) find the profile again. `None` for any other
/// profile: ours, and `.cube` profiles, which the other app can't use.
pub fn sidecar_look(d: &lightcraft_develop::DevelopSettings, luts: &[LutProfile]) -> Option<Value> {
    let p = luts.iter().find(|p| p.id == d.profile.id)?;
    let look = p.look.as_ref()?;
    let amount = if look.supports_amount { d.profile.amount.clamp(0.0, 200.0) } else { 100.0 };
    let mut v = json!({"name": p.name, "group": p.group, "amount": if amount.is_finite() { amount } else { 100.0 }});
    if !look.uuid.is_empty() {
        v["uuid"] = json!(look.uuid);
    }
    Some(v)
}

/// What a preset's profile reference resolved to.
#[derive(Clone, Debug, PartialEq)]
pub enum Resolved {
    /// A profile the user imported (`lut:…`).
    Imported(String),
    /// One of our built-in profiles standing in for the other app's basic profile of that name.
    BuiltIn(String),
    /// One of the other app's own creative or camera profiles: not available here.
    OtherAppBuiltIn,
    /// A third-party profile the user hasn't imported (yet).
    NotImported,
}

pub(crate) fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The other app's basic profiles and ours that stand in for them.
const BASIC: &[(&str, &str)] = &[
    ("adobe color", "lc.color"),
    ("adobe neutral", "lc.neutral"),
    ("adobe vivid", "lc.vivid"),
    ("adobe landscape", "lc.landscape"),
    ("adobe portrait", "lc.portrait"),
    ("adobe monochrome", "lc.mono"),
];

/// The other app's own profiles: everything named `Adobe …` or `Camera …`, and its numbered
/// creative profiles (`Artistic 01`, `B&W 05`, `Modern 10`, `Vintage 02`).
fn other_app_builtin(name: &str) -> bool {
    let n = norm(name);
    if n.starts_with("adobe ") || n.starts_with("camera ") {
        return true;
    }
    ["artistic ", "b&w ", "modern ", "vintage "]
        .iter()
        .any(|p| n.strip_prefix(p).is_some_and(|rest| !rest.is_empty() && rest.len() <= 2 && rest.chars().all(|c| c.is_ascii_digit())))
}

/// The profile among `luts` that `look` names: the profile with its UUID first (a same-named profile of another pack
/// doesn't take its place, and a renamed one is still found), then by name, the group breaking ties, among the
/// profiles that don't have another UUID than the reference names (by name only where one of the two has none).
fn named<'a>(look: &Value, luts: impl Iterator<Item = &'a LutProfile> + Clone) -> Option<&'a LutProfile> {
    let name = norm(look.get("name").and_then(Value::as_str).unwrap_or_default());
    let group = look.get("group").and_then(Value::as_str).map(norm);
    if let Some(p) = luts.clone().find(|p| names_uuid(look, p)) {
        return Some(p);
    }
    if name.is_empty() {
        return None;
    }
    // by name only where one side has no UUID: a profile with another UUID is another profile, whatever its name
    let same_name: Vec<&LutProfile> = luts.filter(|p| norm(&p.name) == name && !has_other_uuid(look, p)).collect();
    same_name.iter().find(|p| group.as_deref() == Some(norm(&p.group).as_str())).or(same_name.first()).copied()
}

/// Whether `p` has the UUID `look` names.
fn names_uuid(look: &Value, p: &LutProfile) -> bool {
    ref_uuid(look).is_some_and(|u| p.look.as_ref().is_some_and(|l| l.uuid.eq_ignore_ascii_case(u)))
}

/// Whether `look` names a UUID and `p` has another one.
fn has_other_uuid(look: &Value, p: &LutProfile) -> bool {
    ref_uuid(look).is_some_and(|u| p.look.as_ref().is_some_and(|l| !l.uuid.is_empty() && !l.uuid.eq_ignore_ascii_case(u)))
}

/// Whether `p` is the profile `look` names, by UUID or by name and group, not a namesake in another group.
fn names(look: &Value, p: &LutProfile) -> bool {
    let text = |key: &str| look.get(key).and_then(Value::as_str).map(norm);
    names_uuid(look, p) || text("name").is_some_and(|n| n == norm(&p.name)) && text("group").is_none_or(|g| g == norm(&p.group))
}

/// What `look` says about the profile it found ([`PROVISIONAL`]; `None`: nothing).
fn provisional(look: &Value) -> Option<bool> {
    look.get(PROVISIONAL).and_then(Value::as_bool)
}

fn is_provisional(look: &Value) -> bool {
    provisional(look) == Some(true)
}

/// Resolve `look` (a `profile.look` value) against the imported profiles `luts` by UUID and name ([`named`]), else
/// one of the other app's own profiles by name. A reference read from a photo's sidecar is resolved this way; a
/// preset's by [`apply`] or [`apply_imported`], which try the fingerprint it keeps first ([`resolve_in`]).
pub fn resolve(look: &Value, luts: &[LutProfile]) -> Resolved {
    if let Some(p) = named(look, luts.iter()) {
        return Resolved::Imported(p.id.clone());
    }
    let name = norm(look.get("name").and_then(Value::as_str).unwrap_or_default());
    if let Some((_, ours)) = BASIC.iter().find(|(theirs, _)| *theirs == name) {
        return Resolved::BuiltIn((*ours).to_string());
    }
    if other_app_builtin(&name) { Resolved::OtherAppBuiltIn } else { Resolved::NotImported }
}

/// Whether `look`'s UUID rules out `p`, whichever file the reference keeps:
/// - `p` has another UUID, also when its file is the same (a profile keeps its UUID when a file without one replaces
///   it).
/// - `p` has none, and an imported profile has the one `look` names (a profile replaced by a new version keeps its
///   UUID): a copy of a file without that UUID, or the profile the preset applied before, doesn't take its place.
fn uuid_rules_out(look: &Value, luts: &[LutProfile], p: &LutProfile) -> bool {
    has_other_uuid(look, p) || ref_uuid(look).is_some() && !names_uuid(look, p) && luts.iter().any(|q| names_uuid(look, q))
}

/// [`resolve`] for a preset's reference, which may keep the fingerprint of the profile's file it resolved to before
/// ([`apply`]): the profiles whose file has that fingerprint ([`LutProfile::digest`]) come first.
/// Those its UUID rules out don't count ([`uuid_rules_out`]). Among
/// several the one the preset applies now (`current`) stays, else name and group decide, else the first. A reference
/// that none of them is left for keeps `current` while that one has no fingerprint to find it by, else takes the profile
/// it names, else one that filled in before ([`FILLS_IN`]), else is resolved by [`resolve`]. One whose profile only
/// stands in ([`PROVISIONAL`]) or fills in takes the profile it names as soon as that is there, whether or not the
/// other has a fingerprint.
fn resolve_in(look: &Value, luts: &[LutProfile], current: Option<&str>) -> Resolved {
    let by_name = std::cell::LazyCell::new(|| named(look, luts.iter()));
    let named_itself = || by_name.filter(|p| names(look, p));
    let of_file = |fp: u128| {
        let same: Vec<&LutProfile> = luts.iter().filter(|p| p.digest == Some(fp) && !uuid_rules_out(look, luts, p)).collect();
        same.iter().copied().find(|p| Some(p.id.as_str()) == current).or_else(|| named(look, same.iter().copied())).or_else(|| same.first().copied())
    };
    // the profile it applies stays while its id is all there is to go by: by its name, a namesake could take its place.
    // (its file can't be read, or couldn't when the reference found it, so that no fingerprint of it is kept)
    let by_id = || {
        let unknown = |p: &LutProfile| p.digest.is_none() || kept_fingerprint(look).is_none() && provisional(look).is_some();
        luts.iter().find(|p| Some(p.id.as_str()) == current && unknown(p) && !uuid_rules_out(look, luts, p))
    };
    let fill_ins = FillIns::of(look).0;
    let applies = look.get(APPLIES).and_then(fingerprint);
    let fill_in = |f: &Option<u128>| (*f == applies).then(by_id).flatten().or_else(|| f.and_then(of_file));
    // that profile is the reference's own, not one that stands or fills in
    let own = look.get(FILLS_IN).is_none() && provisional(look).map_or(kept_fingerprint(look).is_some(), |stands_in| !stands_in);
    let found = is_provisional(look)
        .then(named_itself)
        .flatten()
        .or_else(|| kept_fingerprint(look).and_then(of_file))
        .or_else(|| own.then(by_id).flatten())
        .or_else(named_itself)
        .or_else(|| fill_ins.iter().find_map(fill_in))
        .or_else(by_id);
    found.map_or_else(|| resolve(look, luts), |p| Resolved::Imported(p.id.clone()))
}

/// Set (or clear) `profile.id` / `profile.amount` in a preset's partial settings from its
/// `profile.look` ([`resolve_in`]), and keep the fingerprint of the file of the imported profile it resolved to in the
/// reference. Returns what the reference resolved to (`None`: the preset names no profile) and whether `settings`
/// changed.
///
/// For presets already in the library; for one read from a file see [`apply_imported`].
fn apply(settings: &mut Value, luts: &[LutProfile]) -> Option<(Resolved, bool)> {
    let profile = settings.get_mut("profile")?.as_object_mut()?;
    let mut look = profile.get("look")?.clone();
    let current = profile.get("id").and_then(Value::as_str).map(str::to_owned);
    let r = resolve_in(&look, luts, current.as_deref());
    let state = |profile: &serde_json::Map<String, Value>| (profile.get("id").cloned(), profile.get("amount").cloned());
    let before = state(profile);
    match &r {
        Resolved::Imported(id) | Resolved::BuiltIn(id) => {
            let found = luts.iter().find(|p| &p.id == id);
            let info = found.and_then(|p| p.look.as_ref());
            // a profile without an Amount applies fully, whatever the preset says
            let fixed = info.is_some_and(|l| !l.supports_amount);
            let amount = if fixed { json!(100.0) } else { look.get("amount").cloned().unwrap_or(json!(100.0)) };
            profile.insert("id".into(), json!(id));
            profile.insert("amount".into(), amount);
            // a fingerprint kept from before stays unless the profile is the one the reference names by UUID (a new
            // version of it) or takes the place of a stand-in: one found by its name alone may be another file of
            // that name, or another stand-in, and the file the reference keeps is still found when it is imported.
            // The fingerprint of the profile that fills in meanwhile goes to `FILLS_IN`.
            if let Some(p) = found {
                let kept = kept_fingerprint(&look);
                let is_named = names(&look, p);
                let applied = current.as_ref() == Some(&p.id);
                // (one that was the reference's own while it had no fingerprint may have been renamed since)
                let own = is_named || applied && provisional(&look) == Some(false);
                let takes_over = kept.is_none() || is_provisional(&look) && is_named;
                let replaces = takes_over || names_uuid(&look, p);
                let fill_ins = FillIns::of(&look);
                if let Some(o) = look.as_object_mut() {
                    if let Some(fp) = p.digest {
                        let fingerprint = json!(Hash128(fp).to_string());
                        if replaces || kept == Some(fp) {
                            o.remove(FILLS_IN);
                            o.remove(APPLIES);
                        } else {
                            o.insert(APPLIES.into(), fingerprint.clone());
                            o.insert(FILLS_IN.into(), fill_ins.then(Some(fp), is_named).to_value());
                        }
                        if replaces {
                            o.insert(FINGERPRINT.into(), fingerprint);
                            if own {
                                o.remove(PROVISIONAL);
                            } else {
                                o.insert(PROVISIONAL.into(), json!(true));
                            }
                        }
                    } else if takes_over {
                        // a kept fingerprint goes, unless it is this profile's from before
                        if !applied || o.contains_key(FILLS_IN) {
                            o.remove(FINGERPRINT);
                            o.remove(FILLS_IN);
                            o.remove(APPLIES);
                        }
                        o.insert(PROVISIONAL.into(), json!(!own));
                    } else if !applied {
                        // one that starts to fill in is noted without a fingerprint, so that the one it has once its file
                        // is back isn't taken for another's ([`follow_new_version`])
                        o.insert(FILLS_IN.into(), fill_ins.then(None, is_named).to_value());
                        o.remove(APPLIES);
                    }
                }
            }
        }
        // the photo keeps its own profile; the reference keeps its fingerprint, so the profile is found again when
        // it is imported (under any name)
        Resolved::OtherAppBuiltIn | Resolved::NotImported => {
            profile.remove("id");
            profile.remove("amount");
        }
    }
    let changed = before != state(profile) || profile.get("look") != Some(&look);
    if changed {
        profile.insert("look".into(), look);
    }
    Some((r, changed))
}

/// [`apply`] for a preset read from a file, returning what its reference resolved to. The id it was exported with is
/// dropped first: here it can be another profile's, and the preset would keep that one while its file can't be read.
pub(crate) fn apply_imported(settings: &mut Value, luts: &[LutProfile]) -> Option<Resolved> {
    let profile = settings.get_mut("profile")?.as_object_mut()?;
    // (a preset without a reference keeps its id: it has nothing else to find the profile by)
    profile.get("look")?;
    profile.remove("id");
    apply(settings, luts).map(|(r, _)| r)
}

/// How the import reports a reference it couldn't resolve, or a profile it resolved to that can't
/// give all of its look (one of the preset's `unmapped` names).
pub fn report(look: &Value, r: &Resolved, luts: &[LutProfile]) -> Option<String> {
    let name = look.get("name").and_then(Value::as_str).unwrap_or_default();
    match r {
        Resolved::Imported(id) => {
            let note = luts.iter().find(|p| &p.id == id).and_then(LutProfile::table_note)?;
            Some(format!("Profile “{name}” ({note})"))
        }
        Resolved::BuiltIn(_) => None,
        Resolved::OtherAppBuiltIn => Some(format!("Profile “{name}” (Lightroom's own)")),
        Resolved::NotImported => Some(format!("Profile “{name}” (not imported yet)")),
    }
}

/// Resolve every user preset's profile reference again (after profiles were imported, deleted, renamed or moved, and
/// when a library opens, so references resolved before they kept fingerprints get them while the names still match).
/// Only the presets that change are touched, so an unchanged list isn't saved again.
pub fn refresh(s: &mut Session) {
    let luts = &s.lut_profiles;
    // a preset that applies the profile whose file has the fingerprint its reference keeps resolves to it again (and
    // the same file has the same Amount rule): not resolved again, so opening a library with thousands of them stays
    // fast. (This must stay a case in which `apply` changes nothing. A preset with a stand-in isn't one:
    // it is resolved each time, to find the profile it names once that is imported. Nor is one that keeps what filled in
    // for that profile, which goes once it is back.)
    let current = |settings: &Value| {
        let id = settings.pointer("/profile/id").and_then(Value::as_str);
        let Some(look) = settings.pointer("/profile/look").filter(|look| !is_provisional(look) && look.get(FILLS_IN).is_none()) else {
            return false;
        };
        kept_fingerprint(look)
            .zip(id)
            .is_some_and(|(fp, id)| luts.iter().any(|p| p.id == id && p.digest == Some(fp) && !uuid_rules_out(look, luts, p)))
    };
    let stale: Vec<usize> = s
        .presets
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.builtin && p.settings.pointer("/profile/look").is_some() && !current(&p.settings))
        .filter(|(_, p)| {
            let mut settings = p.settings.clone();
            apply(&mut settings, luts).is_some_and(|(_, changed)| changed)
        })
        .map(|(i, _)| i)
        .collect();
    if stale.is_empty() {
        return;
    }
    let presets = &mut *s.presets;
    for i in stale {
        if let Some(p) = presets.get_mut(i) {
            apply(&mut p.settings, luts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lut(id: &str, name: &str, group: &str) -> LutProfile {
        LutProfile { id: id.into(), name: name.into(), group: group.into(), file: String::new(), look: None, digest: None, imported_as: None }
    }

    fn look_profile(id: &str, name: &str, group: &str, uuid: &str) -> LutProfile {
        let look = crate::cmd::lut_profiles::LookInfo { uuid: uuid.into(), supports_amount: true, ..Default::default() };
        LutProfile { look: Some(look), ..lut(id, name, group) }
    }

    #[test]
    fn the_uuid_beats_a_same_named_profile_of_the_named_group() {
        // the same name in the group the preset names, and the profile with its UUID in another
        let luts = [lut("lut:a", "mb1 profile", "Pack A"), look_profile("lut:b", "mb1 profile", "Pack B", "0a1b2c")];
        let look = json!({"name": "mb1 profile", "group": "Pack A", "uuid": "0a1b2c", "amount": 100.0});
        assert_eq!(resolve(&look, &luts), Resolved::Imported("lut:b".into()));
        // no profile with that UUID: by name and group as before
        let look = json!({"name": "mb1 profile", "group": "Pack A", "uuid": "ffff", "amount": 100.0});
        assert_eq!(resolve(&look, &luts), Resolved::Imported("lut:a".into()));
        // a profile without an Amount applies fully; one whose colour table can't be used says so
        let mut fixed = look_profile("lut:c", "Fixed", "Pack C", "cc");
        if let Some(l) = fixed.look.as_mut() {
            l.supports_amount = false;
            l.color_table = crate::cmd::lut_profiles::ColorTable::NotSupported;
            l.table_error = "its colour space (9) is one LightCraft doesn't know".into();
        }
        let mut s = json!({"profile": {"look": {"name": "Fixed", "uuid": "cc", "amount": 40.0}}});
        let (r, _) = apply(&mut s, std::slice::from_ref(&fixed)).unwrap();
        assert_eq!(s["profile"]["amount"], json!(100.0));
        assert_eq!(
            report(&s["profile"]["look"], &r, std::slice::from_ref(&fixed)).as_deref(),
            Some("Profile “Fixed” (its colour table can't be used: its colour space (9) is one LightCraft doesn't know)")
        );
        // one whose colour table is read and applied has nothing to say
        if let Some(l) = fixed.look.as_mut() {
            l.color_table = crate::cmd::lut_profiles::ColorTable::Supported;
            l.table_error.clear();
        }
        assert_eq!(report(&s["profile"]["look"], &r, &[fixed]), None);
        assert_eq!(report(&s["profile"]["look"], &Resolved::Imported("lut:a".into()), &luts), None, "a .cube profile has nothing to say");
    }

    /// A reference naming UUID A never binds by name and group to a profile with another UUID B (another profile that
    /// happens to share its name): it isn't imported. The UUID still wins over a rename, and name and group still
    /// decide where one side has no UUID. Before, the name fallback took B and applying the preset selected it.
    #[test]
    fn a_reference_never_binds_by_name_to_a_profile_with_another_uuid() {
        let luts = [look_profile("lut:b", "mb1 profile", "Pack A", "bbbb")];
        let other = json!({"name": "mb1 profile", "group": "Pack A", "uuid": "AAAA", "amount": 100.0});
        assert_eq!(resolve(&other, &luts), Resolved::NotImported);
        let mut s = json!({"profile": {"look": other}});
        assert_eq!(apply(&mut s, &luts).map(|r| r.0), Some(Resolved::NotImported));
        assert!(s["profile"].get("id").is_none(), "{s}");
        // its own UUID, after a rename
        let renamed = json!({"name": "an old name", "group": "Old Pack", "uuid": "BBBB"});
        assert_eq!(resolve(&renamed, &luts), Resolved::Imported("lut:b".into()));
        // no UUID on one side: by name and group
        assert_eq!(resolve(&json!({"name": "mb1 profile", "group": "Pack A"}), &luts), Resolved::Imported("lut:b".into()));
        let plain = [look_profile("lut:p", "mb1 profile", "Pack A", "")];
        assert_eq!(resolve(&other, &plain), Resolved::Imported("lut:p".into()));
        // among namesakes, the one with another UUID is passed over for one without
        let both = [look_profile("lut:b", "mb1 profile", "Pack A", "bbbb"), look_profile("lut:p", "mb1 profile", "Pack B", "")];
        assert_eq!(resolve(&other, &both), Resolved::Imported("lut:p".into()));
    }

    /// A session with `profile`, whose file has the digest 20, and a preset that applies it: its reference keeps that
    /// file's fingerprint and names the UUID `AAAA`.
    fn session_applying(profile: LutProfile) -> crate::Session {
        let look = json!({"name": "Portra", "group": "Pack A", "uuid": "AAAA", FINGERPRINT: Hash128(20).to_string()});
        let settings = json!({"profile": {"id": profile.id, "amount": 100.0, "look": look}});
        let mut s = crate::Session::new();
        s.lut_profiles = vec![LutProfile { digest: Some(20), ..profile }];
        s.presets.push(lightcraft_develop::Preset {
            id: "p".into(),
            name: "P".into(),
            group: String::new(),
            settings,
            favorite: false,
            builtin: false,
        });
        s
    }

    /// What `key` of the profile that preset applies is.
    fn applied(s: &crate::Session, key: &str) -> Option<Value> {
        s.presets.iter().find(|p| p.id == "p").and_then(|p| p.settings.pointer(&format!("/profile/{key}")).cloned())
    }

    /// A preset that applies a profile with its file but another UUID than it names doesn't keep it. One whose profile
    /// had no UUID, and is replaced by a version with another one, doesn't follow it: it keeps the file it used.
    #[test]
    fn a_profile_with_another_uuid_is_not_kept_nor_followed() {
        let mut s = session_applying(look_profile("lut:b", "Portra", "Pack A", "bbbb"));
        refresh(&mut s);
        assert_eq!(applied(&s, "id"), None);
        let mut s = session_applying(look_profile("lut:b", "Portra", "Pack A", ""));
        refresh(&mut s);
        assert_eq!(applied(&s, "id"), Some(json!("lut:b")), "no UUID");
        s.lut_profiles = vec![LutProfile { digest: Some(99), ..look_profile("lut:b", "Portra", "Pack A", "bbbb") }];
        follow_new_version(&mut s, "lut:b", Some(20));
        refresh(&mut s);
        assert_eq!((applied(&s, "id"), applied(&s, "look/fingerprint")), (None, Some(json!(Hash128(20).to_string()))));
    }

    /// A reference that keeps a fingerprint finds the profile whose file has it, whatever its name and group are now;
    /// among several with the same file the one the preset applies stays, else name and group decide, else the first.
    /// A fingerprint no profile has falls back to the name, and a reference whose profile is gone keeps its
    /// fingerprint for when the profile comes back.
    #[test]
    fn the_fingerprint_finds_the_profile_before_its_name() {
        let with = |p: LutProfile, digest: u128| LutProfile { digest: Some(digest), ..p };
        // (b and c: the same file)
        let luts =
            [with(lut("lut:a", "Portra", "Pack A"), 10), with(lut("lut:b", "Renamed", "Pack B"), 20), with(lut("lut:c", "Copy", "Pack C"), 20)];
        let fp = |id: &str| Hash128(luts.iter().find(|p| p.id == id).and_then(|p| p.digest).unwrap_or_default()).to_string();
        let look = |name: &str, fingerprint: String| json!({"name": name, "group": "Pack A", "fingerprint": fingerprint});
        assert_eq!(resolve_in(&look("Portra", fp("lut:b")), &luts, None), Resolved::Imported("lut:b".into()), "not the namesake");
        assert_eq!(resolve_in(&look("Copy", fp("lut:b")), &luts, None), Resolved::Imported("lut:c".into()), "the same content");
        assert_eq!(resolve_in(&look("Gone", fp("lut:b")), &luts, None), Resolved::Imported("lut:b".into()));
        assert_eq!(resolve_in(&look("Copy", fp("lut:b")), &luts, Some("lut:b")), Resolved::Imported("lut:b".into()), "the one it applies");
        assert_eq!(resolve_in(&look("Portra", Hash128(7).to_string()), &luts, None), Resolved::Imported("lut:a".into()), "by name");

        let mut s = json!({"profile": {"look": {"name": "Portra", "amount": 80.0}}});
        assert_eq!(apply(&mut s, &luts), Some((Resolved::Imported("lut:a".into()), true)));
        assert_eq!(s["profile"]["look"][FINGERPRINT], json!(fp("lut:a")));
        assert_eq!(apply(&mut s, &luts).map(|r| r.1), Some(false), "kept");
        assert_eq!(apply(&mut s, &[]).map(|r| r.1), Some(true), "the profile deleted");
        assert!(s["profile"].get("id").is_none());
        assert_eq!(s["profile"]["look"][FINGERPRINT], json!(fp("lut:a")), "for when it comes back");
        // found by its name alone: another file of that name, which doesn't take the fingerprint's place
        let other = [with(lut("lut:a", "Portra", "Pack A"), 99)];
        assert_eq!(apply(&mut s, &other).map(|r| r.0), Some(Resolved::Imported("lut:a".into())));
        assert_eq!(s["profile"]["look"][FINGERPRINT], json!(fp("lut:a")), "kept");
        // the profile its UUID names: a new version of it, whose fingerprint it keeps from now on
        let versioned = [with(look_profile("lut:a", "Portra", "Pack A", "aaaa"), 99)];
        if let Some(look) = s.pointer_mut("/profile/look") {
            look["uuid"] = json!("AAAA");
        }
        apply(&mut s, &versioned);
        assert_eq!(s["profile"]["look"][FINGERPRINT], json!(Hash128(99).to_string()), "a new version");
        // also when another copy of the old file, without that UUID, is still imported
        if let Some(look) = s.pointer_mut("/profile/look") {
            look[FINGERPRINT] = json!(Hash128(20).to_string());
        }
        let replaced = [with(look_profile("lut:a", "Portra", "Pack A", "aaaa"), 99), with(look_profile("lut:y", "Portra", "Pack Y", ""), 20)];
        assert_eq!(apply(&mut s, &replaced).map(|r| r.0), Some(Resolved::Imported("lut:a".into())), "the profile its UUID names");
        assert_eq!(s["profile"]["look"][FINGERPRINT], json!(Hash128(99).to_string()), "and its new version");
        // two copies of one file, one with the UUID: that one, not the copy the preset applied before
        let copies = [with(look_profile("lut:y", "Portra", "Pack Y", ""), 20), with(look_profile("lut:a", "Portra", "Pack A", "aaaa"), 20)];
        let uuid_look = json!({"name": "Portra", "uuid": "AAAA", FINGERPRINT: Hash128(20).to_string()});
        assert_eq!(resolve_in(&uuid_look, &copies, Some("lut:y")), Resolved::Imported("lut:a".into()), "the copy with its UUID");
    }

    /// A preset that applies a copy of its profile's file without the profile's UUID follows the profile its UUID names
    /// once that one is imported, also when its file is another version.
    #[test]
    fn refresh_follows_the_uuid_past_a_copy_of_the_old_file() {
        let mut s = session_applying(look_profile("lut:y", "Portra", "Pack Y", ""));
        refresh(&mut s);
        assert_eq!(applied(&s, "id"), Some(json!("lut:y")), "the copy, while no profile has its UUID");
        s.lut_profiles.push(LutProfile { digest: Some(99), ..look_profile("lut:a", "Portra", "Pack A", "aaaa") });
        refresh(&mut s);
        assert_eq!(applied(&s, "id"), Some(json!("lut:a")), "the profile its UUID names");
    }

    #[test]
    fn resolves_by_name_with_the_group_breaking_ties() {
        let luts = [lut("lut:a", "Kodak Portra 400", "Films A"), lut("lut:b", "Kodak  portra 400", "RNI Films")];
        let look = json!({"name": "Kodak Portra 400", "group": "RNI Films", "amount": 100.0});
        assert_eq!(resolve(&look, &luts), Resolved::Imported("lut:b".into()));
        let look = json!({"name": "kodak portra 400", "amount": 100.0});
        assert_eq!(resolve(&look, &luts), Resolved::Imported("lut:a".into()), "first by name without a group");
        assert_eq!(resolve(&json!({"name": "Fuji 400H"}), &luts), Resolved::NotImported);
    }

    #[test]
    fn other_app_profiles_map_to_ours_or_are_reported() {
        assert_eq!(resolve(&json!({"name": "Adobe Monochrome"}), &[]), Resolved::BuiltIn("lc.mono".into()));
        for n in ["Adobe Standard", "Camera Faithful", "Artistic 01", "B&W 12", "Vintage 3"] {
            assert_eq!(resolve(&json!({"name": n}), &[]), Resolved::OtherAppBuiltIn, "{n}");
        }
        assert_eq!(resolve(&json!({"name": "Vintage Film"}), &[]), Resolved::NotImported);
        // an imported profile wins over the mapping
        assert_eq!(resolve(&json!({"name": "Adobe Vivid"}), &[lut("lut:v", "Adobe Vivid", "Mine")]), Resolved::Imported("lut:v".into()));
    }

    #[test]
    fn apply_sets_and_clears_the_profile() {
        let mut s = json!({"profile": {"look": {"name": "mb1 profile", "amount": 80.0}}, "light": {"highlights": -6.0}});
        assert_eq!(apply(&mut s, &[]), Some((Resolved::NotImported, false)));
        let luts = [lut("lut:mb1", "mb1 profile", "Imported")];
        assert_eq!(apply(&mut s, &luts), Some((Resolved::Imported("lut:mb1".into()), true)));
        assert_eq!((s["profile"]["id"].clone(), s["profile"]["amount"].clone()), (json!("lut:mb1"), json!(80.0)));
        assert_eq!(apply(&mut s, &luts), Some((Resolved::Imported("lut:mb1".into()), false)), "already resolved");
        assert_eq!(apply(&mut s, &[]), Some((Resolved::NotImported, true)), "profile deleted");
        assert!(s["profile"].get("id").is_none());
        assert_eq!(apply(&mut json!({"light": {}}), &luts), None);
    }

    #[test]
    fn look_ref_reads_name_group_uuid_and_amount() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="0">
           <crs:Look><rdf:Description crs:Name="mb1 profile" crs:Amount="0.75" crs:UUID="0A1B2C">
             <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Erich McVey B&amp;W Profiles</rdf:li></rdf:Alt></crs:Group>
           </rdf:Description></crs:Look>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let props = lightcraft_meta::parse_xmp(x).unwrap().properties;
        assert_eq!(look_ref(&props), Some(json!({"name": "mb1 profile", "amount": 75.0, "group": "Erich McVey B&W Profiles", "uuid": "0a1b2c"})));
        assert_eq!(look_ref(&Props::new()), None);
    }
}
