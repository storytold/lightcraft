//! A second copy of the masks' local Curves in a sidecar, for LightCraft versions without them (catalog format 37 and
//! older).
//!
//! Such a version reads `lc:settings` without [`Mask::curve`], and its next save replaces everything in `lc:`, so the
//! curves would be gone from the file with nothing said. It leaves properties of namespaces it doesn't know as they are,
//! so [`PROPERTY`] outlives that save, and [`restore`] puts the curves back on the masks they were drawn on. This
//! version owns the property: each save writes it again, or removes it when no mask has a curve.

use std::collections::BTreeMap;

use lightcraft_develop::{DevelopSettings, Mask, MaskShape, PointCurves};
use serde::{Deserialize, Serialize};

use crate::import::{ImportWarning, ImportWarningCode};

/// The property: JSON, a list of [`Saved`].
pub(super) const PROPERTY: &str = "lcKeep:maskCurves";

/// One mask's curve, and what tells the mask it belongs to.
#[derive(Serialize, Deserialize)]
struct Saved {
    id: u32,
    /// [`marks`] of the mask's shapes.
    shapes: Vec<String>,
    /// Whole-mask inversion flag when saved (`None` in older packets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invert: Option<bool>,
    /// [`component_marks`] of the mask's components when saved (`None` in older packets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    components: Option<Vec<String>>,
    curve: PointCurves,
    /// The Curve's eye is off ([`Mask::disabled_sections`], which versions before the eyes drop too).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
}

/// Hash of one shape: painting more strokes, or clicking or computing a selection again, leaves it as it is.
fn shape_mark(shape: &MaskShape) -> String {
    let json = match shape {
        MaskShape::Brush { strokes } => serde_json::to_string(&("brush", strokes.first())),
        MaskShape::Object { hint, .. } => serde_json::to_string(&("object", hint.first())),
        MaskShape::Prompt { text, .. } => serde_json::to_string(&("prompt", text)),
        shape => serde_json::to_string(shape),
    };
    format!("{:016x}", crate::aidefringe::fnv(json.unwrap_or_default().as_bytes()))
}

/// What tells a mask's shapes from another mask's: a deleted mask's id can be given to a new one. Painting more strokes,
/// or clicking or computing a selection again, leaves the mark as it is.
pub(super) fn marks(mask: &Mask) -> Vec<String> {
    mask.components.iter().map(|c| shape_mark(&c.shape)).collect()
}

/// Per-component marks hashing `(op, invert, shape_mark)`, so masks sharing a shape with different component
/// operations or inversion flags are told apart.
pub(super) fn component_marks(mask: &Mask) -> Vec<String> {
    mask.components
        .iter()
        .map(|c| {
            let json = serde_json::to_string(&(c.op, c.invert, shape_mark(&c.shape)));
            format!("{:016x}", crate::aidefringe::fnv(json.unwrap_or_default().as_bytes()))
        })
        .collect()
}

/// What tells `mask` from others of `masks` with its id, for its copy: whether it is inverted, and its
/// [`component_marks`]. Nothing when no other has the id, so that it gets its settings back when an older version
/// inverted it.
pub(super) fn told_apart(mask: &Mask, masks: &[Mask]) -> (Option<bool>, Option<Vec<String>>) {
    let shared = masks.iter().filter(|m| m.id == mask.id).count() > 1;
    (shared.then_some(mask.invert), shared.then(|| component_marks(mask)))
}

/// One saved mask section (`curve` or `mixer`) unpacked for [`restore_sections`].
pub(super) struct SavedSection<T> {
    pub(super) id: u32,
    pub(super) shapes: Vec<String>,
    pub(super) invert: Option<bool>,
    pub(super) components: Option<Vec<String>>,
    pub(super) value: T,
    pub(super) off: bool,
}

/// Accessors for a per-mask section recovered through [`restore_sections`].
pub(super) trait MaskSection {
    type Value: PartialEq + Clone;
    const SECTION: &'static str;
    fn is_empty(value: &Self::Value) -> bool;
    fn get(mask: &Mask) -> &Self::Value;
    fn set(mask: &mut Mask, value: Self::Value);
}

struct MaskId {
    shapes: Vec<String>,
    invert: bool,
    components: Vec<String>,
}

impl MaskId {
    fn of(mask: &Mask) -> Self {
        Self { shapes: marks(mask), invert: mask.invert, components: component_marks(mask) }
    }

    fn exact_match<T>(&self, s: &SavedSection<T>) -> bool {
        self.shapes == s.shapes
            && s.invert.is_none_or(|inv| self.invert == inv)
            && s.components.as_deref().is_none_or(|comps| self.components == comps)
    }

