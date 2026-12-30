//! The menu bar while a system Open or Save panel is up (macOS).
//!
//! AppKit offers ⌘X/⌘C/⌘V/⌘A/⌘Z to the menu bar before a panel's text field. LightCraft's own items
//! hold those keys, and while a panel runs modally AppKit matches the item but drops its command:
//! nothing is pasted into the panel, and no photo command runs either. So for as long as a panel is
//! open the menu bar is a small one with the standard Edit items, which AppKit sends to the field
//! with the focus. [`NativeMenu::update`](crate::native_menu::NativeMenu::update) puts the app's own
//! bar back, untouched, in the first frame after the last panel has closed.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lightcraft_ui_egui::i18n::tr;
use muda::{Menu, PredefinedMenuItem, Submenu};

/// Which bar is installed. Generic over the bar, so it can be tested without a main-thread
/// `muda::Menu`.
struct Swap<B> {
    /// Panels open now. Shared with their guards: a command's panel closes on its own thread.
    open: Arc<AtomicUsize>,
    /// The panel bar, while it is the installed one.
    bar: Option<B>,
}

/// What the app's menu bar has to do this frame.
#[derive(Debug, PartialEq)]
pub enum Bar<B> {
    /// The app's own bar is installed.
    Own,
    /// A panel is open: leave the menu bar alone.
    Panel,
    /// The last panel has closed: install the app's own bar, then drop this one.
    Restore(B),
}

impl<B> Swap<B> {
    fn new() -> Self {
        Swap { open: Arc::default(), bar: None }
    }

    /// A panel is about to open; `install` puts the panel bar up if it isn't yet.
    fn enter(&mut self, ctx: &egui::Context, install: impl FnOnce() -> B) -> PanelOpen {
        self.open.fetch_add(1, Ordering::SeqCst);
        self.bar.get_or_insert_with(install);
        PanelOpen { open: self.open.clone(), ctx: ctx.clone() }
    }

    fn frame(&mut self) -> Bar<B> {
        if self.open.load(Ordering::SeqCst) > 0 {
            return Bar::Panel;
        }
        self.bar.take().map_or(Bar::Own, Bar::Restore)
    }
}

/// Held while a panel is open, on whichever thread waits for it.
pub struct PanelOpen {
    open: Arc<AtomicUsize>,
    ctx: egui::Context,
}

impl Drop for PanelOpen {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
        // the frame that puts the app's menu bar back: a cancelled panel need not cause one
        self.ctx.request_repaint();
    }
}

thread_local! {
    /// Set on the main thread once the native menu bar is installed.
    static HOST: RefCell<Option<(egui::Context, Swap<Menu>)>> = const { RefCell::new(None) };
}

/// The native menu bar is installed: panels swap it from now on.
pub fn install(ctx: &egui::Context) {
    HOST.with_borrow_mut(|host| *host = Some((ctx.clone(), Swap::new())));
}

/// Puts the panel bar up until the guard is dropped. Call on the main thread, before the panel
/// opens. `None` without a native menu bar.
pub fn enter() -> Option<PanelOpen> {
    HOST.with_borrow_mut(|host| host.as_mut().map(|(ctx, swap)| swap.enter(ctx, install_panel_bar)))
}

/// What the app's menu bar has to do this frame (main thread).
pub fn frame() -> Bar<Menu> {
    HOST.with_borrow_mut(|host| host.as_mut().map_or(Bar::Own, |(_, swap)| swap.frame()))
}

/// The standard items only: their actions go to the focused field, never to LightCraft.
fn install_panel_bar() -> Menu {
    let menu = Menu::new();
    let app = Submenu::new("LightCraft", true);
    let _ = app.append_items(&[
        &PredefinedMenuItem::hide(Some(tr("Hide LightCraft"))),
        &PredefinedMenuItem::hide_others(Some(tr("Hide Others"))),
        &PredefinedMenuItem::show_all(Some(tr("Show All"))),
    ]);
    let edit = Submenu::new(tr("Edit"), true);
    let _ = edit.append_items(&[
        &PredefinedMenuItem::undo(Some(tr("Undo"))),
        &PredefinedMenuItem::redo(Some(tr("Redo"))),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::cut(Some(tr("Cut"))),
        &PredefinedMenuItem::copy(Some(tr("Copy"))),
        &PredefinedMenuItem::paste(Some(tr("Paste"))),
        &PredefinedMenuItem::select_all(Some(tr("Select All"))),
    ]);
    let _ = menu.append_items(&[&app, &edit]);
    menu.init_for_nsapp();
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app's bar, with every LightCraft shortcut, comes back once, after the last panel has
    /// closed, and closing asks for the frame that does it (a cancelled panel causes no other).
    #[test]
    fn the_apps_menu_bar_returns_after_the_last_panel_closes() {
        let ctx = egui::Context::default();
        // (a context of its own: egui reports only the first repaint request before a frame)
        let threaded = egui::Context::default();
        let repaints = Arc::new(AtomicUsize::new(0));
        let seen = repaints.clone();
        threaded.set_request_repaint_callback(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        let mut swap = Swap::new();
        assert_eq!(swap.frame(), Bar::Own);
        let first = swap.enter(&ctx, || "panel bar");
        let second = swap.enter(&threaded, || "a second bar");
        drop(first);
        assert_eq!(swap.frame(), Bar::Panel, "one is still open");
        let before = repaints.load(Ordering::SeqCst);
        // a command's panel closes on its own thread
        std::thread::spawn(move || drop(second)).join().expect("the panel's thread");
        assert!(repaints.load(Ordering::SeqCst) > before, "closing asks for a frame");
        // another panel opens before that frame: the bar stays up for it
        let third = swap.enter(&ctx, || "a third bar");
        assert_eq!(swap.frame(), Bar::Panel);
        drop(third);
        assert_eq!(swap.frame(), Bar::Restore("panel bar"));
        assert_eq!(swap.frame(), Bar::Own, "restored once");
    }
}
