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
//! another group, or with their group renamed), so a pack works in either order. Only the user's own files are read; no profile content ships with LightCraft.

use serde_json::{Value, json};

use crate::Session;
use crate::cmd::lut_profiles::LutProfile;
use crate::crs::Props;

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
///
/// Settings that name a profile this library doesn't have by the reference a sidecar gave it
/// ([`lightcraft_develop::Profile::unresolved`]) write that reference back as it came, every member of it (`members`:
/// the other app's parameters, copyright…), at the settings' amount: a fresh sidecar, an exported original or DNG, a
/// converted copy and every photo the settings were carried to name the profile as the photo's first sidecar did
/// (issue #5771).
pub fn sidecar_look(d: &lightcraft_develop::DevelopSettings, luts: &[LutProfile]) -> Option<Value> {
    let Some(p) = luts.iter().find(|p| p.id == d.profile.id) else {
        let r = d.profile.unresolved()?;
        let amount = d.profile.amount.clamp(0.0, 200.0);
        let mut v = json!({"name": r.name, "amount": if amount.is_finite() { amount } else { 100.0 }});
        if let Some(g) = &r.group {
            v["group"] = json!(g);
        }
        if let Some(u) = &r.uuid {
            v["uuid"] = json!(u);
        }
        if !r.members.is_empty() {
            v["members"] = json!(r.members);
        }
        return Some(v);
    };
    let look = p.look.as_ref()?;
    let amount = if look.supports_amount { d.profile.amount.clamp(0.0, 200.0) } else { 100.0 };
    let mut v = json!({"name": p.name, "group": p.group, "amount": if amount.is_finite() { amount } else { 100.0 }});
    if !look.uuid.is_empty() {
        v["uuid"] = json!(look.uuid);
    }
    Some(v)
}

