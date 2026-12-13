//! Settings ▸ Other Computers: pairing with another computer by its buttons, the code both screens show
//! named for screen readers.

use std::sync::Arc;

use egui::{Rect, vec2};
use lightcraft_peer::keystore::MemKeyStore;
use serde_json::{Value, json};

use crate::headless::HeadlessView;
use crate::{LightcraftApp, Services};

fn temp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-ui-computers-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn computer(root: &std::path::Path, name: &str) -> lightcraft_engine::Session {
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.peers.configure(Arc::new(MemKeyStore::default()), root.join(format!("{name}-peers.json")), "127.0.0.1:0");
    s.open_library(root.join(name), false).unwrap();
    s.execute("peer.setName", &json!({"name": name})).unwrap();
    s
}

/// The tab drawn frame after frame: clicks land on registered widgets; what screen readers get is kept.
struct Tab {
    ctx: egui::Context,
    frame: u64,
    widgets: Vec<(String, Rect)>,
    /// (role, name) of every AccessKit node of the last frame.
    nodes: Vec<(String, String)>,
}

impl Tab {
    fn new() -> Tab {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        ctx.enable_accesskit();
        // the framework the app's controls run on, as the window installs it
        let spec = craft::ui::InstallSpec::new(craft::host::target::ShellInfo::default(), std::sync::Arc::new(craft::window::system::NoWindows));
        craft::ui::install(&ctx, spec).expect("the framework installs");
        Tab { ctx, frame: 0, widgets: Vec::new(), nodes: Vec::new() }
    }

    fn draw(&mut self, app: &mut LightcraftApp, click: Option<&str>) {
        self.draw_with(app, click, &mut |app, ui, t| crate::panels::computers::settings_tab(app, ui, t));
    }

    fn draw_with(
        &mut self,
        app: &mut LightcraftApp,
        click: Option<&str>,
        body: &mut dyn FnMut(&mut LightcraftApp, &mut egui::Ui, &crate::theme::Tokens),
    ) {
        let Some(id) = click else {
            return self.frame_with(app, Vec::new(), body);
        };
        let at = self.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.center()).unwrap_or_else(|| panic!("{id} not drawn: {:?}", self.widgets));
        // a click as a person makes it, over three frames: the framework's buttons act on a release that follows a press
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
            self.frame_with(app, events, body);
        }
    }

    fn frame_with(
        &mut self,
        app: &mut LightcraftApp,
        events: Vec<egui::Event>,
        body: &mut dyn FnMut(&mut LightcraftApp, &mut egui::Ui, &crate::theme::Tokens),
    ) {
        self.frame += 1;
        let raw = HeadlessView::raw_input(vec2(700.0, 1600.0), 1.0, self.frame as f64 / 60.0, events);
        let mut out = self.ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                let t = crate::theme::Tokens::get(ui.ctx());
                body(app, ui, &t);
            });
        });
        out.textures_delta.clear();
        self.widgets = crate::widgets::take_registry(&self.ctx);
        if let Some(update) = out.platform_output.accesskit_update.take() {
            self.nodes =
                update.nodes.iter().map(|(_, n)| (format!("{:?}", n.role()), n.label().or(n.value()).unwrap_or_default().to_string())).collect();
        }
    }

    fn says(&self, start: &str) -> Option<String> {
        self.nodes.iter().map(|(_, name)| name).find(|n| n.starts_with(start)).cloned()
    }

    /// Draw until `done`, at most a few seconds of frames.
    fn until(&mut self, app: &mut LightcraftApp, done: impl Fn(&Tab) -> bool) -> bool {
        self.until_with(app, done, &mut |app, ui, t| crate::panels::computers::settings_tab(app, ui, t))
    }

    fn until_with(
        &mut self,
        app: &mut LightcraftApp,
        done: impl Fn(&Tab) -> bool,
        body: &mut dyn FnMut(&mut LightcraftApp, &mut egui::Ui, &crate::theme::Tokens),
    ) -> bool {
        for _ in 0..600 {
            self.draw_with(app, None, body);
            if done(self) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }
}

