use std::{collections::HashSet, sync::Arc};

use lightcraft_catalog::{Photo, SortKey, query::cmp_name};

use super::{AlbumId, Flag, LibrarySource, Op, PhotoId, Result, Selection, Session, Value, bad, bool_or, json, ok};

/// A selection that a change of source or filter moved off a photo the view no longer showed, to give back once the
/// view shows that photo again. It lasts while the selection is still the stand-in the change chose.
pub(crate) struct Displaced {
    original: Selection,
    stand_in: Selection,
    /// The source and filter list the photo again, but the view's own narrowing (the map's) hides it: it waits on.
    withheld: bool,
}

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

impl Session {
    /// How many times a command changed what the view shows (its source, folder or filter bar): a frontend keeps the
    /// active photo on screen across one.
    pub fn view_changes(&self) -> u64 {
        self.view_changes
    }

    /// Run a change of the filter bar and have the selection follow it. Where nothing was active (and nothing waits
    /// to be given back), a filter chooses no photo.
    pub(crate) fn change_filter(&mut self, change: impl FnOnce(&mut Session)) {
        let follow = self.selection.active.is_some() || self.displaced.is_some();
        let before = follow.then(|| self.view_listing());
        change(self);
        self.view_changes += 1;
        if let Some(before) = before {
            self.keep_active_in_view(&before);
        }
    }

    /// What the source, folder and filter bar list (the view's own narrowing aside), to take before one of them
    /// changes and hand to [`Session::keep_active_in_view`]. Missing Photos checks each original as it lists it
    /// (where no background checks run), so there this is the last listing, never a new one.
    pub fn view_listing(&mut self) -> Arc<[PhotoId]> {
        if self.source == LibrarySource::Missing && !self.media.availability.is_background() {
            let listed = self.visible_key.as_ref().is_some_and(|k| k.is(self, true, None));
            return if listed { self.visible.clone() } else { Vec::new().into() };
        }
        self.visible_base_shared().1
    }

    /// [`Session::keep_active_in_view`] after a change of view the user asked for, which also counts as one
    /// ([`Session::view_changes`]).
    pub fn follow_view_change(&mut self, before: &[PhotoId]) {
        self.view_changes += 1;
        self.keep_active_in_view(before);
    }

