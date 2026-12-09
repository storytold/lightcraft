//! Actual Masks-list right-click menu: Delete All Masks (issue #2466), in a framework-installed egui
//! context. No photo rendering, AI masks/models, OS UI or filesystem services are started.
use std::collections::BTreeMap;

use egui::{Event, Modifiers, PointerButton, Rect};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::Mask;
use serde_json::{Value, json};

use crate::headless::HeadlessView;
use crate::{LightcraftApp, Services};

fn drain(mut output: egui::FullOutput) {
    output.textures_delta.clear();
    output.platform_output.commands.clear();
    output.viewport_output.clear();
    output.shapes.clear();
}

struct Fixture {
    app: LightcraftApp,
    ctx: egui::Context,
    /// The edited photo, then a second photo that has a mask of its own.
    photos: [PhotoId; 2],
    /// The edited photo's three masks, in list order.
    masks: [u32; 3],
    /// The second photo's only mask: the same ID as the edited photo's first one.
    other_mask: u32,
    tick: u32,
    journal_start: usize,
    rects: BTreeMap<String, Rect>,
}

impl Fixture {
    fn new() -> Self {
        let mut app =
            LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, local_places: Some(vec![]), ..Default::default() });
        let ids: Vec<_> = app.session.visible_cloned().into_iter().take(2).collect();
        let photos = [ids[0], ids[1]];
        app.run("library.select", json!({"ids":[photos[1].0],"active":photos[1].0})).unwrap();
        app.run("mask.add", json!({"kind":"linear","name":"Other photo mask"})).unwrap();
        let other_mask = app.session.active_mask.unwrap();
        app.run("library.select", json!({"ids":[photos[0].0],"active":photos[0].0})).unwrap();
        let mut masks = [0; 3];
        for (slot, (kind, name)) in masks.iter_mut().zip([("linear", "First mask"), ("radial", "Second mask"), ("linear", "Third mask")]) {
            app.run("mask.add", json!({"kind":kind,"name":name})).unwrap();
            *slot = app.session.active_mask.unwrap();
        }
        app.run("panel.masking", json!({})).unwrap();
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        app.install_framework(&ctx);
        let journal_start = app.session.journal.len();
        let mut f = Self { app, ctx, photos, masks, other_mask, tick: 0, journal_start, rects: BTreeMap::new() };
        for _ in 0..3 {
            f.frame(vec![]);
        }
        f
    }

    fn frame(&mut self, mut events: Vec<Event>) {
        assert!(self.app.session.library.is_none() && self.app.session.library_folder.is_none());
        assert!(!self.app.session.segmenter.analyzing() && !self.app.session.segmenter.busy());
        let mods = events
            .iter()
            .find_map(|e| match e {
                Event::Key { modifiers, .. } | Event::PointerButton { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        events.insert(0, Event::ModifiersChanged(mods));
        crate::widgets::take_registries(&self.ctx);
        self.tick += 1;
        let raw = HeadlessView::raw_input(egui::vec2(1000.0, 1400.0), 1.0, f64::from(self.tick) / 60.0, events);
        let app = &mut self.app;
        let mut published = (vec![], vec![]);
        let out = self.ctx.run_ui(raw, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                ui.set_max_width(360.0);
                if let Some(id) = app.session.active() {
                    super::show(app, ui, id);
                }
            });
            let now = crate::widgets::take_registries(root.ctx());
            published = if root.ctx().will_discard() { (vec![], vec![]) } else { now };
        });
        drain(out);
        self.rects = published.0.into_iter().collect();
    }

    fn rect(&self, key: &str) -> Rect {
        *self.rects.get(key).unwrap_or_else(|| panic!("missing {key}: {:?}", self.rects.keys()))
    }

    fn has(&self, key: &str) -> bool {
        self.rects.contains_key(key)
    }

    /// The same four real input passes a user's click makes: move, press, release, one idle pass.
    fn click_button(&mut self, key: &str, button: PointerButton) {
        let at = self.rect(key).center();
        self.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE }]);
        }
        self.frame(vec![]);
    }

    fn open_menu_of(&mut self, mask: u32) {
        self.click_button(&format!("mask:{mask}"), PointerButton::Secondary);
        assert!(self.has("maskMenu:delete"), "the right-click menu of mask {mask} is open");
    }

    fn masks_of(&self, photo: PhotoId) -> Vec<Mask> {
        self.app.session.develop_of(photo).unwrap().masks.clone()
    }

    fn documents(&self) -> Value {
        json!(self.photos.map(|p| serde_json::to_value(self.app.session.catalog.photo(p).unwrap()).unwrap()))
    }

    fn commands(&self) -> &[(String, Value)] {
        self.app.session.journal.get(self.journal_start..).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let raw = HeadlessView::raw_input(egui::vec2(1000.0, 1400.0), 1.0, f64::from(self.tick + 1) / 60.0, vec![]);
            drain(self.ctx.run_ui(raw, |_| {}));
            crate::widgets::take_registries(&self.ctx);
        }
    }
}

