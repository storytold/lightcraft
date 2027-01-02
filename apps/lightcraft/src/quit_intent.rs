//! Whether the person asked LightCraft to quit, for what the host decides after the window is
//! gone (issue #6901): its GPU device was lost, or its renderer panicked.
//!
//! The one record every quit goes through, read by both ways out (macOS `App::on_exit`, and
//! `main` after the event loop, including after a renderer panic). A quit counts from the moment
//! it is asked for until the person takes it back (Cancel in the quit prompt): chosen in the menu
//! bar and not read yet, taken from Finder and not handed on yet, and from then on whatever the
//! window is carrying out ([`lightcraft_ui_egui::LightcraftApp::quitting`]: the quit prompt, the
//! wait for Trash work, the close), and what was asked for while the window closed on a lost device
//! (the closing passes and the control and agent intake, including during panic cleanup).

use std::sync::Arc;
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};

/// Clones share one record: the host keeps one to decide what follows a lost window, the menu's
/// queue, Finder and the window keep the others.
#[derive(Clone, Default)]
pub struct QuitIntent(Arc<Asked>);

#[derive(Default)]
struct Asked {
    /// Quits chosen in the menu bar that the window has not read yet (macOS).
    #[cfg(any(target_os = "macos", test))]
    menu: AtomicUsize,
    /// A quit Finder sent that the window took and has not handed to the app yet (macOS).
    #[cfg(any(target_os = "macos", test))]
    finder: AtomicBool,
    /// The window is carrying out a quit, as of its last pass or the loss.
    window: AtomicBool,
    /// A quit asked for while the window closed on a lost device, which the window will never
    /// carry out (`App::note_quit_while_closing`): nothing can take it back.
    closing: AtomicBool,
}

impl QuitIntent {
    /// The person asked to quit and did not take it back, whether the window read it or not.
    pub fn asked(&self) -> bool {
        #[cfg(any(target_os = "macos", test))]
        if self.0.menu.load(Ordering::SeqCst) > 0 || self.0.finder.load(Ordering::SeqCst) {
            return true;
        }
        self.0.window.load(Ordering::SeqCst) || self.0.closing.load(Ordering::SeqCst)
    }

    /// A quit was asked for while the window closed on a lost device: it counts to the end.
    pub fn asked_while_closing(&self) {
        self.0.closing.store(true, Ordering::SeqCst);
    }

    /// What the window is carrying out now ([`lightcraft_ui_egui::LightcraftApp::quitting`]),
    /// noted after each pass and as the window closes on a loss.
    pub fn note_window(&self, quitting: bool) {
        self.0.window.store(quitting, Ordering::SeqCst);
    }

    /// A Quit was chosen in the menu bar.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn menu_chosen(&self) {
        self.0.menu.fetch_add(1, Ordering::SeqCst);
    }

    /// Remove a Quit from the menu's count after recording who will carry it out.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn menu_read(&self) {
        let _ = self.0.menu.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
    }

    /// The window took a quit from Finder.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn finder_taken(&self) {
        self.0.finder.store(true, Ordering::SeqCst);
    }

    /// The quit Finder sent is handed to the app, which carries it out from now on: whether one was.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn finder_handed_on(&self) -> bool {
        if !self.0.finder.load(Ordering::SeqCst) {
            return false;
        }
        self.note_window(true);
        self.0.finder.swap(false, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #6901: a quit counts from where it is asked for to the window, and only while the window
    /// still carries it out: one the person took back counts as none.
    #[test]
    fn a_quit_counts_until_the_window_lets_it_go() {
        let intent = QuitIntent::default();
        let host = intent.clone();
        assert!(!host.asked());
        intent.finder_taken();
        assert!(host.asked(), "taken from Finder, not handed on");
        assert!(intent.finder_handed_on());
        assert!(host.asked(), "the window took the quit before it could finish handling it");
        assert!(!intent.finder_handed_on(), "the same quit isn't delivered twice");
        intent.note_window(false);
        assert!(!host.asked(), "taken back");
    }
}
