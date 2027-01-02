//! Stacks: photos grouped under a top photo.
//!
//! A stack is catalog data ([`Stack`], changed by `AddStack` / `RemoveStack` / `SetStack` ops), so
//! grouping is undoable and journaled like everything else. The helpers here build the ops for the
//! usual gestures (group, ungroup, remove from stack, set top, collapse) and for programmatic
//! grouping such as merge results stacked with their sources ([`Catalog::stack_with_ops`]).
//! [`Catalog::arrange_stacks`] turns a query result into display order (members together,
//! collapsed stacks reduced to one photo).

use std::collections::{HashMap, HashSet};

use crate::query::cmp_name;
use crate::{Catalog, CatalogError, MediaKind, Op, PhotoId, Result, Source, Stack, StackId};

impl Catalog {
    pub fn stack(&self, id: StackId) -> Option<&Stack> {
        self.stacks.get(&id)
    }
    pub fn stacks(&self) -> impl Iterator<Item = &Stack> {
        self.stacks.values()
    }
    /// The stack a photo belongs to.
    pub fn stack_of(&self, photo: PhotoId) -> Option<&Stack> {
        self.stack_id_of(photo).and_then(|id| self.stacks.get(&id))
    }
    /// `ids` with each collapsed stack they touch brought in whole, in stack order where its first photo in `ids`
    /// was: a collapsed stack shows as one photo (its top, or the first member a filter lets through), so
    /// selecting it selects that photo alone, though the stack is what was picked. Each photo once.
    /// Each stack is walked once, however many of its photos `ids` holds.
    pub fn with_collapsed_stacks(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        let mut seen = HashSet::new();
        let mut walked = HashSet::new();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            match self.stack_of(*id).filter(|st| st.collapsed) {
                Some(st) if !walked.insert(st.id) => {}
                Some(st) => out.extend(st.photos.iter().copied().filter(|p| seen.insert(*p))),
                None if seen.insert(*id) => out.push(*id),
                None => {}
            }
        }
        out
    }

    /// Photo → (stack, position in the stack), for every stacked photo.
    pub fn stack_index(&self) -> HashMap<PhotoId, (StackId, usize)> {
        self.stacks.iter().flat_map(|(id, s)| s.photos.iter().enumerate().map(move |(i, p)| (*p, (*id, i)))).collect()
    }

    pub(crate) fn validate_stack(&self, id: StackId, photos: &[PhotoId]) -> Result<()> {
        if photos.len() < 2 {
            return Err(CatalogError::Invalid("a stack needs at least two photos".into()));
        }
        let mut seen = HashSet::new();
        for p in photos {
            if !seen.insert(*p) {
                return Err(CatalogError::Invalid(format!("photo {p:?} twice in a stack")));
            }
            if !self.photos.contains_key(p) {
                return Err(CatalogError::NoPhoto(*p));
            }
        }
        if photos.iter().any(|p| self.stack_id_of(*p).is_some_and(|s| s != id)) {
            return Err(CatalogError::Invalid("a photo can be in only one stack".into()));
        }
        Ok(())
    }

    /// Ops that put `top` and `members` into one stack with `top` on top. Stacks they already
    /// belong to are merged into it (their other members follow, in order). `None` if fewer than
    /// two photos would be in the stack.
    pub fn group_ops(&mut self, top: PhotoId, members: &[PhotoId], collapsed: bool) -> Option<Op> {
        let mut order: Vec<PhotoId> = Vec::new();
        // sets, not a search of the lists: a selection can be the whole library (CWE-407)
        let mut seen = crate::DedupSet::new();
        let mut push = |order: &mut Vec<PhotoId>, p: PhotoId| {
            if self.photos.contains_key(&p) && seen.insert(p) {
                order.push(p);
            }
        };
        push(&mut order, top);
        for m in members {
            push(&mut order, *m);
        }
        let mut touched: Vec<StackId> = Vec::new();
        let mut seen_stacks = crate::DedupSet::new();
        for p in &order {
            if let Some(s) = self.stack_of(*p)
                && seen_stacks.insert(s.id)
            {
                touched.push(s.id);
            }
        }
        for sid in &touched {
            for p in self.stacks.get(sid).map(|s| s.photos.clone()).unwrap_or_default() {
                push(&mut order, p);
            }
        }
        if order.len() < 2 || order.first() != Some(&top) {
            return None;
        }
        let mut ops: Vec<Op> = touched.iter().skip(1).map(|id| Op::RemoveStack { id: *id }).collect();
        match touched.first() {
            Some(keep) => ops.push(Op::SetStack { id: *keep, photos: order, collapsed }),
            None => {
                let id = self.alloc_stack_id();
                ops.push(Op::AddStack { stack: Stack { id, photos: order, collapsed } });
            }
        }
        Some(Op::Batch { ops })
    }

    /// Stack `sources` under `result` (e.g. an HDR or panorama merge with the photos it was made
    /// from), collapsed so the grid shows the result.
    pub fn stack_with_ops(&mut self, result: PhotoId, sources: &[PhotoId]) -> Option<Op> {
        self.group_ops(result, sources, true)
    }

    /// Move `photo` `delta` places within its stack (towards the top for negative; index 0 is the
    /// top). `None` when it isn't stacked or can't move.
    pub fn move_in_stack_ops(&self, photo: PhotoId, delta: isize) -> Option<Op> {
        let st = self.stack_of(photo)?;
        let i = st.photos.iter().position(|p| *p == photo)?;
        let to = (i as isize + delta).clamp(0, st.photos.len() as isize - 1) as usize;
        if to == i {
            return None;
        }
        let mut photos = st.photos.clone();
        let p = photos.remove(i);
        photos.insert(to, p);
        Some(Op::SetStack { id: st.id, photos, collapsed: st.collapsed })
    }

    /// Split `photo`'s stack in two: the photos before it stay, it and the ones after it form a
    /// new stack (topped by it). A part with a single photo is no longer stacked.
    pub fn split_stack_ops(&mut self, photo: PhotoId) -> Option<Op> {
        let st = self.stack_of(photo)?.clone();
        let i = st.photos.iter().position(|p| *p == photo)?;
        if i == 0 {
            return None;
        }
        let (head, tail) = st.photos.split_at(i);
        let mut ops = vec![if head.len() >= 2 {
            Op::SetStack { id: st.id, photos: head.to_vec(), collapsed: st.collapsed }
        } else {
            Op::RemoveStack { id: st.id }
        }];
        if tail.len() >= 2 {
            let id = self.alloc_stack_id();
            ops.push(Op::AddStack { stack: Stack { id, photos: tail.to_vec(), collapsed: st.collapsed } });
        }
        Some(Op::Batch { ops })
    }

    /// Ops that dissolve every stack containing one of `photos`.
    pub fn ungroup_ops(&self, photos: &[PhotoId]) -> Vec<Op> {
        let photos: HashSet<PhotoId> = photos.iter().copied().collect();
        self.stacks.values().filter(|s| s.photos.iter().any(|p| photos.contains(p))).map(|s| Op::RemoveStack { id: s.id }).collect()
    }

    /// Ops that take `photos` out of their stacks (a stack left with one photo is dissolved).
    pub fn remove_from_stacks_ops(&self, photos: &[PhotoId]) -> Vec<Op> {
        let photos: HashSet<PhotoId> = photos.iter().copied().collect();
        self.stacks
            .values()
            .filter(|s| s.photos.iter().any(|p| photos.contains(p)))
            .map(|s| {
                let rest: Vec<PhotoId> = s.photos.iter().copied().filter(|p| !photos.contains(p)).collect();
                if rest.len() < 2 { Op::RemoveStack { id: s.id } } else { Op::SetStack { id: s.id, photos: rest, collapsed: s.collapsed } }
            })
            .collect()
    }

    /// The op that moves `photo` to the top of its stack (`None` if unstacked or already on top).
    pub fn set_top_ops(&self, photo: PhotoId) -> Option<Op> {
        let s = self.stack_of(photo)?;
        if s.top() == photo {
            return None;
        }
        let mut photos = vec![photo];
        photos.extend(s.photos.iter().copied().filter(|p| *p != photo));
        Some(Op::SetStack { id: s.id, photos, collapsed: s.collapsed })
    }

    /// Ops that collapse or expand stacks.
    pub fn set_collapsed_ops(&self, stacks: &[StackId], collapsed: bool) -> Vec<Op> {
        stacks
            .iter()
            .filter_map(|id| self.stacks.get(id))
            .filter(|s| s.collapsed != collapsed)
            .map(|s| Op::SetStack { id: s.id, photos: s.photos.clone(), collapsed })
            .collect()
    }

    /// Display order for a query result: a stack's members appear together (in stack order) where
    /// its first member appears; a collapsed stack shows only its highest-ranked member in `ids` (the top,
    /// unless the filter hides it).
    pub fn arrange_stacks(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        if self.stacks.is_empty() {
            return ids.to_vec();
        }
        let index = self.stack_index();
        let present: HashSet<PhotoId> = ids.iter().copied().collect();
        let mut done: HashSet<StackId> = HashSet::new();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            match index.get(id) {
                None => out.push(*id),
                Some((sid, _)) => {
                    if !done.insert(*sid) {
                        continue;
                    }
                    let Some(s) = self.stacks.get(sid) else {
                        out.push(*id);
                        continue;
                    };
                    let members = s.photos.iter().copied().filter(|p| present.contains(p));
                    if s.collapsed {
                        out.extend(members.take(1));
                    } else {
                        out.extend(members);
                    }
                }
            }
        }
        out
    }

    /// Auto-stack by capture time: runs of `ids` (not deleted, not already stacked, with a
    /// capture time) whose consecutive captures are at most `gap_secs` apart, in time order.
    /// Only runs of two or more are returned.
    pub fn auto_stack_groups(&self, ids: &[PhotoId], gap_secs: f64) -> Vec<Vec<PhotoId>> {
        let index = self.stack_index();
        let mut timed: Vec<(i64, &str, PhotoId)> = ids
            .iter()
            .filter_map(|id| self.photos.get(id))
            .filter(|p| !p.deleted && !index.contains_key(&p.id))
            .filter_map(|p| Some((iso_seconds(p.captured.as_deref()?)?, p.file_name.as_str(), p.id)))
            .collect();
        // a burst within one second goes in file name order (the first file is the stack's cover) ...
        timed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| cmp_name(a.1, b.1)).then(a.2.cmp(&b.2)));
        // equal ids are the same photo, so same time and name: adjacent after the sort
        timed.dedup_by_key(|(_, _, id)| *id);
        // ... unless the camera told the fraction of the second for each: the names start over after DSC_9999
        let fraction = |id: PhotoId| -> Option<&str> {
            let digits = crate::bursts::wall_clock(self.photos.get(&id)?.captured.as_deref()?)?.get(20..).filter(|f| !f.is_empty())?;
            Some(digits.trim_end_matches('0')) // (.1 and .100 are one time)
        };
        for second in timed.chunk_by_mut(|a, b| a.0 == b.0) {
            if second.iter().all(|x| fraction(x.2).is_some()) {
                second.sort_by_key(|x| fraction(x.2));
            }
        }
        let mut groups: Vec<Vec<PhotoId>> = Vec::new();
        let mut last: Option<i64> = None;
        for (t, _, id) in timed {
            match (last, groups.last_mut()) {
                (Some(l), Some(g)) if (t - l) as f64 <= gap_secs => g.push(id),
                _ => groups.push(vec![id]),
            }
            last = Some(t);
        }
        groups.retain(|g| g.len() >= 2);
        groups
    }
}

