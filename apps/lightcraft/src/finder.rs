//! Finder open-document and quit requests for the desktop host.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use craft::host::Wake;
use craft::platform::open::{FileIntake, Intake, IntakeSender};
use lightcraft_ui_egui::LightcraftApp;
use lightcraft_ui_egui::panels::{
    library_problem,
    notices::{self, HostImport, Notice},
};

use super::launch::LaunchArgs;
use crate::quit_intent::QuitIntent;

const RECHECK: Duration = Duration::from_millis(250);

/// The window's end of what Finder sends: it takes opens and quits from the [`FinderRecord`],
/// checks the opens on a worker and hands them to the app.
pub(super) struct Finder {
    record: FinderRecord,
    context: Arc<OnceLock<egui::Context>>,
    /// The worker checking the batch in [`Taken::checking`]. On discard the batch is let go and
    /// only the receiver is kept, until the worker is done and the slot is free.
    probe: Option<Receiver<Option<LaunchArgs>>>,
}

/// What Finder sent that the app has not been handed yet, in one record that the window and the
/// host share (issue #6901): the intake Finder writes to, the opens the window took from it, and
/// the host's [`QuitIntent`], where a quit taken counts. The window fills it where it reads the
/// intake and empties it where it hands a file to the app, and nothing of it is kept anywhere
/// else: so every way out ([`FinderRecord::for_retry`]: macOS `App::on_exit`, and `main`
/// after the event loop, after a renderer panic or a renderer that failed to start) sees each
/// open the app does not hold, whether the window is still there or not.
#[derive(Clone)]
pub(super) struct FinderRecord(Arc<Shared>);

struct Shared {
    intake: FileIntake,
    taken: Mutex<Taken>,
    quit: QuitIntent,
}

/// Opens taken from the intake and not handed to the app yet, by how far they got.
#[derive(Default)]
struct Taken {
    /// Taken, not checked yet.
    paths: Vec<String>,
    /// Being checked on the worker ([`Finder::probe`]).
    checking: Vec<String>,
    /// Checked, waiting to be handed on (behind a notice, or a quit being asked about).
    files: Vec<String>,
    /// Opens a quit under way gave up (paths to check again, files already checked), kept in case
    /// it is cancelled (issue #6948). Not handed to the app either, so a way out reads them too.
    aside: (Vec<String>, Vec<String>),
}

impl FinderRecord {
    fn taken(&self) -> MutexGuard<'_, Taken> {
        self.0.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take what Finder sent: opens wait in the record to be handed on, a quit counts in the
    /// host's record of quits.
    fn receive(&self) {
        let requests = self.0.intake.take();
        let mut taken = self.taken();
        for request in requests {
            if matches!(request, Intake::Quit) {
                self.0.quit.finder_taken();
            } else if let Some(paths) = open_paths(request) {
                taken.paths.extend(paths);
            }
        }
    }

    /// For a way out after the window is gone or never came (a renderer retry, macOS
    /// `App::on_exit`, `main` after the event loop): `earlier` (opens from the previous launch
    /// not handed on yet), then every open the app was not handed, taken by the window or still in
    /// the intake (which this takes as the window would), once each; and whether a quit was asked
    /// for and not taken back, here or anywhere else the host counts one. Read, not emptied: each
    /// way out ends the process, and a second reading gives the same answer.
    pub(super) fn for_retry(&self, earlier: Vec<String>) -> (Vec<String>, bool) {
        self.receive();
        let mut paths = earlier;
        {
            let taken = self.taken();
            for list in [&taken.paths, &taken.checking, &taken.files, &taken.aside.0, &taken.aside.1] {
                paths.extend(list.iter().cloned());
            }
        }
        dedup(&mut paths, &[]);
        (paths, self.0.quit.asked())
    }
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
    fn new() -> (Self, IntakeSender) {
        let context = Arc::new(OnceLock::<egui::Context>::new());
        let repaint = context.clone();
        let (intake, sender) = FileIntake::new(Wake::new(move || {
            if let Some(ctx) = repaint.get() {
                ctx.request_repaint();
            }
        }));
        let record = FinderRecord(Arc::new(Shared { intake, taken: Mutex::default(), quit: QuitIntent::default() }));
        (Self { record, context, probe: None }, sender)
    }

    /// The record the host reads on its way out, shared with this Finder ([`FinderRecord`]).
    pub(super) fn record(&self) -> FinderRecord {
        self.record.clone()
    }

