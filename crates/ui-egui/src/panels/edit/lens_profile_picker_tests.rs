//! The Lens Profile picker (issue #1049) on the framework's searchable dropdown, driven by raw pointer and keyboard
//! events: typing narrows the lenses and the keys pick one, Esc picks nothing and keeps the keyboard on the field,
//! the arrow keys on the closed field pick nothing, and the lenses are asked for once, not on every frame.
use std::sync::Arc;

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect};

use crate::headless::HeadlessView;
use crate::lens_db::Picked;
use crate::widgets::take_registries;

const FACE: &str = "combo:lensProfile";

struct Frames {
    ctx: egui::Context,
    time: f64,
    names: Vec<String>,
    shown: Picked,
    picked: Vec<String>,
    asked: usize,
    rects: Vec<(String, Rect)>,
    nodes: Vec<egui::accesskit::Node>,
}

impl Frames {
    fn new() -> Self {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        ctx.enable_accesskit();
        let spec = craft::ui::InstallSpec::new(craft::host::target::ShellInfo::default(), Arc::new(craft::window::system::NoWindows));
        craft::ui::install(&ctx, spec).unwrap();
        let names = ["Othercam 35mm f/2", "Testcam 18-55mm f/3.5-5.6", "Testcam 50mm f/1.8"].map(str::to_owned).to_vec();
        let mut f = Self { ctx, time: 0.0, names, shown: Picked::Nothing, picked: vec![], asked: 0, rects: vec![], nodes: vec![] };
        f.settle();
        f
    }

    fn frame(&mut self, events: Vec<Event>) {
        let _ = take_registries(&self.ctx);
        self.time += 0.02;
        let raw = HeadlessView::raw_input(egui::vec2(700.0, 500.0), 1.0, self.time, events);
        let ctx = self.ctx.clone();
        let mut out = ctx.run_ui(raw, |ui| {
            let names = &self.names;
            let asked = &mut self.asked;
            ui.set_max_width(260.0);
            let picked = super::show(ui, 7, &self.shown, || {
                *asked += 1;
                names.clone()
            });
            self.picked.extend(picked);
        });
        out.textures_delta.clear();
        if let Some(update) = out.platform_output.accesskit_update {
            self.nodes = update.nodes.into_iter().map(|(_, node)| node).collect();
        }
        (self.rects, _) = take_registries(&ctx);
    }

    fn settle(&mut self) {
        for _ in 0..4 {
            self.frame(vec![]);
        }
    }

    fn face(&self) -> Pos2 {
        self.rects.iter().find(|(id, _)| id == FACE).unwrap_or_else(|| panic!("missing {FACE}: {:?}", self.rects)).1.center()
    }

    fn click_face(&mut self) {
        let at = self.face();
        self.frame(vec![Event::PointerMoved(at)]);
        self.frame(vec![pointer(at, true)]);
        self.frame(vec![pointer(at, false)]);
        self.settle();
    }

    /// A press and a release, each in a pass of its own, as a host delivers them.
    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE }]);
        }
        self.settle();
    }

    fn combo(&self) -> &egui::accesskit::Node {
        self.nodes.iter().find(|n| n.role() == Role::ComboBox && n.label() == Some("Lens Profile")).expect("a combo box named Lens Profile")
    }

    /// Whether the list is open, as screen readers hear it.
    fn open(&self) -> bool {
        self.combo().is_expanded() == Some(true)
    }

    /// The lens rows the open list shows, by name.
    fn rows(&self) -> Vec<String> {
        let mut rows: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.role() == Role::ListBoxOption)
            .filter_map(|n| n.label().or(n.value()).map(str::to_owned))
            .filter(|name| self.names.contains(name))
            .collect();
        rows.dedup();
        rows
    }
}

fn pointer(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
}