impl Catalog {
    /// `ids` with one photo per file, in order: a photo and its virtual copies share a file, which is one frame to a
    /// merge however often it is named. Where a photo and a copy of it are both given, the photo is the one kept, in its
    /// own place, unless it is in Recently Deleted and the copy is not.
    pub fn one_per_file(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        let rank = |id: PhotoId| self.photos.get(&id).map(|p| (p.deleted, p.copy_of.is_some()));
        let mut best: HashMap<&str, PhotoId> = HashMap::new();
        for id in ids {
            if let Some(path) = self.file_of(*id) {
                let kept = best.entry(path).or_insert(*id);
                if rank(*id) < rank(*kept) {
                    *kept = *id;
                }
            }
        }
        let mut seen = HashSet::new();
        let kept = |id: &PhotoId| self.file_of(*id).is_none_or(|path| best.get(path) == Some(id));
        ids.iter().copied().filter(|id| kept(id) && seen.insert(*id)).collect()
    }

    /// `ids` with one photo per shot, in order: [`Catalog::one_per_file`], and of a raw and the JPEG (or other image)
    /// beside it, the best available form: live before Recently Deleted, and within each a usable raw, then a rendered
    /// image, then a [`crate::Photo::preview_only`] raw. Distinct photos of the same best form (such as a JPEG and a
    /// TIFF with no raw) are kept.
    pub fn one_per_shot(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        let mut frames = self.one_per_file(ids);
        let best = self.best_shot_ranks(&frames);
        frames.retain(|&id| self.keeps_shot_rank(id, &best));
        frames
    }

    /// The photos of `asked` that a merge of `frames` (one photo per file, as [`Catalog::bracket_sets`] gives them) was
    /// asked for in another form: those not in `frames` that are of the same file as one of them, such as a virtual
    /// copy asked for where its photo is the frame. `frames` is left out of the result; `asked` keeps its order.
    pub fn asked_as_frames(&self, frames: &[PhotoId], asked: &[PhotoId]) -> Vec<PhotoId> {
        let files: HashSet<&str> = frames.iter().filter_map(|id| self.file_of(*id)).collect();
        let mut seen: HashSet<PhotoId> = frames.iter().copied().collect();
        asked.iter().copied().filter(|id| self.file_of(*id).is_some_and(|path| files.contains(path)) && seen.insert(*id)).collect()
    }

