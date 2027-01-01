//! Native macOS menus use the same LightCraft command model as the in-window menus.
//! craft-menu owns AppKit, standard application/window roles, responder routing and shortcuts.
use craft_menu::{Chord, CommandRef, Gate, Item, ItemRole, Layout, LayoutOptions, Menu, MenuBar, MenuRole, Node, mac, mac_layout};
use lightcraft_ui_egui::menubar::{self, MenuNode, NativeCommand};
use lightcraft_ui_egui::{LightcraftApp, channel, i18n};
use std::cell::RefCell;
use std::collections::HashSet;

const CONTEXTUAL: &[&str] = &["X", "Delete", "Cmd+Up", "Cmd+Down"];

fn translated(english: &'static str) -> String {
    let key = match english {
        "About {app}" => "About LightCraft",
        "Hide {app}" => "Hide LightCraft",
        "Quit {app}" => "Quit LightCraft",
        _ => english,
    };
    i18n::tr(key).replace("LightCraft", channel::name())
}

fn rows(app: &LightcraftApp, nodes: &[MenuNode], seen: &mut HashSet<(String, String)>) -> Vec<Node> {
    nodes
        .iter()
        .filter_map(|node| {
            Some(match node {
                MenuNode::Separator => Node::Separator,
                MenuNode::Submenu { id, label, children } => {
                    let sub = Node::submenu(menubar::display_submenu_label(id.as_deref(), label), rows(app, children, seen)).english(label);
                    if let Some(id) = id { sub.keyed(id) } else { sub }
                }
                // The shared layout supplies Cmd+Q, but the app command must remain explicit:
                // LightCraft saves and exits without closing the eframe viewport (#444).
                MenuNode::Item { id, label, .. } if id == "app.quit" => Item::new(CommandRef::new(id), label.clone()).role(ItemRole::Quit).into(),
                MenuNode::Item { id, params, label, shortcut, enabled, checked } => {
                    let (mut text, native_key) = menubar::native_item_presentation(&app.ui.settings.keymap, id, params, label, shortcut.as_deref());
                    let duplicate = !seen.insert((id.clone(), params.to_string()));
                    let chord = native_key.filter(|key| !duplicate && !CONTEXTUAL.contains(key)).and_then(|key| Chord::parse(key).ok());
                    // craft-menu only gives AppKit Cmd or Ctrl equivalents. Keep the visible hint
                    // for all tool, ratings, and contextual shortcuts without intercepting those keys.
                    let equivalent = chord.filter(|chord| chord.mods.cmd || chord.mods.ctrl);
                    if equivalent.is_none()
                        && !duplicate
                        && let Some(key) = native_key
                    {
                        text.push_str(&format!(" ({})", menubar::shortcut_text(key, true)));
                    }
                    let mut item = Item::new(CommandRef::with_params(id, params.clone()), text).enabled(*enabled).english(label);
                    if let Some(checked) = checked {
                        item = item.check(*checked);
                    }
                    if let Some(chord) = equivalent {
                        item = item.shortcut(chord);
                    }
                    match id.as_str() {
                        "app.about" => item.role(ItemRole::About),
                        "app.settings" => item.role(ItemRole::Settings),
                        _ => item,
                    }
                    .into()
                }
            })
        })
        .collect()
}

fn layout(app: &LightcraftApp) -> Layout {
    i18n::set_language(app.ui.language);
    let mut seen = HashSet::new();
    let model = MenuBar::new(
        menubar::menu_bar(app)
            .iter()
            .map(|(name, nodes)| {
                let role = match name.as_str() {
                    "File" => MenuRole::File,
                    "Edit" => MenuRole::Edit,
                    "View" => MenuRole::View,
                    "Window" => MenuRole::Window,
                    "Help" => MenuRole::Help,
                    _ => MenuRole::Other,
                };
                Menu::new(i18n::tr(name), rows(app, nodes, &mut seen)).english(name).role(role)
            })
            .collect(),
    );
    // The keymap, not the menu, owns the contextual bindings and reassigned shortcuts.
    let keys = |chord: &Chord| {
        lightcraft_ui_egui::shortcuts::bindable().iter().find_map(|binding| {
            if binding.id == "app.quit" {
                return None;
            }
            let assigned = lightcraft_ui_egui::shortcuts::binding(&app.ui.settings.keymap, binding.id, binding.default)?;
            (Chord::parse(assigned).ok().as_ref() == Some(chord)).then(|| CommandRef::new(binding.id))
        })
    };
    mac_layout(&model, &LayoutOptions::new(channel::name()).label(&translated).keys(&keys))
}

fn gate(app: &LightcraftApp, ctx: &egui::Context) -> Gate {
    Gate::default()
        .modal(menubar::native_command_policy(app, "app.about") == NativeCommand::Blocked)
        .recording_shortcut(app.recording_shortcut.is_some())
        .text_editing(ctx.egui_wants_keyboard_input())
}

