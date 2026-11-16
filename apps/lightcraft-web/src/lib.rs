//! LightCraft in the browser: the same egui UI as the desktop app, compiled to WASM.
//!
//! Build with `cargo xtask web` (→ `target/web-site/`), then serve that folder over HTTP (see
//! `docs/web.md`). Differences from the desktop host:
//! - the library lives in browser storage (OPFS, or IndexedDB where OPFS can't be written from the
//!   main thread): catalog journal, presets, view state and prefs are mirrored in memory and
//!   flushed in the background ([`files`]); imported originals are stored by content hash
//!   ([`store`]); a new library starts with the procedural demo photos;
//! - renders run in Web Workers, each a second instance of this module ([`wire`], `workers`), and
//!   fall back to the main thread (one job per frame) if workers can't start;
//! - export downloads the file through the browser.
//!
//! `?bench` in the URL runs a scripted first-paint / slider-latency measurement and logs it to the
//! console (see [`bench`]) on the generated demo photos in an unsaved library (it implies `?store=memory`, so it never edits
//! the library in browser storage); `?store=idb` forces the IndexedDB backend, `?store=memory` disables
//! persistence and `?workers=0` renders on the main thread.
//! `?host=parent` speaks to a same-origin page framing LightCraft (see [`host`]): it hands
//! photos in, receives what would be downloaded and hears about unsaved changes. A page can also
//! host LightCraft in its own document, no iframe: `data-host="page"` on the canvas opts in, and
//! the same messages travel as DOM `CustomEvent`s on the canvas.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod automation;
pub mod backup;
pub mod bench;
// The web host's drop gate, also compiled natively so its queue handling has tests (the module is
// unused in a native, non-test library build and would otherwise be dead code there).
#[cfg(any(test, target_arch = "wasm32"))]
mod drop_gate;
pub mod files;
pub mod host;
pub mod store;
#[cfg(any(test, target_arch = "wasm32"))]
mod ui_prefs;
pub mod wire;

#[cfg(target_arch = "wasm32")]
mod backend;
#[cfg(target_arch = "wasm32")]
mod fonts;
#[cfg(target_arch = "wasm32")]
mod safety;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
mod workers;

#[cfg(any(test, target_arch = "wasm32"))]
mod notices {
    use lightcraft_ui_egui::{UiState, i18n::tr};

    const SAMPLE: usize = 3;
    const NOTICE_SECS: f64 = 8.0;

    #[derive(Default)]
    pub(crate) struct Notices {
        pub messages: Vec<String>,
        refused: usize,
        names: Vec<String>,
    }