    /// The bracket sets among `ids`, an HDR merge each: every stack one of them is in (its photos, less earlier merge
    /// results), then the unstacked ones in capture order, a set running while each starts within about a second of the
    /// previous one's end (its shutter time; capture times are whole seconds). A run is a set when its exposures span at
    /// least ½ EV: a burst at one exposure is no bracket. Photos without a capture time or shutter speed are left out.
    /// A virtual copy is no frame of its own, and neither is the JPEG beside a raw ([`Catalog::one_per_shot`]).
    pub fn bracket_sets(&self, ids: &[PhotoId]) -> Vec<Vec<PhotoId>> {
        let merged = |p: &crate::Photo| crate::query::merged_kind(&p.file_name).is_some();
        let mut sets: Vec<Vec<PhotoId>> = Vec::new();
        let mut stacks = HashSet::new();
        let mut loose = Vec::new();
        let asked: HashSet<PhotoId> = ids.iter().copied().collect();
        for id in ids {
            match self.stack_of(*id) {
                Some(s) if stacks.insert(s.id) => {
                    let frames: Vec<PhotoId> = s.photos.iter().copied().filter(|p| self.photos.get(p).is_some_and(|p| !merged(p))).collect();
                    let set = self.one_per_shot(&frames);
                    if set.len() >= 2 {
                        sets.push(set);
                    } else if frames.len() >= 2 {
                        // a photo stacked only with its virtual copies or its JPEG is as good as unstacked: those asked for count
                        loose.extend(frames.iter().filter(|p| asked.contains(p)));
                    }
                }
                Some(_) => {}
                None => loose.push(*id),
            }
        }
        self.stacks_as_raws(&mut sets, &loose);
        let in_stacks: HashSet<PhotoId> = sets.iter().flatten().copied().collect();
        loose.retain(|id| !in_stacks.contains(id));
        let mut timed: Vec<Timed<'_>> = loose
            .iter()
            .filter_map(|id| self.photos.get(id))
            .filter(|p| !p.deleted && !merged(p))
            .filter_map(|p| {
                let t = iso_seconds(p.captured.as_deref()?)?;
                let s = p.meta.shutter_seconds()?;
                let n = p.meta.aperture.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(1.0) as f64;
                let iso = p.meta.iso.filter(|i| *i > 0).unwrap_or(100) as f64;
                Some((t, p.file_name.as_str(), p.id, s, (s * iso / (n * n)).log2()))
            })
            .collect();
        timed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| cmp_name(a.1, b.1)).then(a.2.cmp(&b.2)));
        timed.dedup_by_key(|x| x.2);
        // a copy of a photo in a stacked bracket is no frame of another one
        let stacked = self.files_of(&sets);
        timed.retain(|x| !self.is_copy(x.2) || self.file_of(x.2).is_none_or(|path| !stacked.contains(path)));
        // nor is a photo whose shot is already claimed by a stacked bracket (a raw — usable or not — claims its shot
        // against both raws and images; a stacked image claims its shot against raws)
        let shot = |id: PhotoId| self.file_of(id).and_then(shot_of);
        let stacked_raw_shots: HashSet<_> = sets.iter().flatten().copied().filter(|id| self.is_raw_kind(*id)).filter_map(shot).collect();
        let stacked_image_shots: HashSet<_> = sets.iter().flatten().copied().filter(|id| self.is_image_kind(*id)).filter_map(shot).collect();
        timed.retain(|x| {
            let Some(of) = shot(x.2) else { return true };
            if self.is_raw_kind(x.2) {
                !stacked_raw_shots.contains(&of) && !stacked_image_shots.contains(&of)
            } else if self.is_image_kind(x.2) {
                !stacked_raw_shots.contains(&of)
            } else {
                true
            }
        });
        // among the remaining loose photos, keep only the best form of each shot (usable raw > image > preview-only raw)
        let best = self.best_shot_ranks(timed.iter().map(|x| &x.2));
        timed.retain(|x| self.keeps_shot_rank(x.2, &best));
        sets.extend(self.loose_sets(timed));
        sets
    }

    /// A stacked bracket (one of `sets`) whose shots all have usable raws (in another stack or among `loose`) is merged
    /// as those raws; one with unusable ([`crate::Photo::preview_only`] or deleted) raws switches each to a usable raw
    /// or live image when all of them have one. A set whose photos are all in another one is then left out, whichever
    /// comes first, and any shot shared across remaining stacked sets is kept once (sets that natively stayed with
    /// images keep their shots before pure-raw or rewritten sets, and earlier sets before later ones), dropping sets
    /// that fall below two frames.
    fn stacks_as_raws(&self, sets: &mut Vec<Vec<PhotoId>>, loose: &[PhotoId]) {
        let loose = self.one_per_file(loose);
        let raws = self.raw_shots(sets.iter().flatten().chain(&loose));
        let images = self.image_shots(sets.iter().flatten().chain(&loose));
        let mut tagged: Vec<(Vec<PhotoId>, bool)> = Vec::with_capacity(sets.len());
        for set in sets.drain(..) {
            let as_raws = set.iter().map(|id| if self.is_raw(*id) { Some(*id) } else { self.usable_raw_for(*id, &raws) });
            if let Some(as_raws) = as_raws.collect::<Option<Vec<PhotoId>>>() {
                let upgraded = self.one_per_file(&as_raws);
                if upgraded.len() >= 2 {
                    tagged.push((upgraded, false));
                }
                continue;
            }
            let (upgraded, rewritten) = if set.iter().any(|id| self.is_unusable_raw(*id)) {
                let mapped = set.iter().map(|&id| if self.is_unusable_raw(id) { self.upgrade_raw(id, &raws, &images) } else { Some(id) });
                match mapped.collect::<Option<Vec<PhotoId>>>() {
                    Some(photos) => (self.one_per_file(&photos), true),
                    None => (set, false),
                }
            } else {
                (set, false)
            };
            let native_image = !rewritten && upgraded.iter().any(|id| self.is_image_kind(*id));
            // (two images of one shot are no bracket: its raw stays among the unstacked photos)
            if upgraded.len() >= 2 {
                tagged.push((upgraded, native_image));
            }
        }
        let mut sets_of: HashMap<PhotoId, Vec<usize>> = HashMap::new();
        for (i, (set, _)) in tagged.iter().enumerate() {
            set.iter().for_each(|id| sets_of.entry(*id).or_default().push(i));
        }
        // (of two equal sets a natively image-bearing one stays before a rewritten one, else the first stays)
        let within = |(i, (set, native)): (usize, &(Vec<PhotoId>, bool)), j: usize| {
            tagged.get(j).is_some_and(|(other, other_native)| {
                (other.len(), *other_native, i) > (set.len(), *native, j) && set.iter().all(|id| other.contains(id))
            })
        };
        let kept: Vec<(Vec<PhotoId>, bool)> = tagged
            .iter()
            .enumerate()
            .filter(|x| !x.1.0.first().and_then(|id| sets_of.get(id)).is_some_and(|others| others.iter().any(|j| within(*x, *j))))
            .map(|(_, item)| item.clone())
            .collect();
        *sets = self.dedup_stacked_shots(kept);
    }

    /// Resolve shots and files shared across stacked sets: sets that natively stayed with images keep their shots before
    /// pure-raw (or rewritten-from-raw) sets (and earlier sets before later ones within each group), so a raw in another
    /// stack doesn't reuse a shot already merged as its JPEG or steal a JPEG from an image stack, whichever order the
    /// stacks were selected in. Any set that falls below two frames is dropped (without claiming its remaining frame),
    /// and surviving sets keep their original order.
    fn dedup_stacked_shots(&self, sets: Vec<(Vec<PhotoId>, bool)>) -> Vec<Vec<PhotoId>> {
        let mut order: Vec<usize> = sets.iter().enumerate().filter(|(_, (_, native))| *native).map(|(i, _)| i).collect();
        order.extend(sets.iter().enumerate().filter(|(_, (_, native))| !*native).map(|(i, _)| i));
        let mut out: Vec<Option<Vec<PhotoId>>> = vec![None; sets.len()];
        let mut claimed_ids: HashSet<PhotoId> = HashSet::new();
        let mut claimed_files: HashSet<&str> = HashSet::new();
        let mut claimed_raw_shots: HashSet<(String, String)> = HashSet::new();
        let mut claimed_image_shots: HashSet<(String, String)> = HashSet::new();
        for i in order {
            let Some((set, _)) = sets.get(i) else { continue };
            let trimmed: Vec<PhotoId> = set
                .iter()
                .copied()
                .filter(|&id| {
                    if claimed_ids.contains(&id) || self.file_of(id).is_some_and(|path| claimed_files.contains(path)) {
                        return false;
                    }
                    let Some(shot) = self.file_of(id).and_then(shot_of) else { return true };
                    match self.photos.get(&id).map(|p| p.kind) {
                        Some(MediaKind::Raw) => !claimed_raw_shots.contains(&shot) && !claimed_image_shots.contains(&shot),
                        Some(MediaKind::Image) => !claimed_raw_shots.contains(&shot),
                        _ => true,
                    }
                })
                .collect();
            if trimmed.len() < 2 {
                continue;
            }
            for &id in &trimmed {
                claimed_ids.insert(id);
                if let Some(path) = self.file_of(id) {
                    claimed_files.insert(path);
                    if let Some(shot) = shot_of(path) {
                        if self.is_raw_kind(id) {
                            claimed_raw_shots.insert(shot);
                        } else if self.is_image_kind(id) {
                            claimed_image_shots.insert(shot);
                        }
                    }
                }
            }
            if let Some(slot) = out.get_mut(i) {
                *slot = Some(trimmed);
            }
        }
        out.into_iter().flatten().collect()
    }

    /// The bracket sets among unstacked photos, in capture order. The photos' own brackets come first, looked for without
    /// any virtual copy. A copy then stands in for a photo that is in none of them (its capture time was changed, or it
    /// isn't selected): it may join a bracket or make one with other photos, but not split a bracket or bridge two.
    fn loose_sets(&self, mut timed: Vec<Timed<'_>>) -> Vec<Vec<PhotoId>> {
        let ids: Vec<PhotoId> = timed.iter().map(|x| x.2).collect();
        let order: HashMap<PhotoId, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        let photos: HashSet<PhotoId> = self.one_per_file(&ids).into_iter().filter(|id| !self.is_copy(*id)).collect();
        let own = self.capture_sets(timed.iter().copied().filter(|x| photos.contains(&x.2)).collect());
        let owner: HashMap<PhotoId, &Vec<PhotoId>> = own.iter().flat_map(|set| set.iter().map(move |id| (*id, set))).collect();
        // it holds one of the photos' own brackets whole, or no part of any
        let keeps_own = |set: &Vec<PhotoId>| {
            let owners: Vec<_> = set.iter().filter_map(|id| owner.get(id)).collect();
            owners.first().is_none_or(|own| own.len() == owners.len() && owners.iter().all(|o| std::ptr::eq(**o, **own)))
        };
        let framed = self.files_of(&own);
        timed.retain(|x| owner.contains_key(&x.2) || self.file_of(x.2).is_none_or(|path| !framed.contains(path)));
        let mut sets = self.capture_sets(timed.clone());
        sets.retain(keeps_own);
        let used: HashSet<PhotoId> = sets.iter().flatten().copied().collect();
        sets.extend(own.iter().filter(|set| !set.iter().any(|id| used.contains(id))).cloned());
        // what a set turned down above leaves over
        let used: HashSet<PhotoId> = sets.iter().flatten().copied().collect();
        let framed = self.files_of(&sets);
        timed.retain(|x| !used.contains(&x.2) && self.file_of(x.2).is_none_or(|path| !framed.contains(path)));
        sets.extend(self.capture_sets(timed));
        sets.sort_by_key(|set| set.first().and_then(|id| order.get(id)).copied());
        sets
    }

    /// The bracket sets among `timed`. A file is one frame of one set, however many photos of it there are: what one set
    /// has is left out of the next.
    fn capture_sets(&self, timed: Vec<Timed<'_>>) -> Vec<Vec<PhotoId>> {
        let mut sets = Vec::new();
        let mut framed: HashSet<&str> = HashSet::new();
        for mut run in capture_runs(timed) {
            loop {
                run.retain(|x| self.file_of(x.2).is_none_or(|path| !framed.contains(path)));
                let Some(set) = self.first_set(&run) else { break };
                framed.extend(set.iter().filter_map(|x| self.file_of(x.2)));
                let taken: HashSet<PhotoId> = set.iter().map(|x| x.2).collect();
                run.retain(|x| !taken.contains(&x.2));
                sets.push(set.iter().map(|x| x.2).collect());
            }
        }
        sets
    }

    /// The first bracket set in `run`, one frame per file. Where photos of one file have different exposures and none of
    /// the usual choices makes a bracket, each two photos far enough apart in exposure are tried as their files' frames.
    fn first_set<'a>(&self, run: &[Timed<'a>]) -> Option<Vec<Timed<'a>>> {
        if let Some(set) = self.usual_set(run) {
            return Some(set);
        }
        // the photos of a file, one of each time and exposure
        let mut variants: HashMap<&str, Vec<Timed<'a>>> = HashMap::new();
        for x in run {
            if let Some(file) = self.file_of(x.2) {
                let of_file = variants.entry(file).or_default();
                if !of_file.iter().any(|y| (y.0, y.3, y.4) == (x.0, x.3, x.4)) {
                    of_file.push(*x);
                }
            }
        }
        // (two photos that are the only exposures of their files have been tried)
        let varied = |x: &Timed<'a>| self.file_of(x.2).and_then(|f| variants.get(f)).is_some_and(|of_file| of_file.iter().any(|y| y.4 != x.4));
        let kept = |x: &Timed<'a>| self.file_of(x.2).is_none_or(|f| variants.get(f).is_some_and(|of_file| of_file.iter().any(|y| y.2 == x.2)));
        let tried: Vec<Timed<'a>> = run.iter().copied().filter(kept).collect();
        tried.iter().filter(|p| varied(p)).find_map(|p| {
            tried.iter().filter(|q| (p.4 - q.4).abs() >= MIN_BRACKET_EV && self.file_of(p.2) != self.file_of(q.2)).find_map(|q| {
                let fixed = [p.2, q.2];
                let files = fixed.map(|id| self.file_of(id));
                let others = |x: &Timed<'a>| fixed.contains(&x.2) || self.file_of(x.2).is_none() || !files.contains(&self.file_of(x.2));
                self.usual_set(&run.iter().copied().filter(others).collect::<Vec<_>>())
            })
        })
    }

    /// The first bracket set in `run` with the photos of each file that reach furthest, or the first of them where those
    /// do as well. Without photos of one file this is all of `run`.
    fn usual_set<'a>(&self, run: &[Timed<'a>]) -> Option<Vec<Timed<'a>>> {
        let mut start = 0;
        // (a burst at one exposure has no set, however its copies are picked)
        while let Some(rest) = run.get(start..).filter(|rest| spans_exposures(rest)) {
            let mut set: Vec<Timed<'a>> = Vec::new();
            let mut files = HashSet::new();
            let (mut twins, mut end) = (false, run.len());
            for (i, x) in rest.iter().enumerate() {
                let file = self.file_of(x.2);
                if file.is_some_and(|f| !files.insert(f)) {
                    twins = true;
                    // the later one reaches further: it takes the place, unless the frames would then be apart
                    let mut later: Vec<Timed<'a>> = set.iter().copied().filter(|y| self.file_of(y.2) != file).collect();
                    later.push(*x);
                    if in_one_run(&later) {
                        set = later;
                    }
                } else if set.last().is_none_or(|l| follows(l, x)) {
                    set.push(*x);
                } else {
                    end = start + i;
                    break;
                }
            }
            if twins {
                // a photo rather than its copy, and the first copy rather than a later one, where they do as well
                let of_set: Vec<Timed<'a>> = run.iter().copied().filter(|x| self.file_of(x.2).is_some_and(|f| files.contains(f))).collect();
                let best: HashSet<PhotoId> = self.one_per_file(&of_set.iter().map(|x| x.2).collect::<Vec<_>>()).into_iter().collect();
                let best: Vec<Timed<'a>> = of_set.into_iter().filter(|x| best.contains(&x.2)).collect();
                if best.len() == set.len() && is_bracket(&best) {
                    return Some(best);
                }
            }
            if is_bracket(&set) {
                return Some(set);
            }
            start = if twins { start + 1 } else { end };
        }
        None
    }

    fn is_copy(&self, id: PhotoId) -> bool {
        self.photos.get(&id).is_some_and(|p| p.copy_of.is_some())
    }

    /// A decodable raw not in Recently Deleted: a deleted or [`crate::Photo::preview_only`] raw leaves its shot to the
    /// image beside it.
    fn is_raw(&self, id: PhotoId) -> bool {
        self.photos.get(&id).is_some_and(|p| p.develops_raw() && !p.deleted)
    }

    /// Any raw record, including one in Recently Deleted or marked [`crate::Photo::preview_only`].
    fn is_raw_kind(&self, id: PhotoId) -> bool {
        self.photos.get(&id).is_some_and(|p| p.kind == MediaKind::Raw)
    }

    /// A raw that cannot be merged as a raw: in Recently Deleted or marked [`crate::Photo::preview_only`].
    fn is_unusable_raw(&self, id: PhotoId) -> bool {
        self.photos.get(&id).is_some_and(|p| p.kind == MediaKind::Raw && (!p.develops_raw() || p.deleted))
    }

    /// Any rendered image record (JPEG, TIFF, PNG…).
    fn is_image_kind(&self, id: PhotoId) -> bool {
        self.photos.get(&id).is_some_and(|p| p.kind == MediaKind::Image)
    }

    /// A rendered image (JPEG, TIFF, PNG…) not in Recently Deleted.
    fn is_live_image(&self, id: PhotoId) -> bool {
        self.photos.get(&id).is_some_and(|p| p.kind == MediaKind::Image && !p.deleted)
    }

    /// Preference rank of a raw or image within a shot (lower wins): live before Recently Deleted, and within each:
    /// usable raw (`develops_raw`), then rendered image, then `preview_only` raw. `None` for non-photo kinds (videos).
    fn shot_rank(&self, id: PhotoId) -> Option<(bool, u8)> {
        let p = self.photos.get(&id)?;
        let tier = match p.kind {
            MediaKind::Raw if p.develops_raw() => 0,
            MediaKind::Image => 1,
            MediaKind::Raw => 2,
            MediaKind::Video => return None,
        };
        Some((p.deleted, tier))
    }

    /// The best [`Catalog::shot_rank`] present among `ids` for each shot ([`shot_of`]).
    fn best_shot_ranks<'a>(&self, ids: impl IntoIterator<Item = &'a PhotoId>) -> HashMap<(String, String), (bool, u8)> {
        let mut best: HashMap<(String, String), (bool, u8)> = HashMap::new();
        for &id in ids {
            if let (Some(rank), Some(shot)) = (self.shot_rank(id), self.file_of(id).and_then(shot_of)) {
                best.entry(shot).and_modify(|b| *b = (*b).min(rank)).or_insert(rank);
            }
        }
        best
    }

    /// Whether `id` matches the best rank in `best` for its shot (or isn't ranked / has no shot).
    fn keeps_shot_rank(&self, id: PhotoId, best: &HashMap<(String, String), (bool, u8)>) -> bool {
        match (self.shot_rank(id), self.file_of(id).and_then(shot_of)) {
            (Some(rank), Some(shot)) => best.get(&shot) == Some(&rank),
            _ => true,
        }
    }

    /// The usable raws among `ids` by the shot ([`shot_of`]) they are of, the first one of each.
    fn raw_shots<'a>(&self, ids: impl IntoIterator<Item = &'a PhotoId>) -> ShotMap {
        let mut raws = HashMap::new();
        for id in ids.into_iter().filter(|id| self.is_raw(**id)) {
            if let Some(shot) = self.file_of(*id).and_then(shot_of) {
                raws.entry(shot).or_insert(*id);
            }
        }
        raws
    }

    /// The non-deleted images among `ids` by the shot ([`shot_of`]) they are of, the first one of each.
    fn image_shots<'a>(&self, ids: impl IntoIterator<Item = &'a PhotoId>) -> ShotMap {
        let mut images = HashMap::new();
        for id in ids.into_iter().filter(|id| self.is_live_image(**id)) {
            if let Some(shot) = self.file_of(*id).and_then(shot_of) {
                images.entry(shot).or_insert(*id);
            }
        }
        images
    }

    /// The usable raw in `raws` that replaces `id` (an image or unusable raw of the same shot).
    fn usable_raw_for(&self, id: PhotoId, raws: &ShotMap) -> Option<PhotoId> {
        let replaceable = self.is_image_kind(id) || self.is_unusable_raw(id);
        raws.get(&replaceable.then(|| self.file_of(id).and_then(shot_of)).flatten()?).copied()
    }

    /// The one of `images` that photo `id` is an unusable raw beside.
    fn image_beside(&self, id: PhotoId, images: &ShotMap) -> Option<PhotoId> {
        images.get(&self.is_unusable_raw(id).then(|| self.file_of(id).and_then(shot_of)).flatten()?).copied()
    }

    /// The usable raw in `raws`, else live image in `images`, that replaces an unusable raw `id`.
    fn upgrade_raw(&self, id: PhotoId, raws: &ShotMap, images: &ShotMap) -> Option<PhotoId> {
        self.usable_raw_for(id, raws).or_else(|| self.image_beside(id, images))
    }

    /// The files the photos of `sets` are of.
    fn files_of(&self, sets: &[Vec<PhotoId>]) -> HashSet<&str> {
        sets.iter().flatten().filter_map(|id| self.file_of(*id)).collect()
    }

    /// The file photo `id` is of.
    fn file_of(&self, id: PhotoId) -> Option<&str> {
        match &self.photos.get(&id)?.source {
            Source::File { path } => Some(path),
            _ => None,
        }
    }
}

