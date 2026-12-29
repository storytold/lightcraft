use super::*;
use lightcraft_develop::{Mask, MaskComponent, MaskOp, SegMask};
use lightcraft_geom::Point;
use serde_json::json;

fn settings() -> DevelopSettings {
    let source = SegMask::from_logits(2, &[8.0, -8.0, -8.0, -8.0]);
    let mut d = DevelopSettings::default();
    d.light.exposure = 0.7;
    d.masks.push(Mask {
        id: 7,
        name: "People".into(),
        components: vec![
            MaskComponent {
                name: Some("Description".into()),
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Prompt { text: "person".into(), seg: Some(source.clone()), detail: vec![source.clone()], edge: 24.0 },
            },
            MaskComponent {
                name: Some("Object".into()),
                op: MaskOp::Subtract,
                invert: true,
                shape: MaskShape::Object {
                    hint: vec![Point::new(0.2, 0.3)],
                    exclude: vec![Point::new(0.8, 0.7)],
                    seg: Some(source.clone()),
                    detail: vec![source],
                    edge: -12.0,
                },
            },
            MaskComponent {
                name: Some("Manual".into()),
                op: MaskOp::Intersect,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0.1, 0.2), end: Point::new(0.7, 0.8) },
            },
        ],
        ..Default::default()
    });
    d.masks[0].adjust.exposure = 1.3;
    d
}

fn copied() -> (Session, PhotoId, PhotoId) {
    let mut s = Session::with_demo();
    let source = s.active().unwrap();
    let target = s.catalog.photos().find(|p| p.id != source).unwrap().id;
    s.set_develop(source, settings(), "Source").unwrap();
    s.execute("develop.copy", &json!({"groups": ["light", "masks"]})).unwrap();
    s.previous_active = Some(source);
    (s, source, target)
}

#[test]
fn a_build_without_the_model_pastes_ai_masks_with_their_stored_shapes() {
    if crate::segment::Segmenter::AVAILABLE {
        return;
    }
    for command in ["develop.paste", "develop.pastePrevious"] {
        let (mut s, _, target) = copied();
        let commits = s.commits();
        let out = s.execute(command, &json!({"ids": [target.0], "groups": ["light", "masks"]})).unwrap();
        assert_eq!(out["changed"], 1, "{command}");
        assert!(out.get("pending").is_none());
        let after = s.develop_of(target).unwrap();
        assert_eq!(after.light.exposure, 0.7);
        assert_eq!(after.masks, settings().masks, "{command}: the stored shapes stay");
        assert_eq!(s.commits(), commits + 1);
        assert!(s.activity.list().is_empty());
    }
}

/// These commands formerly succeeded by installing the source photo's cached segmentation.
#[test]
fn paste_ai_masks_requires_a_model_without_changing_any_destination() {
    // (a build without the model pastes the stored shapes instead: see the test above)
    if !crate::segment::Segmenter::AVAILABLE {
        return;
    }
    #[cfg(feature = "sam")]
    if lightcraft_segment::remote::configured().is_some() {
        // Change only the child's environment so other tests can run in parallel.
        let test = concat!(module_path!(), "::paste_ai_masks_requires_a_model_without_changing_any_destination");
        let test = test.split_once("::").unwrap().1;
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env_remove(lightcraft_segment::remote::ENV)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&child.stderr));
        return;
    }
    for background in [false, true] {
        for command in ["develop.paste", "develop.pastePrevious"] {
            let (mut s, _, target) = copied();
            s.segmenter.background = background;
            let before = s.develop_of(target).unwrap();
            let commits = s.commits();
            let e = s.execute(command, &json!({"ids": [target.0], "groups": ["light", "masks"]})).unwrap_err();
            assert!(e.to_string().contains("AI masks") || e.to_string().contains("SAM 3"), "{command}: {e}");
            assert_eq!(s.develop_of(target).unwrap(), before);
            assert_eq!(s.commits(), commits);
            assert!(s.activity.list().is_empty());
        }
    }
}

#[test]
fn paste_without_masking_preserves_the_destinations_masks_without_needing_a_model() {
    let (mut s, _, target) = copied();
    let mut own = settings();
    own.light.exposure = -0.4;
    s.set_develop(target, own.clone(), "Own").unwrap();
    s.execute("develop.paste", &json!({"ids": [target.0], "groups": ["light"]})).unwrap();
    let after = s.develop_of(target).unwrap();
    assert_eq!(after.light.exposure, 0.7);
    assert_eq!(after.masks, own.masks);
    s.undo_step().unwrap();
    assert_eq!(*s.develop_of(target).unwrap(), own);
}

#[test]
fn manual_masks_still_paste_immediately_in_one_undo_step() {
    let (mut s, source, target) = copied();
    let mut manual = settings();
    manual.masks[0].components.drain(..2);
    s.set_develop(source, manual.clone(), "Manual").unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    let before = s.develop_of(target).unwrap();
    let commits = s.commits();
    let out = s.execute("develop.paste", &json!({"ids": [target.0]})).unwrap();
    assert_eq!(out["changed"], 1);
    assert!(out.get("pending").is_none());
    assert_eq!(s.develop_of(target).unwrap().masks, manual.masks);
    assert_eq!(s.commits(), commits + 1);
    s.undo_step().unwrap();
    assert_eq!(s.develop_of(target).unwrap(), before);
}

#[test]
fn paste_bounds_inference_work_before_cloning_the_clipboard_for_all_targets() {
    // (a build without the model recomputes nothing, so there is no inference work to bound)
    if !crate::segment::Segmenter::AVAILABLE {
        return;
    }
    let (mut s, _, target) = copied();
    let before = s.develop_of(target).unwrap();
    let partial = s.clipboard.clone().unwrap();
    let ids = vec![target; MAX_SELECTIONS];
    let err = s.paste_settings(&ids, None, partial, "Paste Settings", None).unwrap_err();
    assert!(err.to_string().contains("fewer photos"), "{err}");
    assert_eq!(s.develop_of(target).unwrap(), before);
    assert!(s.activity.list().is_empty());
}

#[test]
fn paste_expands_only_mask_structure_and_prompts() {
    let source = settings();
    let mut partial = json!({"masks": source.masks, "light": {"exposure": 0.7}});
    let mut expected = partial.clone();
    for i in 0..2 {
        let shape = expected["masks"][0]["components"][i]["shape"].as_object_mut().unwrap();
        shape.remove("seg").unwrap();
        shape.remove("detail").unwrap();
    }
    assert_eq!(prepare_paste_partial(&mut partial).unwrap(), 2);
    assert_eq!(partial, expected, "only the cached grids and detail should be removed");
}

#[cfg(feature = "sam")]
fn outcome(result: std::result::Result<Option<SegMask>, String>) -> worker::Outcome {
    worker::Outcome { tag: Tag::Wait, result, superseded: false, notice: None }
}