    fn overlap_match<T>(&self, s: &SavedSection<T>) -> bool {
        list_matches(&self.shapes, &s.shapes)
            && s.invert.is_none_or(|inv| self.invert == inv)
            && s.components.as_deref().is_none_or(|comps| list_matches(&self.components, comps))
    }

    fn matches<T>(&self, s: &SavedSection<T>, exact: bool) -> bool {
        if exact { self.exact_match(s) } else { self.overlap_match(s) }
    }
}

fn list_matches(now: &[String], saved: &[String]) -> bool {
    now == saved || now.iter().any(|m| saved.contains(m))
}

fn populated_matches<S: MaskSection>(mask: &Mask, mid: &MaskId, entry: &SavedSection<S::Value>, tier: u8) -> bool {
    let same_val = *S::get(mask) == entry.value;
    let same_eye = mask.section_enabled(S::SECTION) == !entry.off;
    match tier {
        0 => same_val && same_eye && mid.exact_match(entry),
        1 => same_val && mid.exact_match(entry),
        2 => same_val && mid.overlap_match(entry),
        3 => mid.exact_match(entry),
        _ => mid.overlap_match(entry),
    }
}

/// Pass 1: already-populated masks claim their matching `SavedSection` entries first, from strongest
/// match to weakest, so neutral/empty siblings never steal a populated mask's backup.
/// For value-mismatch tiers (`tier >= 3`), only claim when every unclaimed matching entry carries the
/// same payload, so ambiguous legacy backups aren't guessed onto an empty sibling in Pass 2.
fn claim_populated<S: MaskSection>(masks: &[Mask], mask_indices: &[usize], ids: &[MaskId], entries: &[SavedSection<S::Value>]) -> Vec<bool> {
    let mut claimed = vec![false; entries.len()];
    let mut mask_claimed = vec![false; mask_indices.len()];
    for tier in 0..5u8 {
        for (li, &mi) in mask_indices.iter().enumerate() {
            let mask = &masks[mi];
            if mask_claimed[li] || S::is_empty(S::get(mask)) {
                continue;
            }
            let matching: Vec<usize> = claimed
                .iter()
                .zip(entries)
                .enumerate()
                .filter(|&(_, (&used, e))| !used && populated_matches::<S>(mask, &ids[li], e, tier))
                .map(|(ei, _)| ei)
                .collect();
            let Some(&ei) = matching.first() else {
                continue;
            };
            if tier >= 3 && matching.iter().any(|&ej| entries[ej].value != entries[ei].value || entries[ej].off != entries[ei].off) {
                continue;
            }
            claimed[ei] = true;
            mask_claimed[li] = true;
        }
    }
    claimed
}

/// Find one unambiguous restoration step `(entry_indices, local_mask_indices)` under `exact` matching.
fn next_unambiguous_step<T: PartialEq>(
    ids: &[MaskId],
    entries: &[SavedSection<T>],
    rem_entries: &[usize],
    rem_masks: &[usize],
    exact: bool,
) -> Option<(Vec<usize>, Vec<usize>)> {
    let same_payload = |a: usize, b: usize| entries[a].value == entries[b].value && entries[a].off == entries[b].off;
    for &ei in rem_entries {
        let matched: Vec<usize> = rem_masks.iter().copied().filter(|&li| ids[li].matches(&entries[ei], exact)).collect();
        if matched.is_empty() {
            continue;
        }
        let all_same =
            rem_entries.iter().copied().filter(|&ej| matched.iter().any(|&li| ids[li].matches(&entries[ej], exact))).all(|ej| same_payload(ei, ej));
        if !all_same {
            continue;
        }
        if matched.len() == 1 {
            return Some((vec![ei], matched));
        }
        let covering: Vec<_> = rem_entries.iter().copied().filter(|&ej| matched.iter().all(|&li| ids[li].matches(&entries[ej], exact))).collect();
        if covering.len() >= matched.len() {
            return Some((covering.into_iter().take(matched.len()).collect(), matched));
        }
    }
    None
}

