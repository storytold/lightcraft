//! Organizing commands: stacks (group, ungroup, set top, expand/collapse, auto-stack by capture
//! time) and virtual copies.

use lightcraft_catalog::{HistoryStep, Op, PhotoId, Stack, StackId};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use super::{CommandSpec, always, bad, bool_or, cmd, f64_or, has_selection, str_param};
use crate::{Result, Selection, Session};

/// Stacks containing any of `targets`, in first-seen order.
fn stacks_of(s: &Session, targets: &[PhotoId]) -> Vec<StackId> {
    let mut v = Vec::new();
    for t in targets {
        if let Some(st) = s.catalog.stack_of(*t)
            && !v.contains(&st.id)
        {
            v.push(st.id);
        }
    }
    v
}

fn in_stack(s: &Session) -> std::result::Result<(), String> {
    has_selection(s)?;
    if stacks_of(s, &s.selected()).is_empty() { Err("no stacked photo selected".into()) } else { Ok(()) }
}

fn has_stacks(s: &Session) -> std::result::Result<(), String> {
    if s.catalog.stacks().next().is_none() { Err("no stacks".into()) } else { Ok(()) }
}

fn commit_ops(s: &mut Session, label: &str, ops: Vec<Op>) -> Result<usize> {
    let n = ops.len();
    if n > 0 {
        s.commit(label, Op::Batch { ops })?;
    }
    Ok(n)
}

/// After collapsing, keep the active photo visible (move it to its stack's top).
fn fix_active(s: &mut Session) {
    let vis = s.visible_cloned();
    if let Some(a) = s.selection.active
        && !vis.contains(&a)
        && let Some(st) = s.catalog.stack_of(a)
    {
        let top = vis.iter().copied().find(|p| st.photos.contains(p)).unwrap_or(st.top());
        s.selection = Selection::single(top);
    }
}

/// After stacking RAW+JPEG pairs or putting another photo on top of one: each selected photo now
/// hidden in a collapsed stack is replaced by the stack's visible photo (once), the active one
/// too, so an edit (or Auto Sync) never reaches a photo the grid doesn't show. A photo hidden for
/// another reason (a filter) is left as it is, and so is the selection a drag under way edits.
pub(crate) fn fix_selection(s: &mut Session) {
    if s.interaction.is_some() {
        return;
    }
    let vis: std::collections::HashSet<PhotoId> = s.visible_cloned().into_iter().collect();
    // (what the view holds before stacks are arranged: a photo that isn't in it is hidden by a filter)
    // Some views don't keep that: there the stack is taken to hide it.
    let held: Option<std::collections::HashSet<PhotoId>> = s.base.as_ref().map(|(_, _, ids)| ids.iter().copied().collect());
    let shown = |s: &Session, id: PhotoId| -> PhotoId {
        if vis.contains(&id) || held.as_ref().is_some_and(|held| !held.contains(&id)) {
            return id;
        }
        s.catalog.stack_of(id).filter(|st| st.collapsed).and_then(|st| st.photos.iter().copied().find(|p| vis.contains(p))).unwrap_or(id)
    };
    let mut ids: Vec<PhotoId> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in s.selection.ids.clone() {
        let id = shown(s, id);
        if seen.insert(id) {
            ids.push(id);
        }
    }
    let active = s.selection.active.map(|a| shown(s, a));
    s.selection.ids = ids;
    s.selection.active = active;
}

fn set_collapsed(s: &mut Session, stacks: Vec<StackId>, collapsed: bool, label: &str) -> Result<Value> {
    let ops = s.catalog.set_collapsed_ops(&stacks, collapsed);
    let n = commit_ops(s, label, ops)?;
    if collapsed {
        fix_active(s);
    }
    Ok(json!({"changed": n}))
}

/// "Copy 3" → 3.
fn copy_number(name: Option<&str>) -> u32 {
    name.and_then(|n| n.strip_prefix("Copy ")).and_then(|n| n.trim().parse().ok()).unwrap_or(0)
}

