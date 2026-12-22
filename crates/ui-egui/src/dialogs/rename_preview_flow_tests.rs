//! Real Rename parent preview/Cancel, with catalog-only Demo sources and no rename confirmation.
use crate::LightcraftApp;
use crate::headless::HeadlessView;
use crate::state::Dialog;
use egui::{Event, Key, Modifiers, PointerButton, Rect};
use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_engine::rename::RenamePlan;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TEMPLATE: &str = "field:renameTemplate";
type Rows = Arc<Mutex<Option<Vec<RenamePlan>>>>;

struct Output(egui::FullOutput);
impl Drop for Output {
    fn drop(&mut self) {
        self.0.textures_delta.clear();
        self.0.platform_output.commands.clear();
        self.0.viewport_output.clear();
        self.0.shapes.clear();
    }
}

struct Review {
    app: LightcraftApp,
    ctx: egui::Context,
    tick: u32,
    size: egui::Vec2,
    pass_index: usize,
    ids: [PhotoId; 2],
    rects: Vec<(String, Rect)>,
    hits: Vec<(String, crate::widgets::WidgetHit)>,
    sdk: BTreeMap<String, String>,
    painted: Vec<String>,
    unchanged: Value,
    old_language: crate::i18n::Locale,
}
impl Review {
    fn new() -> Self {
        let old_language = crate::i18n::language();
        crate::i18n::set_language(crate::i18n::Locale::En);
        let mut session = lightcraft_engine::Session::new();
        let ids = [session.catalog.alloc_photo_id(), session.catalog.alloc_photo_id()];
        for (id, name, format) in [(ids[0], "IMG_0042.CR2", "CR2"), (ids[1], "IMG_0099.JPG", "JPEG")] {
            let photo = Photo::new(id, Source::Demo { scene: 0 }, name, format, 6000, 4000, "2026-01-14T05:58:48");
            session.commit("fixture", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        session.execute("library.select", &json!({"ids":ids})).unwrap();
        assert_eq!(session.selected().len(), 2);
        let app = LightcraftApp::new(session, crate::Services { local_places: Some(vec![]), png: None, ..Default::default() });
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        app.install_framework(&ctx);
        let mut this = Self {
            app,
            ctx,
            tick: 0,
            size: egui::vec2(1600.0, 1200.0),
            pass_index: 0,
            ids,
            rects: vec![],
            hits: vec![],
            sdk: BTreeMap::new(),
            painted: vec![],
            unchanged: Value::Null,
            old_language,
        };
        this.unchanged = this.document();
        this.app.run("dialog.rename", json!({"template":"{name}","start":5})).unwrap();
        this.idle();
        this.draft("{name}", 5);
        this
    }
    fn document(&self) -> Value {
        let s = &self.app.session;
        json!({"catalog":s.catalog,"undo":format!("{:?}",s.undo),"redo":format!("{:?}",s.redo),
            "commits":s.commits(),"journal":s.journal,"selection":format!("{:?}",s.selection),"selected":s.selected(),
            "settings":self.app.ui.settings,"imports":s.import_defaults,"xmp":s.xmp,"lastExport":s.last_export,
            "presets":s.presets.iter().cloned().collect::<Vec<_>>(),"print":s.print,"printTemplates":s.print_templates,
            "toast":self.app.ui.toast.as_ref().map(|toast|toast.0.as_str()),"pendingPicks":self.app.pending_picks.len()})
    }
    fn safety(&self) {
        let s = &self.app.session;
        assert_eq!(s.catalog.len(), 2);
        assert!(s.catalog.photos().all(|photo| matches!(photo.source, Source::Demo { .. })), "no file source may reach a disk probe or rename");
        assert!(s.library.is_none() && s.library_folder.is_none());
        assert!(s.smart_previews_dir.is_none() && s.media.rendered.disk().is_none());
        assert!(self.app.services.write.is_none() && self.app.services.write_shared.is_none());
        assert!(self.app.services.picker.is_none() && self.app.services.pick_files.is_none() && self.app.services.pick_folder.is_none());
        assert!(self.app.services.png.is_none());
        assert!(self.app.pending_picks.is_empty());
        assert!(self.app.import.is_none() && self.app.export.is_none() && self.app.scan.is_none());
        assert_eq!(self.app.renderer.in_flight(), 0);
        assert_eq!(self.document(), self.unchanged, "preview and draft controls never rename or mutate the catalog/history/journal");
    }
    fn texts(shape: &egui::epaint::Shape, clip: Rect, out: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    Self::texts(shape, clip, out);
                }
            }
            egui::epaint::Shape::Text(text) if clip.contains_rect(text.galley.rect.translate(text.pos.to_vec2())) => {
                // The backing job can contain text that did not survive elision. Read painted rows.
                out.push(text.galley.rows.iter().map(|row| row.text()).collect());
            }
            _ => {}
        }
    }
    fn frame(&mut self, events: Vec<Event>) {
        self.safety();
        crate::widgets::take_registries(&self.ctx);
        self.tick += 1;
        let raw = HeadlessView::raw_input(self.size, 1.0, f64::from(self.tick) / 60.0, events);
        let app = &mut self.app;
        let ctx = self.ctx.clone();
        let mut last = None;
        let out = Output(ctx.run_ui(raw, |root| {
            let (_, recorded) = craft::ui::runtime::inspect::record(root, egui::Id::unique("rename-preview-sdk-owner"), |_| {
                // Only the actual dialog. Never app.ui/logic/renderer or a grid thumbnail pass.
                crate::dialogs::show(app, &ctx, false);
            });
            last = Some((crate::widgets::take_registries(&ctx), recorded, ctx.current_pass_index()));
        }));
        let ((rects, hits), recorded, pass_index) = last.unwrap();
        self.pass_index = pass_index;
        self.sdk.clear();
        for (name, hit) in &hits {
            if let Some(element) =
                recorded.iter().flat_map(|record| record.elements.iter()).find(|element| element.id == hit.id && element.part.is_none())
            {
                self.sdk.insert(name.clone(), element.component.to_string());
            }
        }
        self.rects = rects;
        self.hits = hits;
        self.painted.clear();
        for shape in &out.0.shapes {
            Self::texts(&shape.shape, shape.clip_rect, &mut self.painted);
        }
        drop(out);
        self.safety();
    }
    fn idle(&mut self) {
        for _ in 0..3 {
            self.frame(vec![]);
        }
    }
    fn draft(&self, template: &str, start: u32) {
        assert_eq!(self.app.ui.dialog, Some(Dialog::Rename { template: template.into(), start }));
    }
    fn rect(&self, id: &str) -> Rect {
        let rects: Vec<_> = self.rects.iter().filter(|(name, _)| name == id).collect();
        assert_eq!(rects.len(), 1, "one actual presentation of {id}");
        rects[0].1
    }
    fn visible(&self, id: &str) -> Rect {
        let rect = self.rect(id);
        let hit = self.hits.iter().find(|(name, _)| name == id).unwrap().1;
        assert!(self.rect("dialog:window").contains_rect(rect) && self.ctx.content_rect().contains_rect(rect));
        assert!(hit.interact_rect.contains(rect.center()), "{id} is clipped, not a click target");
        rect
    }
    // Use the rendered frame: the worker can publish after this pass has already laid out the pending row.
    fn painted_preview(&self) -> &'static str {
        if self.painted.iter().any(|text| text == "Checking names…") {
            "pending"
        } else if self.ids.iter().all(|&photo| self.painted.iter().any(|text| text == self.originals(photo).0)) {
            "rows painted"
        } else {
            "not visible"
        }
    }
    fn settle_target(&mut self, id: &str) {
        self.settle_target_when(id, |review| review.painted_preview() != "pending");
    }
    fn settle_target_when(&mut self, id: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut previous = None;
        let mut stable = 0;
        while Instant::now() < deadline {
            self.frame(vec![]);
            let rect = self.visible(id);
            let hit = self.hits.iter().find(|(name, _)| name == id).unwrap().1.interact_rect;
            let geometry = (rect, hit);
            if !ready(self) {
                previous = None;
                stable = 0;
            } else {
                stable = if previous == Some(geometry) { stable + 1 } else { 0 };
                previous = Some(geometry);
                if stable >= 2 {
                    return;
                }
            }
            std::thread::yield_now();
        }
        panic!(
            "Rename target did not settle within 3 seconds: {id}, frame={}, pass={}, painted preview={}, stable comparisons={stable}, last settled candidate (rect, hit)={previous:?}",
            self.tick,
            self.pass_index,
            self.painted_preview(),
        );
    }
    fn click(&mut self, id: &str) {
        self.settle_target(id);
        let rect = self.visible(id);
        let at = rect.center();
        let readback = |review: &Self, rect| {
            let hit = review.hits.iter().find(|(name, _)| name == id).unwrap().1;
            (review.tick, review.pass_index, rect, hit, review.rect("dialog:window"), review.painted_preview(), review.ctx.memory(|m| m.focused()))
        };
        let mut previous = readback(self, rect);
        self.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            let rect = self.visible(id);
            let current = readback(self, rect);
            assert!(
                current.3.interact_rect.contains(at),
                "{id} moved away from the real pointer: phase={}, fixed_point={at:?}, ppP={}, viewport={:?}, layer_to_global={:?},                  editor={:?}, sdk_owner={:?}, selected={:?};                  (frame, pass, field rect, clipped hit/id/layer, dialog rect, painted preview, focus): previous={previous:?}, current={current:?}",
                if pressed { "after hover, before press" } else { "after press, before release" },
                self.ctx.pixels_per_point(),
                self.ctx.content_rect(),
                self.ctx.layer_transform_to_global(current.3.layer_id),
                self.app.ui.dialog,
                self.sdk.get(id),
                self.app.session.selected(),
            );
            previous = current;
            self.frame(vec![
                Event::PointerMoved(at),
                Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
            ]);
        }
        self.idle();
    }
    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }]);
        }
    }
    fn select_all(&mut self) {
        self.key(Key::A, Modifiers { ctrl: true, command: true, ..Modifiers::NONE });
    }
    fn replace(&mut self, id: &str, text: &str) {
        self.click(id);
        if id == TEMPLATE {
            // The Template is the framework's text field since the raw-egui port: egui's focus is on its text part.
            let template = egui::Id::unique("rename-template");
            assert!(crate::text_field::has_focus_id(&self.ctx, template), "the Template field has the focus");
            assert!(self.sdk.contains_key(TEMPLATE), "the Template is the framework's text field");
        }
        self.select_all();
        self.frame(vec![Event::Text(text.into())]);
    }
    fn sdk(&self, id: &str, component: &str) {
        assert_eq!(self.sdk.get(id).map(String::as_str), Some(component), "the registered ordinary control really belongs to the SDK");
    }
    fn cache(&self) -> (u64, Rows) {
        self.ctx.data(|data| data.get_temp::<(u64, Rows)>(egui::Id::unique("rename-preview-rows"))).unwrap()
    }
    fn originals(&self, id: PhotoId) -> (&'static str, &'static str) {
        if id == self.ids[0] {
            ("IMG_0042.CR2", "CR2")
        } else {
            assert_eq!(id, self.ids[1]);
            ("IMG_0099.JPG", "JPG")
        }
    }
    fn expected(&mut self, stems: Option<[&str; 2]>) -> Vec<RenamePlan> {
        // This references only fixture literals and the real selected ordering, never the production expander/planner.
        // The selection is numbered in the grid's order, as `photo.rename` writes it, not the order it was picked in.
        let selected = self.app.session.selected();
        let shown = self.app.session.visible_cloned();
        let mut ordered: Vec<PhotoId> = shown.into_iter().filter(|id| selected.contains(id)).collect();
        let rest: Vec<PhotoId> = selected.iter().copied().filter(|id| !ordered.contains(id)).collect();
        ordered.extend(rest);
        ordered
            .into_iter()
            .enumerate()
            .map(|(i, id)| {
                let (from, ext) = self.originals(id);
                RenamePlan {
                    id: id.0,
                    from: from.into(),
                    to: stems.map_or_else(|| from.into(), |stems| format!("{}.{ext}", stems[i])),
                    from_path: None,
                    to_path: None,
                }
            })
            .collect()
    }
    fn preview(&mut self, expected: &[RenamePlan], stage: &str) -> (u64, Rows) {
        self.preview_when(expected, stage, |painted| expected.iter().all(|row| painted.contains(&row.from) && painted.contains(&row.to)))
    }
    fn preview_when(&mut self, expected: &[RenamePlan], stage: &str, visible: impl Fn(&[String]) -> bool) -> (u64, Rows) {
        let deadline = Instant::now() + Duration::from_secs(3);
        for frame in 0..120 {
            self.frame(vec![]);
            let (key, shared) = self.cache();
            let rows = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            if let Some(rows) = rows {
                assert_eq!(rows, expected, "the real async planner returned exact full preview rows");
                assert!(rows.iter().all(|row| row.from_path.is_none() && row.to_path.is_none()));
                if visible(&self.painted) {
                    println!("RENAME_PREVIEW_READY {}", json!({"stage":stage,"frames":frame,"key":key,"rows":rows }));
                    return (key, shared);
                }
            }
            assert!(Instant::now() < deadline, "actual async preview/UI did not become ready: {stage}");
            std::thread::yield_now();
        }
        panic!("real preview did not paint within bounded readiness: {stage}");
    }
    fn quiet_reuses(&mut self, previous: &(u64, Rows)) {
        self.idle();
        let current = self.cache();
        assert_eq!(current.0, previous.0);
        assert!(Arc::ptr_eq(&current.1, &previous.1), "unchanged parent frames reuse the actual preview rows cache");
    }
    fn cancel(&mut self) {
        self.click("button:dialogCancel");
        assert!(self.app.ui.dialog.is_none());
        self.safety();
    }
}
impl Drop for Review {
    fn drop(&mut self) {
        crate::i18n::set_language(self.old_language);
    }
}