#[cfg(feature = "sam")]
#[test]
fn recompute_keeps_adjustments_and_manual_components_but_replaces_every_cached_shape() {
    let (mut s, source, target) = copied();
    let other = s.catalog.photos().find(|p| p.id != source && p.id != target).unwrap().id;
    let before = [s.develop_of(target).unwrap(), s.develop_of(other).unwrap()];
    let original = s.develop_of(source).unwrap();
    let mut pending = Pending::new(&s, vec![(target, (*original).clone()), (other, (*original).clone())], "Paste Settings").unwrap();
    assert_eq!(pending.queue.len(), 4);
    assert_eq!(s.activity.list()[0].label, "Recomputing AI masks");
    for t in &pending.targets {
        assert_eq!(t.settings.masks[0].adjust, original.masks[0].adjust);
        assert_eq!(t.settings.masks[0].components[2], original.masks[0].components[2]);
        for c in &t.settings.masks[0].components[..2] {
            match &c.shape {
                MaskShape::Object { seg, detail, .. } | MaskShape::Prompt { seg, detail, .. } => {
                    assert!(seg.is_none() && detail.is_empty(), "nothing from the source photo");
                }
                _ => panic!("an AI selection"),
            }
        }
        let (_, input) = s.segment_key_for(t.id, &t.settings).unwrap();
        assert!(input.masks.is_empty());
        assert_eq!(input.light.exposure, 0.7, "model sees the pasted look, not the old look");
    }
    let mut expected = [(*original).clone(), (*original).clone()];
    let mut n = 0;
    while let Some(selection) = pending.queue.pop_front() {
        // Each component of each photo gets a different result. The final one finds nothing.
        let found = (n != 3).then(|| SegMask::from_logits(2, &[n as f32 + 1.0; 4]));
        let c = &mut expected[selection.target].masks[selection.mask].components[selection.component];
        match &mut c.shape {
            MaskShape::Object { seg, detail, .. } | MaskShape::Prompt { seg, detail, .. } => {
                *seg = Some(found.clone().unwrap_or_else(|| SegMask::from_logits(1, &[-16.0])));
                detail.clear();
            }
            _ => panic!("AI"),
        }
        pending.accept(selection, outcome(Ok(found))).unwrap();
        n += 1;
    }
    let commits = s.commits();
    pending.finish(&mut s).unwrap();
    assert!(s.activity.list().is_empty());
    assert_eq!(s.commits(), commits + 1);
    assert_eq!(*s.develop_of(target).unwrap(), expected[0]);
    assert_eq!(*s.develop_of(other).unwrap(), expected[1]);
    assert_eq!(s.develop_of(source).unwrap(), original, "clipboard source unchanged");
    s.undo_step().unwrap();
    assert_eq!(s.develop_of(target).unwrap(), before[0]);
    assert_eq!(s.develop_of(other).unwrap(), before[1]);
    s.redo_step().unwrap();
    assert_eq!(*s.develop_of(target).unwrap(), expected[0]);
    assert_eq!(*s.develop_of(other).unwrap(), expected[1]);
}

#[cfg(feature = "sam")]
#[test]
fn background_results_finish_after_navigation_but_never_overwrite_edits_or_cancellation() {
    for mode in ["success", "edited", "undone", "library", "cancelled", "failed"] {
        let (mut s, _, target) = copied();
        if mode == "undone" {
            s.set_develop(target, settings(), "Earlier edit").unwrap();
        }
        let mut d = settings();
        d.masks[0].components.truncate(1);
        let mut pending = Pending::new(&s, vec![(target, d)], "Paste Settings").unwrap();
        let selection = pending.queue.pop_front().unwrap();
        let (tx, rx) = mpsc::channel();
        pending.flight = Some(Flight { selection, rx, started: Instant::now(), memo: None });
        let task = pending.task.id();
        s.segmenter.paste = Some(pending);
        assert!(s.segmenter.busy());
        if mode == "edited" {
            let mut edit = (*s.develop_of(target).unwrap()).clone();
            edit.light.exposure += 1.0;
            s.set_develop(target, edit, "New edit").unwrap();
        } else if mode == "undone" {
            assert_eq!(s.undo_step().unwrap(), "Earlier edit");
        } else if mode == "library" {
            s.library_identity = Arc::new(());
        } else if mode == "cancelled" {
            s.activity.cancel(task).unwrap();
        }
        let before = s.develop_of(target).unwrap();
        let result = if mode == "failed" { Err("test inference failed".into()) } else { Ok(Some(SegMask::from_logits(1, &[7.0]))) };
        tx.send(outcome(result)).unwrap();
        if mode == "success" {
            assert_ne!(s.active(), Some(target), "background results can finish on an inactive photo");
        }
        let polled = s.segment_poll();
        assert_eq!(polled.changed, mode == "success", "{mode}");
        if mode == "success" {
            assert!(polled.messages.is_empty());
            let d = s.develop_of(target).unwrap();
            assert_eq!(d.masks[0].adjust.exposure, 1.3);
            assert!(matches!(&d.masks[0].components[0].shape, MaskShape::Prompt { seg: Some(_), detail, .. } if detail.is_empty()));
        } else {
            assert_eq!(s.develop_of(target).unwrap(), before, "{mode}");
            assert_eq!(polled.messages.len(), 1, "{mode}: {:?}", polled.messages);
        }
        assert!(!s.segmenter.busy());
        assert!(s.activity.list().is_empty());
    }
}

#[cfg(feature = "sam")]
fn completed_paste(s: &Session, ids: &[PhotoId]) -> Pending {
    let mut pending = Pending::new(s, ids.iter().map(|id| (*id, settings())).collect(), "Paste Settings").unwrap();
    complete(&mut pending);
    pending
}

#[cfg(feature = "sam")]
fn complete(pending: &mut Pending) {
    while let Some(selection) = pending.queue.pop_front() {
        pending.accept(selection, outcome(Ok(Some(SegMask::from_logits(1, &[7.0]))))).unwrap();
    }
}

#[cfg(feature = "sam")]
#[test]
fn queued_paste_uses_its_own_kept_profiles_when_committing() {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let kept = ids[0];
    let repeated = ids[1];
    let proposed = ids.iter().map(|&id| (id, (*s.develop_of(id).unwrap()).clone())).collect();
    let mut pending = Pending::new(&s, proposed, "Paste Settings").unwrap();
    pending.kept_profiles.insert(kept);
    s.segmenter.paste_queue.push_back(pending);

    // A different carry reported a kept profile for the repeat while the paste waited.
    s.note_kept_own_profile(repeated);
    let history = |s: &Session, id| s.catalog.photo(id).unwrap().history.len();
    let before = (history(&s, kept), history(&s, repeated));
    let polled = s.segment_poll();
    assert!(polled.changed);
    assert!(polled.messages.is_empty(), "{:?}", polled.messages);
    assert_eq!(history(&s, kept), before.0);
    assert!(history(&s, repeated) > before.1);
}

#[cfg(feature = "sam")]
struct DamagedModel(std::path::PathBuf);

#[cfg(feature = "sam")]
impl DamagedModel {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("lc-sam3-paste-queue-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"\x10\x00\x00\x00\x00\x00\x00\x00{not json at all}").unwrap();
        std::fs::write(dir.join("vocab.json"), b"{}").unwrap();
        std::fs::write(dir.join("merges.txt"), b"#version: 0.2\n").unwrap();
        Self(dir)
    }
}

