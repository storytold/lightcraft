use std::{collections::HashSet, sync::Arc};

use super::{AlbumId, Flag, Op, PhotoId, Result, Selection, Session, Value, bad, bool_or, json, ok};

impl Session {
    /// Only membership edits of the album on screen can displace its
    /// selection. Toggle Target and Clear Quick also update the cover in the
    /// same step. Undo reverses the order of those two operations.
    pub(crate) fn album_removal_order(&mut self, op: &Op) -> Option<Arc<[PhotoId]>> {
        let crate::LibrarySource::Album(shown) = self.source else { return None };
        let change = match op {
            Op::Batch { ops } => match ops.as_slice() {
                [change, Op::SetAlbumCover { .. }] | [Op::SetAlbumCover { .. }, change] => change,
                _ => return None,
            },
            change => change,
        };
        let Op::SetAlbumPhotos { id, photos } = change else { return None };
        if *id != shown {
            return None;
        }
        let current = &self.catalog.album(shown)?.photos;
        if photos.len() >= current.len() {
            return None;
        }
        // Check actual members, not the caller's list, which can include
        // photos outside the album. Keep this linear even for Select All.
        let mut leaving: HashSet<_> = self.selection.ids.iter().copied().chain(self.selection.active).collect();
        for id in photos {
            leaving.remove(id);
        }
        if leaving.is_empty() || !current.iter().any(|id| leaving.contains(id)) {
            return None;
        }
        Some(self.visible_shared().1)
    }

    /// Run only after a successful change. Keep the displaced selection on
    /// the inverse step, never the entire displayed order. Each replay uses
    /// the filter and sort in effect now.
    pub(crate) fn follow_album_change(
        &mut self,
        before: Option<Arc<[PhotoId]>>,
        restore: Option<Box<(AlbumId, Selection)>>,
    ) -> Option<Box<(AlbumId, Selection)>> {
        let crate::LibrarySource::Album(shown) = self.source else { return None };
        let active = self.selection.active;
        let displaced = if let Some(order) = before {
            let previous = self.selection.clone();
            select_after_deletion(self, &order);
            Some(Box::new((shown, previous)))
        } else {
            let (album, mut selection) = *restore?;
            if album != shown {
                return None;
            }
            let visible: HashSet<_> = self.visible().iter().copied().collect();
            retain_visible(&mut selection, &visible);
            if selection.active.is_some() {
                self.selection = selection;
            }
            None
        };
        if active != self.selection.active {
            self.active_mask = None;
            self.active_spot = None;
        }
        displaced
    }
}

fn retain_visible(selection: &mut Selection, visible: &HashSet<PhotoId>) {
    selection.ids.retain(|id| visible.contains(id));
    selection.active = selection.active.filter(|id| visible.contains(id)).or_else(|| selection.ids.first().copied());
}

/// The selection after photos left the view (deleted, or rated, flagged or labelled out of it).
/// Its callers end an open edit (a slider drag) before their own change, as moving to the next
/// photo does, so it is its own undo step and comes first.
pub(crate) fn select_after_deletion(s: &mut Session, before: &[PhotoId]) {
    // each photo's place in the view, looked up (the view and the selection can both be large)
    let mut places: std::collections::HashMap<PhotoId, usize> = std::collections::HashMap::with_capacity(before.len());
    for (i, id) in before.iter().enumerate() {
        places.entry(*id).or_insert(i);
    }
    let at = s.selection.active.and_then(|id| places.get(&id).copied());
    let visible = s.visible_shared().1;
    let remaining: HashSet<_> = visible.iter().copied().collect();
    s.selection.ids.retain(|id| remaining.contains(id));
    s.selection.active = s.selection.active.filter(|id| remaining.contains(id)).or_else(|| {
        // the selected photo nearest the one that left: the first after its place, else the last before it
        let place = |id: &PhotoId| places.get(id).copied();
        let (after, earlier): (Vec<_>, Vec<_>) =
            s.selection.ids.iter().filter_map(|id| place(id).map(|p| (p, *id))).partition(|(p, _)| Some(*p) >= at);
        after
            .into_iter()
            .min_by_key(|(p, _)| *p)
            .or_else(|| earlier.into_iter().max_by_key(|(p, _)| *p))
            .map(|(_, id)| id)
            .or_else(|| s.selection.ids.first().copied())
    });
    if s.selection.active.is_none()
        && let Some(at) = at
    {
        // Keep culling near the deleted photo: next visible survivor, or the previous one at the end.
        let neighbour = before.iter().skip(at.saturating_add(1)).chain(before.iter().take(at).rev()).find(|id| remaining.contains(id));
        // A collapsed stack may reveal a member absent from the old order.
        s.selection = neighbour.or_else(|| visible.first()).copied().map(Selection::single).unwrap_or_default();
    }
}