    /// Follow a change of the source, folder or filter bar, `before` being what they listed until then
    /// ([`Session::view_listing`]). A view never keeps an active photo its source and filter don't list (issue
    /// #1447: a Local folder kept a library photo active, so Detail and the info showed a photo the grid didn't).
    /// The shown photo nearest to it stands in (of several selected, the nearest still shown, the hidden ones being
    /// set aside; for a collapsed stack's photo, the stack), and what was selected comes back with the change that
    /// lists it again, unless the user selected something else meanwhile (#4837). A photo only outside the view's
    /// own narrowing (the map's) is not hidden by such a change and stays, as [`step`] treats it; but one that was
    /// left doesn't come back while the narrowing hides it, only with a later change that shows it.
    pub fn keep_active_in_view(&mut self, before: &[PhotoId]) {
        self.forget_displaced();
        let mut listed: HashSet<_> = self.visible_base_shared().1.iter().copied().collect();
        let mut shown: HashSet<_> = self.visible_shared().1.iter().copied().collect();
        // an open drag ends before the view is read, if the selection may move: what it commits (to the other
        // selected photos too, with Auto Sync) can change what the view lists
        let returning = self.displaced.as_ref().is_some_and(|d| match d.original.active {
            Some(a) if !listed.contains(&a) => false,
            // the active photo is back already: only more of its selection coming back moves anything
            Some(a) if self.selection.active == Some(a) => {
                let held: HashSet<_> = self.selection.ids.iter().copied().collect();
                d.original.ids.iter().any(|id| shown.contains(id) && !held.contains(id))
            }
            Some(a) => shown.contains(&a) && (d.withheld || !before.contains(&a)),
            None => false,
        });
        // (a photo only the narrowing hides stays, unless it was only standing in: nobody chose that one, so a command
        // must not act on it unseen)
        let standing_in = self.displaced.as_ref().is_some_and(|d| d.original.active != self.selection.active);
        let stays = |active: Option<PhotoId>, listed: &HashSet<PhotoId>, shown: &HashSet<PhotoId>| {
            active.is_some_and(|a| if standing_in { shown.contains(&a) } else { listed.contains(&a) })
        };
        if self.interaction.is_some() && (returning || !stays(self.selection.active, &listed, &shown)) {
            self.end_open_edit();
            listed = self.visible_base_shared().1.iter().copied().collect();
            shown = self.visible_shared().1.iter().copied().collect();
        }
        if let Some(d) = &self.displaced
            && let Some(original) = d.original.active
            && listed.contains(&original)
        {
            // given back by the change that lists it again; after that, only the rest of its selection follows
            let back = self.selection.active == Some(original);
            if !back && !shown.contains(&original) && (d.withheld || !before.contains(&original)) {
                // (not while the map hides it: a command such as Delete would take a photo that isn't shown)
                if let Some(d) = &mut self.displaced {
                    d.withheld = true;
                }
            } else if back || d.withheld || !before.contains(&original) {
                // (what is selected beside the photo stays while it is still the active one; coming back to it from
                // another photo selects beside it only what this view shows, its own narrowing included: a command must
                // not act on a photo it hides)
                let held: HashSet<_> =
                    if self.selection.active == Some(original) { self.selection.ids.iter().copied().collect() } else { HashSet::new() };
                let mut selection = d.original.clone();
                selection.ids.retain(|id| *id == original || shown.contains(id) || held.contains(id));
                let whole = selection.ids.len() == d.original.ids.len();
                match &mut self.displaced {
                    Some(d) if !whole => d.stand_in = selection.clone(),
                    _ => self.displaced = None,
                }
                self.select_for_view(selection);
                return;
            } else {
                // it came back some other way (an edit) before this change: what is selected now stays
                self.displaced = None;
            }
        }
        if stays(self.selection.active, &listed, &shown) {
            return;
        }
        let visible = self.visible_shared().1;
        let previous = self.selection.clone();
        // the photo being left: the active one, or, after a view that showed nothing, the one waiting to return
        let anchor = previous.active.or_else(|| self.displaced.as_ref().and_then(|d| d.original.active));
        let mut selection = previous.clone();
        // after a view that showed nothing, what is waiting to return is still what is selected
        if previous.active.is_none()
            && let Some(d) = &self.displaced
        {
            selection.ids.clone_from(&d.original.ids);
        }
        selection.ids.retain(|id| shown.contains(id));
        // a collapsed stack stands in for its own photos; else the neighbour, among the selected ones still shown
        let stack = anchor.and_then(|a| self.catalog.stack_of(a)).filter(|st| st.collapsed);
        let top = stack.and_then(|st| st.photos.iter().copied().find(|p| shown.contains(p)));
        selection.active = top.or_else(|| {
            if selection.ids.is_empty() {
                self.nearest_shown(anchor, before, &visible, &shown)
            } else {
                let kept = selection.ids.iter().copied().collect();
                self.nearest_shown(anchor, before, &selection.ids, &kept)
            }
        });
        if let Some(a) = selection.active.filter(|a| !selection.ids.contains(a)) {
            selection.ids.push(a);
        }
        if selection == previous {
            return;
        }
        self.select_for_view(selection);
        match &mut self.displaced {
            Some(d) => d.stand_in = self.selection.clone(),
            None if previous.active.is_some() => {
                self.displaced = Some(Displaced { original: previous, stand_in: self.selection.clone(), withheld: false })
            }
            None => {}
        }
    }

    /// Whatever was selected in the meantime stays selected: a displaced selection is not given back over it.
    pub(crate) fn forget_displaced(&mut self) {
        if self.displaced.as_ref().is_some_and(|d| d.stand_in != self.selection) {
            self.displaced = None;
        }
    }

    /// Select `selection` where a stack closed over the active photo: when that one stood in for a hidden photo, the
    /// stack's top does now, and what is hidden still comes back.
    pub(crate) fn replace_stand_in(&mut self, selection: Selection) {
        if let Some(d) = self.displaced.as_mut().filter(|d| d.stand_in == self.selection) {
            d.stand_in = selection.clone();
        }
        self.selection = selection;
    }

    /// The user chose the selection (a selection command, also one that chooses what is already selected, as a
    /// click on the photo standing in): nothing is given back over it.
    pub(crate) fn selection_chosen(&mut self) {
        self.displaced = None;
    }