#[cfg(feature = "sam")]
impl Drop for DamagedModel {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(feature = "sam")]
#[test]
fn active_paste_checks_only_the_next_target_until_the_catalog_changes() {
    let model = DamagedModel::new();
    let (mut s, source, _) = copied();
    s.segmenter.dir = Some(model.0.clone());
    let ids: Vec<_> = s.catalog.photos().filter(|p| p.id != source).take(3).map(|p| p.id).collect();
    let mut d = settings();
    d.masks[0].components.truncate(1);
    let mut pending = Pending::new(&s, ids.iter().map(|id| (*id, d.clone())).collect(), "Paste Settings").unwrap();
    for checks in [3, 4] {
        pending.submit_next(&mut s).unwrap();
        assert_eq!(pending.targets_checked.get(), checks);
        let flight = pending.flight.take().unwrap();
        pending.accept(flight.selection, outcome(Ok(None))).unwrap();
    }

    // The first target has no jobs left. An edit there should still stop the batch early.
    s.set_develop(ids[0], d, "New edit").unwrap();
    let before: Vec<_> = ids.iter().map(|id| s.develop_of(*id).unwrap()).collect();
    let history = (s.commits(), s.undo.len(), s.redo.len());
    let err = pending.submit_next(&mut s).unwrap_err();
    assert!(err.contains("destination photo changed"), "{err}");
    assert!(pending.flight.is_none());
    assert_eq!(ids.iter().map(|id| s.develop_of(*id).unwrap()).collect::<Vec<_>>(), before);
    assert_eq!((s.commits(), s.undo.len(), s.redo.len()), history);
}

#[cfg(feature = "sam")]
#[test]
fn a_second_paste_queues_without_replacing_the_running_paste() {
    let model = DamagedModel::new();
    for command in ["develop.paste", "develop.pastePrevious"] {
        let (mut s, source, first) = copied();
        let second = s.catalog.photos().find(|p| p.id != source && p.id != first).unwrap().id;
        let before = [s.develop_of(first).unwrap(), s.develop_of(second).unwrap()];
        s.segmenter.background = true;
        s.segmenter.dir = Some(model.0.clone());
        s.segmenter.paste = Some(completed_paste(&s, &[first]));
        let commits = s.commits();
        let result = s.execute(command, &json!({"ids": [second.0]})).unwrap();
        assert_eq!(result["pending"], true);
        assert_eq!(result["queued"], true);
        assert_eq!(s.activity.list().len(), 2, "each paste click has its own cancellable operation");
        assert_eq!(result["task"], s.activity.list()[1].id);
        assert_eq!(s.activity.list()[1].label, "Queued AI mask paste");
        assert_eq!(s.activity.list()[1].detail, s.catalog.photo(second).unwrap().file_name);
        assert_eq!(s.develop_of(first).unwrap(), before[0]);
        assert_eq!(s.develop_of(second).unwrap(), before[1]);
        assert_eq!(s.commits(), commits);
    }
}

/// The app says that a mask is past the photo's limit when its description was found, not when a paste finishing in the
/// background brought it.
#[cfg(feature = "sam")]
#[test]
fn a_described_mask_past_the_limit_is_told_apart_from_a_finished_paste() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    // (a catalog size with room for few masks)
    let size = lightcraft_catalog::Op::SetContent {
        id,
        width: 16_000,
        height: 9_000,
        file_size: 1,
        content_hash: None,
        preview_only: None,
        preview_checked: String::new(),
    };
    s.catalog.apply(size).unwrap();
    let mut full = settings();
    let copy = |id| Mask { id, ..settings().masks[0].clone() };
    full.masks = (1..=s.max_masks(id).unwrap() as u32 + 1).map(copy).collect();
    let mut paste = Pending::new(&s, vec![(id, full)], "Paste Settings").unwrap();
    complete(&mut paste);
    s.segmenter.paste = Some(paste);
    let polled = s.segment_poll();
    assert!(polled.changed && !polled.past_limit, "{polled:?}");
    assert_eq!(s.masks_past_limit(id).len(), 1);

    let tag = Tag::NewPrompt { photo: id, mask: None, op: "add".into(), name: None, text: "sky".into(), invert: false };
    let found = worker::Outcome { tag, ..outcome(Ok(Some(SegMask::from_logits(1, &[7.0])))) };
    s.segmenter.results.0.send(found).unwrap();
    let polled = s.segment_poll();
    assert!(polled.changed && polled.past_limit, "{polled:?}");
    assert_eq!(s.masks_past_limit(id).len(), 2);
}

#[cfg(feature = "sam")]
#[test]
fn queued_pastes_capture_each_click_and_commit_in_order_with_separate_undo_steps() {
    let model = DamagedModel::new();
    let (mut s, source, first) = copied();
    let rest: Vec<_> = s.catalog.photos().filter(|p| p.id != source && p.id != first).take(2).map(|p| p.id).collect();
    let [second, third] = [rest[0], rest[1]];
    let ids = [first, second, third];
    let before = ids.map(|id| s.develop_of(id).unwrap());
    s.segmenter.background = true;
    s.segmenter.dir = Some(model.0.clone());
    let mut active = completed_paste(&s, &[first]);
    active.label = "First paste".into();
    s.segmenter.paste = Some(active);
    s.execute("develop.paste", &json!({"ids": [second.0]})).unwrap();
    let mut later = settings();
    later.light.exposure = 1.4;
    s.set_develop(source, later.clone(), "Later source").unwrap();
    s.execute("develop.pastePrevious", &json!({"ids": [third.0]})).unwrap();
    later.light.exposure = 2.1;
    s.set_develop(source, later, "After queue").unwrap();
    let latest_source = s.develop_of(source).unwrap();
    s.clipboard = Some(json!({"light": {"exposure": 9.0}}));
    let commits = s.commits();
    assert_eq!(s.segmenter.paste_queue.len(), 2);
    assert!(s.segment_poll().changed, "first click completes first");
    assert!(s.develop_of(second).unwrap().masks.is_empty());
    complete(s.segmenter.paste_queue.front_mut().unwrap());
    assert!(s.segment_poll().changed);
    assert_eq!(s.develop_of(second).unwrap().light.exposure, 0.7, "clipboard is captured at the click");
    assert!(s.develop_of(third).unwrap().masks.is_empty());
    complete(s.segmenter.paste_queue.front_mut().unwrap());
    assert!(s.segment_poll().changed);
    assert_eq!(s.develop_of(third).unwrap().light.exposure, 1.4, "Previous is captured at the click");
    assert_eq!(s.develop_of(source).unwrap(), latest_source);
    assert_eq!(s.commits(), commits + 3);
    assert!(s.activity.list().is_empty());
    assert!(!s.segmenter.busy());
    for (id, label) in [(third, "Paste from Previous"), (second, "Paste Settings"), (first, "First paste")] {
        assert_eq!(s.undo_step().unwrap(), label);
        assert_eq!(s.develop_of(id).unwrap(), before[ids.iter().position(|p| *p == id).unwrap()]);
    }
    for (id, exposure) in [(first, 0.7), (second, 0.7), (third, 1.4)] {
        s.redo_step().unwrap();
        assert_eq!(s.develop_of(id).unwrap().light.exposure, exposure);
    }
}

