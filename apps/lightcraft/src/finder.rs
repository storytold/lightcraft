//! Finder open-document and quit requests for the desktop host.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use craft::host::Wake;
use craft::platform::open::{FileIntake, Intake, IntakeSender};
use lightcraft_ui_egui::LightcraftApp;
use lightcraft_ui_egui::panels::{
    library_problem,
    notices::{self, HostImport, Notice},
};

use super::launch::LaunchArgs;

const RECHECK: Duration = Duration::from_millis(250);

pub(super) struct Finder {
    pub(super) intake: Arc<FileIntake>,
    context: Arc<OnceLock<egui::Context>>,
    paths: Vec<String>,
    probe: Option<Probe>,
    files: Vec<String>,
    /// Opens a quit under way gave up (paths to check again, files already checked), kept in case it is cancelled.
    aside: (Vec<String>, Vec<String>),
    quit: bool,
}

struct Probe {
    // Keep the input for a failed worker. On discard, keep only the receiver until the slot is free.
    paths: Option<Arc<[String]>>,
    result: Receiver<Option<LaunchArgs>>,
}

/// The app creator can be dropped before it sees the Apple events, and the window can stop before
/// it takes them. Drain the retained inbox on the main thread: the paths stay in the Finder launch
/// flow, including on subsequent retries, and the flag says a quit was asked for (don't relaunch).
pub(super) fn collect_retry_paths(intake: &FileIntake, mut paths: Vec<String>) -> (Vec<String>, bool) {
    let mut quit = false;
    for request in intake.take() {
        if matches!(request, Intake::Quit) {
            quit = true;
        } else if let Some(batch) = open_paths(request) {
            paths.extend(batch);
        }
    }
    dedup(&mut paths, &[]);
    (paths, quit)
}

fn open_paths(request: Intake) -> Option<impl Iterator<Item = String>> {
    match request {
        Intake::Open(batch) => Some(batch.into_iter().map(|path| path.to_string_lossy().into_owned())),
        _ => None,
    }
}

fn dedup(paths: &mut Vec<String>, existing: &[String]) {
    let mut seen: HashSet<_> = existing.iter().cloned().collect();
    paths.retain(|path| seen.insert(path.clone()));
}

/// Register before winit starts AppKit and keep the guard until the event loop returns.
#[cfg(target_os = "macos")]
pub(super) fn install() -> (Finder, craft::platform::open::apple_events::AppleEvents) {
    let (finder, sender) = Finder::new();
    (finder, craft::platform::open::apple_events::install(sender))
}

impl Finder {
    pub(super) fn new() -> (Self, IntakeSender) {
        let context = Arc::new(OnceLock::<egui::Context>::new());
        let repaint = context.clone();
        let (intake, sender) = FileIntake::new(Wake::new(move || {
            if let Some(ctx) = repaint.get() {
                ctx.request_repaint();
            }
        }));
        (
            Self { intake: Arc::new(intake), context, paths: Vec::new(), probe: None, files: Vec::new(), aside: Default::default(), quit: false },
            sender,
        )
    }

    /// The launch event can arrive before egui exists. Drain it before deciding whether to seed demo photos.
    pub(super) fn launch(
        &mut self,
        ctx: &egui::Context,
        mut files: Vec<String>,
        mut notices: Vec<Notice>,
        retry_paths: Vec<String>,
    ) -> (Vec<String>, Vec<Notice>) {
        let _ = self.context.set(ctx.clone());
        self.paths = retry_paths;
        self.receive();
        dedup(&mut self.paths, &[]);
        if !self.paths.is_empty() {
            let found = super::launch_imports(&std::mem::take(&mut self.paths));
            self.accept(found, &mut notices);
        }
        dedup(&mut self.files, &files);
        files.append(&mut self.files);
        (files, notices)
    }

    /// Publish pending opens before either native Quit or the viewport close handler can ask.
    pub(super) fn update(&mut self, app: &mut LightcraftApp, ctx: &egui::Context, menu_quit: bool) -> bool {
        match app.host_import {
            HostImport::Discard => {
                if let Some(paths) = self.probe.as_mut().and_then(|probe| probe.paths.take()) {
                    self.aside.0.extend(paths.iter().cloned());
                }
                self.aside.0.append(&mut self.paths);
                self.aside.1.append(&mut self.files);
            }
            HostImport::Restore => {
                self.paths.append(&mut self.aside.0);
                self.files.append(&mut self.aside.1);
            }
            HostImport::Idle | HostImport::Pending => {}
        }
        self.receive();
        self.poll_probe(app, ctx);
        let quit = std::mem::take(&mut self.quit);
        if !(quit || menu_quit || app.ui.quit || app.quit_confirmed || ctx.input(|i| i.viewport().close_requested())) {
            self.dispatch(app, ctx);
        }
        app.host_import = if self.has_files() { HostImport::Pending } else { HostImport::Idle };
        quit
    }

