//! Finder open-document and quit requests for the desktop host.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use craft::host::Wake;
use craft::platform::open::{FileIntake, Intake, IntakeSender};
use lightcraft_ui_egui::panels::{
    library_problem,
    notices::{self, Notice},
};
use lightcraft_ui_egui::{LightcraftApp, library_open};

pub(super) struct Finder {
    intake: FileIntake,
    context: Arc<OnceLock<egui::Context>>,
    files: Vec<String>,
    quit: bool,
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
        (Self { intake, context, files: Vec::new(), quit: false }, sender)
    }

    /// The launch event can arrive before egui exists. Drain it before deciding whether to seed demo photos.
    pub(super) fn launch(&mut self, ctx: &egui::Context, mut files: Vec<String>, mut notices: Vec<Notice>) -> (Vec<String>, Vec<Notice>) {
        let _ = self.context.set(ctx.clone());
        self.receive(&mut notices);
        files.extend(self.take_new_files(&files));
        (files, notices)
    }

    /// AppKit delivers Quit through the same handler, even when the native menu is off.
    pub(super) fn update(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
        self.receive(&mut app.notices);
        self.dispatch(app, ctx);
        std::mem::take(&mut self.quit)
    }

    fn receive(&mut self, notices: &mut Vec<Notice>) {
        let mut paths = Vec::new();
        for request in self.intake.take() {
            match request {
                Intake::Open(batch) => paths.extend(batch.into_iter().map(|path| path.to_string_lossy().into_owned())),
                Intake::Quit => self.quit = true,
                _ => {}
            }
        }
        if paths.is_empty() {
            return;
        }
        let found = super::launch_imports(&paths);
        self.files.extend(found.files);
        notices.extend(found.notices);
        if let Some(library) = found.library {
            notices.push(Notice::new(
                notices::LIBRARY_NOT_OPENED,
                format!("{}\n{}", library.display(), lightcraft_ui_egui::i18n::tr("Open this library with File → Open Library…")),
            ));
        }
    }

    pub(super) fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    fn take_new_files(&mut self, existing: &[String]) -> Vec<String> {
        let mut seen: HashSet<_> = existing.iter().cloned().collect();
        let mut files = std::mem::take(&mut self.files);
        files.retain(|path| seen.insert(path.clone()));
        files
    }

    fn dispatch(&mut self, app: &mut LightcraftApp, ctx: &egui::Context) {
        use craft::ui::runtime::overlay::{OpenFilter, any_open};
        if !self.has_files() {
            return;
        }
        let holds_files = library_problem::holds_drops(app);
        if library_problem::blocks_file_drops(app)
            || library_open::blocks_input(app)
            || notices::blocks_input(app)
            || app.ui.dialog.is_some()
            || app.lightroom.is_some()
            || (!holds_files && any_open(ctx, OpenFilter::Modal))
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        // The chooser and waiting-import queues already handle library selection, busy imports and folder sync.
        let existing = if holds_files {
            app.library_problem.as_ref().map_or(&[][..], |problem| problem.pending_import.as_slice())
        } else {
            app.waiting_import.files.as_slice()
        };
        let files = self.take_new_files(existing);
        if let Some(files) = library_problem::hold_dropped(app, ctx, files) {
            app.waiting_import.files.extend(files);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_engine::Session;
    use lightcraft_ui_egui::Services;

    #[test]
    fn cold_open_coalesces_with_launch_args_and_keeps_the_quit_request() {
        let (mut finder, sender) = Finder::new();
        let first = std::env::temp_dir().join("lightcraft-finder-first.dng");
        let second = first.with_file_name("lightcraft-finder-second.dng");
        sender.open(vec![first.clone()]);
        sender.open(vec![first.clone(), second.clone()]);
        sender.quit();
        let ctx = egui::Context::default();
        let (files, notices) = finder.launch(&ctx, vec![first.to_string_lossy().into_owned()], Vec::new());
        assert_eq!(files, [first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned()]);
        assert!(notices.is_empty());
        let mut app = LightcraftApp::new(Session::new(), Services::default());
        assert!(finder.update(&mut app, &ctx));
        assert!(!finder.update(&mut app, &ctx));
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
        finder.update(&mut app, &ctx);
        assert!(finder.has_files());
        assert_eq!(app.library_problem.as_ref().map(|problem| problem.pending_import.len()), Some(0));

        app.notices.clear();
        sender.open(vec![first.clone()]);
        finder.update(&mut app, &ctx);
        assert_eq!(app.library_problem.take().map(|problem| problem.pending_import), Some(vec![first.to_string_lossy().into_owned()]));

        let second = first.with_file_name("lightcraft-finder-busy.dng");
        assert!(lightcraft_ui_egui::import::start_paths(&mut app, vec![first.to_string_lossy().into_owned()]).is_ok());
        sender.open(vec![second.clone()]);
        finder.update(&mut app, &ctx);
        sender.open(vec![second.clone()]);
        finder.update(&mut app, &ctx);
        assert_eq!(app.waiting_import.files, [second.to_string_lossy().into_owned()]);
        assert!(app.import.is_some());
        assert!(!finder.has_files());
    }
}