/// Resolve every requested name before creating copies, so an exhausted counter cannot leave a
/// partially completed batch. Explicit names do not depend on the numeric sequence.
fn virtual_copy_names(s: &Session, targets: &[PhotoId], name: Option<&str>) -> Result<Vec<Option<String>>> {
    if let Some(name) = name {
        return Ok(targets.iter().map(|id| s.catalog.photo(*id).map(|_| name.to_string())).collect());
    }

    let mut last_by_master = HashMap::new();
    for id in targets {
        if let Some(photo) = s.catalog.photo(*id) {
            last_by_master.entry(photo.copy_of.unwrap_or(*id)).or_insert(0_u32);
        }
    }
    for photo in s.catalog.photos() {
        if let Some(master) = photo.copy_of
            && let Some(last) = last_by_master.get_mut(&master)
        {
            *last = (*last).max(copy_number(photo.copy_name.as_deref()));
        }
    }

    targets
        .iter()
        .map(|id| {
            let Some(photo) = s.catalog.photo(*id) else { return Ok(None) };
            let master = photo.copy_of.unwrap_or(*id);
            let last = last_by_master.get_mut(&master).ok_or_else(|| bad("photo.virtualCopy", "could not resolve the virtual-copy master"))?;
            let number = last.checked_add(1).ok_or_else(|| {
                bad("photo.virtualCopy", format!("default virtual-copy numbering is exhausted for master {}; provide an explicit name", master.0))
            })?;
            *last = number;
            Ok(Some(format!("Copy {number}")))
        })
        .collect()
}

/// Insert each source's copies after its first occurrence, newest first as for successive copies.
fn insert_virtual_copies(members: &[PhotoId], copies: &HashMap<PhotoId, Vec<PhotoId>>) -> Option<Vec<PhotoId>> {
    let first = members.iter().position(|id| copies.contains_key(id))?;
    let mut expanded = members[..first].to_vec();
    let mut inserted = HashSet::new();
    for &id in &members[first..] {
        expanded.push(id);
        if let Some(new) = copies.get(&id)
            && inserted.insert(id)
        {
            expanded.extend(new.iter().rev().copied());
        }
    }
    Some(expanded)
}