#[cfg(feature = "sam")]
#[test]
fn queued_cancellation_does_not_wait_for_or_cancel_the_active_paste() {
    let (mut s, source, first) = copied();
    let rest: Vec<_> = s.catalog.photos().filter(|p| p.id != source && p.id != first).take(2).map(|p| p.id).collect();
    let [second, third] = [rest[0], rest[1]];
    let before = [s.develop_of(first).unwrap(), s.develop_of(second).unwrap()];
    let mut active = Pending::new(&s, vec![(first, settings())], "First").unwrap();
    let selection = active.queue.pop_front().unwrap();
    let (tx, rx) = mpsc::channel();
    active.flight = Some(Flight { selection, rx, started: Instant::now(), memo: None });
    let active_id = active.task.id();
    s.segmenter.paste = Some(active);
    let cancelled = completed_paste(&s, &[second]);
    s.activity.cancel(cancelled.task.id()).unwrap();
    s.segmenter.paste_queue.push_back(cancelled);
    s.segmenter.paste_queue.push_back(completed_paste(&s, &[third]));
    let polled = s.segment_poll();
    assert!(!polled.changed);
    assert_eq!(s.segmenter.paste_queue.len(), 1);
    assert_eq!(s.activity.list().len(), 2, "cancelled queued row disappears while the active worker waits");
    assert!(!s.segmenter.paste.as_ref().unwrap().task.is_cancelled());
    s.activity.cancel(active_id).unwrap();
    tx.send(outcome(Ok(Some(SegMask::from_logits(1, &[7.0]))))).unwrap();
    assert!(!s.segment_poll().changed);
    assert_eq!(s.develop_of(first).unwrap(), before[0]);
    assert_eq!(s.develop_of(second).unwrap(), before[1]);
    assert!(s.segment_poll().changed, "the uncancelled third click still completes");
    assert!(!s.develop_of(third).unwrap().masks.is_empty());
    assert!(s.activity.list().is_empty());
}

#[cfg(feature = "sam")]
#[test]
fn active_cancellation_releases_an_unanswered_flight_and_preserves_later_pastes() {
    let (mut s, source, first) = copied();
    let second = s.catalog.photos().find(|p| p.id != source && p.id != first).unwrap().id;
    let before = [s.develop_of(first).unwrap(), s.develop_of(second).unwrap()];
    let mut active = Pending::new(&s, vec![(first, settings())], "First").unwrap();
    let selection = active.queue.pop_front().unwrap();
    let (tx, rx) = mpsc::channel();
    active.flight = Some(Flight { selection, rx, started: Instant::now(), memo: None });
    let active_id = active.task.id();
    s.segmenter.paste = Some(active);
    let later = completed_paste(&s, &[second]);
    let later_id = later.task.id();
    s.segmenter.paste_queue.push_back(later);
    let history = (s.commits(), s.undo.len(), s.redo.len(), s.pending_log.len());
    s.activity.cancel(active_id).unwrap();

    // Keep the sender connected without replying: cancellation must not wait for inference.
    let polled = s.segment_poll();
    assert!(!polled.changed);
    assert_eq!(polled.messages, ["AI mask paste cancelled; no settings were changed."]);
    assert!(s.segmenter.paste.is_none());
    assert_eq!(s.segmenter.paste_queue.len(), 1);
    assert_eq!(s.activity.list().iter().map(|t| t.id).collect::<Vec<_>>(), [later_id]);
    assert_eq!((s.commits(), s.undo.len(), s.redo.len(), s.pending_log.len()), history);
    assert_eq!(s.develop_of(first).unwrap(), before[0]);
    assert_eq!(s.develop_of(second).unwrap(), before[1]);
    assert!(tx.send(outcome(Ok(Some(SegMask::from_logits(1, &[7.0]))))).is_err(), "late results have no recipient");

    assert!(s.segment_poll().changed, "the next paste can finish without the cancelled worker replying");
    assert_eq!(s.develop_of(first).unwrap(), before[0]);
    assert_ne!(s.develop_of(second).unwrap(), before[1]);
    assert_eq!(s.commits(), history.0 + 1);
    assert!(s.activity.list().is_empty());
    assert!(!s.segmenter.busy());
    s.undo_step().unwrap();
    assert_eq!(s.develop_of(first).unwrap(), before[0]);
    assert_eq!(s.develop_of(second).unwrap(), before[1]);
}

#[cfg(feature = "sam")]
#[test]
fn a_failed_paste_does_not_discard_the_next_queued_paste() {
    let (mut s, source, first) = copied();
    let second = s.catalog.photos().find(|p| p.id != source && p.id != first).unwrap().id;
    let before = s.develop_of(first).unwrap();
    let mut active = Pending::new(&s, vec![(first, settings())], "First").unwrap();
    let selection = active.queue.pop_front().unwrap();
    let (tx, rx) = mpsc::channel();
    active.flight = Some(Flight { selection, rx, started: Instant::now(), memo: None });
    s.segmenter.paste = Some(active);
    s.segmenter.paste_queue.push_back(completed_paste(&s, &[second]));
    tx.send(outcome(Err("synthetic inference failure".into()))).unwrap();
    let failed = s.segment_poll();
    assert!(!failed.changed);
    assert_eq!(failed.messages, ["synthetic inference failure"]);
    assert_eq!(s.develop_of(first).unwrap(), before);
    assert!(s.segmenter.busy());
    assert!(s.segment_poll().changed);
    assert!(!s.develop_of(second).unwrap().masks.is_empty());
    assert!(s.activity.list().is_empty());
}

#[cfg(feature = "sam")]
#[test]
fn an_unanswered_paste_does_not_keep_lost_object_clicks_pending() {
    let (mut s, _, target) = copied();
    let mut pending = Pending::new(&s, vec![(target, settings())], "Paste Settings").unwrap();
    let selection = pending.queue.pop_front().unwrap();
    let (_reply, rx) = mpsc::channel();
    pending.flight = Some(Flight { selection, rx, started: Instant::now(), memo: None });
    s.segmenter.paste = Some(pending);
    s.segmenter.pending =
        vec![super::super::PendingClicks { photo: target, mask: 7, comp: 0, hint: vec![Point::new(0.2, 0.3)], exclude: vec![], sent_as: 0 }];
    assert!(s.segmenter.busy());
    assert_eq!(s.segmenter.worker.pending(), 0);

    s.segment_poll();

    assert!(s.segmenter.pending_clicks().is_none(), "an idle worker has no click reply left to send");
    assert!(s.segmenter.busy(), "the unanswered paste still has work pending");
}

#[cfg(feature = "sam")]
#[test]
fn edited_queued_destinations_are_not_started_and_later_jobs_still_finish() {
    let (mut s, source, first) = copied();
    let second = s.catalog.photos().find(|p| p.id != source && p.id != first).unwrap().id;
    s.segmenter.paste_queue.push_back(Pending::new(&s, vec![(first, settings())], "Stale").unwrap());
    s.segmenter.paste_queue.push_back(completed_paste(&s, &[second]));
    let mut edited = DevelopSettings::default();
    edited.light.exposure = -0.2;
    s.set_develop(first, edited.clone(), "User edit").unwrap();
    let polled = s.segment_poll();
    assert!(!polled.changed);
    assert!(polled.messages[0].contains("destination photo changed"), "{:?}", polled.messages);
    assert_eq!(*s.develop_of(first).unwrap(), edited);
    assert!(s.segment_poll().changed);
    assert!(!s.develop_of(second).unwrap().masks.is_empty());
    assert!(s.activity.list().is_empty());
}