    /// The launch event can arrive before egui exists. Drain it before deciding whether to seed
    /// demo photos. What is found is handed on with the launch files: the app holds it from here.
    pub(super) fn launch(
        &mut self,
        ctx: &egui::Context,
        mut files: Vec<String>,
        mut notices: Vec<Notice>,
        retry_paths: Vec<String>,
    ) -> (Vec<String>, Vec<Notice>) {
        let _ = self.context.set(ctx.clone());
        self.record.taken().paths = retry_paths;
        self.record.receive();
        let mut paths = std::mem::take(&mut self.record.taken().paths);
        dedup(&mut paths, &[]);
        if !paths.is_empty() {
            let found = super::launch_imports(&paths);
            self.accept(found, &mut notices);
        }
        let mut found = std::mem::take(&mut self.record.taken().files);
        dedup(&mut found, &files);
        files.append(&mut found);
        (files, notices)
    }

    /// The host's record of quits ([`QuitIntent`]), which counts the one this takes from Finder
    /// until it is handed to the app; the menu and the window count theirs in it too.
    #[cfg(target_os = "macos")]
    pub(super) fn quit_intent(&self) -> QuitIntent {
        self.record.0.quit.clone()
    }

    /// Publish pending opens before either native Quit or the viewport close handler can ask.
    pub(super) fn update(&mut self, app: &mut LightcraftApp, ctx: &egui::Context, menu_quit: bool) -> bool {
        match app.host_import {
            HostImport::Discard => {
                // (the batch being checked is let go: its late result finds `checking` empty)
                let mut taken = self.record.taken();
                let taken = &mut *taken;
                taken.aside.0.append(&mut taken.checking);
                taken.aside.0.append(&mut taken.paths);
                taken.aside.1.append(&mut taken.files);
            }
            HostImport::Restore => {
                let mut taken = self.record.taken();
                let taken = &mut *taken;
                taken.paths.append(&mut taken.aside.0);
                taken.files.append(&mut taken.aside.1);
            }
            HostImport::Idle | HostImport::Pending => {}
        }
        self.receive();
        self.poll_probe(app, ctx);
        let quit = self.record.0.quit.finder_handed_on();
        if !(quit || menu_quit || app.ui.quit || app.quit_confirmed || ctx.input(|i| i.viewport().close_requested())) {
            self.dispatch(app, ctx);
        }
        app.host_import = if self.has_files() { HostImport::Pending } else { HostImport::Idle };
        quit
    }

    /// Take what Finder sent ([`FinderRecord::receive`]).
    pub(super) fn receive(&self) {
        self.record.receive();
    }

    fn poll_probe(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) {
        if let Some(probe) = &self.probe {
            match probe.try_recv() {
                Ok(result) => self.finish_probe(result, &mut app.notices),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.finish_probe(None, &mut app.notices),
            }
        }
        let batch: Arc<[String]> = {
            let mut taken = self.record.taken();
            if taken.paths.is_empty() {
                return;
            }
            // A single worker keeps the launch classifier's filesystem probes off the frame loop.
            let mut paths = std::mem::take(&mut taken.paths);
            dedup(&mut paths, &[]);
            taken.checking.clone_from(&paths);
            paths.into()
        };
        let repaint = ctx.clone();
        let (send, result) = mpsc::channel();
        let started = std::thread::Builder::new().name("finder-open".into()).spawn(move || {
            let found = std::panic::catch_unwind(|| super::launch_imports(&batch)).ok();
            let _ = send.send(found);
            repaint.request_repaint();
        });
        self.probe = Some(result);
        if let Err(e) = started {
            log::warn!("Finder: could not start the open-path check: {e}");
            self.finish_probe(None, &mut app.notices);
        }
    }

    fn finish_probe(&mut self, result: Option<LaunchArgs>, notices: &mut Vec<Notice>) {
        self.probe = None;
        let paths = std::mem::take(&mut self.record.taken().checking);
        // (none: the batch was discarded while it was checked)
        if paths.is_empty() {
            return;
        }
        if let Some(found) = result {
            self.accept(found, notices);
        } else {
            let reason = lightcraft_ui_egui::i18n::tr("LightCraft could not check these files. Try opening them again.");
            notices.push(Notice::new(notices::NOT_IMPORTED, format!("{reason}\n{}", paths.join("\n"))));
        }
    }