/// Pass 1 + Pass 2 for one mask `id` group. Returns `true` if any entry could not be unambiguously
/// restored while an unassigned empty mask with this `id` remains.
fn restore_id_group<S: MaskSection>(masks: &mut [Mask], mask_indices: &[usize], entries: &[SavedSection<S::Value>]) -> bool {
    let ids: Vec<MaskId> = mask_indices.iter().map(|&mi| MaskId::of(&masks[mi])).collect();
    let entry_claimed = claim_populated::<S>(masks, mask_indices, &ids, entries);
    let mut rem_entries: Vec<usize> = (0..entries.len()).filter(|&ei| !entry_claimed[ei]).collect();
    let mut rem_masks: Vec<_> = mask_indices.iter().enumerate().filter(|&(_, &mi)| S::is_empty(S::get(&masks[mi]))).map(|(li, _)| li).collect();

    for exact in [true, false] {
        while !rem_entries.is_empty() && !rem_masks.is_empty() {
            let Some((used_entries, matched_masks)) = next_unambiguous_step(&ids, entries, &rem_entries, &rem_masks, exact) else {
                break;
            };
            for (&ei, &li) in used_entries.iter().zip(&matched_masks) {
                let mask = &mut masks[mask_indices[li]];
                S::set(mask, entries[ei].value.clone());
                mask.set_section_enabled(S::SECTION, !entries[ei].off);
            }
            rem_entries.retain(|ei| !used_entries.contains(ei));
            rem_masks.retain(|li| !matched_masks.contains(li));
        }
    }

    !rem_entries.is_empty() && !rem_masks.is_empty()
}

/// Restore saved per-mask sections (`curve` or `mixer`) onto `masks`, returning `true` when any backup
/// could not be unambiguously matched to an unassigned empty mask with the same `id`.
pub(super) fn restore_sections<S: MaskSection>(masks: &mut [Mask], saved: Vec<SavedSection<S::Value>>) -> bool {
    let mut by_id: BTreeMap<u32, Vec<SavedSection<S::Value>>> = BTreeMap::new();
    for entry in saved {
        if !S::is_empty(&entry.value) {
            by_id.entry(entry.id).or_default().push(entry);
        }
    }
    if by_id.is_empty() {
        return false;
    }
    let mut masks_by_id: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (idx, mask) in masks.iter().enumerate() {
        if by_id.contains_key(&mask.id) {
            masks_by_id.entry(mask.id).or_default().push(idx);
        }
    }
    let mut missing = false;
    for (id, entries) in by_id {
        if let Some(mask_indices) = masks_by_id.get(&id)
            && restore_id_group::<S>(masks, mask_indices, &entries)
        {
            missing = true;
        }
    }
    missing
}

/// The mask's section the curve is in.
const SECTION: &str = "curve";

struct CurveSection;

impl MaskSection for CurveSection {
    type Value = PointCurves;
    const SECTION: &'static str = SECTION;
    fn is_empty(value: &PointCurves) -> bool {
        value.is_empty()
    }
    fn get(mask: &Mask) -> &PointCurves {
        &mask.curve
    }
    fn set(mask: &mut Mask, value: PointCurves) {
        mask.curve = value;
    }
}

/// `packet` with the curves of `develop`'s masks as [`PROPERTY`]; as it is when no mask has one.
pub(super) fn with_copy(packet: String, develop: &DevelopSettings) -> String {
    let copy = |m: &Mask| Saved {
        id: m.id,
        shapes: marks(m),
        invert: told_apart(m, &develop.masks).0,
        components: told_apart(m, &develop.masks).1,
        curve: m.curve.clone(),
        off: !m.section_enabled(SECTION),
    };
    let saved: Vec<Saved> = develop.masks.iter().filter(|m| !m.curve.is_empty()).map(copy).collect();
    if saved.is_empty() {
        return packet;
    }
    // (numbers, booleans and hex digits only: nothing to escape)
    let Ok(json) = serde_json::to_string(&saved) else { return packet };
    super::with_property(packet, "lcKeep", lightcraft_meta::LC_KEEP_NS, &format!("\n   <{PROPERTY}>{json}</{PROPERTY}>"))
}

/// Put the curves of [`PROPERTY`] back on the masks of `settings` (a sidecar's `lc:settings`) that came without one.
/// A mask that is gone was deleted, and its curve with it. The warning says a curve was left out: a mask with its id is
/// there but shares no shape with the one it was made for, or the match is ambiguous among duplicate-id masks.
pub(super) fn restore(settings: &mut DevelopSettings, properties: &BTreeMap<String, Vec<String>>) -> Option<ImportWarning> {
    let json = properties.get(PROPERTY)?.first()?;
    let left_out =
        || ImportWarning { path: String::new(), code: ImportWarningCode::UnmappedXmp, profile: None, mode: None, fields: vec!["Mask Curve".into()] };
    let Ok(saved) = serde_json::from_str::<Vec<Saved>>(json) else {
        // (the settings' own curves, if they have them, are read all the same)
        return settings.masks.iter().all(|m| m.curve.is_empty()).then(left_out);
    };
    let sections = saved
        .into_iter()
        .map(|s| SavedSection { id: s.id, shapes: s.shapes, invert: s.invert, components: s.components, value: s.curve.clamped(), off: s.off })
        .collect();
    restore_sections::<CurveSection>(&mut settings.masks, sections).then(left_out)
}