    pub(crate) fn memory_reason() -> &'static str {
        tr("Photo not added. The originals would exceed this session's memory limit. Try a smaller file or enable browser storage.")
    }

    impl Notices {
        pub fn refuse(&mut self, name: &str) {
            self.refused = self.refused.saturating_add(1);
            if self.names.len() < SAMPLE {
                let mut chars = name.chars();
                let mut short = chars.by_ref().take(48).collect::<String>().replace(['\r', '\n'], " ");
                if chars.next().is_some() {
                    short.push('…');
                }
                self.names.push(short);
            }
        }
    }

    // Async reads can finish in different frames. Keep the current group until its
    // toast expires or is dismissed, without retaining every refused filename.
    type Toast = (
        String,
        f64,
        Option<lightcraft_engine::catalog::ColorLabel>,
        Option<Vec<lightcraft_engine::import::ImportWarning>>,
    );

    #[derive(Default)]
    pub(crate) struct VisibleNotices {
        batch: Notices,
        until: f64,
        message: Option<(String, f64)>,
        action: Option<Toast>,
        shown: Option<Toast>,
    }

    impl VisibleNotices {
        pub fn is_showing(&self) -> bool {
            self.shown.is_some()
        }

        pub fn show(&mut self, pending: Notices, ui: &mut UiState, now: f64) {
            if std::mem::take(&mut ui.toast_dismissed) {
                *self = Self::default();
            }
            let empty = pending.messages.is_empty() && pending.refused == 0;
            if !self.is_showing() && empty {
                return;
            }
            if ui.toast.is_some() && ui.toast != self.shown {
                // An app toast can replace the composed text or append to it.
                // Keep only the app's contribution when it appends, and keep the
                // action already on screen: the app's text is built on top of it.
                let live = self.action.take().filter(|(_, end, _, _)| now <= *end);
                self.action = ui.toast.take().and_then(|(text, end, label, details)| {
                    let appended = self.shown.as_ref().and_then(|(shown, _, _, _)| text.strip_prefix(shown));
                    match appended {
                        Some(suffix) if suffix.is_empty() || suffix.starts_with(' ') => {
                            let suffix = suffix.trim();
                            match live {
                                Some((old, old_end, old_label, old_details)) if suffix.is_empty() => {
                                    Some((old, old_end.max(end), old_label, old_details))
                                }
                                Some((old, old_end, old_label, old_details)) => {
                                    Some((format!("{old} {suffix}"), old_end.max(end), old_label.or(label), old_details.or(details)))
                                }
                                None => (!suffix.is_empty()).then(|| (suffix.to_owned(), end, label, details)),
                            }
                        }
                        Some(_) => Some((text, end, label, details)),
                        None => (!text.trim().is_empty()).then_some((text, end, label, details)),
                    }
                });
            } else if ui.toast == self.shown && empty && self.shown.as_ref().is_some_and(|(_, end, _, _)| now <= *end) {
                return;
            }
            if now > self.until {
                self.batch = Notices::default();
            }
            if pending.refused > 0 && self.batch.refused == 0 {
                self.until = now + NOTICE_SECS;
            }
            if !pending.messages.is_empty() {
                self.message = Some((pending.messages.join("\n"), now + NOTICE_SECS));
            }
            self.message = self.message.take().filter(|(_, end)| now <= *end);
            self.action = self.action.take().filter(|(_, end, _, _)| now <= *end);
            if self.batch.refused == 0 && pending.refused == 0 && self.message.is_none() {
                ui.toast = self.action.take();
                self.shown = None;
                return;
            }
            let batch = &mut self.batch;
            batch.refused = batch.refused.saturating_add(pending.refused);
            batch.names.extend(pending.names.into_iter().take(SAMPLE - batch.names.len()));

            // Repaint at the first expiry so the remaining lines keep their own
            // deadlines. Never append the previous composed text back to itself.
            let mut lines = Vec::new();
            let mut end = f64::INFINITY;
            if let Some((text, expires)) = &self.message {
                lines.push(text.clone());
                end = end.min(*expires);
            }
            if batch.refused > 0 {
                end = end.min(self.until);
                let names = batch.names.join(", ");
                if batch.refused == 1 {
                    lines.push(format!("{names}: {}", memory_reason()));
                } else {
                    let reason = tr("Photos not added: {count}. The originals would exceed this session's memory limit. Try smaller files or enable browser storage.")
                        .replace("{count}", &batch.refused.to_string());
                    let more = if batch.refused > SAMPLE { ", …" } else { "" };
                    lines.push(format!("{reason}\n{names}{more}"));
                }
            }
            if let Some((text, expires, _, _)) = &self.action {
                lines.push(text.clone());
                end = end.min(*expires);
            }
            self.shown = Some((
                lines.join("\n"),
                end,
                self.action.as_ref().and_then(|a| a.2),
                self.action.as_ref().and_then(|a| a.3.clone()),
            ));
            ui.toast.clone_from(&self.shown);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_later_drop_keeps_the_refusals_until_their_original_deadline() {
            let mut ui = UiState::default();
            let mut visible = VisibleNotices::default();
            let mut pending = Notices::default();
            pending.refuse("first.jpg");
            pending.refuse("second.jpg");
            visible.show(pending, &mut ui, 1.0);
            let deadline = ui.toast.as_ref().unwrap().1;

            ui.toast = Some(("Added one".into(), 3.0, None, None));
            visible.show(Notices::default(), &mut ui, 2.0);
            visible.show(Notices::default(), &mut ui, 2.1);
            let text = &ui.toast.as_ref().unwrap().0;
            assert!(text.contains("first.jpg, second.jpg") && text.contains("Added one"));
            assert_eq!(text.matches("first.jpg").count(), 1);
            ui.toast = None; // the renderer expired the action before the next frame
            visible.show(Notices::default(), &mut ui, 3.1);
            let (text, until, _, _) = ui.toast.as_ref().unwrap();
            assert!(!text.contains("Added one") && text.contains("second.jpg"));
            assert!(*until <= deadline);

            let mut pending = Notices::default();
            pending.refuse("third.jpg");
            pending.messages.push("Backup failed".into());
            ui.toast = Some(("Another drop".into(), deadline + 2.0, None, None));
            visible.show(pending, &mut ui, deadline - 0.5);
            let text = &ui.toast.as_ref().unwrap().0;
            assert!(text.contains("first.jpg, second.jpg, third.jpg") && text.contains("Another drop") && text.contains("Backup failed"));
            ui.toast = None; // the group expires before the action and the backup warning
            visible.show(Notices::default(), &mut ui, deadline + 0.1);
            let text = &ui.toast.as_ref().unwrap().0;
            assert!(!text.contains("first.jpg") && text.contains("Another drop") && text.contains("Backup failed"));
            ui.toast = None;
            visible.show(Notices::default(), &mut ui, deadline + 2.1);
            assert_eq!(ui.toast.as_ref().unwrap().0, "Backup failed");
            ui.toast = None; // dismiss the warning while it is still live
            ui.toast_dismissed = true;
            visible.show(Notices::default(), &mut ui, deadline + 2.2);
            assert!(ui.toast.is_none());
        }

        #[test]
        fn an_appended_action_keeps_only_its_own_text_after_the_notices_expire() {
            for suffix in [" Mask limit reached", " ", ""] {
                let mut ui = UiState::default();
                let mut visible = VisibleNotices::default();
                let mut pending = Notices::default();
                pending.messages.push("Storage refused a file".into());
                pending.refuse("large.jpg");
                visible.show(pending, &mut ui, 1.0);
                let (shown, deadline, _, _) = ui.toast.clone().unwrap();
                ui.toast = Some((format!("{shown}{suffix}"), deadline + 2.0, None, None));
                visible.show(Notices::default(), &mut ui, 2.0);
                let (text, until, _, _) = ui.toast.as_ref().unwrap();
                assert_eq!(*until, deadline);
                let action = suffix.trim();
                let expected = if action.is_empty() { shown } else { format!("{shown}\n{action}") };
                assert_eq!(text, &expected);

                visible.show(Notices::default(), &mut ui, deadline + 1.0);
                assert_eq!(ui.toast.as_ref().map(|(text, ..)| text.as_str()), (!action.is_empty()).then_some(action));
            }
        }

        #[test]
        fn an_action_already_on_screen_survives_an_append_or_a_repeat() {
            let mut ui = UiState::default();
            let mut visible = VisibleNotices::default();
            let mut pending = Notices::default();
            pending.refuse("large.jpg");
            ui.toast = Some(("Imported one".into(), 20.0, None, None));
            visible.show(pending, &mut ui, 1.0);
            let (shown, deadline, _, _) = ui.toast.clone().unwrap();

            // The app appends a sentence to the toast on screen.
            ui.toast = Some((format!("{shown} Mask limit reached"), 30.0, None, None));
            visible.show(Notices::default(), &mut ui, 2.0);
            let (text, until, _, _) = ui.toast.clone().unwrap();
            assert_eq!(text.matches("large.jpg").count(), 1);
            assert!(text.ends_with("Imported one Mask limit reached"));
            assert_eq!(until, deadline);

            // It repeats the sentence: the text stays and the deadline moves.
            ui.toast = Some((text.clone(), 40.0, None, None));
            visible.show(Notices::default(), &mut ui, 3.0);
            assert_eq!(ui.toast.as_ref().unwrap().0, text);
            visible.show(Notices::default(), &mut ui, deadline + 1.0);
            assert_eq!(ui.toast.as_ref().unwrap().0, "Imported one Mask limit reached");
            assert_eq!(ui.toast.as_ref().unwrap().1, 40.0);
        }

        #[test]
        fn a_dismissed_notice_stays_closed_after_its_earliest_deadline() {
            let mut ui = UiState::default();
            let mut visible = VisibleNotices::default();
            let mut pending = Notices::default();
            pending.refuse("large.jpg");
            ui.toast = Some(("Added one".into(), 3.0, None, None));
            visible.show(pending, &mut ui, 1.0);
            let deadline = ui.toast.as_ref().unwrap().1;

            ui.toast = None;
            ui.toast_dismissed = true;
            visible.show(Notices::default(), &mut ui, deadline + 0.1);
            assert!(ui.toast.is_none());
            assert!(!ui.toast_dismissed);
        }

        #[test]
        fn refusals_share_one_toast_across_and_within_frames() {
            let mut ui = UiState::default();
            let mut visible = VisibleNotices::default();
            visible.show(Notices::default(), &mut ui, 0.0);
            assert!(ui.toast.is_none());
            let mut pending = Notices::default();
            pending.messages.push("Save failed".into());
            pending.refuse("a.jpg");
            pending.refuse("b.jpg");
            visible.show(pending, &mut ui, 1.0);
            let (text, until, _, _) = ui.toast.as_ref().unwrap();
            assert!(text.contains("Save failed") && text.contains("a.jpg") && text.contains("b.jpg"));
            assert!(*until > 1.0);

            let mut pending = Notices::default();
            for i in 0..1000 {
                pending.refuse(&format!("file-{i}.jpg"));
            }
            assert_eq!(pending.names.len(), SAMPLE);
            visible.show(pending, &mut ui, 2.0);
            let text = &ui.toast.as_ref().unwrap().0;
            assert!(text.contains("1002") && text.contains("a.jpg, b.jpg, file-0.jpg, …"));
            assert!(!text.contains("file-1.jpg"));

            let mut pending = Notices::default();
            pending.refuse("next.jpg");
            let expired = ui.toast.as_ref().unwrap().1 + 1.0;
            visible.show(pending, &mut ui, expired);
            assert_eq!(ui.toast.as_ref().unwrap().0, format!("next.jpg: {}", memory_reason()));

            ui.toast = None;
            ui.toast_dismissed = true;
            let mut pending = Notices::default();
            pending.refuse("after-dismissal.jpg");
            visible.show(pending, &mut ui, expired + 0.1);
            assert_eq!(ui.toast.as_ref().unwrap().0, format!("after-dismissal.jpg: {}", memory_reason()));
        }
    }
}