#[cfg(feature = "sam")]
#[test]
fn a_library_switch_discards_queued_results_even_when_photo_ids_are_reused() {
    let (mut s, _, target) = copied();
    let before = s.develop_of(target).unwrap();
    s.segmenter.paste_queue.push_back(completed_paste(&s, &[target]));
    s.library_identity = Arc::new(());
    let polled = s.segment_poll();
    assert!(!polled.changed);
    assert_eq!(polled.messages.len(), 1);
    assert_eq!(s.develop_of(target).unwrap(), before);
    assert!(!s.segmenter.busy());
    assert!(s.activity.list().is_empty());

    // Pastes of a closed library, in flight or queued, neither delay nor count against a new paste.
    let model = DamagedModel::new();
    let second = s.catalog.photos().find(|p| p.id != target).unwrap().id;
    s.segmenter.background = true;
    s.segmenter.dir = Some(model.0.clone());
    s.segmenter.paste = Some(completed_paste(&s, &[target]));
    for _ in 0..MAX_PASTES - 1 {
        s.segmenter.paste_queue.push_back(completed_paste(&s, &[target]));
    }
    s.library_identity = Arc::new(());
    let result = s.execute("develop.paste", &json!({"ids": [second.0]})).unwrap();
    assert_eq!(result["pending"], true);
    assert_eq!(result["queued"], false, "the closed library's pastes are not ahead of it");
    assert!(s.segmenter.paste_queue.is_empty());
    assert_eq!(s.activity.list().len(), 1, "only the new paste has an Activity row");
}

#[cfg(feature = "sam")]
#[test]
fn overlapping_queue_requests_are_refused_as_a_whole() {
    let model = DamagedModel::new();
    let (mut s, source, first) = copied();
    let rest: Vec<_> = s.catalog.photos().filter(|p| p.id != source && p.id != first).take(2).map(|p| p.id).collect();
    let [second, third] = [rest[0], rest[1]];
    s.segmenter.dir = Some(model.0.clone());
    s.segmenter.background = true;
    s.segmenter.paste = Some(completed_paste(&s, &[first]));
    s.segmenter.paste_queue.push_back(completed_paste(&s, &[second]));
    let before = s.develop_of(third).unwrap();
    let err = s.execute("develop.paste", &json!({"ids": [second.0, third.0]})).unwrap_err();
    assert!(err.to_string().contains("already has a pending"), "{err}");
    assert_eq!(s.segmenter.paste_queue.len(), 1);
    assert_eq!(s.activity.list().len(), 2);
    assert_eq!(s.develop_of(third).unwrap(), before);
}

#[cfg(feature = "sam")]
#[test]
fn pastes_excluding_masking_are_allowed_on_pending_ai_paste_destinations() {
    for command in ["develop.paste", "develop.pastePrevious"] {
        let (mut s, _, target) = copied();
        let before = s.develop_of(target).unwrap();
        s.segmenter.paste = Some(completed_paste(&s, &[target]));
        let commits = s.commits();

        let out = s.execute(command, &json!({"ids": [target.0], "groups": ["light"]})).unwrap();
        assert_eq!(out["changed"], 1, "{command}");
        assert!(out.get("pending").is_none());
        let after = s.develop_of(target).unwrap();
        assert_eq!(after.light.exposure, 0.7);
        assert_eq!(after.masks, before.masks);
        assert_eq!(s.commits(), commits + 1);
        assert_eq!(s.activity.list().len(), 1);

        let polled = s.segment_poll();
        assert!(!polled.changed, "the pending paste must not overwrite this newer edit");
        assert!(polled.messages[0].contains("destination photo changed"), "{:?}", polled.messages);
        assert_eq!(s.develop_of(target).unwrap(), after);
        assert!(s.activity.list().is_empty());
        s.undo_step().unwrap();
        assert_eq!(s.develop_of(target).unwrap(), before);
    }
}

#[cfg(feature = "sam")]
#[test]
fn paste_queue_bounds_all_requests_before_cloning_more_settings() {
    let model = DamagedModel::new();
    let (mut s, source, first) = copied();
    let second = s.catalog.photos().find(|p| p.id != source && p.id != first).unwrap().id;
    s.segmenter.dir = Some(model.0.clone());
    s.segmenter.background = true;
    let mut active = completed_paste(&s, &[first]);
    active.total = MAX_SELECTIONS as u64;
    s.segmenter.paste = Some(active);
    let err = s.execute("develop.paste", &json!({"ids": [second.0]})).unwrap_err();
    assert!(err.to_string().contains("10,000"), "{err}");
    assert_eq!(s.activity.list().len(), 1);
    s.segmenter.paste = None;
    for _ in 0..MAX_PASTES {
        s.segmenter.paste_queue.push_back(completed_paste(&s, &[first]));
    }
    let err = s.execute("develop.paste", &json!({"ids": [second.0]})).unwrap_err();
    assert!(err.to_string().contains("64"), "{err}");
    let commits = s.commits();
    let empty = s.execute("develop.pastePrevious", &json!({"ids": [source.0], "groups": ["masks"]})).unwrap();
    assert_eq!(empty, json!({"changed": 0, "from": source.0}));
    assert_eq!(s.commits(), commits, "a request without destinations does not create an undo step");
    assert_eq!(s.segmenter.paste_queue.len(), MAX_PASTES);
    assert_eq!(s.activity.list().len(), MAX_PASTES);
}

#[cfg(feature = "sam")]
#[test]
fn a_new_click_does_not_jump_a_queue_between_polls() {
    let model = DamagedModel::new();
    let (mut s, source, first) = copied();
    let second = s.catalog.photos().find(|p| p.id != source && p.id != first).unwrap().id;
    s.segmenter.dir = Some(model.0.clone());
    s.segmenter.background = true;
    s.segmenter.paste_queue.push_back(completed_paste(&s, &[first]));
    assert!(s.segmenter.busy(), "queued jobs keep the UI polling even without an active flight");
    let r = s.execute("develop.paste", &json!({"ids": [second.0]})).unwrap();
    assert_eq!(r["queued"], true);
    assert!(s.segmenter.paste.is_none());
    assert_eq!(s.segmenter.paste_queue.front().unwrap().targets[0].id, first);
    assert!(s.segment_poll().changed);
    assert!(!s.develop_of(first).unwrap().masks.is_empty());
    assert!(s.develop_of(second).unwrap().masks.is_empty());
    complete(s.segmenter.paste_queue.front_mut().unwrap());
    assert!(s.segment_poll().changed);
    assert!(!s.develop_of(second).unwrap().masks.is_empty());
}