#[test]
fn rename_actual_sdk_preset_start_preview_and_cancel_leave_catalog_sources_and_history_unchanged() {
    let mut r = Review::new();
    let initial = {
        let expected = r.expected(None);
        r.preview(&expected, "initial-name")
    };
    r.quiet_reuses(&initial);
    r.sdk("button:renamePreset-3", "ToggleButton");
    r.click("button:renamePreset-3");
    r.draft("Photo-{seq:3}", 5);
    let preset = {
        let expected = r.expected(Some(["Photo-005", "Photo-006"]));
        r.preview(&expected, "custom-preset")
    };
    assert_ne!(preset.0, initial.0);
    assert!(!Arc::ptr_eq(&preset.1, &initial.1));
    r.sdk("field:renameStart", "NumberField");
    r.replace("field:renameStart", "42");
    r.key(Key::Enter, Modifiers::NONE);
    r.draft("Photo-{seq:3}", 42); // Return commits Start, never confirms Rename.
    let numbered = {
        let expected = r.expected(Some(["Photo-042", "Photo-043"]));
        r.preview(&expected, "typed-start")
    };
    assert_ne!(numbered.0, preset.0);
    assert!(!Arc::ptr_eq(&numbered.1, &preset.1));
    r.quiet_reuses(&numbered);
    r.cancel();
}

