//! The Lens Profile picker (issue #1049) on the framework's popover, driven by raw pointer and keyboard events: it
//! opens on a click with the search box ready, typing narrows the lenses, a click picks one and closes it, Esc closes
//! it without a pick, and a measuring run publishes nothing. Screen readers hear a combo box named "Lens Profile".
use std::sync::Arc;

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect};

use crate::headless::HeadlessView;
use crate::widgets::take_registries;

const FACE: &str = "dropdown:lensProfileChoose";
const SEARCH: &str = "lensProfileSearch";

struct Frames {
    ctx: egui::Context,
    time: f64,
    names: Vec<String>,
    current: String,
    picked: Vec<String>,
    asked: usize,
    measure: bool,
    rects: Vec<(String, Rect)>,
    hits: Vec<(String, crate::widgets::WidgetHit)>,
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
        let names = ["Testcam 18-55mm f/3.5-5.6", "Testcam 50mm f/1.8", "Othercam 35mm f/2"].map(str::to_owned).to_vec();
        let mut f = Self {
            ctx,
            time: 0.0,
            names,
            current: "Choose…".into(),
            picked: vec![],
            asked: 0,
            measure: false,
            rects: vec![],
            hits: vec![],
            nodes: vec![],
        };
        f.settle();
        f
    }

    fn frame(&mut self, events: Vec<Event>) {
        let _ = take_registries(&self.ctx);
        self.time += 0.02;
        let raw = HeadlessView::raw_input(egui::vec2(700.0, 500.0), 1.0, self.time, events);
        let ctx = self.ctx.clone();
        let mut out = ctx.run_ui(raw, |ui| {
            if self.measure {
                // (what earlier work of this pass registered is not the measuring run's)
                let _ = take_registries(&ctx);
                craft::ui::runtime::measure::run(&ctx, || {
                    let mut child = ui.new_child(egui::UiBuilder::new().sizing_pass().max_rect(ui.max_rect()));
                    let picked = super::show(&mut child, 7, &self.current, || panic!("a measuring run must not ask for the lenses"));
                    assert_eq!(picked, None);
                });
                let (rects, _) = take_registries(&ctx);
                assert!(rects.is_empty(), "no automation targets from a measuring run: {rects:?}");
            }
            let names = &self.names;
            let asked = &mut self.asked;
            let picked = ui
                .horizontal(|ui| {
                    super::show(ui, 7, &self.current, || {
                        *asked += 1;
                        names.clone()
                    })
                })
                .inner;
            self.picked.extend(picked);
        });
        out.textures_delta.clear();
        if let Some(update) = out.platform_output.accesskit_update {
            self.nodes = update.nodes.into_iter().map(|(_, node)| node).collect();
        }
        (self.rects, self.hits) = take_registries(&ctx);
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.frame(vec![]);
        }
    }

    fn has(&self, name: &str) -> bool {
        self.rects.iter().any(|(id, _)| id == name)
    }

    fn rows(&self) -> usize {
        self.rects.iter().filter(|(id, _)| id.starts_with("lensProfileOption:")).count()
    }

    fn click(&mut self, name: &str) {
        let at = self.rects.iter().find(|(id, _)| id == name).unwrap_or_else(|| panic!("missing {name}: {:?}", self.rects)).1.center();
        self.frame(vec![Event::PointerMoved(at)]);
        self.frame(vec![pointer(at, true)]);
        self.frame(vec![pointer(at, false)]);
        self.settle();
    }

    fn key(&mut self, key: Key) {
        self.frame(
            [true, false].map(|pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE }).to_vec(),
        );
        self.settle();
    }

    fn combo(&self) -> &egui::accesskit::Node {
        self.nodes.iter().find(|n| n.role() == Role::ComboBox && n.label() == Some("Lens Profile")).expect("a combo box named Lens Profile")
    }
}

fn pointer(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
}

/// A click opens the list with the search box focused; typing narrows it; a click on a lens picks it and closes.
#[test]
fn typing_narrows_the_lenses_and_a_click_picks_one() {
    let mut f = Frames::new();
    assert!(!f.has(SEARCH) && f.asked == 0, "closed, and the lenses aren't asked for");
    assert_eq!(f.combo().value(), Some("Choose…"));
    assert_eq!(f.combo().is_expanded(), Some(false));
    f.click(FACE);
    assert!(f.has(SEARCH), "open: {:?}", f.rects);
    assert_eq!(f.rows(), 3);
    assert_eq!(f.combo().is_expanded(), Some(true));
    assert!(crate::text_field::focused(&f.ctx, SEARCH), "the search box has the keyboard");
    f.frame(vec![Event::Text("testcam 50".to_owned())]);
    f.settle();
    assert_eq!(f.rows(), 1, "every word typed, any case");
    f.click("lensProfileOption:0");
    assert_eq!(f.picked, ["Testcam 50mm f/1.8"]);
    assert!(!f.has(SEARCH) && f.rows() == 0, "picking closes it");
    // it opens again with an empty search
    f.click(FACE);
    assert_eq!(f.rows(), 3);
}

/// Esc closes the list, picks nothing and gives the keyboard back to the dropdown.
#[test]
fn escape_closes_without_a_pick() {
    let mut f = Frames::new();
    f.click(FACE);
    assert!(f.has(SEARCH));
    f.key(Key::Escape);
    assert!(!f.has(SEARCH) && f.rows() == 0, "closed: {:?}", f.rects);
    assert!(f.picked.is_empty());
    let face = f.hits.iter().find(|(id, _)| id == FACE).expect("the dropdown").1.id;
    assert_eq!(f.ctx.memory(|m| m.focused()), Some(face), "the keyboard is back on the dropdown");
}

/// A framework measuring run of the row neither opens nor picks, asks for no lenses and registers nothing, while the
/// real run keeps its open list and search.
#[test]
fn a_measuring_run_publishes_nothing() {
    let mut f = Frames::new();
    f.measure = true;
    f.settle();
    f.click(FACE);
    f.frame(vec![Event::Text("other".to_owned())]);
    f.settle();
    assert_eq!(f.rows(), 1, "the real run's search is kept");
    f.click("lensProfileOption:0");
    assert_eq!(f.picked, ["Othercam 35mm f/2"]);
}

/// The list stops at its row limit and says how many matching lenses are past it.
#[test]
fn a_cut_lens_list_counts_the_lenses_left_out() {
    let names: Vec<String> = (0..250).map(|i| format!("Lens {i:03}mm")).chain(["Zoom 18-55mm".to_string()]).collect();
    let (shown, more) = super::matching(&names, "", super::ROWS);
    assert_eq!((shown.len(), more), (200, 51));
    let (shown, more) = super::matching(&names, "lens 24", 5);
    assert_eq!(shown, ["Lens 024mm", "Lens 124mm", "Lens 224mm", "Lens 240mm", "Lens 241mm"]);
    assert_eq!(more, 8, "Lens 242mm to Lens 249mm");
    let (shown, more) = super::matching(&names, "ZOOM 18", 200);
    assert_eq!((shown.len(), more), (1, 0), "every word, any case");
}

/// The keyboard alone picks a lens: Tab from the search box to the first lens, Enter picks it.
#[test]
fn tab_and_enter_pick_a_lens() {
    let mut f = Frames::new();
    f.click(FACE);
    assert!(crate::text_field::focused(&f.ctx, SEARCH));
    f.key(Key::Tab);
    f.key(Key::Enter);
    assert_eq!(f.picked, ["Testcam 18-55mm f/3.5-5.6"]);
    assert!(!f.has(SEARCH), "picking closes it");
}
