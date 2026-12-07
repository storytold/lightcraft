//! Menu rows AppKit adds to the menu bar by itself, switched off through the app's user defaults
//! (macOS).
//!
//! AppKit puts "Send <app> Feedback" at the top of the Help menu for every app (Feedback
//! Assistant's entry), beside LightCraft's own Help ▸ Send Feedback…. Setting `NSShowFeedbackMenu`
//! to `false` removes it (read on macOS 27 from the app's menu bar).
//!
//! AppKit also inserts its own "Enter Full Screen" row into the View menu (measured: not when
//! LightCraft runs in German, so the menu bar had two rows in English and one in German).
//! LightCraft's row (the menu model's `view.enterFullScreen`) is the one row in every language: it
//! reads "Exit Full Screen" while the window is full screen and takes the system key ⌃⌘F. So
//! `NSFullScreenMenuItemEverywhere` is set to `false` and AppKit adds none.
//!
//! AppKit reads these defaults when it builds the menus, so they are set before the menu bar
//! exists. The values are written to the app's preferences (the safe `setBool:forKey:`; registering
//! them only for the process takes `unsafe`, which this crate forbids) and written again at every
//! start, except in a `--memory` session, which writes nothing (issue #164); a run with
//! `LIGHTCRAFT_NO_PREFS` still writes them.
//!
//! `setBool:forKey:` on the standard user defaults writes the application domain only: the domain
//! named by the app's bundle identifier (by the executable's name for an unbundled `cargo run`),
//! never the global domain other apps read. It reports no error. The process's own copy changes at
//! once, which is what AppKit reads; the copy on disk follows later, and is written again at the next
//! start. What the write cannot change is a domain that ranks above the app's own: a launch argument
//! (`-NSFullScreenMenuItemEverywhere YES`) or a profile an administrator installed. So each key is
//! read back after the write, and one that still reads as on is reported: logged, and a notice
//! ([`still_on_notice`]) names the row that can show twice.

#[cfg(target_os = "macos")]
use objc2_foundation::{NSString, NSUserDefaults};

/// The user defaults that stop AppKit adding a row, each set to `false`, with the LightCraft row
/// AppKit's would sit beside (menu, row; English, the keys of the translation catalogs).
const OFF: &[(&str, (&str, &str))] =
    &[("NSShowFeedbackMenu", ("Help", "Send Feedback…")), ("NSFullScreenMenuItemEverywhere", ("View", "Enter Full Screen"))];

/// Writes [`OFF`] into `defaults` and returns the keys that still read as on afterwards: a domain
/// above the one written holds them, so AppKit adds those rows anyway.
#[cfg(target_os = "macos")]
fn switch_off(defaults: &NSUserDefaults) -> Vec<&'static str> {
    let mut still_on = Vec::new();
    for (key, _) in OFF {
        let name = NSString::from_str(key);
        defaults.setBool_forKey(false, &name);
        if defaults.boolForKey(&name) {
            still_on.push(*key);
        }
    }
    still_on
}

/// Switches off the rows in [`OFF`] for this app and returns the keys a higher domain kept on
/// (logged here; [`still_on_notice`] tells the user). Call before the menu bar is installed.
#[cfg(target_os = "macos")]
pub fn install() -> Vec<&'static str> {
    let still_on = switch_off(&NSUserDefaults::standardUserDefaults());
    if !still_on.is_empty() {
        log::warn!(
            "AppKit menu rows: {} still on after writing false (a launch argument or an installed profile sets it); AppKit adds its own rows",
            still_on.join(", ")
        );
    }
    still_on
}

/// The notice for the keys [`install`] could not switch off, in the user's language: the rows of
/// LightCraft's menu bar that AppKit's own row now sits beside. None when every row is off.
pub fn still_on_notice(still_on: &[&str]) -> Option<String> {
    use lightcraft_ui_egui::i18n::tr;
    let rows: Vec<String> =
        OFF.iter().filter(|(key, _)| still_on.contains(key)).map(|(_, (menu, row))| format!("{} ▸ {}", tr(menu), tr(row))).collect();
    if rows.is_empty() {
        return None;
    }
    let why = tr(
        "A macOS setting outside LightCraft (a launch argument or an installed profile) keeps the system's own menu rows on, so these rows can show twice in the menu bar:",
    );
    Some(format!("{why}\n{}", rows.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Given a launch argument or an installed profile that keeps AppKit's full-screen row on, When
    /// LightCraft has written its defaults, Then the user is told which row can show twice, and only
    /// that one.
    #[test]
    fn a_row_the_write_could_not_switch_off_is_named_in_a_notice() {
        let notice = still_on_notice(&["NSFullScreenMenuItemEverywhere"]).expect("a notice");
        assert!(notice.contains("View ▸ Enter Full Screen"), "{notice}");
        assert!(!notice.contains("Send Feedback"), "the feedback row was switched off: {notice}");
    }

    /// Given every row switched off, Then there is nothing to tell.
    #[test]
    fn rows_that_were_switched_off_raise_no_notice() {
        assert_eq!(still_on_notice(&[]), None);
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use super::super::*;
        use objc2::AllocAnyThread;

        /// Removes the throwaway domain, also when an assertion fails.
        struct Domain(objc2::rc::Retained<NSString>, objc2::rc::Retained<NSUserDefaults>);
        impl Drop for Domain {
            fn drop(&mut self) {
                self.1.removePersistentDomainForName(&self.0);
            }
        }

        /// A throwaway domain: a test never touches the real preferences of the app.
        fn throwaway(name: &str) -> (Domain, objc2::rc::Retained<NSUserDefaults>) {
            let suite = NSString::from_str(&format!("com.storytold.lightcraft.test.appkit-defaults.{name}.{}", std::process::id()));
            let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).expect("a test domain");
            (Domain(suite, defaults.clone()), defaults)
        }

        #[test]
        fn the_system_feedback_row_is_switched_off() {
            let (_domain, defaults) = throwaway("feedback");
            let key = NSString::from_str("NSShowFeedbackMenu");
            // the row shows while the default is on (AppKit registers `true`, measured); set it so the
            // test doesn't depend on the developer's own defaults
            defaults.setBool_forKey(true, &key);
            assert!(defaults.boolForKey(&key), "the row shows until the default says otherwise");
            assert_eq!(switch_off(&defaults), Vec::<&str>::new(), "no key is reported as kept on");
            assert!(!defaults.boolForKey(&key), "AppKit's Send Feedback row is off");
        }

        #[test]
        fn appkits_own_full_screen_row_is_switched_off() {
            let (_domain, defaults) = throwaway("full-screen");
            let key = NSString::from_str("NSFullScreenMenuItemEverywhere");
            assert!(defaults.objectForKey(&key).is_none(), "nothing sets it until the call");
            assert_eq!(switch_off(&defaults), Vec::<&str>::new(), "no key is reported as kept on");
            assert!(defaults.objectForKey(&key).is_some(), "the key is set, not just absent");
            assert!(!defaults.boolForKey(&key), "the default AppKit reads is off");
        }
    }
}