#[test]
fn pairing_by_the_tabs_buttons_with_the_code_named_for_screen_readers() {
    let root = temp("pair");
    let mut app = LightcraftApp::new(computer(&root, "Desk"), Services::default());
    let mut tab = Tab::new();
    tab.draw(&mut app, None);
    tab.draw(&mut app, None);
    assert!(tab.says("Fingerprint ").is_some(), "the fingerprint is named: {:?}", tab.nodes);
    tab.draw(&mut app, Some("button:pairComputer"));
    let port = app.session.peer_port().expect("open for pairing: listening");
    // the laptop asks to pair, and says yes once its owner has compared the codes
    let laptop = std::thread::spawn(move || {
        let mut s = computer(&root, "Laptop");
        let asked: Value = s.execute("peer.pair", &json!({"address": format!("127.0.0.1:{port}")})).unwrap();
        let done = s.execute("peer.confirmPair", &json!({"accept": true})).unwrap();
        (asked["code"].as_str().unwrap_or_default().to_string(), done, root)
    });
    assert!(tab.until(&mut app, |t| t.says("Pairing code ").is_some()), "the code is shown: {:?}", tab.nodes);
    let shown = tab.says("Pairing code ").unwrap_or_default();
    let button = tab.widgets.iter().map(|(w, _)| w.clone()).find(|w| w.starts_with("button:codesMatch-")).expect("The Codes Match");
    tab.draw(&mut app, Some(&button));
    let (code, done, root) = laptop.join().unwrap();
    assert_eq!(shown, format!("Pairing code {code}"), "the same code on both screens");
    assert_eq!(done["paired"], json!(true), "{done}");
    assert!(tab.until(&mut app, |t| t.says("Paired with Laptop").is_some()), "{:?}", tab.nodes);
    let info = app.session.execute("peer.info", &json!({})).unwrap();
    assert_eq!(info["paired"][0]["name"], json!("Laptop"));
    let _ = std::fs::remove_dir_all(&root);
}

/// The Pair a Computer window takes its owner through the steps: find the other computer, compare the code,
/// then the computer paired; the top bar's panel then lists it, its network row named for screen readers.
#[test]
fn the_pairing_window_goes_step_by_step_and_the_panel_lists_the_computer() {
    let root = temp("window");
    let mut app = LightcraftApp::new(computer(&root, "Desk"), Services::default());
    app.session.execute("peer.visible", &json!({"on": true})).unwrap();
    let port = app.session.peer_port().expect("open for pairing: listening");
    let (mut after, mut errors, mut close) = (0u64, 0u64, false);
    let mut tab = Tab::new();
    let mut window = |app: &mut LightcraftApp, ui: &mut egui::Ui, t: &crate::theme::Tokens| {
        crate::panels::computers::pair_dialog(app, ui, t, &mut after, &mut errors, &mut close);
    };
    tab.draw_with(&mut app, None, &mut window);
    tab.draw_with(&mut app, None, &mut window);
    assert!(tab.says("Step 1 of 2").is_some(), "first, find the other computer: {:?}", tab.nodes);
    let laptop = std::thread::spawn(move || {
        let mut s = computer(&root, "Laptop");
        let asked: Value = s.execute("peer.pair", &json!({"address": format!("127.0.0.1:{port}")})).unwrap();
        let done = s.execute("peer.confirmPair", &json!({"accept": true})).unwrap();
        (asked["code"].as_str().unwrap_or_default().to_string(), done, root)
    });
    assert!(tab.until_with(&mut app, |t| t.says("Pairing code ").is_some(), &mut window), "then the code: {:?}", tab.nodes);
    assert!(tab.says("Step 2 of 2").is_some());
    let button = tab.widgets.iter().map(|(w, _)| w.clone()).find(|w| w.starts_with("button:codesMatch-")).expect("The Codes Match");
    tab.draw_with(&mut app, Some(&button), &mut window);
    let (code, done, root) = laptop.join().unwrap();
    assert_eq!(done["paired"], json!(true), "{done}");
    assert!(tab.until_with(&mut app, |t| t.says("Paired with Laptop").is_some(), &mut window), "{:?}", tab.nodes);
    tab.draw_with(&mut app, Some("button:pairDone"), &mut window);
    drop(window);
    assert!(close, "Done closes the window");
    assert!(!code.is_empty());
    // the panel lists the computer, and names this computer's address row
    let mut panel = |app: &mut LightcraftApp, ui: &mut egui::Ui, t: &crate::theme::Tokens| crate::panels::computers::popover(app, ui, t);
    tab.draw_with(&mut app, None, &mut panel);
    tab.draw_with(&mut app, None, &mut panel);
    assert!(tab.says("Laptop").is_some(), "{:?}", tab.nodes);
    assert!(tab.says(&format!("{} ", crate::i18n::tr("Address"))).is_some(), "{:?}", tab.nodes);
    let _ = std::fs::remove_dir_all(&root);
}