#[test]
fn rename_actual_native_selection_tag_warning_preview_and_cancel_never_apply_a_rename() {
    let mut r = Review::new();
    r.replace(TEMPLATE, "Trip-{bogus}-{seq:3}");
    r.draft("Trip-{bogus}-{seq:3}", 5);
    {
        let expected = r.expected(Some(["Trip-{bogus}-005", "Trip-{bogus}-006"]));
        r.preview(&expected, "unknown-tag-literal")
    };
    let warning = "Unknown tag {bogus} stays as typed (see Tags)";
    assert!(r.painted.iter().any(|text| text == warning), "the actual unknown-tag warning was painted: {:?}", r.painted);
    r.sdk("button:renameTemplateTags", "Button");
    r.click("button:renameTemplateTags");
    // Natural Ctrl/Cmd+A selection, not a stored cursor or forced focus. The real shared
    // tag helper owns its existing selection replacement and focus restoration behavior.
    r.click(TEMPLATE);
    assert!(crate::text_field::has_focus_id(&r.ctx, egui::Id::unique("rename-template")), "the Template field has the focus");
    r.select_all();
    r.click("button:renameTemplateTag-0");
    r.draft("{name}", 5);
    let named = {
        let expected = r.expected(None);
        r.preview(&expected, "real-tag-selection-replacement")
    };
    assert!(!r.painted.iter().any(|text| text == warning), "replacing the unknown template removes its real warning");
    r.quiet_reuses(&named);
    r.cancel();
}