/// The reported gap: every mask of a photo had to be deleted in turn. The entry sits right under
/// Delete Mask, takes only the edited photo's masks, is one Undo step, and Undo brings all back.
#[test]
fn delete_all_masks_in_the_mask_menu_clears_the_photo_in_one_undo_step() {
    let mut f = Fixture::new();
    assert_eq!(f.masks_of(f.photos[0]).len(), 3);
    let other_before = f.masks_of(f.photos[1]);
    assert_eq!(other_before.len(), 1);
    let documents = f.documents();
    let undo = f.app.session.undo.len();
    // O hid two overlays: one of the edited photo, one of the other photo (the colliding mask ID)
    f.app.ui.mask_overlay_hidden.push((f.photos[0], f.masks[1]));
    f.app.ui.mask_overlay_hidden.push((f.photos[1], f.other_mask));

    f.open_menu_of(f.masks[1]);
    assert!(f.has("maskMenu:deleteAll"), "the menu offers Delete All Masks");
    let (delete, all) = (f.rect("maskMenu:delete"), f.rect("maskMenu:deleteAll"));
    assert!(all.top() >= delete.bottom() - 0.5, "Delete All Masks sits below Delete Mask: {delete:?} vs {all:?}");
    f.click_button("maskMenu:deleteAll", PointerButton::Primary);

    assert!(f.masks_of(f.photos[0]).is_empty(), "every mask of the edited photo is gone");
    assert_eq!(f.app.session.active_mask, None);
    assert_eq!(f.masks_of(f.photos[1]), other_before, "the other photo keeps its mask, whatever its ID");
    assert_eq!(f.commands(), &[("mask.deleteAll".to_string(), json!({}))], "one command, no per-mask deletes");
    assert_eq!(f.app.session.undo.len(), undo + 1, "one Undo step for all three");
    assert!(!f.has("maskMenu:deleteAll"), "the menu closed");
    assert!(f.masks.iter().all(|m| !f.has(&format!("mask:{m}"))), "no mask row is left in the list");
    assert!(
        f.app.ui.mask_overlay_hidden == [(f.photos[1], f.other_mask)],
        "the freed mask IDs do not start hidden; the other photo's mark stays: {:?}",
        f.app.ui.mask_overlay_hidden
    );

    f.app.run("edit.undo", json!({})).unwrap();
    f.frame(vec![]);
    assert_eq!(f.documents(), documents, "Undo restores every mask of both photos exactly");
    assert_eq!(f.app.session.undo.len(), undo);
}

/// Control: the entry next to it is unchanged. Delete Mask still removes only the mask it was
/// opened on, so a swapped or merged wiring of the two entries fails here.
#[test]
fn delete_mask_still_removes_only_the_mask_its_menu_belongs_to() {
    let mut f = Fixture::new();
    let other_before = f.masks_of(f.photos[1]);
    f.open_menu_of(f.masks[1]);
    f.click_button("maskMenu:delete", PointerButton::Primary);
    let left: Vec<u32> = f.masks_of(f.photos[0]).iter().map(|m| m.id).collect();
    assert_eq!(left, [f.masks[0], f.masks[2]], "only the middle mask is deleted");
    assert_eq!(f.masks_of(f.photos[1]), other_before);
    assert_eq!(f.commands(), &[("mask.delete".to_string(), json!({"id": f.masks[1]}))]);
}