    fn accept(&mut self, found: LaunchArgs, notices: &mut Vec<Notice>) {
        self.record.taken().files.extend(found.files);
        notices.extend(found.notices);
        if let Some(library) = found.library {
            notices.push(Notice::new(
                notices::LIBRARY_NOT_OPENED,
                format!("{}\n{}", library.display(), lightcraft_ui_egui::i18n::tr("Open this library with File → Open Library…")),
            ));
        }
    }

    fn has_files(&self) -> bool {
        let taken = self.record.taken();
        !(taken.paths.is_empty() && taken.checking.is_empty() && taken.files.is_empty())
    }

    /// Hand the checked opens to the app: from here on the app holds them, not the record.
    fn dispatch(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) {
        if self.record.taken().files.is_empty() {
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
        let mut files = std::mem::take(&mut self.record.taken().files);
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
        let result = finder.probe.as_ref().and_then(|probe| probe.recv_timeout(TEST_LIMIT).ok());
        assert!(matches!(result, Some(Some(_))), "Finder classification should complete");
        finder.finish_probe(result.flatten(), &mut app.notices);
    }

    #[test]
    fn successive_renderer_retries_keep_open_batches_for_launch() {
        let (finder, sender) = Finder::new();
        let retained = finder.record();
        let first = std::env::temp_dir().join("lightcraft-finder-retry-a.dng");
        let second = first.with_file_name("lightcraft-finder-retry-b.dng");
        let third = first.with_file_name("lightcraft-finder-retry-c.dng");
        sender.open(vec![second.clone()]);
        sender.open(vec![first.clone(), second.clone()]);
        drop(finder); // renderer failed before eframe called the app creator

        let (paths, quit) = retained.for_retry(Vec::new());
        assert!(!quit);
        let (mut finder, sender) = Finder::new();
        sender.quit();
        sender.open(vec![second.clone(), third.clone()]);
        let (paths, quit) = finder.record().for_retry(paths);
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
        let record = finder.record();
        assert!(!finder.update(&mut app, &ctx, false), "the quit was delivered once");
        drop(finder);
        assert!(record.for_retry(Vec::new()).1, "a panic before quit handling finished still sees it");
        assert!(app.waiting_import.files.is_empty());
    }

    /// #6901: a window closed on a lost device before its first update still sees the quit that
    /// [`Finder::launch`] took, and an open not read yet.
    #[test]
    fn a_window_closing_before_its_first_update_keeps_the_quit_request() {
        let (mut finder, sender) = Finder::new();
        sender.quit();
        let ctx = egui::Context::default();
        let _ = finder.launch(&ctx, Vec::new(), Vec::new(), Vec::new());
        assert!(finder.record.0.intake.take().is_empty(), "launch took the quit");
        let late = std::env::temp_dir().join("lightcraft-finder-late.dng");
        sender.open(vec![late.clone()]);
        assert_eq!(finder.record().for_retry(Vec::new()), (vec![late.to_string_lossy().into_owned()], true));
    }

    /// #6901: a window closing on a lost device takes what Finder sent without handing anything
    /// on: a quit counts in the host's record from then on (a pass that finds the loss or a
    /// closing pass), one sent after the last pass is found when the exit decides, opens wait for
    /// the retry. Nothing sent: no quit. Read as `App::on_exit` reads it (the window still there)
    /// and as `main` reads it after a renderer panic took the window and its Finder.
    #[test]
    fn a_closing_window_takes_finder_quits_and_keeps_opens() {
        let open = std::env::temp_dir().join("lightcraft-finder-closing.dng");
        let path = open.to_string_lossy().into_owned();
        for panicked in [false, true] {
            for (case, quit, taken_in_a_pass) in [("nothing", false, true), ("in a pass", true, true), ("before the exit", true, false)] {
                let (finder, sender) = Finder::new();
                let quits = finder.record.0.quit.clone();
                let record = finder.record();
                sender.open(vec![open.clone()]);
                if quit {
                    sender.quit();
                }
                if taken_in_a_pass {
                    finder.receive();
                    assert!(record.0.intake.take().is_empty(), "{case}: taken");
                    assert_eq!(quits.asked(), quit, "{case}: in the record");
                }
                if panicked {
                    drop(finder);
                }
                assert_eq!(record.for_retry(Vec::new()), (vec![path.clone()], quit), "{case}, panicked: {panicked}");
            }
        }
    }

    /// #6901: every state a Finder open can be in, on every way out (macOS `App::on_exit` with the
    /// window still there; `main` after a renderer panic took the window and its Finder, and a try
    /// with the next renderer: all read [`FinderRecord::for_retry`]). An open the app was not
    /// handed is given to the way out once, and a second reading gives the same; one the app was
    /// handed is not given (the app holds it, which stops a restart instead).
    #[test]
    fn every_finder_open_is_given_to_a_way_out_once_or_held_by_the_app() {
        #[derive(Clone, Copy, Debug)]
        enum State {
            InTheIntake,
            Taken,
            BeingChecked,
            BehindANotice,
            HandedOn,
            HeldAtLaunch,
            /// Given up by a quit under way, kept in case it is cancelled (issue #6948).
            SetAsideWhileChecked,
            SetAsideBehindANotice,
        }
        let states = [
            State::InTheIntake,
            State::Taken,
            State::BeingChecked,
            State::BehindANotice,
            State::HandedOn,
            State::HeldAtLaunch,
            State::SetAsideWhileChecked,
            State::SetAsideBehindANotice,
        ];
        for panicked in [false, true] {
            for state in states {
                let case = format!("{state:?}, panicked: {panicked}");
                let (mut finder, sender) = Finder::new();
                let record = finder.record();
                let mut app = LightcraftApp::new(Session::new(), Services::default());
                let ctx = egui::Context::default();
                let open = std::env::temp_dir().join(format!("lightcraft-finder-way-out-{state:?}.dng"));
                let path = open.to_string_lossy().into_owned();
                sender.open(vec![open]);
                let mut launch_files = Vec::new();
                match state {
                    State::InTheIntake => {}
                    State::Taken => finder.receive(),
                    State::BeingChecked | State::BehindANotice | State::SetAsideWhileChecked | State::SetAsideBehindANotice => {
                        app.notices.push(Notice::new(notices::SETTINGS_FILE_PROBLEM, "Test notice"));
                        finder.update(&mut app, &ctx, false);
                        assert!(finder.record.taken().checking.contains(&path), "{case}: checked on the worker");
                        if matches!(state, State::BehindANotice | State::SetAsideBehindANotice) {
                            finish_probe(&mut finder, &mut app);
                            finder.update(&mut app, &ctx, false);
                            assert!(finder.record.taken().files.contains(&path), "{case}: waits behind the notice");
                        }
                        if matches!(state, State::SetAsideWhileChecked | State::SetAsideBehindANotice) {
                            app.host_import = HostImport::Discard;
                            finder.update(&mut app, &ctx, false);
                            assert!(!finder.has_files() && app.host_import == HostImport::Idle, "{case}: given up by the quit");
                        }
                    }
                    State::HandedOn => {
                        finder.update(&mut app, &ctx, false);
                        finish_probe(&mut finder, &mut app);
                        finder.update(&mut app, &ctx, false);
                        assert_eq!(app.waiting_import.files, std::slice::from_ref(&path), "{case}: handed to the app");
                    }
                    State::HeldAtLaunch => launch_files = finder.launch(&ctx, Vec::new(), Vec::new(), Vec::new()).0,
                }
                let handed = matches!(state, State::HandedOn | State::HeldAtLaunch);
                if panicked {
                    drop(finder);
                }
                let given = record.for_retry(Vec::new()).0;
                let held = crate::launch_files_held(&app, false) || launch_files.contains(&path);
                if handed {
                    assert!(given.is_empty() && held, "{case}: the app holds it, the way out is not given it: {given:?}");
                } else {
                    assert!(given == [path.clone()] && !held, "{case}: given once, not held: {given:?}");
                }
                assert_eq!(record.for_retry(Vec::new()).0, given, "{case}: read, not emptied");
            }
        }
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
        let unchecked = |finder: &Finder| {
            let taken = finder.record.taken();
            !(taken.paths.is_empty() && taken.checking.is_empty())
        };
        while unchecked(&finder) || finder.probe.is_some() {
            // (the batch let go at Discard ends unread; the one restored is checked again)
            if let Some(probe) = &finder.probe {
                let result = probe.recv_timeout(TEST_LIMIT).ok().flatten();
                finder.finish_probe(result, &mut app.notices);
            }
            finder.update(&mut app, &ctx, false);
        }
        assert_eq!(finder.record.taken().files, [held, checked].map(|p| p.to_string_lossy().into_owned()));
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
            let result = probe.recv_timeout(TEST_LIMIT).ok().flatten();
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