#[test]
fn rename_preview_arriving_during_a_template_click_keeps_the_target_under_the_pointer() {
    let mut r = Review::new();
    let expected = r.expected(None);
    let (key, ready) = r.preview(&expected, "fixture-ready");
    // Use the real planner's rows but hold their visibility until after the press. The old
    // worker has already finished, so only this test can publish to the replacement cache slot.
    let rows = ready.lock().unwrap().clone().unwrap();
    r.click("field:renameStart");
    assert!(!crate::text_field::has_focus_id(&r.ctx, egui::Id::unique("rename-template")));
    let held: Rows = Arc::default();
    r.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rename-preview-rows"), (key, held.clone())));
    // The test itself will publish after the press; wait for stable pending geometry, not rows.
    r.settle_target_when(TEMPLATE, |review| review.painted_preview() == "pending");
    assert!(r.painted.iter().any(|text| text == "Checking names…"));
    let at = r.visible(TEMPLATE).center();
    let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    r.frame(vec![Event::PointerMoved(at)]);
    let pending = r.visible(TEMPLATE);
    let pending_window = r.rect("dialog:window");
    r.frame(vec![button(true)]);
    assert!(r.ctx.input(|i| i.pointer.primary_down()));
    assert!(r.painted.iter().any(|text| text == "Checking names…"));
    assert!(held.lock().unwrap().is_none());

    *held.lock().unwrap() = Some(rows);
    r.settle_target(TEMPLATE);
    assert!(expected.iter().all(|row| r.painted.contains(&row.from) && r.painted.contains(&row.to)));
    let visible = r.visible(TEMPLATE);
    let ready_window = r.rect("dialog:window");
    let hit = r.hits.iter().find(|(name, _)| name == TEMPLATE).unwrap().1.interact_rect;
    r.frame(vec![button(false)]);
    assert!(
        pending == visible && pending_window == ready_window && hit.contains(at),
        "Rename preview moved the click target: fixed={at:?}, template {pending:?} -> {visible:?}, window {pending_window:?} -> {ready_window:?}"
    );
    assert!(crate::text_field::has_focus_id(&r.ctx, egui::Id::unique("rename-template")));
    r.select_all();
    r.frame(vec![Event::Text("Trip-{seq:3}".into())]);
    r.draft("Trip-{seq:3}", 5);
    let expected = r.expected(Some(["Trip-005", "Trip-006"]));
    r.preview(&expected, "typed-after-held-preview");
    r.cancel();
}