    fn receive(&mut self) {
        for request in self.intake.take() {
            if matches!(request, Intake::Quit) {
                self.quit = true;
            } else if let Some(paths) = open_paths(request) {
                self.paths.extend(paths);
            }
        }
    }

    fn poll_probe(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) {
        if let Some(probe) = &self.probe {
            match probe.result.try_recv() {
                Ok(result) => self.finish_probe(result, &mut app.notices),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.finish_probe(None, &mut app.notices),
            }
        }
        if self.paths.is_empty() {
            return;
        }
        // A single worker keeps the launch classifier's filesystem probes off the frame loop.
        dedup(&mut self.paths, &[]);
        let paths: Arc<[String]> = std::mem::take(&mut self.paths).into();
        let batch = paths.clone();
        let repaint = ctx.clone();
        let (send, result) = mpsc::channel();
        let started = std::thread::Builder::new().name("finder-open".into()).spawn(move || {
            let found = std::panic::catch_unwind(|| super::launch_imports(&batch)).ok();
            let _ = send.send(found);
            repaint.request_repaint();
        });
        self.probe = Some(Probe { paths: Some(paths), result });
        if let Err(e) = started {
            log::warn!("Finder: could not start the open-path check: {e}");
            self.finish_probe(None, &mut app.notices);
        }
    }

    fn finish_probe(&mut self, result: Option<LaunchArgs>, notices: &mut Vec<Notice>) {
        let Some(paths) = self.probe.take().and_then(|probe| probe.paths) else { return };
        if let Some(found) = result {
            self.accept(found, notices);
        } else {
            let reason = lightcraft_ui_egui::i18n::tr("LightCraft could not check these files. Try opening them again.");
            notices.push(Notice::new(notices::NOT_IMPORTED, format!("{reason}\n{}", paths.join("\n"))));
        }
    }