/// What a raw and the JPEG beside it have in common: their folder ([`crate::query::folder_key`]) and their file name (it
/// may hold a backslash, except on Windows; so may a folder's) without its extension, in lower case.
fn shot_of(path: &str) -> Option<(String, String)> {
    let (folder, name) = path.split_at(path.rfind(std::path::is_separator).map_or(0, |i| i + 1));
    let (stem, _) = name.rsplit_once('.')?;
    // `folder_key` reads a backslash as a separator; off Windows it is a letter of a name (a path has no NUL to mix up)
    let folder = if cfg!(windows) { folder.to_string() } else { folder.replace('\\', "\0") };
    Some((crate::query::folder_key(&folder), stem.to_lowercase()))
}

/// Shots ([`shot_of`]) mapped to a representative photo of each.
type ShotMap = HashMap<(String, String), PhotoId>;

/// A photo in a capture run: capture second, file name, id, shutter seconds, EV.
type Timed<'a> = (i64, &'a str, PhotoId, f64, f64);

/// The exposures of a bracket are at least this far apart.
const MIN_BRACKET_EV: f64 = 0.5;

/// Whether `x` starts within about a second of the end of `last`.
fn follows(last: &Timed<'_>, x: &Timed<'_>) -> bool {
    (x.0 - last.0) as f64 <= last.3.ceil() + 1.0
}

fn in_one_run(timed: &[Timed<'_>]) -> bool {
    timed.iter().zip(timed.iter().skip(1)).all(|(a, b)| follows(a, b))
}

/// Whether the exposures of `timed` are at least half a stop apart (so there are two at least).
fn spans_exposures(timed: &[Timed<'_>]) -> bool {
    let (lo, hi) = timed.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(x.4), hi.max(x.4)));
    hi - lo >= MIN_BRACKET_EV
}