pub(super) fn album_param(p: &Value, key: &str, c: &str) -> Result<AlbumId> {
    p.get(key).and_then(Value::as_u64).map(AlbumId).ok_or_else(|| bad(c, format!("missing album `{key}`")))
}

/// An optional album id: absent or `null` is `None`, anything but a number is an error.
pub(super) fn opt_album_param(p: &Value, key: &str, c: &str) -> Result<Option<AlbumId>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(|n| Some(AlbumId(n))).ok_or_else(|| bad(c, format!("`{key}` must be an album id or null"))),
    }
}

pub(super) fn strs(p: &Value, key: &str) -> Vec<String> {
    p.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// The targets an album can hold and how many were browsed (Local) photos, which album views
/// never show (issue #684): those are skipped, and reported, instead of becoming invisible members.
/// An id the catalog doesn't have (named outright, or kept selected after an undo took its photo
/// away) is dropped before anything changes, and isn't counted: `skipped` stays the Local count
/// the toasts name. A photo named twice is taken once, at its first place.
pub(super) fn album_targets(s: &Session, targets: Vec<PhotoId>) -> (Vec<PhotoId>, usize) {
    let mut skipped = 0;
    let mut seen = std::collections::HashSet::new();
    let kept: Vec<PhotoId> = targets
        .into_iter()
        .filter(|id| seen.insert(*id))
        .filter(|id| match s.catalog.photo(*id) {
            None => false,
            Some(p) if p.local => {
                skipped += 1;
                false
            }
            Some(_) => true,
        })
        .collect();
    (kept, skipped)
}

/// Album targets, or the error for a selection that was nothing but Local photos.
pub(super) fn album_targets_or_err(s: &Session, command: &str, targets: Vec<PhotoId>) -> Result<(Vec<PhotoId>, usize)> {
    let (kept, skipped) = album_targets(s, targets);
    if kept.is_empty() && skipped > 0 {
        return Err(bad(command, crate::cmd::LOCAL_ONLY));
    }
    Ok((kept, skipped))
}

/// Move to Recently Deleted and drop the photos from stacks so leftover members do not keep
/// showing `i/n` (issue #1493).
pub(super) fn mark_deleted(s: &mut Session, ids: &[PhotoId], label: &str) -> Result<usize> {
    let mut ops: Vec<Op> = ids.iter().map(|id| Op::SetDeleted { id: *id, deleted: true }).collect();
    let n = ops.len();
    if n == 0 {
        return Ok(0);
    }
    ops.extend(s.catalog.remove_from_stacks_ops(ids));
    s.commit(label, Op::Batch { ops })?;
    Ok(n)
}

/// Apply one op per target as a single undo step.
pub(super) fn for_targets(s: &mut Session, p: &Value, label: &str, f: impl Fn(PhotoId) -> Option<Op>) -> Result<Value> {
    let targets = s.targets(p)?;
    let ops: Vec<Op> = targets.iter().filter_map(|id| f(*id)).collect();
    let n = ops.len();
    if n > 0 {
        s.commit(label, Op::Batch { ops })?;
    }
    Ok(json!({"changed": n}))
}

/// Adjust each target's own rating; unchanged bounds do not create an undo step.
pub(super) fn change_rating(s: &mut Session, p: &Value, delta: i8, label: &str) -> Result<Value> {
    let mut ops = Vec::new();
    for id in s.targets(p)? {
        let old = s.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?.rating;
        let rating = (i16::from(old) + i16::from(delta)).clamp(0, 5) as u8;
        if rating != old {
            ops.push(Op::SetRating { id, rating });
        }
    }
    let n = ops.len();
    if n > 0 {
        s.commit(label, Op::Batch { ops })?;
    }
    Ok(json!({"changed": n}))
}

/// Move each target's own flag by `step`: cycling wraps unflagged -> pick -> reject -> unflagged,
/// raising/lowering clamps on reject < unflagged < pick. Unchanged photos make no history step.
pub(super) fn change_flag(s: &mut Session, p: &Value, label: &str, step: impl Fn(Flag) -> Flag) -> Result<Value> {
    let mut ops = Vec::new();
    for id in s.targets(p)? {
        let old = s.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?.flag;
        let flag = step(old);
        if flag != old {
            ops.push(Op::SetFlag { id, flag });
        }
    }
    let n = ops.len();
    if n > 0 {
        s.commit(label, Op::Batch { ops })?;
    }
    Ok(json!({"changed": n}))
}

/// The active photo and the view it was in, taken before a command runs: what [`move_on_if_left`] needs.
pub(crate) type ViewBefore = (PhotoId, std::sync::Arc<[PhotoId]>, u64);

/// Whether a call says Compare or Survey show the photo it edits (`keepActive`): they keep showing a photo they rate or
/// tag even when the view no longer has it. Every other caller, naming its photos or not, gets [`move_on_if_left`].
pub(crate) fn keeps_active(p: &Value) -> bool {
    bool_or(p, "keepActive", false)
}

/// The view as it is before a command, when the rule may need it: the call doesn't keep the active photo and one is open.
pub(crate) fn watch_active(s: &mut Session, p: &Value) -> Option<ViewBefore> {
    let active = s.selection.active.filter(|_| !keeps_active(p))?;
    // while a slider drag is open, measure from the view before the drag, so the command that ends it (or undoes it)
    // sees the photo the drag itself took out of the view
    if let Some(i) = s.interaction.as_ref().filter(|i| i.view.0 == active) {
        return Some(i.view.clone());
    }
    let (_, view) = s.visible_shared();
    Some((active, view, s.catalog.revision))
}

/// THE rule for every command: an edit that took the active photo out of the view (the filter bar, a person filter, a
/// search, Picks or a smart album shows it no more) goes on from its place, as after a delete: the photo after it is
/// active, or the one before it at the end, or nothing for an empty view. A held view still shows the photo, so nothing
/// moves. Nothing moves either when the command changed no photo, moved the selection itself, or left a slider drag open.
/// Returns whether the selection moved. Idempotent: the photo it moved to is in the view.
pub(crate) fn move_on_if_left(s: &mut Session, before: Option<ViewBefore>) -> bool {
    let Some((active, view, revision)) = before else { return false };
    if s.catalog.revision == revision || s.selection.active != Some(active) || s.interaction.is_some() {
        return false;
    }
    if !view.contains(&active) || s.visible().contains(&active) {
        return false;
    }
    select_after_deletion(s, &view);
    s.active_mask = None;
    s.active_spot = None;
    true
}

/// Rate, flag or label (`edit`), then `advance`. When the edit took the active photo out of the view, the rule of
/// [`move_on_if_left`] applies (#2312); that photo is the next one, so `advance` doesn't step past it. An open drag ends
/// first, as its own undo step, unless the call keeps the active photo (Compare and Survey) or names the photos (`ids`,
/// `id`): then the drag goes on, and only the photos it is not changing are written.
pub(super) fn cull(s: &mut Session, p: &Value, edit: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
    let before = watch_active(s, p);
    let named = [p.get("ids"), p.get("id")].into_iter().any(|t| t.is_some_and(|t| !t.is_null()));
    if !keeps_active(p) && !named {
        s.end_interaction()?;
    }
    let v = edit(s)?;
    if !move_on_if_left(s, before) {
        advance_if(s, p);
    }
    Ok(v)
}

fn advance_if(s: &mut Session, p: &Value) {
    if bool_or(p, "advance", false) {
        let _ = step(s, 1);
    }
}

pub(super) fn step(s: &mut Session, d: isize) -> Result<Value> {
    // (the shared list: every Next / Previous keypress comes through here, and a copy costs what the view holds)
    let vis = s.visible_shared().1;
    if vis.is_empty() {
        return ok();
    }
    let cur = s.selection.active.and_then(|a| vis.iter().position(|x| *x == a));
    let next = match cur {
        Some(i) => (i as isize + d).clamp(0, vis.len() as isize - 1) as usize,
        None => 0,
    };
    s.end_interaction()?;
    s.selection = Selection::single(vis[next]);
    s.active_mask = None;
    s.active_spot = None;
    Ok(json!({"active": vis[next].0}))
}

/// `library.up` / `library.down`: how many photos to move (at least 1, capped so hostile input
/// can't overflow).
pub(super) fn row_step(p: &Value) -> isize {
    p.get("rows").and_then(Value::as_u64).unwrap_or(1).clamp(1, 1 << 20) as isize
}

pub(super) fn rotate(s: &mut Session, p: &Value, cw: bool) -> Result<Value> {
    let targets = s.targets(p)?;
    let mut ops = Vec::new();
    for id in targets {
        if let Some(before) = s.develop_of(id) {
            let mut d = (*before).clone();
            d.orientation = d.orientation.rotated(cw);
            // the crop lives in the oriented frame, so it turns with the image (else it keeps the old width and height and cuts the photo)
            let turn = lightcraft_geom::Orientation::Normal.rotated(cw);
            d.crop.geometry.rect = turn.map_norm_rect(d.crop.geometry.rect);
            // and so do the masks: on the photo first (an old one), then turned with it
            s.attach_masks(id, &before, &mut d);
            for m in &mut d.masks {
                lightcraft_pipeline::mask_space::turn(m, turn);
            }
            d.crop.aspect = d.crop.aspect.map(|(w, h)| (h, w));
            ops.extend(s.develop_op(id, d, "Rotate"));
        }
    }
    let n = ops.len();
    s.commit(if cw { "Rotate Right" } else { "Rotate Left" }, Op::Batch { ops })?;
    Ok(json!({"changed": n}))
}

pub(super) fn flip(s: &mut Session, p: &Value, horizontal: bool) -> Result<Value> {
    let targets = s.targets(p)?;
    let mut ops = Vec::new();
    for id in targets {
        if let Some(d) = s.develop_of(id) {
            let mut d = (*d).clone();
            if horizontal {
                d.crop.flip_h = !d.crop.flip_h;
            } else {
                d.crop.flip_v = !d.crop.flip_v;
            }
            ops.extend(s.develop_op(id, d, "Flip"));
        }
    }
    let n = ops.len();
    s.commit("Flip", Op::Batch { ops })?;
    Ok(json!({"changed": n}))
}

/// `library.selectBy`: select the photos in view that match every given criterion.
pub(super) fn select_by(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.selectBy";
    let flag: Option<lightcraft_catalog::Flag> = match p.get("flag") {
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|_| bad(C, "flag is pick, reject or none"))?),
        None => None,
    };
    let rating = p.get("rating").and_then(Value::as_u64).map(|r| r.min(5) as u8);
    let op = p.get("ratingOp").and_then(Value::as_str).unwrap_or("gte");
    let label: Option<Option<lightcraft_catalog::ColorLabel>> = match p.get("label").and_then(Value::as_str) {
        Some("none") => Some(None),
        Some(l) => Some(Some(serde_json::from_value(json!(l)).map_err(|_| bad(C, format!("unknown label `{l}`")))?)),
        None => None,
    };
    if flag.is_none() && rating.is_none() && label.is_none() {
        return Err(bad(C, "give flag, rating and/or label"));
    }
    let matches = |ph: &lightcraft_catalog::Photo| {
        flag.is_none_or(|f| ph.flag == f)
            && rating.is_none_or(|r| match op {
                "eq" => ph.rating == r,
                "lte" => ph.rating <= r,
                _ => ph.rating >= r,
            })
            && label.is_none_or(|l| ph.label == l)
    };
    let mut ids: Vec<PhotoId> = if bool_or(p, "add", false) { s.selection.ids.clone() } else { Vec::new() };
    let mut selected: HashSet<_> = ids.iter().copied().collect();
    for &id in s.visible_shared().1.iter() {
        if s.catalog.photo(id).is_some_and(|ph| matches(ph)) && selected.insert(id) {
            ids.push(id);
        }
    }
    let active = s.selection.active.filter(|a| selected.contains(a)).or(ids.first().copied());
    let n = ids.len();
    s.selection = Selection { ids, active };
    Ok(json!({"selected": n}))
}

pub(super) fn has_library(s: &Session) -> std::result::Result<(), String> {
    if s.library.is_some() { Ok(()) } else { Err("no library is open (in-memory session)".into()) }
}