    fn accept(&mut self, found: LaunchArgs, notices: &mut Vec<Notice>) {
        self.files.extend(found.files);
        notices.extend(found.notices);
        if let Some(library) = found.library {
            notices.push(Notice::new(
                notices::LIBRARY_NOT_OPENED,
                format!("{}\n{}", library.display(), lightcraft_ui_egui::i18n::tr("Open this library with File → Open Library…")),
            ));
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn blocks_restart(&mut self) -> bool {
        self.receive();
        self.quit || self.has_files()
    }

    fn has_files(&self) -> bool {
        !self.paths.is_empty() || self.probe.as_ref().is_some_and(|probe| probe.paths.is_some()) || !self.files.is_empty()
    }

    fn dispatch(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) {
        if self.files.is_empty() {
            return;
        }
        if library_problem::blocks_queued_import(app, ctx) {
            ctx.request_repaint_after(RECHECK);
            return;
        }
        // The chooser and waiting-import queues already handle library selection, busy imports and folder sync.
        let existing = if library_problem::holds_drops(app) {
            app.library_problem.as_ref().map_or(&[][..], |problem| problem.pending_import.as_slice())
        } else {
            app.waiting_import.files.as_slice()
        };
        let mut files = std::mem::take(&mut self.files);
        dedup(&mut files, existing);
        if let Some(files) = library_problem::hold_dropped(app, ctx, files) {
            app.waiting_import.files.extend(files);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_engine::Session;
    use lightcraft_ui_egui::{QuitPrompt, Services, headless::Headless};

    const TEST_LIMIT: Duration = Duration::from_secs(60);

    fn finish_probe(finder: &mut Finder, app: &mut LightcraftApp) {
        let result = finder.probe.as_ref().and_then(|probe| probe.result.recv_timeout(TEST_LIMIT).ok());
        assert!(matches!(result, Some(Some(_))), "Finder classification should complete");
        finder.finish_probe(result.flatten(), &mut app.notices);
    }

    #[test]
    fn successive_renderer_retries_keep_open_batches_for_launch() {
        let (finder, sender) = Finder::new();
        let retained = finder.intake.clone();
        let first = std::env::temp_dir().join("lightcraft-finder-retry-a.dng");
        let second = first.with_file_name("lightcraft-finder-retry-b.dng");
        let third = first.with_file_name("lightcraft-finder-retry-c.dng");
        sender.open(vec![second.clone()]);
        sender.open(vec![first.clone(), second.clone()]);
        drop(finder); // renderer failed before eframe called the app creator

        let (paths, quit) = collect_retry_paths(&retained, Vec::new());
        assert!(!quit);
        let (mut finder, sender) = Finder::new();
        sender.quit();
        sender.open(vec![second.clone(), third.clone()]);
        let (paths, quit) = collect_retry_paths(&finder.intake, paths);
        assert!(quit, "a queued quit must stop the relaunch");
        assert_eq!(paths, [&second, &first, &third].map(|p| p.to_string_lossy().into_owned()));
        let (files, notices) = finder.launch(&egui::Context::default(), vec![first.to_string_lossy().into_owned()], Vec::new(), paths);
        assert_eq!(files, [&first, &second, &third].map(|p| p.to_string_lossy().into_owned()));
        assert!(notices.is_empty());
    }

    #[test]
    fn cold_open_coalesces_with_launch_args_and_keeps_the_quit_request() {
        let (mut finder, sender) = Finder::new();
        let first = std::env::temp_dir().join("lightcraft-finder-first.dng");
        let second = first.with_file_name("lightcraft-finder-second.dng");
        sender.open(vec![first.clone()]);
        sender.open(vec![first.clone(), second.clone()]);
        sender.quit();
        let ctx = egui::Context::default();
        let (files, notices) = finder.launch(&ctx, vec![first.to_string_lossy().into_owned()], Vec::new(), Vec::new());
        assert_eq!(files, [first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned()]);
        assert!(notices.is_empty());
        let mut app = LightcraftApp::new(Session::new(), Services::default());
        assert!(finder.update(&mut app, &ctx, false));
        assert!(!finder.update(&mut app, &ctx, false));
        assert!(app.waiting_import.files.is_empty());
    }

    #[test]
    fn warm_opens_wait_behind_a_notice_and_join_the_chooser_or_import_queue() {
        let (mut finder, sender) = Finder::new();
        let mut app = LightcraftApp::new(Session::new(), Services::default());
        let ctx = egui::Context::default();
        app.library_problem = Some(library_problem::LibraryProblem::choose_later(&app.ui.settings));
        app.notices.push(Notice::new(notices::SETTINGS_FILE_PROBLEM, "Test notice"));

        let first = std::env::temp_dir().join("lightcraft-finder-chooser.dng");
        sender.open(vec![first.clone()]);
        finder.update(&mut app, &ctx, false);
        assert!(finder.has_files());
        finish_probe(&mut finder, &mut app);
        finder.update(&mut app, &ctx, false);
        assert_eq!(app.library_problem.as_ref().map(|problem| problem.pending_import.len()), Some(0));

        app.notices.clear();
        sender.open(vec![first.clone()]);
        finder.update(&mut app, &ctx, false);
        finish_probe(&mut finder, &mut app);
        finder.update(&mut app, &ctx, false);
        assert_eq!(app.library_problem.take().map(|problem| problem.pending_import), Some(vec![first.to_string_lossy().into_owned()]));

        let second = first.with_file_name("lightcraft-finder-busy.dng");
        assert!(lightcraft_ui_egui::import::start_paths(&mut app, vec![first.to_string_lossy().into_owned()]).is_ok());
        for _ in 0..2 {
            sender.open(vec![second.clone()]);
            finder.update(&mut app, &ctx, false);
            finish_probe(&mut finder, &mut app);
            finder.update(&mut app, &ctx, false);
        }
        assert_eq!(app.waiting_import.files, [second.to_string_lossy().into_owned()]);
        assert!(app.import.is_some());
        assert!(!finder.has_files());
    }

    fn click_quit(h: &mut Headless, button: &str) {
        assert!(h.step_until(TEST_LIMIT, |h| h.app.widgets.iter().any(|(id, _)| id == button)));
        h.step();
        assert_eq!(h.request("ui.clickWidget", serde_json::json!({"id": button}), TEST_LIMIT)["ok"], true);
        for _ in 0..4 {
            h.step();
        }
    }

    #[test]
    fn finder_opens_given_up_by_a_quit_come_back_when_it_is_cancelled() {
        let (mut finder, sender) = Finder::new();
        let mut app = LightcraftApp::new(Session::new(), Services::default());
        let ctx = egui::Context::default();
        app.notices.push(Notice::new(notices::SETTINGS_FILE_PROBLEM, "Test notice"));
        let [held, checked] = ["held", "checked"].map(|name| std::env::temp_dir().join(format!("lightcraft-finder-back-{name}.dng")));
        sender.open(vec![held.clone()]);
        finder.update(&mut app, &ctx, false);
        finish_probe(&mut finder, &mut app);
        sender.open(vec![checked.clone()]);
        finder.update(&mut app, &ctx, false);
        app.host_import = HostImport::Discard;
        finder.update(&mut app, &ctx, false);
        assert!(!finder.has_files() && app.host_import == HostImport::Idle);
        app.host_import = HostImport::Restore;
        finder.update(&mut app, &ctx, false);
        assert!(app.host_import == HostImport::Pending);
        while !finder.paths.is_empty() || finder.probe.is_some() {
            finder.probe = finder.probe.take().filter(|probe| probe.paths.is_some());
            if finder.probe.is_some() {
                finish_probe(&mut finder, &mut app);
            }
            finder.update(&mut app, &ctx, false);
        }
        assert_eq!(finder.files, [held, checked].map(|p| p.to_string_lossy().into_owned()));
    }

    #[test]
    fn quit_anyway_discards_finder_opens_held_or_still_classifying() {
        let (mut finder, sender) = Finder::new();
        let app = LightcraftApp::new(Session::new(), Services::default());
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        let ctx = h.view.ctx.clone();
        h.app.notices.push(Notice::new(notices::SETTINGS_FILE_PROBLEM, "Test notice"));
        let held = std::env::temp_dir().join("lightcraft-finder-held.dng");
        sender.open(vec![held]);
        finder.update(&mut h.app, &ctx, false);
        finish_probe(&mut finder, &mut h.app);

        sender.open(vec![std::env::temp_dir().join("lightcraft-finder-classifying.dng")]);
        sender.quit();
        assert!(finder.update(&mut h.app, &ctx, false));
        assert!(!h.app.may_close_after_saving_edits(&ctx));
        assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::Tasks(_))));
        click_quit(&mut h, "button:quitAnyway");
        assert!(h.quit_requested());
        assert!(h.app.quit_prompt.is_none());

        finder.update(&mut h.app, &ctx, false);
        if let Some(probe) = &finder.probe {
            let result = probe.result.recv_timeout(TEST_LIMIT).ok().flatten();
            finder.finish_probe(result, &mut h.app.notices);
        }
        finder.update(&mut h.app, &ctx, false);
        assert!(!finder.has_files());
        assert!(h.app.waiting_import.files.is_empty() && h.app.import.is_none());
        assert!(h.app.may_close_after_saving_edits(&ctx));
    }

    #[test]
    fn an_open_arriving_behind_the_unsaved_prompt_is_asked_about() {
        let (mut finder, sender) = Finder::new();
        let app = LightcraftApp::new(Session::new(), Services::default());
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        let ctx = h.view.ctx.clone();
        h.app.quit_prompt = Some(QuitPrompt::Unsaved("Unsaved changes".into()));
        sender.open(vec![std::env::temp_dir().join("lightcraft-finder-late.dng")]);
        finder.update(&mut h.app, &ctx, false);
        h.step();
        assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::Tasks(_))));
        assert!(!h.quit_requested());
    }

    #[test]
    fn window_close_waits_for_finder_opens_after_they_reach_the_chooser() {
        let (mut finder, sender) = Finder::new();
        let mut app = LightcraftApp::new(Session::new(), Services::default());
        let ctx = egui::Context::default();
        app.library_problem = Some(library_problem::LibraryProblem::choose_later(&app.ui.settings));
        sender.open(vec![std::env::temp_dir().join("lightcraft-finder-close.dng")]);
        finder.update(&mut app, &ctx, false);
        finish_probe(&mut finder, &mut app);
        finder.update(&mut app, &ctx, false);
        assert!(!finder.has_files());

        let mut raw = egui::RawInput::default();
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let _ = ctx.run_logic(&raw, |ctx| app.logic(ctx));
        assert!(matches!(app.quit_prompt, Some(QuitPrompt::Tasks(_))));
    }

    #[test]
    fn cancel_quit_keeps_finder_open_and_it_imports_after_the_prompt() {
        let (mut finder, sender) = Finder::new();
        let app = LightcraftApp::new(Session::new().with_fs(), Services::default());
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        let ctx = h.view.ctx.clone();
        let path = std::env::temp_dir().join(format!("lightcraft-finder-cancel-{}.png", std::process::id()));
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[120, 61, 9, 255]; 64] };
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default());
        assert!(bytes.is_ok_and(|png| std::fs::write(&path, png).is_ok()));

        sender.open(vec![path.clone()]);
        finder.update(&mut h.app, &ctx, true);
        assert!(!h.app.may_close_after_saving_edits(&ctx));
        assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::Tasks(_))));
        finish_probe(&mut finder, &mut h.app);
        finder.update(&mut h.app, &ctx, false);
        assert!(finder.has_files() && h.app.import.is_none() && h.app.waiting_import.files.is_empty());

        click_quit(&mut h, "button:quitCancel");
        assert!(!h.quit_requested());
        assert!(h.app.quit_prompt.is_none());
        assert!(h.settle(TEST_LIMIT));
        finder.update(&mut h.app, &ctx, false);
        assert!(!finder.has_files());
        assert_eq!(h.app.waiting_import.files, [path.to_string_lossy().into_owned()]);
        assert!(h.step_until(TEST_LIMIT, |h| h.app.session.catalog.len() == 1 && h.app.import.is_none()));
        assert!(h.settle(TEST_LIMIT));
        let _ = std::fs::remove_file(path);
    }
}