/// Whether `timed` is a bracket: one run at exposures at least half a stop apart.
fn is_bracket(timed: &[Timed<'_>]) -> bool {
    spans_exposures(timed) && in_one_run(timed)
}

/// Photos in capture order as runs, each photo starting within about a second of the previous one's end.
fn capture_runs(timed: Vec<Timed<'_>>) -> Vec<Vec<Timed<'_>>> {
    let mut runs: Vec<Vec<Timed<'_>>> = Vec::new();
    for x in timed {
        match runs.last_mut() {
            Some(r) if r.last().is_some_and(|l| follows(l, &x)) => r.push(x),
            _ => runs.push(vec![x]),
        }
    }
    runs
}

/// Seconds since 1970-01-01 for an ISO 8601 local time (`2026-04-01T10:00:00`, `2026-04-01 10:00`,
/// `2026-04-01`; fractions and zone suffixes are ignored). `None` if it doesn't parse.
pub fn iso_seconds(s: &str) -> Option<i64> {
    let s = s.trim();
    let num = |a: usize, b: usize| -> Option<i64> { s.get(a..b).filter(|x| x.bytes().all(|c| c.is_ascii_digit())).and_then(|x| x.parse().ok()) };
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm, ss) =
        if s.len() >= 16 { (num(11, 13)?, num(14, 16)?, if s.get(16..17) == Some(":") { num(17, 19).unwrap_or(0) } else { 0 }) } else { (0, 0, 0) };
    if hh >= 24 || mm >= 60 || ss >= 60 {
        return None;
    }
    // Days since 1970-01-01 (proleptic Gregorian). A day past the month's length rolls over the
    // way the old Hinnant arithmetic did (e.g. 2026-02-30 → 2026-03-02), which `normalize_iso`
    // relies on to reject impossible dates.
    let first = chrono::NaiveDate::from_ymd_opt(i32::try_from(y).ok()?, u32::try_from(m).ok()?, 1)?;
    let date = first.checked_add_days(chrono::Days::new(u64::try_from(d - 1).ok()?))?;
    let days = (date - chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?).num_days();
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Photo, Source};

    fn cat(n: usize, times: &[&str]) -> (Catalog, Vec<PhotoId>) {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for i in 0..n {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
            p.captured = times.get(i).map(|t| t.to_string());
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        (c, ids)
    }

    #[test]
    fn auto_stack_keeps_a_burst_in_file_order() {
        let mut c = Catalog::new();
        let mut by_name = Vec::new();
        for (n, name) in ["DSC_0001.ARW", "dsc_0002.ARW", "DSC_0003.ARW"].iter().enumerate() {
            let id = PhotoId(1000 - n as u64);
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "ARW", 60, 40, "2026-01-01T00:00:00");
            p.captured = Some("2026-04-01T10:00:00".into());
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            by_name.push(id);
        }
        let groups = c.auto_stack_groups(&[by_name[2], by_name[0], by_name[1]], 1.0);
        assert_eq!(groups, vec![by_name.clone()]);
        assert_eq!(groups[0][0], by_name[0], "the first file is the stack's cover");
    }

    /// A camera's file names start over after 9999, also in the middle of a burst.
    #[test]
    fn auto_stack_follows_the_fractions_of_a_second_when_every_photo_has_one() {
        let stacked = |fractions: [&str; 4]| {
            let mut c = Catalog::new();
            let mut ids = Vec::new();
            for (name, fraction) in ["DSC_9998.NEF", "DSC_9999.NEF", "DSC_0001.NEF", "DSC_0002.NEF"].into_iter().zip(fractions) {
                let id = c.alloc_photo_id();
                let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "NEF", 60, 40, "2026-01-01T00:00:00");
                p.captured = Some(format!("2026-04-01T10:00:00{fraction}"));
                c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
                ids.push(id);
            }
            (c.auto_stack_groups(&ids, 1.0), ids)
        };
        let (groups, ids) = stacked([".10", ".21", ".32", ".43"]);
        assert_eq!(groups, vec![ids], "in capture order, the first shot on top");
        // one time written in two ways is a tie, for the names to decide
        let (groups, ids) = stacked([".0", ".3", ".10", ".1"]);
        assert_eq!(groups, vec![vec![ids[0], ids[2], ids[3], ids[1]]]);
        // one without a fraction can't be placed among the others: the names decide, as before
        let (groups, ids) = stacked([".10", ".21", "", ".43"]);
        assert_eq!(groups, vec![vec![ids[2], ids[3], ids[0], ids[1]]]);
    }

    #[test]
    fn iso_seconds_parses() {
        assert_eq!(iso_seconds("1970-01-01T00:00:00"), Some(0));
        assert_eq!(iso_seconds("1970-01-02"), Some(86_400));
        assert_eq!(iso_seconds("2026-04-01T10:00:05.123+02:00").unwrap() - iso_seconds("2026-04-01T10:00:00").unwrap(), 5);
        assert_eq!(iso_seconds("2024-03-01").unwrap() - iso_seconds("2024-02-28").unwrap(), 2 * 86_400, "leap year");
        assert_eq!(iso_seconds("2000-01-01T00:00:00"), Some(946_684_800));
        assert_eq!(iso_seconds("garbage"), None);
    }

    /// A large selection keeps photo and stack deduplication linear in the candidates visited.
    #[test]
    fn a_large_group_is_gathered_once_each_in_order() {
        const N: usize = 200_000;
        let mut c = Catalog::new();
        let add = |i: usize| Op::AddPhoto {
            photo: Box::new(Photo::new(PhotoId(i as u64 + 1), Source::Demo { scene: 1 }, "a.jpg", "JPEG", 60, 40, "2026-01-01T00:00:00")),
        };
        c.apply(Op::Batch { ops: (0..N).map(add).collect() }).unwrap();
        let ids: Vec<PhotoId> = (1..=N as u64).map(PhotoId).collect();
        // every pair is a stack, and only each pair's first photo is picked (twice)
        let pairs = ids
            .chunks(2)
            .enumerate()
            .map(|(i, pair)| Op::AddStack { stack: Stack { id: StackId(i as u64 + 1), photos: pair.to_vec(), collapsed: true } });
        c.apply(Op::Batch { ops: pairs.collect() }).unwrap();
        let picked: Vec<PhotoId> = ids.iter().copied().step_by(2).collect();
        let members = [picked.clone(), picked.clone()].concat();
        let photo_work = crate::tests::dedup::key_work::<PhotoId>();
        let stack_work = crate::tests::dedup::key_work::<StackId>();
        let op = c.group_ops(picked[0], &members, false).unwrap();
        crate::tests::dedup::assert_work::<PhotoId>(photo_work, 1 + members.len() + ids.len());
        crate::tests::dedup::assert_work::<StackId>(stack_work, picked.len());
        c.apply(op).unwrap();
        assert_eq!(c.stacks().count(), 1);
        let photos = &c.stack_of(picked[0]).unwrap().photos;
        assert_eq!(photos.len(), N);
        assert_eq!(photos[..picked.len()], picked[..], "the picked photos first, in order");
        assert!(photos[picked.len()..].iter().eq(ids.iter().skip(1).step_by(2)), "then the rest of their stacks, in order");
    }

    #[test]
    fn group_merge_set_top_remove_and_arrange() {
        let (mut c, ids) = cat(6, &[]);
        let [a, b, x, d, e, f] = ids[..] else { panic!("six ids") };
        let op = c.group_ops(b, &[a, b, x], false).unwrap();
        let inv = c.apply(op).unwrap();
        let s = c.stack_of(a).unwrap().clone();
        assert_eq!(s.photos, vec![b, a, x]);
        // query order a b x d e f → stack shown where its first member appears, in stack order
        assert_eq!(c.arrange_stacks(&ids), vec![b, a, x, d, e, f]);
        // collapse: only the top
        let ops = c.set_collapsed_ops(&[s.id], true);
        c.apply(Op::Batch { ops }).unwrap();
        assert_eq!(c.arrange_stacks(&ids), vec![b, d, e, f]);
        // filtered-out top: first visible member stands in
        assert_eq!(c.arrange_stacks(&[x, d, a]), vec![a, d]);
        // grouping with another stack merges both
        let op = c.group_ops(d, &[e], false).unwrap();
        c.apply(op).unwrap();
        let op = c.group_ops(f, &[a, e], true).unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.stacks().count(), 1);
        assert_eq!(c.stack_of(f).unwrap().photos, vec![f, a, e, b, x, d]);
        // set top, remove from stack, ungroup
        c.apply(c.set_top_ops(x).unwrap()).unwrap();
        assert_eq!(c.stack_of(f).unwrap().top(), x);
        assert!(c.set_top_ops(x).is_none());
        c.apply(Op::Batch { ops: c.remove_from_stacks_ops(&[x, a, e, b]) }).unwrap();
        assert_eq!(c.stack_of(f).unwrap().photos, vec![f, d]);
        c.apply(Op::Batch { ops: c.remove_from_stacks_ops(&[d]) }).unwrap();
        assert_eq!(c.stacks().count(), 0, "a one-photo stack dissolves");
        // undo everything back to the first group's inverse state
        let (mut c2, _) = cat(6, &[]);
        let op = c2.group_ops(a, &[b], false).unwrap();
        c2.apply(op).unwrap();
        c2.apply(Op::Batch { ops: c2.ungroup_ops(&[b]) }).unwrap();
        assert_eq!(c2.stacks().count(), 0);
        let _ = inv;
    }

    #[test]
    fn stack_validation_and_permanent_delete() {
        let (mut c, ids) = cat(3, &[]);
        let id = c.alloc_stack_id();
        assert!(c.apply(Op::AddStack { stack: Stack { id, photos: vec![ids[0]], collapsed: false } }).is_err(), "one photo");
        assert!(c.apply(Op::AddStack { stack: Stack { id, photos: vec![ids[0], ids[0]], collapsed: false } }).is_err(), "duplicate");
        assert!(c.apply(Op::AddStack { stack: Stack { id, photos: vec![ids[0], PhotoId(99)], collapsed: false } }).is_err(), "missing");
        c.apply(Op::AddStack { stack: Stack { id, photos: vec![ids[0], ids[1]], collapsed: true } }).unwrap();
        let id2 = c.alloc_stack_id();
        assert!(c.apply(Op::AddStack { stack: Stack { id: id2, photos: vec![ids[1], ids[2]], collapsed: false } }).is_err(), "one stack per photo");
        // deleting a member permanently dissolves the 2-photo stack; undo restores it
        let before = c.to_snapshot();
        let inv = c.apply(c.delete_permanently_ops(ids[1])).unwrap();
        assert!(c.stack_of(ids[0]).is_none());
        c.apply(inv).unwrap();
        assert_eq!(c.to_snapshot(), before);
        // snapshot round trip keeps stacks and the id allocator
        let back = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
        assert_eq!(back.stack(id), c.stack(id));
        assert_eq!(back.clone().alloc_stack_id(), c.clone().alloc_stack_id());
    }

    #[test]
    fn bracket_sets_by_time_and_exposure() {
        // (time, shutter, ISO, file name)
        let shots = [
            ("2026-08-01T09:20:36", "1/125", 640, "A1.ARW"), // a handheld bracket
            ("2026-08-01T09:20:36", "1/125", 200, "A2.ARW"),
            ("2026-08-01T09:20:37", "1/125", 2000, "A3.ARW"),
            ("2026-08-01T09:20:37", "", 0, "A3-HDR.dng"),    // an earlier merge of it
            ("2026-08-01T09:20:44", "1/125", 800, "B1.ARW"), // 7 s later: the next bracket
            ("2026-08-01T09:20:44", "1/125", 250, "B2.ARW"),
            ("2026-08-01T09:20:50", "1/1000", 160, "C1.ARW"), // a burst at one exposure
            ("2026-08-01T09:20:50", "1/1000", 160, "C2.ARW"),
            ("2026-06-27T23:34:59", "2", 320, "N1.ARW"), // 2 s night frames, 2.1 s apart
            ("2026-06-27T23:35:01", "2", 100, "N2.ARW"),
            ("2026-06-27T23:35:04", "2", 800, "N3.ARW"),
            ("2026-06-27T23:36:00", "1/40", 250, "S1.ARW"), // stacked by hand: merged whatever its times
            ("2026-06-27T23:39:00", "1/40", 250, "S2.ARW"),
        ];
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for (t, sh, iso, name) in shots {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "ARW", 60, 40, "2026-01-01T00:00:00");
            p.captured = Some(t.into());
            p.meta.shutter = sh.into();
            p.meta.iso = Some(iso);
            p.meta.aperture = Some(5.6);
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let op = c.group_ops(ids[11], &[ids[12]], true).unwrap();
        c.apply(op).unwrap();
        let sets = c.bracket_sets(&ids);
        assert_eq!(sets, vec![vec![ids[11], ids[12]], vec![ids[8], ids[9], ids[10]], vec![ids[0], ids[1], ids[2]], vec![ids[4], ids[5]]]);
        // a stack's merge result on top is left out; a stack selected twice is merged once
        let op = c.stack_with_ops(ids[3], &[ids[0], ids[1], ids[2]]).unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.bracket_sets(&[ids[3], ids[0]]), vec![vec![ids[0], ids[1], ids[2]]]);
    }

    /// A virtual copy shares its photo's file, so it is no second frame: a photo stacked with its copy is not a bracket
    /// set of the two, and it still joins the bracket it was shot in.
    #[test]
    fn a_virtual_copy_is_no_bracket_frame() {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for (i, iso) in [640, 200, 2000].into_iter().enumerate() {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: format!("/p/A{i}.ARW") }, &format!("A{i}.ARW"), "ARW", 60, 40, "2026-01-01T00:00:00");
            p.captured = Some("2026-08-01T09:20:36".into());
            p.meta.shutter = "1/125".into();
            p.meta.iso = Some(iso);
            p.meta.aperture = Some(5.6);
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let copy = c.alloc_photo_id();
        let mut p = (**c.photos.get(&ids[1]).unwrap()).clone();
        p.id = copy;
        p.copy_of = Some(ids[1]);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        // the copy named before its photo: the photo is the one kept, and the photos stay in the order they were in
        assert_eq!(c.one_per_file(&[ids[0], copy, ids[2], ids[1]]), vec![ids[0], ids[2], ids[1]]);
        assert_eq!(c.one_per_file(&[copy, ids[2]]), vec![copy, ids[2]], "a copy alone stands for its file");
        // a photo in Recently Deleted gives way to its copy, which then stands in for it in the bracket
        c.apply(Op::SetDeleted { id: ids[1], deleted: true, deleted_at: None }).unwrap();
        assert_eq!(c.one_per_file(&[ids[1], copy]), vec![copy]);
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, ids[2]]), vec![vec![ids[0], copy, ids[2]]]);
        c.apply(Op::SetDeleted { id: ids[1], deleted: false, deleted_at: None }).unwrap();
        // so does one whose capture time was changed, taking it out of the bracket its copy is still in
        let undo = c.apply(Op::SetCaptured { id: ids[1], captured: Some("2026-08-01T12:00:00".into()) }).unwrap();
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, ids[2]]), vec![vec![ids[0], copy, ids[2]]]);
        c.apply(undo).unwrap();
        // two brackets a few seconds apart stay two, though a copy timed between them bridges the gap
        let at = |c: &mut Catalog, id: PhotoId, s: u32| c.apply(Op::SetCaptured { id, captured: Some(format!("2026-08-01T10:00:0{s}")) }).unwrap();
        let mut later = Vec::new();
        for i in [0, 2] {
            let id = c.alloc_photo_id();
            let mut p = (**c.photos.get(&ids[i]).unwrap()).clone();
            p.id = id;
            p.source = Source::File { path: format!("/p/B{i}.ARW") };
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            later.push(id);
        }
        let undo = [(ids[0], 0), (ids[1], 1), (copy, 3), (later[0], 5), (later[1], 6)].map(|(id, s)| at(&mut c, id, s));
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, later[0], later[1]]), vec![vec![ids[0], ids[1]], later.clone()]);
        for op in undo {
            c.apply(op).unwrap();
        }
        // one bracket stays one, though a copy timed into its first long exposure would end the run there
        let undo = [(ids[0], 0), (ids[1], 5), (copy, 2), (ids[2], 6)].map(|(id, s)| at(&mut c, id, s));
        let mut long = c.photos.get(&ids[0]).unwrap().meta.clone();
        long.shutter = "4".into();
        let shutter = c.apply(Op::SetMeta { id: ids[0], meta: Box::new(long) }).unwrap();
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, ids[2]]), vec![ids.clone()]);
        // nor does the copy of another photo, one that is in no bracket, whether or not that photo is selected too
        let other = c.alloc_photo_id();
        let mut p = (**c.photos.get(&later[0]).unwrap()).clone();
        p.id = other;
        p.copy_of = Some(later[0]);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        at(&mut c, other, 2);
        let noon = Op::SetCaptured { id: later[0], captured: Some("2026-08-01T12:00:00".into()) };
        let noon = c.apply(noon).unwrap();
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], ids[2], later[0], other]), vec![ids.clone()]);
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], ids[2], other]), vec![ids.clone()]);
        // though it is a frame where the photos make no bracket without it
        assert_eq!(c.bracket_sets(&[ids[0], later[0], other]), vec![vec![ids[0], other]]);
        c.apply(noon).unwrap();
        let back = at(&mut c, ids[2], 4);
        let away = c.apply(Op::SetCaptured { id: ids[1], captured: Some("2026-08-01T12:00:00".into()) }).unwrap();
        // a copy of a photo in a stacked bracket stays out of another one
        let stack = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: stack, photos: vec![ids[1], later[0]], collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, ids[2]]), vec![vec![ids[1], later[0]], vec![ids[0], ids[2]]]);
        c.apply(Op::RemoveStack { id: stack }).unwrap();
        for op in [away, back] {
            c.apply(op).unwrap();
        }
        c.apply(shutter).unwrap();
        for op in undo {
            c.apply(op).unwrap();
        }
        let stack = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: stack, photos: vec![ids[1], copy], collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&[ids[1], copy]), Vec::<Vec<PhotoId>>::new());
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, ids[2]]), vec![ids.clone()]);
        // unstacked again, the copy is still the same file
        c.apply(Op::RemoveStack { id: stack }).unwrap();
        assert_eq!(c.bracket_sets(&[ids[0], ids[1], copy, ids[2]]), vec![ids.clone()]);
        // in a real bracket stack it is left out of the set
        let op = c.group_ops(ids[0], &[copy, ids[1], ids[2]], false).unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.bracket_sets(&[ids[0]]), vec![ids]);
    }

    /// A photo of `file` (a raw when it is a NEF) taken at `time`, at a sensitivity of `iso` and otherwise always the same
    /// exposure.
    fn frame(c: &mut Catalog, file: &str, time: &str, iso: u32, copy_of: Option<PhotoId>) -> PhotoId {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/p/{file}") }, file, "ARW", 60, 40, "2026-01-01T00:00:00");
        p.captured = Some(format!("2026-08-01T{time}"));
        p.meta.shutter = "1/125".into();
        p.meta.iso = Some(iso);
        p.meta.aperture = Some(5.6);
        p.copy_of = copy_of;
        if file.ends_with(".NEF") {
            p.kind = MediaKind::Raw;
        }
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    }

    /// Two copies of a photo, each timed beside other photos: the first bracket has the file, and what is left of the
    /// second one is a bracket only if it still spans enough exposure.
    #[test]
    fn copies_of_one_file_make_no_two_brackets() {
        let mut c = Catalog::new();
        let a = frame(&mut c, "A", "10:09:00", 640, None);
        let (copy, b) = (frame(&mut c, "A", "10:00:00", 640, Some(a)), frame(&mut c, "B", "10:00:00", 200, None));
        let (other, d) = (frame(&mut c, "A", "10:01:00", 640, Some(a)), frame(&mut c, "D", "10:01:00", 200, None));
        let e = frame(&mut c, "E", "10:01:00", 1600, None);
        assert_eq!(c.bracket_sets(&[copy, b, other, d]), vec![vec![copy, b]]);
        assert_eq!(c.bracket_sets(&[copy, b, other, d, e]), vec![vec![copy, b], vec![d, e]]);
        assert_eq!(c.bracket_sets(&[other, d]), vec![vec![other, d]], "on its own it is a bracket");
    }

    /// A photo stacked with its copy, each in time for another photo's bracket: the one asked for decides which it is.
    #[test]
    fn a_photo_asked_for_without_its_copy_brings_no_copy_into_a_bracket() {
        let mut c = Catalog::new();
        let a = frame(&mut c, "A", "10:00:00", 640, None);
        let copy = frame(&mut c, "A", "10:01:00", 640, Some(a));
        let (b, d) = (frame(&mut c, "B", "10:00:00", 200, None), frame(&mut c, "D", "10:01:00", 200, None));
        let stack = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: stack, photos: vec![a, copy], collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&[copy, b, d]), vec![vec![copy, d]]);
        assert_eq!(c.bracket_sets(&[a, b, d]), vec![vec![a, b]]);
    }

    /// The first photo of a file can be too early for a bracket that a later one of it is in.
    #[test]
    fn an_earlier_copy_takes_no_later_one_out_of_its_bracket() {
        let mut c = Catalog::new();
        let early = frame(&mut c, "A", "10:00:00", 640, None);
        let late = frame(&mut c, "A", "10:00:02", 640, Some(early));
        let x = frame(&mut c, "X", "10:00:04", 160, None);
        assert_eq!(c.bracket_sets(&[late, x]), vec![vec![late, x]]);
        assert_eq!(c.bracket_sets(&[early, late, x]), vec![vec![late, x]]);
        // also with the other frames a bracket without it, and with one between the two copies
        let y = frame(&mut c, "Y", "10:00:05", 2500, None);
        assert_eq!(c.bracket_sets(&[early, late, x, y]), vec![vec![late, x, y]]);
        let between = frame(&mut c, "B", "10:00:01", 640, None);
        assert_eq!(c.bracket_sets(&[early, between, late, x, y]), vec![vec![between, late, x, y]]);
    }

    /// Of two copies with different exposures written on them, the one that makes the bracket is taken, whichever is first.
    #[test]
    fn the_copy_whose_exposure_makes_the_bracket_is_taken() {
        let mut c = Catalog::new();
        let a = frame(&mut c, "A", "09:00:00", 640, None);
        let (dark, bright) = (frame(&mut c, "A", "10:00:00", 200, Some(a)), frame(&mut c, "A", "10:00:00", 640, Some(a)));
        let (x, y) = (frame(&mut c, "X", "10:00:00", 200, None), frame(&mut c, "Y", "10:00:00", 640, None));
        assert_eq!(c.bracket_sets(&[dark, bright, x]), vec![vec![bright, x]], "the later one");
        assert_eq!(c.bracket_sets(&[dark, bright, y]), vec![vec![dark, y]], "the first one");
        let dark_again = frame(&mut c, "A", "10:00:00", 200, Some(a));
        assert_eq!(c.bracket_sets(&[dark, bright, dark_again, x]), vec![vec![bright, x]], "the one in the middle");
        // two files of which only the middle photos make the bracket
        let b = frame(&mut c, "B", "09:00:00", 200, None);
        let [first, middle, last] = [250, 160, 250].map(|iso| frame(&mut c, "B", "10:00:00", iso, Some(b)));
        let a = [200, 250, 200].map(|iso| frame(&mut c, "A", "10:00:00", iso, Some(a)));
        assert_eq!(c.bracket_sets(&[a[0], a[1], a[2], first, middle, last]), vec![vec![a[1], middle]]);
    }

    /// A raw and the JPEG beside it are one frame, the raw, whether they are unstacked, stacked with each other or only the
    /// raws are in a stack. JPEGs alone are frames.
    #[test]
    fn the_jpeg_beside_a_raw_is_no_bracket_frame() {
        let mut c = Catalog::new();
        let isos = [640, 200, 2000];
        let raws: Vec<_> = (0..3).map(|i| frame(&mut c, &format!("DSC_{i}.NEF"), "10:00:00", isos[i], None)).collect();
        let jpegs: Vec<_> = (0..3).map(|i| frame(&mut c, &format!("dsc_{i}.jpg"), "10:00:00", isos[i], None)).collect();
        let all = [jpegs.clone(), raws.clone()].concat();
        assert_eq!(c.bracket_sets(&all), vec![raws.clone()]);
        assert_eq!(c.bracket_sets(&jpegs), vec![jpegs.clone()]);
        assert_eq!(c.one_per_shot(&[raws[0], jpegs[0], jpegs[1]]), vec![raws[0], jpegs[1]], "the second raw isn't there");
        let pair = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: pair, photos: vec![jpegs[0], raws[0]], collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&[raws[0], jpegs[0]]), Vec::<Vec<PhotoId>>::new());
        assert_eq!(c.bracket_sets(&all), vec![raws.clone()]);
        c.apply(Op::RemoveStack { id: pair }).unwrap();
        let id = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id, photos: raws.clone(), collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&all), vec![raws.clone()]);
        let of_jpegs = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: of_jpegs, photos: jpegs.clone(), collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&all), vec![raws.clone()], "two stacks of the same shots");
        c.apply(Op::RemoveStack { id }).unwrap();
        assert_eq!(c.bracket_sets(&all), vec![raws.clone()], "a stack of the JPEGs only");
        let two = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: two, photos: raws[..2].to_vec(), collapsed: false } }).unwrap();
        let raws_first = [raws.clone(), jpegs.clone()].concat();
        for order in [&all, &raws_first] {
            assert_eq!(c.bracket_sets(order), vec![raws.clone()], "a stack of two of the raws, and one of all the JPEGs");
        }
        assert_eq!(c.bracket_sets(&jpegs), vec![jpegs.clone()], "the raws weren't asked for");
        c.apply(Op::RemoveStack { id: two }).unwrap();
        let without_the_last_raw = [&jpegs[..], &raws[..2]].concat();
        assert_eq!(c.bracket_sets(&without_the_last_raw), vec![jpegs.clone()], "one of the stacked JPEGs has no raw here");
        let copies: Vec<_> = (0..2).map(|i| frame(&mut c, &format!("DSC_{i}.NEF"), "10:00:00", isos[i], Some(raws[i]))).collect();
        let with_copies = [without_the_last_raw, copies].concat();
        assert_eq!(c.bracket_sets(&with_copies), vec![jpegs.clone()], "nor do copies of the raws make a bracket of them");
        c.apply(Op::RemoveStack { id: of_jpegs }).unwrap();
        let tiff = frame(&mut c, "DSC_0.tif", "10:00:00", isos[0], None);
        let of_one_shot = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: of_one_shot, photos: vec![jpegs[0], tiff], collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&[raws[0], jpegs[0]]), Vec::<Vec<PhotoId>>::new(), "two images of one shot");
        assert_eq!(c.bracket_sets(&all), vec![raws], "its raw is still a frame of the bracket");
    }

    /// A raw whose sensor data can't be decoded (`preview_only`) neither replaces a stacked JPEG bracket nor drops the
    /// decodable JPEG beside it.
    #[test]
    fn preview_only_raw_leaves_its_shot_to_the_jpeg_beside_it() {
        let mut c = Catalog::new();
        let mut orf = |file: &str, iso: u32| {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: format!("/p/{file}") }, file, "ORF", 60, 40, "2026-01-01T00:00:00");
            p.kind = MediaKind::Raw;
            p.captured = Some("2026-08-01T10:00:00".into());
            p.meta.shutter = "1/125".into();
            p.meta.iso = Some(iso);
            p.meta.aperture = Some(5.6);
            p.set_preview_only(Some("compressed ORF".into()));
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            id
        };
        let (orf_a, orf_b) = (orf("A.orf", 640), orf("B.orf", 200));
        let (jpg_a, jpg_b) = (frame(&mut c, "A.jpg", "10:00:00", 640, None), frame(&mut c, "B.jpg", "10:00:00", 200, None));
        // selecting preview-only raws beside their JPEGs keeps the decodable JPEGs, not the undecodable raws
        assert_eq!(c.one_per_shot(&[orf_a, jpg_a, orf_b, jpg_b]), vec![jpg_a, jpg_b]);
        assert_eq!(c.bracket_sets(&[orf_a, jpg_a, orf_b, jpg_b]), vec![vec![jpg_a, jpg_b]]);
        // without JPEGs, the preview-only raws stay as selected
        assert_eq!(c.one_per_shot(&[orf_a, orf_b]), vec![orf_a, orf_b]);
        // a stacked JPEG bracket beside unstacked preview-only raws stays merged as its JPEGs
        let stack = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: stack, photos: vec![jpg_a, jpg_b], collapsed: false } }).unwrap();
        assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, orf_b]), vec![vec![jpg_a, jpg_b]]);
        assert_eq!(c.bracket_sets(&[orf_a, orf_b, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b]]);
    }

    /// Two stacked brackets that share a shot (a JPEG stack that stays JPEG because another shot has no raw, and a raw
    /// stack containing that shot's raw) merge the shared shot once, in either selection order: the raw stack drops the
    /// shared shot and survives only if at least two frames remain.
    #[test]
    fn shared_shot_across_stacked_brackets_is_merged_once() {
        let mut c = Catalog::new();
        let jpg_a = frame(&mut c, "A.jpg", "10:00:00", 640, None);
        let jpg_b = frame(&mut c, "B.jpg", "10:00:00", 200, None);
        let raw_a = frame(&mut c, "A.NEF", "10:00:00", 640, None);
        let raw_c = frame(&mut c, "C.NEF", "10:00:00", 2000, None);
        let raw_d = frame(&mut c, "D.NEF", "10:00:00", 100, None);
        let jpg_stack = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: jpg_stack, photos: vec![jpg_a, jpg_b], collapsed: false } }).unwrap();
        let raw_stack = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: raw_stack, photos: vec![raw_a, raw_c], collapsed: false } }).unwrap();
        // [A.jpg, B.jpg] + [A.NEF, C.NEF] with no B.NEF: raw stack falls below two frames and is dropped in both orders
        assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, raw_a, raw_c]), vec![vec![jpg_a, jpg_b]]);
        assert_eq!(c.bracket_sets(&[raw_a, raw_c, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b]]);
        // [A.jpg, B.jpg] + [A.NEF, C.NEF, D.NEF] with no B.NEF: raw stack drops A.NEF and survives as [C.NEF, D.NEF]
        c.apply(Op::SetStack { id: raw_stack, photos: vec![raw_a, raw_c, raw_d], collapsed: false }).unwrap();
        assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, raw_a, raw_c, raw_d]), vec![vec![jpg_a, jpg_b], vec![raw_c, raw_d]]);
        assert_eq!(c.bracket_sets(&[raw_a, raw_c, raw_d, jpg_a, jpg_b]), vec![vec![raw_c, raw_d], vec![jpg_a, jpg_b]]);
    }

    fn shot_frame(c: &mut Catalog, file: &str, iso: u32, kind: MediaKind, preview_only: bool, deleted: bool) -> PhotoId {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/p/{file}") }, file, "RAW", 60, 40, "2026-01-01T00:00:00");
        p.kind = kind;
        p.captured = Some("2026-08-01T10:00:00".into());
        p.meta.shutter = "1/125".into();
        p.meta.iso = Some(iso);
        p.meta.aperture = Some(5.6);
        p.deleted = deleted;
        if preview_only {
            p.set_preview_only(Some("compressed ORF".into()));
        }
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    }

    /// `one_per_shot` ranks all live/deleted × usable-raw/image/preview-only-raw pairs cleanly while keeping distinct
    /// same-tier images (such as a JPEG and a TIFF) when no higher-ranked raw is present.
    #[test]
    fn one_per_shot_ranks_live_and_deleted_raws_and_images() {
        let mut c = Catalog::new();
        let live_raw = shot_frame(&mut c, "A.NEF", 640, MediaKind::Raw, false, false);
        let live_orf = shot_frame(&mut c, "A.orf", 640, MediaKind::Raw, true, false);
        let live_jpg = shot_frame(&mut c, "A.jpg", 640, MediaKind::Image, false, false);
        let live_tif = shot_frame(&mut c, "A.tif", 640, MediaKind::Image, false, false);
        let del_raw = shot_frame(&mut c, "B.NEF", 640, MediaKind::Raw, false, true);
        let del_orf = shot_frame(&mut c, "B.orf", 640, MediaKind::Raw, true, true);
        let del_jpg = shot_frame(&mut c, "B.jpg", 640, MediaKind::Image, false, true);
        let live_jpg_b = shot_frame(&mut c, "B.png", 640, MediaKind::Image, false, false);
        let del_jpg_a = shot_frame(&mut c, "A.png", 640, MediaKind::Image, false, true);
        // all 8 (live/deleted × usable/preview-only raw) vs (live/deleted image) combinations
        assert_eq!(c.one_per_shot(&[live_raw, live_jpg]), vec![live_raw]);
        assert_eq!(c.one_per_shot(&[live_raw, del_jpg_a]), vec![live_raw]);
        assert_eq!(c.one_per_shot(&[live_orf, live_jpg]), vec![live_jpg]);
        assert_eq!(c.one_per_shot(&[live_orf, del_jpg_a]), vec![live_orf]);
        assert_eq!(c.one_per_shot(&[del_raw, live_jpg_b]), vec![live_jpg_b]);
        assert_eq!(c.one_per_shot(&[del_raw, del_jpg]), vec![del_raw]);
        assert_eq!(c.one_per_shot(&[del_orf, live_jpg_b]), vec![live_jpg_b]);
        assert_eq!(c.one_per_shot(&[del_orf, del_jpg]), vec![del_jpg]);
        // distinct same-tier images stay; usable raw beats preview-only raw
        assert_eq!(c.one_per_shot(&[live_jpg, live_tif]), vec![live_jpg, live_tif]);
        assert_eq!(c.one_per_shot(&[live_raw, live_orf]), vec![live_raw]);
    }

    /// An unusable-raw stack (`preview_only` or deleted) upgrades to usable raws when available, never duplicates a
    /// shot into a loose JPEG bracket when it stays unusable, and never steals a JPEG from an image stack in either
    /// selection order.
    #[test]
    fn unusable_raw_stacks_upgrade_and_respect_shared_shots_in_both_orders() {
        // 1. Unusable-raw stack stays unusable (no B.jpg): loose [A.jpg, C.jpg] must not reuse shot A
        {
            let mut c = Catalog::new();
            let orf_a = shot_frame(&mut c, "A.orf", 640, MediaKind::Raw, true, false);
            let orf_b = shot_frame(&mut c, "B.orf", 200, MediaKind::Raw, true, false);
            let jpg_a = shot_frame(&mut c, "A.jpg", 640, MediaKind::Image, false, false);
            let jpg_c = shot_frame(&mut c, "C.jpg", 2000, MediaKind::Image, false, false);
            let st = c.alloc_stack_id();
            c.apply(Op::AddStack { stack: Stack { id: st, photos: vec![orf_a, orf_b], collapsed: false } }).unwrap();
            assert_eq!(c.bracket_sets(&[orf_a, orf_b, jpg_a, jpg_c]), vec![vec![orf_a, orf_b]]);

            let del_a = shot_frame(&mut c, "D.NEF", 640, MediaKind::Raw, false, true);
            let del_b = shot_frame(&mut c, "E.NEF", 200, MediaKind::Raw, false, true);
            let jpg_d = shot_frame(&mut c, "D.jpg", 640, MediaKind::Image, false, false);
            let jpg_f = shot_frame(&mut c, "F.jpg", 2000, MediaKind::Image, false, false);
            let st2 = c.alloc_stack_id();
            c.apply(Op::AddStack { stack: Stack { id: st2, photos: vec![del_a, del_b], collapsed: false } }).unwrap();
            assert_eq!(c.bracket_sets(&[del_a, del_b, jpg_d, jpg_f]), vec![vec![del_a, del_b]]);
        }
        // 2a. Preview-only raw stack upgrades to loose usable raws of the same shots
        {
            let mut c = Catalog::new();
            let orf_a = shot_frame(&mut c, "A.orf", 640, MediaKind::Raw, true, false);
            let orf_b = shot_frame(&mut c, "B.orf", 200, MediaKind::Raw, true, false);
            let dng_a = shot_frame(&mut c, "A.dng", 640, MediaKind::Raw, false, false);
            let dng_b = shot_frame(&mut c, "B.dng", 200, MediaKind::Raw, false, false);
            let st = c.alloc_stack_id();
            c.apply(Op::AddStack { stack: Stack { id: st, photos: vec![orf_a, orf_b], collapsed: false } }).unwrap();
            assert_eq!(c.bracket_sets(&[orf_a, orf_b, dng_a, dng_b]), vec![vec![dng_a, dng_b]]);
        }
        // 2b. Stack with a deleted raw upgrades to its live virtual copy (not deleted raw or JPEG)
        {
            let mut c = Catalog::new();
            let del_a = shot_frame(&mut c, "A.NEF", 640, MediaKind::Raw, false, true);
            let raw_b = shot_frame(&mut c, "B.NEF", 200, MediaKind::Raw, false, false);
            let copy_a = frame(&mut c, "A.NEF", "10:00:00", 640, Some(del_a));
            let jpg_a = shot_frame(&mut c, "A.jpg", 640, MediaKind::Image, false, false);
            let st = c.alloc_stack_id();
            c.apply(Op::AddStack { stack: Stack { id: st, photos: vec![del_a, raw_b], collapsed: false } }).unwrap();
            assert_eq!(c.bracket_sets(&[del_a, raw_b, copy_a, jpg_a]), vec![vec![copy_a, raw_b]]);
        }
        // 3. Unusable-raw stack overlapping a JPEG stack is order-independent
        {
            let mut c = Catalog::new();
            let jpg_a = shot_frame(&mut c, "A.jpg", 640, MediaKind::Image, false, false);
            let jpg_b = shot_frame(&mut c, "B.jpg", 200, MediaKind::Image, false, false);
            let orf_a = shot_frame(&mut c, "A.orf", 640, MediaKind::Raw, true, false);
            let orf_b = shot_frame(&mut c, "B.orf", 200, MediaKind::Raw, true, false);
            let raw_c = shot_frame(&mut c, "C.NEF", 2000, MediaKind::Raw, false, false);
            let raw_d = shot_frame(&mut c, "D.NEF", 100, MediaKind::Raw, false, false);
            let jpg_stack = c.alloc_stack_id();
            c.apply(Op::AddStack { stack: Stack { id: jpg_stack, photos: vec![jpg_a, jpg_b], collapsed: false } }).unwrap();
            let raw_stack = c.alloc_stack_id();
            // 3a. Same shots [A.orf, B.orf] + [A.jpg, B.jpg] collapse to one [A.jpg, B.jpg] in both orders
            c.apply(Op::AddStack { stack: Stack { id: raw_stack, photos: vec![orf_a, orf_b], collapsed: false } }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, orf_b]), vec![vec![jpg_a, jpg_b]]);
            assert_eq!(c.bracket_sets(&[orf_a, orf_b, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b]]);
            // 3b. Partial overlap [A.orf, C.NEF] + [A.jpg, B.jpg]: JPEG stack keeps A in both orders
            c.apply(Op::SetStack { id: raw_stack, photos: vec![orf_a, raw_c], collapsed: false }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, raw_c]), vec![vec![jpg_a, jpg_b]]);
            assert_eq!(c.bracket_sets(&[orf_a, raw_c, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b]]);
            // 3b with enough remaining frames: [A.orf, C.NEF, D.NEF] survives as [C.NEF, D.NEF] in both orders
            c.apply(Op::SetStack { id: raw_stack, photos: vec![orf_a, raw_c, raw_d], collapsed: false }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, raw_c, raw_d]), vec![vec![jpg_a, jpg_b], vec![raw_c, raw_d]]);
            assert_eq!(c.bracket_sets(&[orf_a, raw_c, raw_d, jpg_a, jpg_b]), vec![vec![raw_c, raw_d], vec![jpg_a, jpg_b]]);
            // 3c. Superset [A.orf, B.orf, C.NEF] + [A.jpg, B.jpg]: upgrades to [A.jpg, B.jpg, C.NEF] in both orders
            c.apply(Op::SetStack { id: raw_stack, photos: vec![orf_a, orf_b, raw_c], collapsed: false }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, orf_b, raw_c]), vec![vec![jpg_a, jpg_b, raw_c]]);
            assert_eq!(c.bracket_sets(&[orf_a, orf_b, raw_c, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b, raw_c]]);
            // Deleted raw [A.NEF (deleted), C.NEF] + [A.jpg, B.jpg]: JPEG stack keeps A in both orders
            let del_a = shot_frame(&mut c, "A.NEF", 640, MediaKind::Raw, false, true);
            c.apply(Op::SetStack { id: raw_stack, photos: vec![del_a, raw_c], collapsed: false }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, del_a, raw_c]), vec![vec![jpg_a, jpg_b]]);
            assert_eq!(c.bracket_sets(&[del_a, raw_c, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b]]);
            // Mixed unusable-raw + JPEG stack [A.orf, C.jpg] / [A.orf, C.jpg, D.jpg]: JPEG stack keeps A in both orders
            let jpg_c = shot_frame(&mut c, "C.jpg", 2000, MediaKind::Image, false, false);
            let jpg_d = shot_frame(&mut c, "D.jpg", 100, MediaKind::Image, false, false);
            c.apply(Op::SetStack { id: raw_stack, photos: vec![orf_a, jpg_c], collapsed: false }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, jpg_c]), vec![vec![jpg_a, jpg_b]]);
            assert_eq!(c.bracket_sets(&[orf_a, jpg_c, jpg_a, jpg_b]), vec![vec![jpg_a, jpg_b]]);
            c.apply(Op::SetStack { id: raw_stack, photos: vec![orf_a, jpg_c, jpg_d], collapsed: false }).unwrap();
            assert_eq!(c.bracket_sets(&[jpg_a, jpg_b, orf_a, jpg_c, jpg_d]), vec![vec![jpg_a, jpg_b], vec![jpg_c, jpg_d]]);
            assert_eq!(c.bracket_sets(&[orf_a, jpg_c, jpg_d, jpg_a, jpg_b]), vec![vec![jpg_c, jpg_d], vec![jpg_a, jpg_b]]);
        }
    }

    #[test]
    fn a_shot_is_told_by_its_folder_as_the_system_names_it() {
        assert_eq!(shot_of("/p/trip/A.NEF"), shot_of("/p/trip/a.jpg"));
        assert_eq!(shot_of("/p/trip/A.NEF") == shot_of("/p/trip\\a.jpg"), cfg!(windows));
        assert_eq!(shot_of("/p/trip/A.NEF") == shot_of("/p/Trip/A.jpg"), cfg!(windows), "only Windows ignores a folder's case");
        assert_eq!(
            shot_of("/p/trip/day/A.NEF") == shot_of("/p/trip\\day/A.jpg"),
            cfg!(windows),
            "only Windows reads a backslash in a folder as a separator"
        );
    }

    #[test]
    fn auto_stack_by_capture_time() {
        let times = ["2026-04-01T10:00:00", "2026-04-01T10:00:02", "2026-04-01T10:00:09", "2026-04-01T11:00:00", "2026-04-01T11:00:01"];
        let (mut c, ids) = cat(6, &times);
        let g = c.auto_stack_groups(&ids, 5.0);
        assert_eq!(g, vec![vec![ids[0], ids[1]], vec![ids[3], ids[4]]]);
        assert_eq!(c.auto_stack_groups(&ids, 10.0), vec![vec![ids[0], ids[1], ids[2]], vec![ids[3], ids[4]]]);
        assert_eq!(c.auto_stack_groups(&ids, 3600.0).len(), 1);
        // already stacked photos are skipped
        let op = c.group_ops(ids[0], &[ids[1]], true).unwrap();
        c.apply(op).unwrap();
        assert_eq!(c.auto_stack_groups(&ids, 10.0), vec![vec![ids[3], ids[4]]]);
    }
}