    fn select_for_view(&mut self, selection: Selection) {
        if selection.active != self.selection.active {
            // an open drag ends first, with the selection it started with
            self.end_open_edit();
            self.active_mask = None;
            self.active_spot = None;
            self.shown_in = None;
        }
        self.selection = selection;
    }

    /// The view's list was worked out again, `before` being the one until then: an active photo that only `before` has
    /// keeps its place in it ([`Session::beside_hidden`]).
    pub(crate) fn note_place(&mut self, before: Arc<[PhotoId]>, resorted: bool) {
        let Some(active) = self.selection.active.filter(|a| !self.visible.contains(a)) else {
            self.shown_in = None;
            return;
        };
        if resorted || self.shown_in.as_ref().is_some_and(|(id, _)| *id != active) {
            self.shown_in = None;
        }
        if !resorted && before.contains(&active) {
            self.shown_in = Some((active, before));
        }
    }

    fn end_open_edit(&mut self) {
        if let Err(e) = self.end_interaction() {
            log::warn!("end the open edit before the view's selection moves: {e}");
        }
    }

    /// The shown photo nearest to `hidden`: the next one in `before` (the list it was last in) that is still shown,
    /// else the previous one; for a photo that list didn't have, by the view's sort. Else the view's first photo.
    fn nearest_shown(&self, hidden: Option<PhotoId>, before: &[PhotoId], visible: &[PhotoId], shown: &HashSet<PhotoId>) -> Option<PhotoId> {
        let near = hidden.and_then(|hidden| match before.iter().position(|id| *id == hidden) {
            Some(at) => before.iter().skip(at.saturating_add(1)).chain(before.iter().take(at).rev()).find(|id| shown.contains(id)).copied(),
            None => {
                let (previous, next) = self.beside_hidden(hidden, visible);
                next.or(previous)
            }
        });
        near.or_else(|| visible.first().copied())
    }