#[test]
fn rename_preview_with_long_names_is_reachable_in_a_short_dialog() {
    let mut r = Review::new();
    let prefix = "LongFilename".repeat(16);
    r.replace(TEMPLATE, &format!("{prefix}-{{seq:3}}"));
    let expected = r.expected(Some([&format!("{prefix}-005"), &format!("{prefix}-006")]));
    let suffixes: Vec<_> = expected.iter().map(|row| &row.to[prefix.len()..]).collect();
    let visible =
        |painted: &[String], suffix: &str| painted.iter().any(|name| name.starts_with("LongFile") && name.contains('…') && name.ends_with(suffix));
    r.preview_when(&expected, "visible long-name suffixes", |painted| suffixes.iter().all(|suffix| visible(painted, suffix)));
    r.size = egui::vec2(570.0, 240.0);
    r.idle();
    let window = r.rect("dialog:window");
    assert!(r.ctx.content_rect().contains_rect(window), "the short dialog fits: {window:?}");
    assert!(suffixes.iter().any(|suffix| !visible(&r.painted, suffix)), "at least one preview row starts below the scroll clip");
    let at = r.visible(TEMPLATE).center();
    r.frame(vec![Event::PointerMoved(at)]);
    r.frame(vec![Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -500.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    }]);
    for _ in 0..24 {
        if suffixes.iter().all(|suffix| visible(&r.painted, suffix)) {
            break;
        }
        r.frame(vec![]);
    }
    assert!(suffixes.iter().all(|suffix| visible(&r.painted, suffix)), "scroll to both preview rows with distinct painted endings");
    assert!(expected.iter().all(|row| !r.painted.contains(&row.to)), "full destination names do not already paint in the short window");
    assert!(r.ctx.content_rect().contains_rect(r.rect("dialog:window")));

    // No hover or requested focus: reach each elided destination by a real Tab and read its tooltip.
    r.frame(vec![Event::PointerGone]);
    let mut read = [false; 2];
    for _ in 0..24 {
        r.key(Key::Tab, Modifiers::NONE);
        r.frame(vec![]);
        for (i, row) in expected.iter().enumerate() {
            read[i] |= r.painted.contains(&row.to);
        }
        if read.iter().all(|&full_name| full_name) {
            break;
        }
    }
    assert_eq!(read, [true; 2], "Tab reveals both entire destination names without a pointer");
    r.cancel();
}