fn virtual_copies(s: &mut Session, targets: &[PhotoId], name: Option<&str>) -> Result<Vec<PhotoId>> {
    let names = virtual_copy_names(s, targets, name)?;
    let mut made = Vec::new();
    let mut copies = HashMap::<PhotoId, Vec<PhotoId>>::new();
    let mut sources = Vec::new();
    let mut ops = Vec::new();
    for (&src, name) in targets.iter().zip(names) {
        let Some(name) = name else { continue };
        let Some(orig) = s.catalog.photo(src).cloned() else { continue };
        let id = s.catalog.alloc_photo_id();
        let mut copy = (*orig).clone();
        copy.id = id;
        copy.copy_of = Some(orig.copy_of.unwrap_or(src));
        copy.copy_name = Some(name);
        copy.versions.clear();
        copy.history = vec![HistoryStep { label: "Virtual Copy".into(), settings: copy.develop.clone(), start: false, control: None }];
        copy.history_exports.clear();
        copy.deleted = false;
        copy.deleted_at = None;
        ops.push(Op::AddPhoto { photo: Box::new(copy) });
        copies
            .entry(src)
            .or_insert_with(|| {
                sources.push(src);
                Vec::new()
            })
            .push(id);
        made.push(id);
    }
    if made.is_empty() {
        return Ok(made);
    }
    for album in s.catalog.albums().filter(|a| !a.is_smart()) {
        if let Some(photos) = insert_virtual_copies(&album.photos, &copies) {
            ops.push(Op::SetAlbumPhotos { id: album.id, photos });
        }
    }
    let mut updated = HashSet::new();
    for src in sources {
        if let Some(stack) = s.catalog.stack_of(src) {
            if updated.insert(stack.id)
                && let Some(photos) = insert_virtual_copies(&stack.photos, &copies)
            {
                ops.push(Op::SetStack { id: stack.id, photos, collapsed: false });
            }
        } else {
            let id = s.catalog.alloc_stack_id();
            let photos = std::iter::once(src).chain(copies[&src].iter().rev().copied()).collect();
            ops.push(Op::AddStack { stack: Stack { id, photos, collapsed: false, pair: None } });
        }
    }
    let result = s.commit("Create Virtual Copy", Op::Batch { ops });
    for (source, copies) in copies {
        for copy in copies.into_iter().filter(|id| s.catalog.photo(*id).is_some()) {
            s.reload_tickets.inherit_copy(copy, source);
            s.media.inherit_shapes(copy, source);
        }
    }
    result?;
    Ok(made)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.virtualCopy",
            "Create Virtual Copy",
            ["Photo"],
            Some("Cmd+'"),
            "{ids?, name?} → {ids: [new photo ids]} — a new catalog entry sharing the original file, with independent settings; stacked with its original and named `name` or \"Copy N\"",
            has_selection,
            |s, p| {
                s.refuse_while_trashing("photo.virtualCopy")?;
                let targets = s.targets(p)?;
                let name = str_param(p, "name").filter(|n| !n.trim().is_empty());
                let made = virtual_copies(s, &targets, name)?;
                if let Some(last) = made.last() {
                    s.selection = Selection { ids: made.clone(), active: Some(*last) };
                }
                Ok(json!({"ids": made.iter().map(|i| i.0).collect::<Vec<_>>()}))
            }
        ),
        cmd!(
            "stack.group",
            "Group into Stack",
            ["Photo", "Stack"],
            Some("Cmd+G"),
            "{ids?, top?: photoId (default: the active photo), collapsed?: bool (default true)} — stacks the photos are already in are merged",
            has_selection,
            |s, p| {
                let targets = s.targets(p)?;
                let top = p
                    .get("top")
                    .and_then(Value::as_u64)
                    .map(PhotoId)
                    .or(s.selection.active.filter(|a| targets.contains(a)))
                    .or(targets.first().copied())
                    .ok_or_else(|| bad("stack.group", "no photos"))?;
                let op = s
                    .catalog
                    .group_ops(top, &targets, bool_or(p, "collapsed", true))
                    .ok_or_else(|| bad("stack.group", "select at least two photos"))?;
                s.commit("Group into Stack", op)?;
                let st = s.catalog.stack_of(top).map(|st| (st.id.0, st.photos.len())).unwrap_or_default();
                s.selection = Selection::single(top);
                Ok(json!({"stack": st.0, "count": st.1}))
            }
        ),
        cmd!("stack.ungroup", "Ungroup Stack", ["Photo", "Stack"], Some("Cmd+Shift+G"), "{ids?}", in_stack, |s, p| {
            let ops = s.catalog.ungroup_ops(&s.targets(p)?);
            Ok(json!({"ungrouped": commit_ops(s, "Ungroup Stack", ops)?}))
        }),
        cmd!("stack.remove", "Remove from Stack", ["Photo", "Stack"], None, "{ids?}", in_stack, |s, p| {
            let ops = s.catalog.remove_from_stacks_ops(&s.targets(p)?);
            Ok(json!({"changed": commit_ops(s, "Remove from Stack", ops)?}))
        }),
        cmd!("stack.setTop", "Set as Top of Stack", ["Photo", "Stack"], Some("Shift+S"), "{id?} (default: the active photo)", in_stack, |s, p| {
            let id = super::photo_id(p, "stack.setTop")?.or(s.active()).ok_or_else(|| bad("stack.setTop", "no photo"))?;
            let op = s.catalog.set_top_ops(id);
            Ok(json!({"changed": commit_ops(s, "Set Top of Stack", op.into_iter().collect())?}))
        }),
        cmd!("stack.moveUp", "Move Up in Stack", ["Photo", "Stack"], None, "{id?} — one place towards the top", in_stack, |s, p| {
            let id = super::photo_id(p, "stack.moveUp")?.or(s.active()).ok_or_else(|| bad("stack.moveUp", "no photo"))?;
            let op = s.catalog.move_in_stack_ops(id, -1);
            Ok(json!({"changed": commit_ops(s, "Move in Stack", op.into_iter().collect())?}))
        }),
        cmd!("stack.moveDown", "Move Down in Stack", ["Photo", "Stack"], None, "{id?} — one place away from the top", in_stack, |s, p| {
            let id = super::photo_id(p, "stack.moveDown")?.or(s.active()).ok_or_else(|| bad("stack.moveDown", "no photo"))?;
            let op = s.catalog.move_in_stack_ops(id, 1);
            Ok(json!({"changed": commit_ops(s, "Move in Stack", op.into_iter().collect())?}))
        }),
        cmd!(
            "stack.split",
            "Split Stack",
            ["Photo", "Stack"],
            None,
            "{id?} — this photo and the ones after it become their own stack",
            in_stack,
            |s, p| {
                let id = super::photo_id(p, "stack.split")?.or(s.active()).ok_or_else(|| bad("stack.split", "no photo"))?;
                let op = s.catalog.split_stack_ops(id).ok_or_else(|| bad("stack.split", "pick a photo below the top of a stack"))?;
                Ok(json!({"changed": commit_ops(s, "Split Stack", vec![op])?}))
            }
        ),
        // `ids` names the stacks' photos without selecting them (a click on a stack badge)
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "stack.toggle",
                "Expand/Collapse Stack",
                ["Photo", "Stack"],
                Some("S"),
                "{ids?, collapsed?: bool} — the stacks of the named photos (else of the selection)",
                in_stack,
                |s, p| {
                    let stacks = stacks_of(s, &s.targets(p)?);
                    if stacks.is_empty() {
                        return Err(bad("stack.toggle", "none of the photos is in a stack"));
                    }
                    let first = stacks.first().and_then(|id| s.catalog.stack(*id)).map(|st| st.collapsed).unwrap_or(false);
                    let collapsed = bool_or(p, "collapsed", !first);
                    set_collapsed(s, stacks, collapsed, if collapsed { "Collapse Stack" } else { "Expand Stack" })
                }
            )
        },
        cmd!("stack.expandAll", "Expand All Stacks", ["View", "Stacks"], None, "{}", has_stacks, |s, _| {
            let all: Vec<StackId> = s.catalog.stacks().map(|st| st.id).collect();
            set_collapsed(s, all, false, "Expand All Stacks")
        }),
        cmd!("stack.collapseAll", "Collapse All Stacks", ["View", "Stacks"], None, "{}", has_stacks, |s, _| {
            let all: Vec<StackId> = s.catalog.stacks().map(|st| st.id).collect();
            set_collapsed(s, all, true, "Collapse All Stacks")
        }),
        cmd!(
            "stack.auto",
            "Auto-Stack by Capture Time",
            [],
            None,
            "{gap?: seconds between consecutive captures (default 60), ids? (default: the selection if several photos, else the current view), preview?: bool} → {stacks, photos}",
            always,
            |s, p| {
                let gap = f64_or(p, "gap", 60.0).max(0.0);
                let explicit = p.get("ids").is_some();
                let pool = if explicit || s.selection.ids.len() > 1 { s.targets(p)? } else { s.visible_cloned() };
                let groups = s.catalog.auto_stack_groups(&pool, gap);
                let photos: usize = groups.iter().map(Vec::len).sum();
                if bool_or(p, "preview", false) {
                    return Ok(json!({"stacks": groups.len(), "photos": photos}));
                }
                let mut ops = Vec::new();
                for g in &groups {
                    ops.extend(s.catalog.group_ops(g[0], g, true));
                }
                commit_ops(s, "Auto-Stack", ops)?;
                fix_active(s);
                Ok(json!({"stacks": groups.len(), "photos": photos}))
            }
        ),
        cmd!(
            "stack.rawJpegPairs",
            "Stack RAW+JPEG Pairs",
            ["Photo", "Stack"],
            None,
            "{ids?, all?: bool (every photo in the library), preview?: bool} → {stacks, photos} — a JPEG or HEIF next to a raw of the same name (same folder, name without the extension, letter case ignored; exactly one raw and one JPEG/HEIF with that name) is stacked with it, collapsed, so the pair shows as one photo: the raw on top, or the JPEG when only the JPEG is edited, or the raw is not and can only be shown from its embedded preview. Photos already in a stack, in Recently Deleted and virtual copies are left alone. Default: the selection if several photos, else the current view. One undo step; Unstack takes a pair apart. library.import's pairRawJpeg does the same on import",
            always,
            |s, p| {
                let pool: Vec<PhotoId> = if bool_or(p, "all", false) {
                    s.catalog.photos().filter(|ph| !ph.local).map(|ph| ph.id).collect()
                } else if p.get("ids").is_some() || s.selection.ids.len() > 1 {
                    s.targets(p)?
                } else {
                    s.visible_cloned()
                };
                let pairs = s.catalog.raw_jpeg_pairs(&pool);
                let out = json!({"stacks": pairs.len(), "photos": pairs.len() * 2});
                if bool_or(p, "preview", false) {
                    return Ok(out);
                }
                // an open drag ends first, as its own undo step (the selection may move on)
                s.end_interaction()?;
                let ops = s.catalog.raw_jpeg_stack_ops(&pairs);
                commit_ops(s, crate::import::RAW_JPEG_UNDO, ops)?;
                fix_selection(s);
                Ok(out)
            }
        ),
        cmd!(
            "stack.keepRawJpegPairs",
            "Keep RAW+JPEG Pairs Stacked",
            ["View", "Stacks"],
            None,
            "{on?: bool (toggles when omitted)} → {on, stacks} — on: every RAW+JPEG pair in the library is stacked (as stack.rawJpegPairs {all: true}), and so are the pairs that imports, folder.synchronize, photo.addToLibrary, photo.restore and photo.duplicate add or bring back from then on (the library preference import.pairRawJpeg). Off: the pairs' stacks are taken apart; a stack with any other photo in it stays. `stacks` is how many stacks the call made or took apart, in one undo step; undo leaves the preference as it is. Off by default. Asking for the state it already has brings the stacks in line with it",
            always,
            |s, p| {
                let was = s.import_defaults.pair_raw_jpeg;
                let on = match p.get("on") {
                    None | Some(Value::Null) => !was,
                    Some(Value::Bool(on)) => *on,
                    Some(_) => return Err(bad("stack.keepRawJpegPairs", "on must be true or false")),
                };
                s.end_interaction()?;
                // (asked for the state it has, the stacks are still brought in line with it: a call that was cut short
                // after the preference was saved is finished by the next one)
                if on != was {
                    s.import_defaults.pair_raw_jpeg = on;
                    s.save_prefs_or_undo(|s| s.import_defaults.pair_raw_jpeg = was)?;
                }
                let (label, ops) = if on {
                    let ids: Vec<PhotoId> = s.catalog.photos().map(|ph| ph.id).collect();
                    let pairs = s.catalog.raw_jpeg_pairs(&ids);
                    (crate::import::RAW_JPEG_UNDO, s.catalog.raw_jpeg_stack_ops(&pairs))
                } else {
                    ("Unstack RAW+JPEG Pairs", s.catalog.raw_jpeg_unstack_ops())
                };
                let stacks = commit_ops(s, label, ops)?;
                fix_selection(s);
                Ok(json!({"on": on, "stacks": stacks}))
            }
        ),
    ]
}