/// The reference a profile reference ([`look_ref`]'s `{name, group?, uuid?}`, with the `members` a sidecar's reference
/// has beside them, [`crate::sidecar::parse_sidecar`]) is kept as in settings that find no profile for it
/// ([`lightcraft_develop::Profile::set_unresolved`]).
pub fn reference_of(look: &Value) -> lightcraft_develop::ProfileReference {
    let text = |k: &str| look.get(k).and_then(Value::as_str).map(lightcraft_develop::ProfileReference::plain).filter(|s| !s.is_empty());
    let members =
        look.get("members").and_then(Value::as_array).map(|m| m.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    lightcraft_develop::ProfileReference { name: text("name").unwrap_or_default(), group: text("group"), uuid: text("uuid"), members }
}

/// `fresh` (the reference a save writes) joined with `kept` (the file's reference to the same profile,
/// [`same_profile`], its `members` read whole): `fresh` with every member of `kept` it doesn't have, and the group and
/// UUID of `kept` where `fresh` names none, so the file loses nothing it had of the profile (issue #5771). `None` when
/// the two together are past the members' bound: the file's reference then stays as it is.
pub(crate) fn joined(kept: &Value, fresh: &Value) -> Option<Value> {
    let members = |l: &Value| -> Vec<String> {
        l.get("members").and_then(Value::as_array).map(|m| m.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    };
    let mut out = fresh.clone();
    for k in ["group", "uuid"] {
        if out.get(k).is_none_or(Value::is_null)
            && let Some(v) = kept.get(k)
        {
            out[k] = v.clone();
        }
    }
    let all = crate::sidecar::joined_members(&members(kept), &members(fresh))?;
    if !all.is_empty() {
        out["members"] = json!(all);
    }
    Some(out)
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

/// Whether two profile references ([`look_ref`] values) name the same profile: by UUID when both have one, else by
/// name and group, as [`resolve`] tells profiles apart.
pub(crate) fn same_profile(a: &Value, b: &Value) -> bool {
    let text = |l: &Value, k: &str| l.get(k).and_then(Value::as_str).map(norm).filter(|s| !s.is_empty());
    match (text(a, "uuid"), text(b, "uuid")) {
        (Some(x), Some(y)) => x == y,
        _ => text(a, "name").is_some() && text(a, "name") == text(b, "name") && text(a, "group") == text(b, "group"),
    }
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

/// Resolve `look` (a `profile.look` value) against the imported profiles: the profile with its
/// UUID first (a same-named profile of another pack doesn't take its place, and a renamed one is
/// still found), then by name, the group breaking ties, among the profiles that don't have
/// another UUID than the reference names (by name only where one of the two has none).
pub fn resolve(look: &Value, luts: &[LutProfile]) -> Resolved {
    let name = norm(look.get("name").and_then(Value::as_str).unwrap_or_default());
    let group = look.get("group").and_then(Value::as_str).map(norm);
    let uuid = look.get("uuid").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty());
    if let Some(uuid) = uuid
        && let Some(p) = luts.iter().find(|p| p.look.as_ref().is_some_and(|l| !l.uuid.is_empty() && l.uuid.eq_ignore_ascii_case(uuid)))
    {
        return Resolved::Imported(p.id.clone());
    }
    if !name.is_empty() {
        // by name only where one side has no UUID: a profile with another UUID is another profile, whatever its name
        let other_uuid =
            |p: &LutProfile| uuid.is_some_and(|u| p.look.as_ref().is_some_and(|l| !l.uuid.is_empty() && !l.uuid.eq_ignore_ascii_case(u)));
        let same_name: Vec<&LutProfile> = luts.iter().filter(|p| norm(&p.name) == name && !other_uuid(p)).collect();
        let pick = same_name.iter().find(|p| group.as_deref() == Some(norm(&p.group).as_str())).or(same_name.first());
        if let Some(p) = pick {
            return Resolved::Imported(p.id.clone());
        }
    }
    if let Some((_, ours)) = BASIC.iter().find(|(theirs, _)| *theirs == name) {
        return Resolved::BuiltIn((*ours).to_string());
    }
    if other_app_builtin(&name) { Resolved::OtherAppBuiltIn } else { Resolved::NotImported }
}

/// Set (or clear) `profile.id` / `profile.amount` in a preset's partial settings from its
/// `profile.look`. Returns what the reference resolved to (`None`: the preset names no profile)
/// and whether `settings` changed.
pub fn apply(settings: &mut Value, luts: &[LutProfile]) -> Option<(Resolved, bool)> {
    let profile = settings.get_mut("profile")?.as_object_mut()?;
    let look = profile.get("look")?.clone();
    let r = resolve(&look, luts);
    let before = (profile.get("id").cloned(), profile.get("amount").cloned());
    match &r {
        Resolved::Imported(id) | Resolved::BuiltIn(id) => {
            // a profile without an Amount applies fully, whatever the preset says
            let fixed = luts.iter().find(|p| &p.id == id).and_then(|p| p.look.as_ref()).is_some_and(|l| !l.supports_amount);
            let amount = if fixed { json!(100.0) } else { look.get("amount").cloned().unwrap_or(json!(100.0)) };
            profile.insert("id".into(), json!(id));
            profile.insert("amount".into(), amount);
        }
        // the photo keeps its own profile
        Resolved::OtherAppBuiltIn | Resolved::NotImported => {
            profile.remove("id");
            profile.remove("amount");
        }
    }
    let changed = before != (profile.get("id").cloned(), profile.get("amount").cloned());
    Some((r, changed))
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

/// Resolve every user preset's profile reference again (after profiles were imported, deleted, renamed or moved).
/// Only the presets that change are touched, so an unchanged list isn't saved again.
pub fn refresh(s: &mut Session) {
    let luts = s.lut_profiles.clone();
    let stale: Vec<usize> = s
        .presets
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.builtin)
        .filter(|(_, p)| {
            let mut settings = p.settings.clone();
            apply(&mut settings, &luts).is_some_and(|(_, changed)| changed)
        })
        .map(|(i, _)| i)
        .collect();
    if stale.is_empty() {
        return;
    }
    let presets = &mut *s.presets;
    for i in stale {
        if let Some(p) = presets.get_mut(i) {
            apply(&mut p.settings, &luts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lut(id: &str, name: &str, group: &str) -> LutProfile {
        LutProfile { id: id.into(), name: name.into(), group: group.into(), file: String::new(), look: None, imported_as: None }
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