pub fn install_fallback(ctx: &egui::Context) {
    if let Err(error) = mac::install_app_menu_with(ctx, &LayoutOptions::new(channel::name()).label(&translated)) {
        log::warn!("macOS app menu: {error}");
    }
}

thread_local! {
    static PANEL_CONTEXT: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
}

/// Called before a file dialog opens, on the main thread. The shared guard remains valid
/// until the final dialog result reaches its worker, even if egui cannot run a modal frame.
pub fn system_panel() -> Option<craft::window::native_menu::SystemPanelGuard> {
    PANEL_CONTEXT.with_borrow(|ctx| ctx.as_ref().and_then(|ctx| mac::system_panel(ctx, &LayoutOptions::new(channel::name()).label(&translated))))
}

pub struct NativeMenu {
    driver: craft_menu::NativeMenu,
    layout: Layout,
    revision: u64,
}

impl NativeMenu {
    pub fn install(app: &LightcraftApp, ctx: &egui::Context) -> Option<Self> {
        let layout = layout(app);
        let Some(mut driver) = mac::install_with(ctx, &layout.bar, mac::MacOptions::default().update_while_open(true))
            .map(|driver| driver.clipboard_keys(craft_menu::ClipboardKeys::RawUnlessTextEditing))
        else {
            install_fallback(ctx);
            return None;
        };
        PANEL_CONTEXT.with_borrow_mut(|slot| *slot = Some(ctx.clone()));
        driver.set_modal_rules(craft_menu::ModalRules::default().in_dialogs(["app.quit"]));
        driver.set_gate(gate(app, ctx));
        let _ = driver.sync_with(&0_u64, || layout.clone());
        Some(Self { driver, layout, revision: 0 })
    }

    pub fn poll(&mut self, app: &LightcraftApp, ctx: &egui::Context) {
        self.driver.set_gate(gate(app, ctx));
        self.driver.poll(ctx);
    }

    pub fn run(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
        self.driver.set_gate(gate(app, ctx));
        let mut quit = false;
        for command in self.driver.take_clicks(ctx) {
            // A menu entry may be stale (selection, recents, dynamic album, or a blocking
            // dialog). Recheck the live model before invoking the app's existing command route.
            if layout(app).bar.items().iter().any(|item| item.command == command && item.enabled)
                && menubar::run_native_command(app, &command.id, command.params) == NativeCommand::Quit
            {
                quit = true;
            }
        }
        quit
    }

    pub fn sync(&mut self, app: &LightcraftApp, ctx: &egui::Context) {
        self.driver.set_gate(gate(app, ctx));
        let next = layout(app);
        if self.layout != next {
            self.layout = next;
            self.revision = self.revision.wrapping_add(1);
        }
        let layout = &self.layout;
        let _ = self.driver.sync_with(&self.revision, || layout.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn app_and_window_menus_are_native_and_tool_keys_remain_hints() {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let model = layout(&app);
        let menu = model.bar.menu(MenuRole::App).unwrap();
        assert!(menu.children.iter().any(|node| matches!(node, Node::Item(item) if item.command.id == "app.about")));
        assert!(menu.children.iter().any(|node| matches!(node, Node::Item(item) if item.command.id == "app.settings")));
        let quit = menu
            .children
            .iter()
            .find_map(|node| match node {
                Node::Item(item) if item.role == Some(ItemRole::Quit) => Some(item),
                _ => None,
            })
            .expect("explicit native Quit");
        assert_eq!(quit.command.id, "app.quit");
        assert_eq!(quit.shortcut, Chord::parse("Cmd+Q").ok());
        assert!(quit.layout_shortcut, "shared driver must return Quit as a click, not close the viewport");
        assert!(Gate::default().modal(true).allows_under(&craft_menu::ModalRules::default().in_dialogs(["app.quit"]), &quit.command));
        assert!(model.bar.menu(MenuRole::Window).is_some());
        assert!(model.bar.items().iter().all(|item| item.shortcut.is_none_or(|chord| chord.mods.cmd || chord.mods.ctrl)));
    }

    #[test]
    fn parameterized_rows_keep_their_commands() {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let a = serde_json::json!({"id": 41});
        let b = serde_json::json!({"id": 42});
        let item = |params: Value, label: &str| MenuNode::Item {
            id: "album.addPhotos".into(),
            params,
            label: label.into(),
            shortcut: None,
            enabled: true,
            checked: None,
        };
        let nodes = rows(&app, &[item(a.clone(), "A&B"), item(b.clone(), "C")], &mut HashSet::new());
        assert!(matches!(&nodes[0], Node::Item(item) if item.command.params == a && item.label == "A&B"));
        assert!(matches!(&nodes[1], Node::Item(item) if item.command.params == b && item.label == "C"));
    }
}