    /// The shown photos that come just before and just after the place `hidden` had when the view last showed it
    /// (stacks can put it elsewhere than the sort does), or, for a photo it didn't show, the one it would have.
    fn beside_hidden(&self, hidden: PhotoId, visible: &[PhotoId]) -> (Option<PhotoId>, Option<PhotoId>) {
        // a collapsed stack with a photo shown is where its other photos are
        if let Some(stack) = self.catalog.stack_of(hidden).filter(|st| st.collapsed)
            && let Some(cover) = visible.iter().copied().find(|id| stack.photos.contains(id))
        {
            return (Some(cover), Some(cover));
        }
        if let Some((_, list)) = self.shown_in.as_ref().filter(|(id, _)| *id == hidden)
            && let Some(at) = list.iter().position(|id| *id == hidden)
        {
            let shown: HashSet<_> = visible.iter().copied().collect();
            let previous = list.iter().take(at).rev().find(|id| shown.contains(id)).copied();
            let next = list.iter().skip(at.saturating_add(1)).find(|id| shown.contains(id)).copied();
            if previous.is_some() || next.is_some() {
                return (previous, next);
            }
        }
        if self.catalog.photo(hidden).is_none() {
            return (None, None);
        }
        let sort = self.view_sort();
        let custom = self.custom_order_album().filter(|_| sort.key == SortKey::Custom);
        let custom: Option<std::collections::HashMap<PhotoId, usize>> =
            custom.map(|a| self.catalog.album_photo_order(a).into_iter().zip(0..).collect());
        let order = |a: &&Photo, b: &&Photo| {
            if self.source == LibrarySource::RecentlyAdded {
                return b.imported.cmp(&a.imported).then_with(|| cmp_name(&a.file_name, &b.file_name)).then(a.id.cmp(&b.id));
            }
            let Some(rank) = &custom else { return sort.order(a, b) };
            let o = rank.get(&a.id).cmp(&rank.get(&b.id));
            if sort.ascending { o } else { o.reverse() }
        };
        // the list with the photo back in it: in the view's order, then its stacks gathered as the view gathers them
        let mut photos: Vec<&Photo> = visible.iter().copied().chain([hidden]).filter_map(|id| Some(&**self.catalog.photo(id)?)).collect();
        photos.sort_by(order);
        let mut ids: Vec<PhotoId> = photos.iter().map(|p| p.id).collect();
        if self.source != LibrarySource::RecentlyDeleted {
            ids = self.catalog.arrange_stacks(&ids);
        }
        let Some(at) = ids.iter().position(|id| *id == hidden) else { return (None, None) };
        (at.checked_sub(1).and_then(|i| ids.get(i)).copied(), ids.get(at.saturating_add(1)).copied())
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
    let active = s.selection.active;
    let visible = s.visible_shared().1;
    let remaining: HashSet<_> = visible.iter().copied().collect();
    retain_visible(&mut s.selection, &remaining);
    if s.selection.active.is_none() && active.is_some() {
        // Keep culling near the deleted photo: next visible survivor, or the previous one at the end.
        // A collapsed stack may reveal a member absent from the old order.
        s.selection = s.nearest_shown(active, before, &visible, &remaining).map(Selection::single).unwrap_or_default();
    }
    // (they were chosen on the photo that left)
    if s.selection.active != active {
        s.active_mask = None;
        s.active_spot = None;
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
    mark_deleted_with(s, ids, Vec::new(), label)
}

/// [`mark_deleted`] with `extra` ops in the same undo step (an empty `ids` still commits them).
pub(super) fn mark_deleted_with(s: &mut Session, ids: &[PhotoId], extra: Vec<Op>, label: &str) -> Result<usize> {
    let now = (s.clock)();
    let mut ops: Vec<Op> = ids.iter().map(|id| s.catalog.delete_op(*id, &now)).collect();
    let n = ops.len();
    if n == 0 && extra.is_empty() {
        return Ok(0);
    }
    ops.extend(s.catalog.remove_from_stacks_ops(ids));
    ops.extend(extra);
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

/// Rate, flag or label (`edit`), then `advance`. When the edit took the active photo out of the view (the filter bar,
/// Picks or a smart album shows it no more), culling goes on from its place, as after a delete: the photo after it is
/// active, or the one before it at the end (#2312), not the view's first photo. That photo is the next one, so
/// `advance` doesn't step past it. Photos named by `ids` / `id` leave the selection to the caller: Compare and Survey
/// keep showing the photo they rate.
pub(super) fn cull(s: &mut Session, p: &Value, edit: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
    let named = [p.get("ids"), p.get("id")].into_iter().any(|t| t.is_some_and(|t| !t.is_null()));
    // the view as it was, then an open drag ends first, as its own undo step (the selection may
    // move on; the drag itself can take the photo out of the view)
    let before = (!named).then(|| s.visible_shared().1);
    if !named {
        s.end_interaction()?;
    }
    let active = s.selection.active;
    let v = edit(s)?;
    if let Some(before) = before
        && active.is_some_and(|a| before.contains(&a) && !s.visible().contains(&a))
    {
        select_after_deletion(s, &before);
        s.active_mask = None;
        s.active_spot = None;
    } else {
        advance_if(s, p);
    }
    Ok(v)
}

fn advance_if(s: &mut Session, p: &Value) {
    if bool_or(p, "advance", false) {
        let _ = step(s, 1);
    }
}

/// `library.next` / `previous` / `up` / `down`: [`step`], as the user's choice of photo.
pub(super) fn arrow(s: &mut Session, d: isize) -> Result<Value> {
    let v = step(s, d)?;
    // (an arrow in a view that shows nothing chooses nothing)
    if !s.visible().is_empty() {
        s.selection_chosen();
    }
    Ok(v)
}

pub(super) fn step(s: &mut Session, d: isize) -> Result<Value> {
    // Commit an open interaction first: its edit can change the view, and the step reads the view the user sees.
    s.end_interaction()?;
    let (generation, vis) = s.visible_shared();
    if vis.is_empty() {
        return ok();
    }
    let cur = s.selection.active.and_then(|id| s.visible_position(generation, &vis, id));
    let next = match (cur, s.selection.active) {
        (Some(i), _) => i as isize + d,
        // an edit took the active photo out of the view: go on from its place, not from the first photo (which is
        // where a photo only outside the view's narrowing, as the map's, goes)
        (None, Some(hidden)) if s.narrow.is_none() || !s.visible_base_shared().1.contains(&hidden) => {
            let (previous, next) = s.beside_hidden(hidden, &vis);
            let near = if d > 0 { next.or(previous) } else { previous.or(next) };
            near.and_then(|id| s.visible_position(generation, &vis, id)).map_or(0, |i| i as isize + d - d.signum())
        }
        (None, _) => 0,
    };
    let next = next.clamp(0, vis.len() as isize - 1) as usize;
    let id = vis[next];
    // The next lookup already has the destination, even when a row step goes far.
    s.visible_position = Some((generation, id, Some(next)));
    s.selection = Selection::single(id);
    s.active_mask = None;
    s.active_spot = None;
    Ok(json!({"active": id.0}))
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
            // the flips mirror the turned frame: a quarter turn of a picture mirrored left to right is the
            // turned picture mirrored top to bottom (else Rotate Right turned a mirrored photo to the left)
            std::mem::swap(&mut d.crop.flip_h, &mut d.crop.flip_v);
            // the crop lives in the oriented frame, so it turns with the image (else it keeps the old width and height and cuts the photo)
            let turn = lightcraft_geom::Orientation::Normal.rotated(cw);
            d.crop.geometry.rect = turn.map_norm_rect(d.crop.geometry.rect);
            // and so do the masks: on the photo first (an old one), then turned with it
            s.attach_masks(id, &before, &mut d);
            for m in &mut d.masks {
                lightcraft_pipeline::mask_space::turn(m, turn);
            }
            d.crop.aspect = d.crop.aspect.map(|(w, h)| (h, w));
            d.geometry.upright_transform = d.geometry.upright_transform.map(|h| lightcraft_pipeline::upright::turned(&h, turn));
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

/// The regular album the library shows, if any (the one Custom Order sorts).
pub(super) fn custom_album(s: &Session) -> Option<AlbumId> {
    s.custom_order_album()
}

/// The album's photos in the order the user sees them: its Custom Order, or — while the album is
/// shown in another sort — the shown photos in the grid's order, with each photo a filter hides kept by
/// the sort before the shown photo that follows it (so clearing the filter later finds it where it was).
pub(super) fn shown_order(s: &mut Session, a: AlbumId) -> Vec<PhotoId> {
    let saved = s.catalog.album_photo_order(a);
    if custom_album(s) != Some(a) || s.sort.key == lightcraft_catalog::SortKey::Custom {
        return saved;
    }
    let members: std::collections::HashSet<PhotoId> = saved.iter().copied().collect();
    let mut seen = std::collections::HashSet::new();
    let visible: Vec<PhotoId> = s.visible().iter().copied().filter(|x| members.contains(x) && seen.insert(*x)).collect();
    // every member in the sort, the filter left out: where the hidden ones go
    let all = s.catalog.query(&s.view_filter(s.source, &lightcraft_catalog::Filter::default()), &s.sort);
    let mut hidden_before: std::collections::HashMap<Option<PhotoId>, Vec<PhotoId>> = std::collections::HashMap::new();
    let mut waiting = Vec::new();
    for x in all.into_iter().filter(|x| members.contains(x)) {
        if seen.contains(&x) {
            hidden_before.entry(Some(x)).or_default().append(&mut waiting);
        } else {
            seen.insert(x);
            waiting.push(x);
        }
    }
    hidden_before.entry(None).or_default().append(&mut waiting);
    let mut out = Vec::with_capacity(saved.len());
    for v in visible {
        out.extend(hidden_before.remove(&Some(v)).unwrap_or_default());
        out.push(v);
    }
    out.extend(hidden_before.remove(&None).unwrap_or_default());
    // (a member the query left out, whatever the reason, keeps its saved place at the end)
    out.extend(saved.into_iter().filter(|x| seen.insert(*x)));
    out
}

/// `ids` for an ordering command: album members, repeats dropped; an id not in the album is an error.
pub(super) fn order_ids(s: &Session, a: AlbumId, p: &Value, c: &str) -> Result<Vec<PhotoId>> {
    let Some(raw) = p.get("ids").and_then(Value::as_array) else { return Err(bad(c, "missing `ids` (an array of photo ids)")) };
    let al = s.catalog.album(a).ok_or_else(|| bad(c, "no such album"))?;
    let members: std::collections::HashSet<PhotoId> = al.photos.iter().copied().collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for v in raw {
        let id = v.as_u64().map(PhotoId).ok_or_else(|| bad(c, "`ids` must be photo ids"))?;
        if !members.contains(&id) {
            return Err(bad(c, format!("photo {} is not in the album", id.0)));
        }
        if seen.insert(id) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Saves the album's Custom Order (one undo step) and sorts the view by it when it's shown.
pub(super) fn set_custom_order(s: &mut Session, a: AlbumId, order: Vec<PhotoId>, label: &str) -> Result<Value> {
    // (compared with the whole order the album has now, so saving the order it already shows is no undo step)
    let committed = s.catalog.album(a).is_some() && s.catalog.album_photo_order(a) != order;
    if committed {
        s.commit(label, Op::SetAlbumPhotoOrder { id: a, order: order.clone() })?;
    }
    if custom_album(s) == Some(a) && s.sort.key != lightcraft_catalog::SortKey::Custom {
        let before = s.sort;
        s.sort = lightcraft_catalog::Sort { key: lightcraft_catalog::SortKey::Custom, ascending: true, ..s.sort };
        // the switch is part of the step: undoing it shows the album in the sort it had before (#6373)
        if committed && let Some(step) = s.undo.last_mut() {
            step.sort = Some(crate::SortSwap { album: a, from: s.sort, to: before });
        }
    }
    Ok(json!({"order": order.iter().map(|x| x.0).collect::<Vec<_>>()}))
}

/// The album's photos left to right as the grid shows them: [`shown_order`], reversed while the album
/// is shown in a descending Custom Order.
pub(super) fn grid_order(s: &mut Session, a: AlbumId) -> Vec<PhotoId> {
    let reversed = custom_album(s) == Some(a) && s.sort.key == lightcraft_catalog::SortKey::Custom && !s.sort.ascending;
    let mut order = shown_order(s, a);
    if reversed {
        order.reverse();
    }
    order
}

/// Moves `moved` (album members), in their grid order, to just left of `before` in the grid (to the end
/// with `None`), and saves that as the album's Custom Order. A descending Custom Order shows the saved
/// order reversed, so the move is worked out on the grid and saved back in forward order.
pub(super) fn move_before(s: &mut Session, a: AlbumId, moved: &[PhotoId], before: Option<PhotoId>, label: &str) -> Result<Value> {
    let reversed = custom_album(s) == Some(a) && s.sort.key == lightcraft_catalog::SortKey::Custom && !s.sort.ascending;
    let base = grid_order(s, a);
    let shown = s.visible_cloned();
    // a stack moves whole: the grid shows it where its first photo in the order is, so moving only the
    // photo on top would leave it where it was
    let unit = |p: PhotoId| s.catalog.stack_of(p).map_or(Unit::Photo(p), |st| Unit::Stack(st.id));
    let moved_units: std::collections::HashSet<Unit> = moved.iter().map(|p| unit(*p)).collect();
    let moving: std::collections::HashSet<PhotoId> = base.iter().copied().filter(|x| moved_units.contains(&unit(*x))).collect();
    // the moved photos keep their order among themselves
    let in_order: Vec<PhotoId> = base.iter().copied().filter(|x| moving.contains(x)).collect();
    // dropping on a stack: before it, where the grid shows it (a collapsed stack is one cell, whichever photo
    // stands for it); aimed at a photo of an expanded stack other than the first the grid shows (the right
    // half of one points at the next), after it, as the line drawn there says
    // (only when the album is the one shown and the grid shows that stack: otherwise there is no line to go by,
    // and `before` means before that photo, as the command says)
    let inside = before.is_some_and(|b| {
        custom_album(s) == Some(a)
            && s.catalog.stack_of(b).is_some_and(|st| !st.collapsed)
            && shown.iter().find(|x| unit(**x) == unit(b)).is_some_and(|first| *first != b)
    });
    let before = before.and_then(|b| {
        let first = base.iter().position(|x| unit(*x) == unit(b))?;
        if inside { base.iter().skip(first).copied().find(|x| unit(*x) != unit(b)) } else { base.get(first).copied() }
    });
    // dropping before one of the moved photos: before the first photo after it that stays
    let anchor = before.and_then(|b| base.iter().skip_while(|x| **x != b).find(|x| !moving.contains(x)).copied());
    let mut order: Vec<PhotoId> = base.iter().copied().filter(|x| !moving.contains(x)).collect();
    let at = anchor.and_then(|b| order.iter().position(|x| *x == b)).unwrap_or(order.len());
    order.splice(at..at, in_order);
    if reversed {
        order.reverse();
    }
    set_custom_order(s, a, order, label)
}

/// One place in a Custom Order: a photo, or a stack with all its photos.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Unit {
    Photo(PhotoId),
    Stack(lightcraft_catalog::StackId),
}

/// The photos a keyboard move takes: `ids`, else the selection; a photo outside the album shown is an error.
fn move_targets(s: &Session, p: &Value, c: &str) -> Result<(AlbumId, Vec<PhotoId>)> {
    let a = custom_album(s).ok_or_else(|| bad(c, "open a regular album to change its Custom Order"))?;
    let targets = s.targets(p)?;
    let members: std::collections::HashSet<PhotoId> = s.catalog.album(a).map(|al| al.photos.iter().copied().collect()).unwrap_or_default();
    // as `album.orderPhotos`: a photo outside the album is an error, not a move of the others
    if let Some(outside) = targets.iter().find(|id| !members.contains(id)) {
        return Err(bad(c, format!("photo {} is not in the album", outside.0)));
    }
    if targets.is_empty() {
        return Err(bad(c, "no photos to move"));
    }
    Ok((a, targets))
}

/// Moves the photos one place earlier (`later` false) or later in the album's Custom Order, as the grid
/// shows it: before the photo left of the first one, or after the photo right of the last one (photos a
/// filter hides keep their place among the others). Photos
/// that weren't side by side end up together. → {order, moved}; `moved` is false when they were already
/// first (or last), and nothing changes.
pub(super) fn move_step(s: &mut Session, p: &Value, later: bool) -> Result<Value> {
    let c = if later { "album.moveLater" } else { "album.moveEarlier" };
    let (a, moved) = move_targets(s, p, c)?;
    // the neighbours are the photos the grid shows: one a filter hides is stepped over, not swapped with
    let members: std::collections::HashSet<PhotoId> = s.catalog.album(a).map(|al| al.photos.iter().copied().collect()).unwrap_or_default();
    let grid: Vec<PhotoId> = s.visible_cloned().into_iter().filter(|x| members.contains(x)).collect();
    // a stack is one place in the grid, whether it shows one photo or all of them
    let unit = |p: PhotoId| s.catalog.stack_of(p).map_or(Unit::Photo(p), |st| Unit::Stack(st.id));
    let mut grid: Vec<PhotoId> = grid;
    grid.dedup_by(|x, y| unit(*x) == unit(*y));
    let moved_units: std::collections::HashSet<Unit> = moved.iter().map(|p| unit(*p)).collect();
    let moving: std::collections::HashSet<PhotoId> = grid.iter().copied().filter(|x| moved_units.contains(&unit(*x))).collect();
    let first = grid.iter().position(|x| moving.contains(x));
    let last = grid.iter().rposition(|x| moving.contains(x));
    let (Some(first), Some(last)) = (first, last) else { return Err(bad(c, "none of these photos is shown in the album")) };
    // already at that end, side by side: nothing to move (a target a filter hides isn't in the grid to count)
    let shown = moving.len();
    let together = last - first + 1 == shown;
    let at_end = if later { last + 1 == grid.len() } else { first == 0 };
    if together && at_end {
        let order = s.catalog.album_photo_order(a);
        return Ok(json!({"order": order.iter().map(|x| x.0).collect::<Vec<_>>(), "moved": false}));
    }
    let before = if later {
        // after the photo right of the last one: before the photo after that (the end when there is none)
        grid.get(last + 1).and_then(|_| grid.get(last + 2)).copied()
    } else {
        // gathered at the start when they were spread out from the first place
        if first == 0 { grid.first().copied() } else { grid.get(first - 1).copied() }
    };
    let label = if later { "Move Later in Album" } else { "Move Earlier in Album" };
    let mut r = move_before(s, a, &moved, before, label)?;
    if let Some(o) = r.as_object_mut() {
        o.insert("moved".into(), json!(true));
    }
    Ok(r)
}

/// Enabled while a regular album is shown and photos are selected.
pub(super) fn in_custom_album(s: &Session) -> std::result::Result<(), String> {
    crate::cmd::has_selection(s)?;
    custom_album(s).map(|_| ()).ok_or_else(|| "open a regular album to change its Custom Order".into())
}