/// A click opens the list of lenses; typing narrows it, the keys pick a lens and the list closes. The lenses are asked
/// for once, however many frames the list is open.
#[test]
fn typing_narrows_the_lenses_and_the_keys_pick_one() {
    let mut f = Frames::new();
    assert_eq!(f.combo().value(), Some("Choose…"), "no profile chosen yet");
    f.click_face();
    assert!(f.open());
    assert_eq!(f.rows().len(), 3, "{:?}", f.rows());
    f.frame(vec![Event::Text("testcam 50".to_owned())]);
    f.settle();
    assert_eq!(f.rows(), ["Testcam 50mm f/1.8"], "narrowed");
    f.key(Key::ArrowDown);
    f.key(Key::Enter);
    assert_eq!(f.picked, ["Testcam 50mm f/1.8"]);
    assert!(!f.open(), "picking closes it");
    assert_eq!(f.asked, 1, "the lenses were asked for once");
    // the chosen profile is the field's value, for screen readers too
    f.shown = Picked::Chosen("Testcam 50mm f/1.8".into());
    f.settle();
    assert_eq!(f.combo().value(), Some("Testcam 50mm f/1.8"));
}

/// Esc closes the list, picks nothing and leaves the keyboard on the dropdown.
#[test]
fn escape_closes_without_a_pick() {
    let mut f = Frames::new();
    f.click_face();
    assert!(f.open());
    f.key(Key::ArrowDown);
    f.key(Key::Escape);
    assert!(!f.open(), "closed");
    assert!(f.picked.is_empty());
    // by the keyboard alone: Tab to the field, Enter opens it, Esc closes it and the field keeps the keyboard
    let mut f = Frames::new();
    f.key(Key::Tab);
    let field = f.ctx.memory(|m| m.focused()).expect("Tab reaches the dropdown");
    f.key(Key::Enter);
    assert!(f.open());
    f.key(Key::Escape);
    assert!(!f.open() && f.picked.is_empty());
    assert_eq!(f.ctx.memory(|m| m.focused()), Some(field), "the keyboard is back on the dropdown");
}

/// The arrow keys, Home and End on the closed field change no profile: each step would read the photo's file and change
/// its correction in passing. (The wheel over the closed field steps through the same stops.)
#[test]
fn the_closed_field_steps_no_lens() {
    let mut f = Frames::new();
    f.shown = Picked::Chosen("Testcam 18-55mm f/3.5-5.6".into());
    f.settle();
    // Tab gives the closed field the keyboard
    f.key(Key::Tab);
    for key in [Key::ArrowDown, Key::ArrowUp, Key::End, Key::Home] {
        f.key(key);
    }
    assert!(!f.open());
    assert!(f.picked.is_empty(), "{:?}", f.picked);
    assert_eq!(f.combo().value(), Some("Testcam 18-55mm f/3.5-5.6"), "the field still shows the chosen lens");
}

/// A profile only remembered for the photo's camera and lens, which the photo may not have, is named by the field but is
/// not its value: picking it from the list applies it, where picking the photo's own is no change.
#[test]
fn a_remembered_profile_the_field_shows_can_still_be_picked() {
    let mut f = Frames::new();
    f.shown = Picked::Chosen("Testcam 50mm f/1.8".into());
    f.settle();
    f.click_face();
    f.frame(vec![Event::Text("testcam 50".to_owned())]);
    f.settle();
    f.key(Key::ArrowDown);
    f.key(Key::Enter);
    assert!(f.picked.is_empty(), "the photo's own profile again is no choice: {:?}", f.picked);

    f.shown = Picked::Suggested("Testcam 50mm f/1.8".into());
    f.settle();
    let field = f.combo();
    assert_ne!(field.value(), Some("Testcam 50mm f/1.8"), "not said to be the photo's profile");
    assert!([field.value(), field.placeholder()].iter().flatten().any(|v| v.contains("Testcam 50mm f/1.8")), "but named: {field:?}");
    f.click_face();
    f.frame(vec![Event::Text("testcam 50".to_owned())]);
    f.settle();
    f.key(Key::ArrowDown);
    f.key(Key::Enter);
    assert_eq!(f.picked, ["Testcam 50mm f/1.8"], "a remembered one is applied to the photo when chosen");
}