#[cfg(feature = "sam")]
#[test]
fn background_paste_rejects_open_destination_interactions_without_changing_history() {
    for (index, cancel) in [(0, false), (0, true), (1, false), (1, true)] {
        let (mut s, source, target) = copied();
        let other = s.catalog.photos().find(|p| p.id != source && p.id != target).unwrap().id;
        let ids = [target, other];
        let before = ids.map(|id| s.develop_of(id).unwrap());
        let pending = completed_paste(&s, &ids);
        let active = ids[index];
        s.execute("library.select", &json!({"ids": [active.0], "active": active.0})).unwrap();
        s.begin_interaction("Exposure").unwrap();
        assert!(Arc::ptr_eq(&s.develop_of(active).unwrap(), &before[index]), "an unchanged gesture passes the old stale check");
        let history = (s.commits(), s.undo.len(), s.redo.len(), s.pending_log.len());
        s.segmenter.paste = Some(pending);
        let polled = s.segment_poll();
        assert!(!polled.changed, "an open destination interaction must reject the entire batch");
        assert_eq!(polled.messages.len(), 1);
        assert!(polled.messages[0].contains("interaction"), "{:?}", polled.messages);
        assert_eq!(s.interaction.as_ref().unwrap().photo, active, "do not end the user's gesture");
        assert!(!s.segmenter.busy());
        assert!(s.activity.list().is_empty());
        assert_eq!(s.develop_of(target).unwrap(), before[0]);
        assert_eq!(s.develop_of(other).unwrap(), before[1]);
        if cancel {
            s.cancel_interaction().unwrap();
        } else {
            s.end_interaction().unwrap();
        }
        assert_eq!((s.commits(), s.undo.len(), s.redo.len(), s.pending_log.len()), history);
        assert_eq!(s.develop_of(target).unwrap(), before[0]);
        assert_eq!(s.develop_of(other).unwrap(), before[1]);
        // Retrying after the gesture ends still commits the whole batch as one undo step.
        s.segmenter.paste = Some(completed_paste(&s, &ids));
        assert!(s.segment_poll().changed);
        assert_eq!(s.commits(), history.0 + 1);
        assert_eq!(s.undo_step().unwrap(), "Paste Settings");
        assert_eq!(s.develop_of(target).unwrap(), before[0]);
        assert_eq!(s.develop_of(other).unwrap(), before[1]);
    }
}

/// An undo of another photo while the AI masks of a paste are computed: committing the paste would drop the redo
/// history the undo made, so it writes nothing and says why.
#[cfg(feature = "sam")]
#[test]
fn an_undo_while_the_ai_masks_are_computed_writes_nothing() {
    let (mut s, source, target) = copied();
    let unrelated = s.catalog.photos().find(|p| p.id != source && p.id != target).unwrap().id;
    let mut edited = (*s.develop_of(unrelated).unwrap()).clone();
    edited.light.exposure = 0.7;
    s.set_develop(unrelated, edited, "Unrelated edit").unwrap();
    let before = s.develop_of(target).unwrap();
    s.segmenter.paste = Some(completed_paste(&s, &[target]));
    assert_eq!(s.undo_step().unwrap(), "Unrelated edit");
    let redo = s.redo.len();
    let polled = s.segment_poll();
    assert!(!polled.changed);
    assert!(polled.messages.iter().any(|m| m.contains("undo")), "{:?}", polled.messages);
    assert_eq!(s.develop_of(target).unwrap(), before, "nothing is pasted");
    assert_eq!(s.redo.len(), redo, "the redo history stays");
}

/// A paste with AI masks onto photos on Auto white balance commits the Auto its measuring worker worked out (on the
/// settings before the masks were computed), unread, for a photo whose settings Auto reads alike; a photo whose worked
/// numbers were for other pixels (another conversion, camera profile, infrared or hot-pixel setting) is read as before.
#[cfg(feature = "sam")]
#[test]
fn an_ai_mask_paste_commits_the_auto_white_balance_its_worker_worked_out() {
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).take(5).collect();
    assert_eq!(ids.len(), 5);
    let mut on_auto = settings();
    on_auto.wb.mode = lightcraft_develop::WbMode::Auto;
    let mut pending = Pending::new(&s, ids.iter().map(|id| (*id, on_auto.clone())).collect(), "Paste Settings").unwrap();
    // the worker's settings: the targets' before the masks are computed, with numbers no read of the demo gives; the
    // first as the worker had them, each other one differing in one thing Auto reads
    let differ: [fn(&mut DevelopSettings); 5] = [
        |_| {},
        |w| w.negative.enabled = !w.negative.enabled,
        |w| w.profile.id = "another profile".into(),
        |w| w.infrared = !w.infrared,
        |w| w.detail.nr_outliers = !w.detail.nr_outliers,
    ];
    pending.auto_wb = pending
        .targets
        .iter()
        .zip(differ)
        .map(|(t, differ)| {
            let mut w = t.settings.clone();
            (w.wb.temp, w.wb.tint) = (7777.0, 13.0);
            differ(&mut w);
            crate::WorkedWb { id: t.id, settings: w, failed: None }
        })
        .collect();
    complete(&mut pending);
    s.segmenter.paste = Some(pending);
    let polled = s.segment_poll();
    assert!(polled.changed, "{:?}", polled.messages);
    let taken = s.develop_of(ids[0]).unwrap();
    assert!(taken.masks[0].components.iter().all(|c| match &c.shape {
        MaskShape::Object { seg, .. } | MaskShape::Prompt { seg, .. } => seg.is_some(),
        _ => true,
    }));
    assert_eq!((taken.wb.mode, taken.wb.temp, taken.wb.tint), (lightcraft_develop::WbMode::Auto, 7777.0, 13.0), "the worker's Auto");
    for (n, id) in ids.iter().enumerate().skip(1) {
        let read = s.develop_of(*id).unwrap();
        assert_eq!(read.wb.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!((read.wb.temp, read.wb.tint), (7777.0, 13.0), "target {n}: numbers worked out for other pixels are not taken");
    }
}

#[cfg(feature = "sam")]
#[test]
fn background_paste_allows_interactions_on_unrelated_photos() {
    for cancel in [false, true] {
        let (mut s, source, target) = copied();
        let unrelated = s.catalog.photos().find(|p| p.id != source && p.id != target).unwrap().id;
        let before = s.develop_of(target).unwrap();
        let own = s.develop_of(unrelated).unwrap();
        let pending = completed_paste(&s, &[target]);
        s.execute("library.select", &json!({"ids": [unrelated.0], "active": unrelated.0})).unwrap();
        s.begin_interaction("Exposure").unwrap();
        let commits = s.commits();
        s.segmenter.paste = Some(pending);
        let polled = s.segment_poll();
        assert!(polled.changed);
        assert!(polled.messages.is_empty());
        assert!(s.activity.list().is_empty());
        assert_eq!(s.interaction.as_ref().unwrap().photo, unrelated);
        let pasted = s.develop_of(target).unwrap();
        assert_ne!(pasted, before);
        if cancel {
            s.cancel_interaction().unwrap();
        } else {
            s.end_interaction().unwrap();
        }
        assert_eq!(s.commits(), commits + 1);
        assert_eq!(s.develop_of(unrelated).unwrap(), own);
        assert_eq!(s.develop_of(target).unwrap(), pasted);
        assert_eq!(s.undo_step().unwrap(), "Paste Settings");
        assert_eq!(s.develop_of(target).unwrap(), before);
        s.redo_step().unwrap();
        assert_eq!(s.develop_of(target).unwrap(), pasted);
    }
}