/// An album's menu shares it with the other computers, and its row then shows it is. A folder shared shares
/// the albums in it: their rows show it too, and their own item can't stop it alone.
#[test]
fn an_albums_menu_shares_it_and_a_shared_folder_shares_what_it_holds() {
    use crate::headless::Headless;
    use lightcraft_catalog::AlbumId;
    let root = temp("share");
    let mut h = Headless::new(LightcraftApp::new(computer(&root, "Desk"), Services { png: None, ..Default::default() }), [1300.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "sidebar": ["albums"]}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    let id = |r: Value| r["id"].as_u64().unwrap();
    let album = id(h.app.run("album.create", json!({"name": "Trip"})).unwrap());
    let folder = id(h.app.run("album.create", json!({"name": "Work", "folder": true})).unwrap());
    let inside = id(h.app.run("album.create", json!({"name": "Client", "parent": folder})).unwrap());
    for _ in 0..4 {
        h.step();
    }
    let widget = |h: &Headless, w: &str| h.app.widgets.iter().find(|(x, _)| x == w).map(|(_, r)| *r);
    let click = |h: &mut Headless, at: egui::Pos2, button: egui::PointerButton| {
        h.app.synthetic.push(egui::Event::PointerMoved(at));
        h.step();
        for pressed in [true, false] {
            h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        h.step();
    };
    let share_from_menu = |h: &mut Headless, row: &str, item: &str| {
        let at = widget(h, row).unwrap_or_else(|| panic!("{row} drawn")).center();
        click(h, at, egui::PointerButton::Secondary);
        let at = widget(h, item).unwrap_or_else(|| panic!("{item} in the menu")).center();
        click(h, at, egui::PointerButton::Primary);
    };
    assert!(h.app.session.shared_albums().is_empty(), "nothing is shared to begin with");
    assert!(widget(&h, &format!("sharedMark:album:{album}")).is_none());
    share_from_menu(&mut h, &format!("source:album:{album}"), &format!("albumShare:{album}"));
    assert_eq!(h.app.session.shared_albums().get(&AlbumId(album)), Some(&true), "shared by its menu");
    assert!(widget(&h, &format!("sharedMark:album:{album}")).is_some(), "its row shows it");
    share_from_menu(&mut h, &format!("source:folder:{folder}"), &format!("albumShare:{folder}"));
    assert_eq!(h.app.session.shared_albums().get(&AlbumId(inside)), Some(&false), "the album in the folder is shared through it");
    assert!(widget(&h, &format!("sharedMark:album:{inside}")).is_some());
    share_from_menu(&mut h, &format!("source:album:{inside}"), &format!("albumShare:{inside}"));
    assert_eq!(h.app.session.shared_albums().get(&AlbumId(inside)), Some(&false), "its own item can't stop what its folder does");
    let _ = std::fs::remove_dir_all(&root);
}