#[cfg(feature = "sam")]
#[test]
fn background_paste_queues_real_worker_and_failed_inference_leaves_settings_unchanged() {
    let (mut s, _, target) = copied();
    let dir = std::env::temp_dir().join(format!("lc-sam3-paste-damaged-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.safetensors"), b"\x10\x00\x00\x00\x00\x00\x00\x00{not json at all}").unwrap();
    std::fs::write(dir.join("vocab.json"), b"{}").unwrap();
    std::fs::write(dir.join("merges.txt"), b"#version: 0.2\n").unwrap();
    s.segmenter.dir = Some(dir.clone());
    s.segmenter.background = true;
    let before = s.develop_of(target).unwrap();
    let commits = s.commits();
    let t = Instant::now();
    let out = s.execute("develop.paste", &json!({"ids": [target.0]})).unwrap();
    assert_eq!(out["pending"], true);
    assert_eq!(out["changed"], 0);
    assert!(t.elapsed() < std::time::Duration::from_secs(1), "UI does not wait");
    assert_eq!(s.activity.list()[0].total, 2);
    assert_eq!(s.activity.list()[0].kind, "segment");
    assert!(s.activity.list()[0].cancellable);
    assert_eq!(s.develop_of(target).unwrap(), before);
    let mut messages = Vec::new();
    while s.segmenter.busy() {
        messages.extend(s.segment_poll().messages);
        assert!(t.elapsed() < std::time::Duration::from_secs(60));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!messages.is_empty());
    assert_eq!(s.develop_of(target).unwrap(), before);
    assert_eq!(s.commits(), commits);
    assert!(s.activity.list().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "sam")]
#[test]
fn object_masks_without_points_or_with_too_many_points_are_actionable_errors() {
    let (s, _, target) = copied();
    for count in [0, super::super::MAX_CLICKS + 1] {
        let mut d = settings();
        let MaskShape::Object { hint, exclude, .. } = &mut d.masks[0].components[1].shape else { panic!("Object") };
        *hint = vec![Point::new(0.4, 0.5); count];
        exclude.clear();
        let err = match Pending::new(&s, vec![(target, d)], "Paste Settings") {
            Err(e) => e,
            Ok(_) => panic!("invalid prompts must not reach inference"),
        };
        assert!(err.contains(if count == 0 { "include point" } else { "at most" }), "{err}");
        assert!(s.activity.list().is_empty());
    }
}

/// An inverted duplicate of a mask, and pasting the same masks again onto the same look, reuse the
/// computed selections; a different look still asks the model.
#[cfg(feature = "sam")]
#[test]
fn identical_selections_on_the_same_look_ask_the_model_once() {
    let model = DamagedModel::new();
    let (mut s, _, target) = copied();
    s.segmenter.dir = Some(model.0.clone());
    let mut d = settings();
    let mut copy = d.masks[0].clone();
    copy.id = 8;
    for c in &mut copy.components {
        c.invert = !c.invert;
    }
    d.masks.push(copy);
    // Runs a paste to completion, answering each worker request with a distinct selection.
    let run = |s: &mut Session, d: &DevelopSettings| {
        let mut pending = Pending::new(s, vec![(target, d.clone())], "Paste Settings").unwrap();
        let mut asked = 0;
        loop {
            pending.submit_next(s).unwrap();
            let Some(flight) = pending.flight.take() else { break };
            asked += 1;
            pending.answer(s, flight, outcome(Ok(Some(SegMask::from_logits(1, &[asked as f32]))))).unwrap();
        }
        assert!(pending.queue.is_empty());
        assert_eq!(pending.done, pending.total);
        (asked, pending.targets.remove(0).settings)
    };
    let segs = |d: &DevelopSettings| -> Vec<_> {
        d.masks
            .iter()
            .flat_map(|m| &m.components)
            .filter_map(|c| match &c.shape {
                MaskShape::Object { seg, .. } | MaskShape::Prompt { seg, .. } => seg.clone(),
                _ => None,
            })
            .collect()
    };

    let (asked, first) = run(&mut s, &d);
    let got = segs(&first);
    assert_eq!(got.len(), 4);
    assert!(asked < got.len(), "the duplicated mask asked the model again");
    assert_eq!(got[..2], got[2..], "the duplicate got different selections");
    assert_ne!(got[0], got[1]);

    let (again, second) = run(&mut s, &d);
    assert_eq!(again, 0, "pasting again onto the same look asked the model");
    assert_eq!(segs(&second), got);

    d.light.exposure += 1.0;
    let (relit, _) = run(&mut s, &d);
    assert!(relit > 0, "a different look reused selections computed for another model input");
}

/// What a paste measured on its scans, and the Auto it worked out there, hold only with the camera profiles the scans
/// were read with. A change of the profiles while the AI masks are computed (the key the paste recorded no longer
/// the current one) makes the paste write nothing and say why, keeping the redo history: the active paste when it
/// commits, and a queued one when it starts. With the key it recorded, the same paste is written.
#[cfg(feature = "sam")]
#[test]
fn a_change_of_the_camera_profiles_while_the_ai_masks_are_computed_writes_nothing() {
    let model = DamagedModel::new();
    let now = crate::camera_profiles::profiles_key();
    for (queued, recorded) in [(false, !now), (true, !now), (false, now)] {
        let (mut s, source, target) = copied();
        s.segmenter.dir = Some(model.0.clone());
        // (a redo history to keep)
        let unrelated = s.catalog.photos().find(|p| p.id != source && p.id != target).unwrap().id;
        let mut edited = (*s.develop_of(unrelated).unwrap()).clone();
        edited.light.exposure = 0.7;
        s.set_develop(unrelated, edited, "Unrelated edit").unwrap();
        s.undo_step().unwrap();
        let (before, redo, commits) = (s.develop_of(target).unwrap(), s.redo.len(), s.commits());
        let mut pending = Pending::new(&s, vec![(target, settings())], "Paste Settings").unwrap();
        pending.profiles = Some(recorded);
        if queued {
            // (its masks not computed yet: it starts on this poll)
            s.segmenter.paste_queue.push_back(pending);
        } else {
            complete(&mut pending);
            s.segmenter.paste = Some(pending);
        }
        let polled = s.segment_poll();
        let case = format!("queued {queued}, key moved {}", recorded != now);
        if recorded == now {
            assert!(polled.changed, "{case}: {:?}", polled.messages);
            assert_ne!(s.develop_of(target).unwrap(), before, "{case}");
            continue;
        }
        assert!(!polled.changed, "{case}");
        assert!(polled.messages.iter().any(|m| m.contains("camera profiles changed")), "{case}: {:?}", polled.messages);
        assert!(s.segmenter.paste.is_none() && s.segmenter.paste_queue.is_empty(), "{case}: nothing left to write");
        assert_eq!(s.develop_of(target).unwrap(), before, "{case}: nothing is pasted");
        assert_eq!((s.redo.len(), s.commits()), (redo, commits), "{case}: the redo history stays");
    }
}

/// A paste of a conversion with AI masks that read a raw to measure it hands the camera profiles of its plan to the
/// AI-mask paste it leaves pending, so the commit can check them; one that read no scan, or only scans developed with
/// no camera profile (the demo scene here, as a JPEG or TIFF), hands none.
#[cfg(feature = "sam")]
#[test]
fn a_measuring_paste_with_ai_masks_records_the_camera_profiles_of_its_plan() {
    let model = DamagedModel::new();
    for (measures, raw) in [(true, true), (true, false), (false, false)] {
        let mut s = Session::with_demo();
        let source = s.active().unwrap();
        let target = s.catalog.photos().find(|p| p.id != source).unwrap().id;
        if raw {
            let scan = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(96, 64, |x, y| [0.2 + x as f32 / 200.0, 0.3, 0.1 + y as f32 / 200.0]));
            let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
            s.media.insert_with_info(target, crate::media::SourceLevel::Preview, scan, info);
        }
        s.set_develop(source, settings(), "Source").unwrap();
        s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
        let groups = if measures { json!(["light", "masks", "convertNegative"]) } else { json!(["light", "masks"]) };
        s.execute("develop.copy", &json!({ "groups": groups })).unwrap();
        s.segmenter.dir = Some(model.0.clone());
        s.segmenter.background = true;
        let plan = crate::cmd::paste::PastePlan::new(&mut s, "develop.paste", &json!({"ids": [target.0]})).unwrap();
        assert_eq!(plan.frames(), usize::from(measures));
        let never = std::sync::atomic::AtomicBool::new(false);
        let out = plan.run(&never, &|_, _| {}).unwrap().apply(&mut s).unwrap();
        assert_eq!(out["pending"], true, "{out}");
        let pending = s.segmenter.paste.as_ref().unwrap();
        let expected = raw.then(crate::camera_profiles::profiles_key);
        assert_eq!(pending.profiles, expected, "measures {measures}, raw {raw}");
    }
}

/// A new version of the photo's profile, imported while a paste runs, is another picture to the model: what it finds
/// there must not be remembered for the version before it.
#[cfg(feature = "sam")]
#[test]
fn a_profile_imported_between_two_selections_gets_its_own_answers() {
    use crate::tests::look_profiles::{bw_table, look_xmp};
    let model = DamagedModel::new();
    let (mut s, _, target) = copied();
    s.segmenter.dir = Some(model.0.clone());
    let swapped = lightcraft_pipeline::color_table::decode::encode::table(17, |c| [c[1], c[0], c[2]], (0, 1, 0, 0.0, 2.0));
    let [old, new] = [("old.xmp", bw_table()), ("new.xmp", swapped)].map(|(name, table)| {
        let path = model.0.join(name);
        std::fs::write(&path, look_xmp("Tabled", Some("Paste Input Pack"), "0DD8", "", Some(&table))).unwrap();
        path.to_string_lossy().to_string()
    });
    let import = |s: &mut Session, path: &str| s.execute("profile.import", &json!({"paths": [path]})).unwrap();
    import(&mut s, &old);
    let mut d = settings();
    d.profile.id = s.lut_profiles.iter().find(|p| p.name == "Tabled").map(|p| p.id.clone()).unwrap();
    // Runs a paste of the two AI selections, importing `between` after each answer: how often the model was asked.
    let run = |s: &mut Session, between: Option<&str>| {
        let mut pending = Pending::new(s, vec![(target, d.clone())], "Paste Settings").unwrap();
        let mut asked = 0;
        loop {
            pending.submit_next(s).unwrap();
            let Some(flight) = pending.flight.take() else { break asked };
            asked += 1;
            pending.answer(s, flight, outcome(Ok(Some(SegMask::from_logits(1, &[asked as f32]))))).unwrap();
            if let Some(path) = between {
                import(s, path);
            }
        }
    };
    assert_eq!(run(&mut s, Some(&new)), 2);
    import(&mut s, &old);
    assert_eq!(run(&mut s, None), 1, "only the first selection was made on the old version");
    assert_eq!(run(&mut s, None), 0, "both are known now");
}

/// A paste whose AI masks are recomputed in the background is journaled when it commits, as the call that names its
/// photos, after an edit that committed while it computed; one cancelled while it computes is not journaled at all.
/// Replaying the journal pastes the same settings. Both as the command asks it and as the app writes a paste that
/// measured a conversion first ([`crate::cmd::paste::PasteRun::call`]).
#[cfg(feature = "sam")]
#[test]
fn a_pending_ai_mask_paste_is_journaled_when_it_commits_and_never_when_cancelled() {
    let model = DamagedModel::new();
    let session = |measured: bool| {
        let mut s = Session::with_demo();
        let source = s.active().unwrap();
        let others: Vec<_> = s.catalog.photos().filter(|p| p.id != source).take(2).map(|p| p.id).collect();
        let (target, blocker) = (others[0], others[1]);
        s.set_develop(source, settings(), "Source").unwrap();
        let groups = if measured {
            s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
            json!(["light", "masks", "convertNegative"])
        } else {
            json!(["light", "masks"])
        };
        s.execute("develop.copy", &json!({ "groups": groups })).unwrap();
        s.segmenter.dir = Some(model.0.clone());
        s.segmenter.background = true;
        // (an earlier paste still computing: the one asked here waits in the queue, where the test answers it)
        s.segmenter.paste = Some(completed_paste(&s, &[blocker]));
        (s, source, target)
    };
    let paste = |s: &mut Session, target: PhotoId, measured: bool| {
        let p = json!({"ids": [target.0]});
        let out = if measured {
            let plan = crate::cmd::paste::PastePlan::new(s, "develop.paste", &p).unwrap();
            assert_eq!(plan.frames(), 1);
            let run = plan.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
            let call = run.call();
            s.execute_call("develop.paste", &call, |s| run.apply(s)).unwrap()
        } else {
            s.execute("develop.paste", &p).unwrap()
        };
        assert_eq!(out["pending"], true, "{out}");
    };
    let pastes = |s: &Session| s.journal.iter().filter(|(c, _)| c == "develop.paste").count();
    for measured in [false, true] {
        // cancelled while its masks are computed: nothing written, nothing journaled
        let (mut s, _, target) = session(measured);
        let before = s.develop_of(target).unwrap();
        paste(&mut s, target, measured);
        assert_eq!(pastes(&s), 0, "measured {measured}: journaled before it wrote");
        s.activity.cancel(s.segmenter.paste_queue.back().unwrap().task.id()).unwrap();
        s.segment_poll();
        s.segment_poll();
        assert!(!s.segmenter.busy());
        assert_eq!(s.develop_of(target).unwrap(), before);
        assert_eq!(pastes(&s), 0, "measured {measured}: a cancelled paste is journaled");

        // an unrelated edit commits while the masks are computed: it comes first in the journal
        let (mut s, source, target) = session(measured);
        let start = s.journal.len();
        paste(&mut s, target, measured);
        s.execute("develop.set", &json!({"values": {"light.exposure": 1.9}})).unwrap();
        assert!(s.segment_poll().changed, "the earlier paste commits");
        complete(s.segmenter.paste_queue.front_mut().unwrap());
        assert!(s.segment_poll().changed, "measured {measured}: the paste commits");
        let calls: Vec<_> = s.journal[start..].iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(calls, ["develop.set", "develop.paste"], "measured {measured}");
        let (_, call) = s.journal.last().unwrap();
        assert_eq!(call["ids"], json!([target.0]), "measured {measured}: the call names its photos");

        // replayed in order, the journal pastes the same settings
        let (mut r, _, _) = session(measured);
        for (c, p) in &s.journal[start..] {
            r.execute(c, p).unwrap();
        }
        assert!(r.segment_poll().changed);
        complete(r.segmenter.paste_queue.front_mut().unwrap());
        assert!(r.segment_poll().changed);
        assert_eq!(r.develop_of(target).unwrap(), s.develop_of(target).unwrap(), "measured {measured}");
        assert_eq!(r.develop_of(source).unwrap(), s.develop_of(source).unwrap(), "measured {measured}");
    }
}
