//! Things the user must not miss (issue #103): what the library says when it opens (a library that
//! was upgraded, a lock that couldn't be taken, settings files that were damaged or unreadable, a
//! saved map source that can't be used) and host warnings such as a damaged `ui.json` or a graphics
//! problem, each under a heading that says what it is about ([`Notice`], issue #5658); and quitting
//! while changes are only in memory or while tasks that would be cut short are running (issue #345).
//! Also, once per session, that the drive holding the preview cache is running low
//! ([`disk_space_notice`]).

use egui::RichText;
use lightcraft_engine::library::{LibraryWarning, LibraryWarningKind};

use crate::theme::Tokens;
use crate::widgets::WidgetHit;
use crate::{LightcraftApp, QuitPrompt};

/// Heading of a notice about a damaged, unreadable or partly unusable settings file.
pub const SETTINGS_FILE_PROBLEM: &str = "Settings file problem";
/// Heading of a notice that settings could not be written.
pub const SETTINGS_NOT_SAVED: &str = "Settings not saved";
/// Heading of a notice that opening the library upgraded it.
pub const LIBRARY_UPGRADED: &str = "Library upgraded";
/// Heading of a notice that the library's lock couldn't be taken.
pub const LIBRARY_NOT_LOCKED: &str = "Library not locked";
/// Heading of a notice that a library asked for at launch was not opened.
pub const LIBRARY_NOT_OPENED: &str = "Library not opened";
/// Heading of a notice that a file or folder asked for at launch was not imported.
pub const NOT_IMPORTED: &str = "Not imported";
/// Heading of the low-disk notice.
pub const DRIVE_ALMOST_FULL: &str = "Drive almost full";
/// Heading of a notice about the graphics processor or the window's graphics.
pub const GRAPHICS_PROBLEM: &str = "Graphics problem";
/// Heading of the notice that the last session ended without a clean exit.
pub const CLOSED_UNEXPECTEDLY: &str = "LightCraft closed unexpectedly";
/// Heading of the notice that the session's exit could not be recorded.
pub const CRASH_REPORTING_UNAVAILABLE: &str = "Crash reporting unavailable";
/// Heading of a notice that the library's saved map source can't be used, so the map shows OpenStreetMap.
pub const MAP_SOURCE_UNAVAILABLE: &str = "Map source unavailable";

/// Heading of a notice that a macOS setting outside LightCraft keeps a system menu row on, so the
/// row can show twice in the menu bar.
pub const SYSTEM_MENU_ROW_SHOWN: &str = "System menu row shown twice";

/// A notice the user must not miss: its heading (an English translation key) and text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub heading: &'static str,
    pub text: String,
}

impl Notice {
    pub fn new(heading: &'static str, text: impl Into<String>) -> Self {
        Self { heading, text: text.into() }
    }

    /// A library warning under the heading for what it is about.
    pub fn from_library(warning: LibraryWarning) -> Self {
        let heading = match warning.kind {
            LibraryWarningKind::Upgraded => LIBRARY_UPGRADED,
            LibraryWarningKind::Unlocked => LIBRARY_NOT_LOCKED,
            LibraryWarningKind::Settings => SETTINGS_FILE_PROBLEM,
            LibraryWarningKind::SettingsNotSaved => return Self::new(SETTINGS_NOT_SAVED, crate::i18n::tr(&warning.text)),
            LibraryWarningKind::MapSource => MAP_SOURCE_UNAVAILABLE,
            LibraryWarningKind::Sidecars => return Self::new("XMP sidecars not written", crate::i18n::tr(&warning.text)),
        };
        Self::new(heading, warning.text)
    }
}

/// Collect the library's warnings (each is shown once), the no-GPU notice once the GPU device has
/// been tried, and the low-disk notice (once per session).
pub fn logic(app: &mut LightcraftApp, ctx: &egui::Context) {
    // an open that arrived after a quit prompt was raised: its Quit Anyway would drop it unasked
    if app.quit_prompt.is_some() && app.host_import == HostImport::Pending && !app.quit_warned_of_opens {
        may_close(app);
    }
    let new = app.session.take_library_notices();
    app.notices.extend(new.into_iter().map(Notice::from_library));
    // a low-disk notice still queued from the library that was open before is not this one's
    if let Some((generation, text)) = app.disk_notice.as_ref()
        && *generation != app.session.library_generation()
    {
        let text = text.clone();
        app.notices.retain(|n| n.text != text);
        app.disk_notice = None;
    }
    if app.disk_space_notice {
        // the cache grows with every thumbnail and preview, not only while previews are built: the
        // engine reads the free space at most every few minutes (a clock check otherwise)
        app.session.check_disk_space(false);
        // an idle window still takes the read's answer and makes the next check: a pass soon while
        // the read runs, and one when the next check is due
        if !app.session.disk_space_alert_raised() {
            let s = &app.session;
            ctx.request_repaint_after(disk_check_wait(s.disk_space_read_running_for(), s.disk_space_next_check_in()));
        }
        if let Some(alert) = app.session.take_disk_space_alert() {
            let text = disk_space_notice(&alert);
            app.disk_notice = Some((app.session.library_generation(), text.clone()));
            app.notices.push(Notice::new(DRIVE_ALMOST_FULL, text));
        }
    }
    use lightcraft_engine::gpu;
    if app.gpu_notice && app.gpu_applied == Some(true) && gpu::ready() {
        app.gpu_notice = false;
        if !gpu::available() {
            app.notices.extend(gpu_notice(gpu::unavailable_reason().as_deref(), app.ui.settings.gpu).map(|text| Notice::new(GRAPHICS_PROBLEM, text)));
        }
    }
}

/// How soon the notice logic looks again for the free-space read: soon while a read runs, less often once it has
/// run for a while (a drive that hangs must not keep an idle window drawing four times a second for good), and
/// when the next check is due (`next_in`: sooner after a read that couldn't start) when none runs.
fn disk_check_wait(running_for: Option<std::time::Duration>, next_in: Option<std::time::Duration>) -> std::time::Duration {
    use std::time::Duration;
    match running_for {
        Some(d) if d < Duration::from_secs(5) => Duration::from_millis(250),
        Some(_) => Duration::from_secs(5),
        None => next_in.unwrap_or(lightcraft_engine::disk_space::CHECK_EVERY),
    }
}

/// What to tell the user when GPU rendering is on (`enabled`) but the GPU could not be used for `reason`: only when no
/// graphics adapter was found at all ("no GPU adapter among …", e.g. no Vulkan loader on Linux), which makes every
/// render much slower without saying so. Nothing when it was turned off (preference, `LIGHTCRAFT_GPU`), a software
/// adapter was skipped, or it failed later; Settings ▸ Performance and Help ▸ System Info show those.
pub fn gpu_notice(reason: Option<&str>, enabled: bool) -> Option<String> {
    if !enabled || !reason?.starts_with("no GPU adapter") {
        return None;
    }
    let mut text =
        crate::i18n::tr("No graphics processor found: LightCraft renders on the CPU, which is much slower. Details in Help → System Info.")
            .to_string();
    if cfg!(target_os = "linux") {
        text.push(' ');
        text.push_str(crate::i18n::tr("On NixOS, start it from `nix develop`."));
    }
    Some(text)
}

/// Bytes in plain words: "12.3 GB", "850 MB" (binary units, as the cache size choices).
fn size_words(bytes: u64) -> String {
    const GB: f64 = (1u64 << 30) as f64;
    const MB: f64 = (1u64 << 20) as f64;
    let b = bytes as f64;
    if b >= 100.0 * GB {
        format!("{:.0} GB", b / GB)
    } else if b >= GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.0} MB", b / MB)
    }
}

/// What to tell the user when the drive holding the preview cache runs low: its free space, the
/// cache's size, and where a limit can be set (the notice's button opens Settings ▸ Performance).
pub fn disk_space_notice(alert: &lightcraft_engine::disk_space::LowDiskAlert) -> String {
    let free = size_words(alert.space.available);
    let total = size_words(alert.space.total);
    let cache = size_words(alert.cache_bytes);
    crate::i18n::tr_format!(
        "The drive with this library's previews is almost full: {free} free of {total}. The preview cache takes {cache} and grows as the library does. To keep it smaller, set a size limit in Settings → Performance.",
        free = free,
        total = total,
        cache = cache
    )
}

/// The quit prompt's text while `count` cancellable tasks run (`names` lists them).
fn tasks_message(count: usize, names: &str) -> String {
    if count == 1 {
        crate::i18n::tr_format!("1 task is still running: {names}. Quitting stops it.", names = names)
    } else {
        crate::i18n::tr_format!("{n} tasks are still running: {names}. Quitting stops them.", n = count, names = names)
    }
}

/// The quit prompt's text when `n` changes couldn't be written to disk, for the reason `e`.
fn unsaved_message(n: usize, e: &str) -> String {
    let s = crate::i18n::plural_s(n);
    let lost = if n == 1 { "it is" } else { "they are" };
    crate::i18n::tr_format!("{n} change{} couldn't be written to disk: {e}\nIf you quit now, {} lost.", s, lost, n = n, e = e)
}

/// Pending native opens that have yet to be handed to the importer or library chooser.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum HostImport {
    /// The host has no opens waiting.
    #[default]
    Idle,
    /// The host is holding or classifying opens.
    Pending,
    /// Quit Anyway gave up these opens. The host puts them aside and resets this state.
    Discard,
    /// The quit was cancelled after all: the host takes back what it put aside and resets this state.
    Restore,
}

/// Files that Quit Anyway gave up while they waited to be imported. The app may still ask about unsaved changes, and a
/// Cancel there brings them back (issue #6948).
#[derive(Default)]
pub(crate) struct GivenUp {
    /// Files that waited for the running import, for the library open now.
    waiting: Vec<String>,
    /// Files that waited for a library to open.
    pending: Vec<String>,
    /// An import that had its files but had not started (issue #7455).
    import: Option<crate::import::ImportTask>,
    /// The host put opens of its own aside.
    host: bool,
}

impl GivenUp {
    /// Take the files not imported yet out of `app`, so that [`may_close`] does not ask about them again.
    pub(crate) fn take(app: &mut LightcraftApp) {
        app.quit_given_up.waiting.append(&mut app.waiting_import.files);
        app.waiting_import = Default::default();
        if let Some(problem) = &mut app.library_problem {
            app.quit_given_up.pending.append(&mut problem.pending_import);
        }
        if app.import.as_ref().is_some_and(|t| !t.listed()) {
            app.quit_given_up.import = app.import.take();
        }
        Self::take_from_host(app);
    }

    fn take_from_host(app: &mut LightcraftApp) {
        app.quit_given_up.host |= matches!(app.host_import, HostImport::Pending | HostImport::Restore);
        app.host_import = HostImport::Discard;
    }

    /// The quit was cancelled: give everything back.
    pub(crate) fn restore(app: &mut LightcraftApp) {
        let GivenUp { waiting, pending, import, host } = std::mem::take(&mut app.quit_given_up);
        // (none began meanwhile: [`crate::import::running`])
        if app.import.is_none() {
            app.import = import;
        }
        app.waiting_import.files.extend(waiting);
        match &mut app.library_problem {
            Some(problem) => problem.pending_import.extend(pending),
            None => app.waiting_import.files.extend(pending),
        }
        if host {
            app.host_import = HostImport::Restore;
        }
    }

    /// Whether an import that had not started waits for the quit to be decided.
    pub(crate) fn holds_import(&self) -> bool {
        self.import.is_some()
    }

    /// Whether some of the files are meant for the library open now: it must stay open until the quit is decided.
    pub(crate) fn needs_library(app: &LightcraftApp) -> bool {
        let given = &app.quit_given_up;
        let host = given.host || app.host_import == HostImport::Restore;
        !given.waiting.is_empty()
            || given.holds_import()
            || (!given.pending.is_empty() && app.library_problem.is_none())
            || (host && !crate::panels::library_problem::holds_drops(app))
    }
}

/// The app stays open without a question (a text edit the engine refuses): the quit is over, as after Cancel. Not while
/// it still waits for an answer or for Trash work, which go on with it.
pub(crate) fn quit_refused(app: &mut LightcraftApp) {
    // the window stays and works on, so it is not closing (a prompt or a Trash wait still is a quit)
    app.quit_closing = false;
    if app.quit_prompt.is_some() || app.quit_waiting_for_trash.is_some() {
        return;
    }
    app.quit_confirmed = false;
    app.quit_tasks_confirmed = false;
    app.quit_force_trash = false;
    GivenUp::restore(app);
}

/// The window may close now (`true`), or the quit prompt is shown (`false`). Running tasks that
/// can be cancelled (an import, an export…) are asked about first; then any cancelled Trash work
/// settles on later frames; then changes that couldn't be written are retried — the log, then a
/// snapshot of everything in memory. The answer is the app's own record of a close under way
/// ([`LightcraftApp::quitting`]).
pub fn may_close(app: &mut LightcraftApp) -> bool {
    // Once Quit Anyway accepted the task warning it stays accepted until the prompt is cancelled:
    // the host keeps reporting the close request for a few frames while the window goes away.
    may_close_with(app, !app.quit_tasks_confirmed)
}

/// The task warning was accepted with Quit Anyway: do not ask about those tasks again, but still
/// check what could not be written to disk.
fn may_close_after_tasks(app: &mut LightcraftApp) -> bool {
    may_close_with(app, false)
}

/// Every answer to "may the app close now?" goes through here, and is recorded as the app's own
/// record of a close under way ([`LightcraftApp::quitting`]).
fn may_close_with(app: &mut LightcraftApp, check_tasks: bool) -> bool {
    let allowed = close_answer(app, check_tasks);
    app.quit_closing = allowed;
    allowed
}

/// [`may_close_with`]'s answer.
fn close_answer(app: &mut LightcraftApp, check_tasks: bool) -> bool {
    // (already waiting for the files: the request that started the wait goes on from `poll_trash_quit`)
    if app.quit_waiting_for_trash.is_some() {
        return false;
    }
    if app.quit_confirmed {
        return !crate::trash_run::defer_quit(app);
    }
    // whether a prompt raised here covers the host's opens ([`logic`] asks again if not)
    app.quit_warned_of_opens = app.host_import == HostImport::Pending;
    // An open that is waiting for the host is asked about even after the task warning was accepted:
    // Quit Anyway on a later prompt would drop it unasked. The tasks themselves were cancelled.
    let waiting_open = app.host_import == HostImport::Pending;
    if check_tasks || waiting_open {
        // before the library is touched: a Cancel here keeps working with it
        let running = if check_tasks { app.session.activity.running_cancellable() } else { Vec::new() };
        let mut names = running.iter().map(|t| crate::i18n::tr(&t.label)).collect::<Vec<_>>();
        // an import handed its files this tick (files that waited for a library, #2779) is listed only
        // from its first tick on, and files still waiting will be imported too
        let unlisted = waiting_open
            || (check_tasks
                && (app.import.as_ref().is_some_and(|t| !t.listed())
                    || !app.waiting_import.files.is_empty()
                    || app.library_problem.as_ref().is_some_and(|p| !p.pending_import.is_empty())));
        if unlisted && !running.iter().any(|t| t.kind == "import") {
            names.push(crate::i18n::tr("Importing"));
        }
        // A cancelled Immich run is off the activity list before its last poll sets `finished`; the
        // downloads it already finished still have to join the library, so quitting waits for it.
        #[cfg(not(target_arch = "wasm32"))]
        if check_tasks && names.is_empty() && app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
            names.push(crate::i18n::tr("Importing from Photo Server"));
        }
        if !names.is_empty() {
            let mut text = tasks_message(names.len(), &names.join(", "));
            // (stopped here too, but listed again at the next start)
            if let Some(kept) = crate::export_task::kept_note(app) {
                text = format!("{text} {kept}");
            }
            app.quit_prompt = Some(QuitPrompt::Tasks(text));
            return false;
        }
    }
    // A task already stopping can still hand back catalog changes.
    if crate::trash_run::defer_quit(app) {
        return false;
    }
    match save_for_close(app) {
        Ok(()) => true,
        Err(unsaved) => {
            app.quit_prompt = Some(QuitPrompt::Unsaved(unsaved_message(unsaved.count, &unsaved.error)));
            false
        }
    }
}

/// Changes applied in memory that the app could not write to disk as it closed
/// ([`save_for_close`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsaved {
    /// How many changes ([`lightcraft_engine::Session::unsaved`]'s count).
    pub count: usize,
    /// Why they could not be written.
    pub error: String,
}

impl Unsaved {
    /// The changes and why, for a message that cannot ask what to do.
    pub fn message(&self) -> String {
        let s = crate::i18n::plural_s(self.count);
        crate::i18n::tr_format!("{n} change{} couldn't be written to disk: {e}", s, n = self.count, e = self.error)
    }
}

/// The close's save, the one rule for every way the app closes (the close button, Quit, and a
/// window closed because its GPU device was lost, issue #6901): what the catalog log's thread was
/// handed is written, and what it could not take is retried, the log first, then a snapshot of
/// everything in memory. `Err`: changes that are still only in memory.
pub fn save_for_close(app: &mut LightcraftApp) -> Result<(), Unsaved> {
    // what the catalog log's thread was handed is written first, and what it holds read now: a
    // change it accepted but hasn't written yet must not pass for saved (review of #3557)
    let flushed = app.session.flush_log();
    if flushed.is_ok() && app.session.unsaved().is_none() {
        return Ok(());
    }
    let _ = app.session.persist();
    // a snapshot of everything in memory saves what the log couldn't take
    let mut closed = Ok(());
    if flushed.is_err() || app.session.unsaved().is_some() {
        crate::lightroom_import::drain_index_before_close(app);
        closed = app.session.close_library();
        if let Err(e) = &closed {
            log::error!("quit: library not saved: {e}");
        }
    }
    left_unsaved(app, flushed, closed)
}

/// What the library's close left unsaved, read after it (`closed`, [`Session::close_library`]'s
/// result): what the catalog log's thread was handed is written first, as [`save_for_close`]
/// does. For the last close as the app exits, after which nothing changes the catalog: a window
/// closed on a lost GPU device decides from this whether LightCraft may start again over the
/// library on disk (issue #6901).
///
/// [`Session::close_library`]: lightcraft_engine::Session::close_library
pub fn unsaved_after_close(app: &mut LightcraftApp, closed: lightcraft_engine::Result<()>) -> Result<(), Unsaved> {
    let flushed = app.session.flush_log();
    left_unsaved(app, flushed, closed)
}

/// The one rule for "is anything still only in memory?" once the library was saved: `flushed`, the
/// catalog log's flush, and `closed`, the snapshot of everything (`Ok` when none was needed).
fn left_unsaved(app: &LightcraftApp, flushed: lightcraft_engine::Result<()>, closed: lightcraft_engine::Result<()>) -> Result<(), Unsaved> {
    match (app.session.unsaved(), flushed, closed) {
        (None, Ok(()), _) | (None, _, Ok(())) => Ok(()),
        (Some((n, e)), _, _) => Err(Unsaved { count: n, error: e.to_string() }),
        // the snapshot landed; only the log's reset after it failed
        (None, Err(_), Err(_)) if app.session.snapshot_holds_everything() => Ok(()),
        // the log's thread didn't finish and the snapshot failed: changes may be lost
        (None, Err(_), Err(e)) => Err(Unsaved { count: 1, error: e.to_string() }),
    }
}

/// Resume normal quit after Trash work has reported back, or offer a way out of a stalled wait.
pub(crate) fn poll_trash_quit(app: &mut LightcraftApp) {
    const STALL_SECONDS: f64 = 5.0;
    let Some(since) = app.quit_waiting_for_trash else { return };
    if !crate::trash_run::file_work_running(app) {
        app.quit_waiting_for_trash = None;
        if matches!(app.quit_prompt, Some(QuitPrompt::TrashStalled(_))) {
            app.quit_prompt = None;
        }
        app.ui.quit = true;
    } else if app.quit_prompt.is_none() && app.tick_now() - since >= STALL_SECONDS {
        // (a run was stopped by the quit request, and stays stopped if the quit is cancelled)
        let text = if app.trash_run.is_some() {
            crate::i18n::tr(
                "LightCraft is still waiting for the current file operation. Moving files was stopped: photos not reached stay in the library, also if you cancel quitting. If you force quit, some files may be moved to the Trash without those changes being recorded in the library.",
            )
        } else {
            crate::i18n::tr(
                "LightCraft is still waiting for the current file operation. If you force quit, some files may stay where they are now, not as the library records them.",
            )
        };
        app.quit_prompt = Some(QuitPrompt::TrashStalled(text.to_string()));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Retry,
    QuitAnyway,
    Cancel,
    Ok,
    Settings,
}

/// The framework dialog id of the prompt (quit or settings notice) that owns input this frame, if any.
fn prompt_id(app: &LightcraftApp) -> Option<&'static str> {
    match (&app.quit_prompt, app.notices.is_empty()) {
        (Some(QuitPrompt::Tasks(_)), _) => Some("quit-tasks"),
        (Some(QuitPrompt::Unsaved(_)), _) => Some("quit-unsaved"),
        (Some(QuitPrompt::TrashStalled(_)), _) => Some("quit-trash-stalled"),
        (None, false) => Some("settings-notice"),
        (None, true) => None,
    }
}

/// The layer of the prompt (quit or settings notice) that owns input this frame, if any: its
/// framework dialog's modal layer.
///
/// The prompt's scrim covers the main view and a dialog under it, so a settled egui pass routes
/// pointer input to the prompt. The control channel and raw keyboard/event handlers do not go
/// through that hit test, however: they must consult this explicit barrier as well.
pub(crate) fn prompt_layer(app: &LightcraftApp) -> Option<egui::LayerId> {
    // The layer it was shown on, once drawn; before that, the one the framework shows a dialog of its id on.
    prompt_id(app).map(|id| app.notice_input.layer.unwrap_or_else(|| crate::dialogs::framework_dialog_layer(egui::Id::unique(id))))
}

/// Whether a prompt is on screen and owns all pointer and keyboard input.
pub fn blocks_input(app: &LightcraftApp) -> bool {
    prompt_layer(app).is_some()
}

/// Whether a registered automation target may receive input. While a prompt is up only its own
/// Foreground window is interactive; the same barrier must hold before the first prompt layout
/// settles, when egui has not yet made the new areas interactable.
pub(crate) fn allows_target(app: &LightcraftApp, hit: Option<WidgetHit>) -> bool {
    match prompt_layer(app) {
        None => true,
        Some(layer) => hit.is_some_and(|hit| hit.layer_id == layer),
    }
}

/// Identity of the prompt whose focus we track. A queued settings notice is a different prompt
/// from the one before it even though both use the same layer and id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PromptKey {
    layer: egui::LayerId,
    text: String,
    queue_len: usize,
}

/// Identity of the prompt currently owning input: its layer, text and, for the settings-notice
/// queue, the number of notices remaining, including the one shown. `None` when no prompt is up.
fn prompt_key(app: &LightcraftApp) -> Option<PromptKey> {
    let (layer, text, queue_len) = match (&app.quit_prompt, app.notices.first()) {
        (Some(prompt), _) => (prompt_layer(app)?, prompt.text().to_string(), 0),
        (None, Some(notice)) => (prompt_layer(app)?, notice.text.clone(), app.notices.len()),
        (None, None) => return None,
    };
    Some(PromptKey { layer, text, queue_len })
}

/// The prompt's input state, isolated from the still-drawn background.
///
/// The first host frame of a new prompt is a shielding pass: pointer/touch/key/accessibility input
/// is removed before panels are drawn, and the frame is discarded so a second pass can lay out the
/// new dialog without any input. From then on only the prompt's own keys (which the framework
/// dialog routes: Tab between its buttons, Return, Space and Escape) and AccessKit actions on its
/// buttons reach egui; everything else is dropped before egui or the panels can see it.
#[derive(Default)]
pub(crate) struct PromptInput {
    key: Option<PromptKey>,
    drawn: bool,
    /// The prompt has completed a layout pass; its layer is interactable and its button ids are
    /// known. Before this, input must not reach it or the panels under it.
    laid_out: bool,
    /// The next `pass 0` is the shielding pass for a newly shown prompt.
    transition: bool,
    /// A button index chosen outside the dialog's own input, taken by the next draw.
    activate: Option<usize>,
    /// The access node ids of the prompt's buttons from its latest draw.
    button_ids: Vec<(String, egui::Id)>,
    /// Pointer state saved before the background draws. Restored only while the prompt itself is
    /// drawn (egui's `Response::clicked` needs `pointer_events`), then hidden again for the
    /// dialogs and overlays drawn after it.
    pointer: Option<egui::PointerState>,
    /// The prompt's own keys, pointer events and AccessKit actions of this pass, taken out of the
    /// live input before the background draws and given back while the prompt draws: the
    /// framework dialog reads them during the pass.
    events: Vec<egui::Event>,
    /// The egui layer the prompt's framework dialog was shown on in its latest real draw.
    layer: Option<egui::LayerId>,
}

impl PromptInput {
    /// Reset the prompt input state for `key`, discarding layout, button ids and pending
    /// activation. A present key arms the shield transition; `None` leaves input unowned.
    fn reset_to(&mut self, key: Option<PromptKey>) {
        let transition = key.is_some();
        self.key = key;
        self.drawn = false;
        self.laid_out = false;
        self.transition = transition;
        self.activate = None;
        self.button_ids.clear();
        self.pointer = None;
        self.events.clear();
        self.layer = None;
    }
}

/// Surrender egui's current keyboard focus before a chosen prompt button disappears.
fn clear_prompt_focus(ctx: &egui::Context) {
    ctx.memory_mut(|memory| {
        if let Some(id) = memory.focused() {
            memory.surrender_focus(id);
        }
    });
}

/// Whether a key press belongs to the prompt: Tab (optionally with Shift) or unmodified Enter,
/// Space or Escape.
fn prompt_key_allowed(key: egui::Key, modifiers: egui::Modifiers) -> bool {
    match key {
        egui::Key::Tab => modifiers.is_none() || modifiers.shift_only(),
        egui::Key::Enter | egui::Key::Space | egui::Key::Escape => modifiers.is_none(),
        _ => false,
    }
}

/// Whether an AccessKit action targets a prompt button on the root tree and is a Focus or Click
/// request.
fn prompt_accesskit_allowed(request: &egui::accesskit::ActionRequest, ids: &[(String, egui::Id)]) -> bool {
    request.target_tree == egui::accesskit::TreeId::ROOT
        && ids.iter().any(|(_, id)| id.accesskit_id() == request.target_node)
        && matches!(request.action, egui::accesskit::Action::Focus | egui::accesskit::Action::Click)
}

/// Drop host and synthetic input that the background must not receive while a prompt is up.
///
/// Key releases and modifier changes always survive: egui updates `keys_down` from them in
/// `begin_pass`, so dropping a release would leave a key held after the prompt goes away. Pointer
/// and accessibility input is kept only once the prompt's first layout has settled. Wheel/zoom/
/// rotate/text/clipboard input has no prompt meaning and is always removed. A touch Start/Move is
/// dropped while the prompt is open; End/Cancel always stays,
/// including the creation/transition frames, because egui's private `touch_states` tracks the
/// finger separately and dropping the release would leave it pressed after the prompt goes away.
fn filter_prompt_events(app: &LightcraftApp, raw: &mut egui::RawInput) {
    raw.events.retain(|event| prompt_allows_event(app, event));
}

/// Whether `event` is the release half of a touch gesture. Its state lives in egui's private
/// `touch_states`, outside the `PointerState` that the prompt's cleanup resets, so it must survive
/// even before the prompt's first layout has settled.
fn touch_release(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Touch { phase: egui::TouchPhase::End | egui::TouchPhase::Cancel, .. })
}

/// Whether an input event may reach egui while a prompt is up. This is the single rule used both
/// for host input before `begin_pass` and for a synthetic batch after `raw_input_hook`; the control
/// channel can therefore reject the exact gestures that the prompt barrier would drop, while an
/// allowed prompt key, pointer action or targeted AccessKit action is still delivered.
pub(crate) fn prompt_allows_event(app: &LightcraftApp, event: &egui::Event) -> bool {
    if app.notice_input.key.is_none() {
        return true;
    }
    let laid_out = app.notice_input.laid_out;
    let ids = &app.notice_input.button_ids;
    match event {
        // Key releases and modifier/window-focus changes always survive: egui updates `keys_down`
        // from them in `begin_pass`, so dropping a release would leave a key held afterwards.
        egui::Event::Key { pressed: false, .. } | egui::Event::ModifiersChanged(_) | egui::Event::WindowFocused(_) => true,
        egui::Event::Key { key, pressed: true, modifiers, .. } => laid_out && prompt_key_allowed(*key, *modifiers),
        egui::Event::AccessKitActionRequest(request) => laid_out && prompt_accesskit_allowed(request, ids),
        egui::Event::Text(_)
        | egui::Event::Ime(_)
        | egui::Event::Cut
        | egui::Event::Copy
        | egui::Event::Paste(_)
        | egui::Event::PasteImage(_)
        | egui::Event::MiddleClickPaste { .. }
        | egui::Event::MouseWheel { .. }
        | egui::Event::Zoom(_)
        | egui::Event::Rotate(_) => false,
        // Pointer input at a settled prompt belongs to its backdrop or buttons. A new touch
        // gesture does not, but its End/Cancel must still clear egui's private touch state even
        // in the prompt's creation/transition frames.
        egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::PointerGone => laid_out,
        touch @ egui::Event::Touch { .. } if touch_release(touch) => true,
        egui::Event::Touch { .. } => false,
        _ => true,
    }
}

/// Whether `event` is one the prompt's framework dialog reads while it draws: a key, a pointer
/// event or an AccessKit action (the host barrier already let only the prompt's own through).
fn prompt_event(event: &egui::Event) -> bool {
    matches!(
        event,
        egui::Event::Key { .. }
            | egui::Event::PointerMoved(_)
            | egui::Event::PointerButton { .. }
            | egui::Event::PointerGone
            | egui::Event::AccessKitActionRequest(_)
    )
}

/// Restore the pointer state saved for the prompt just before it is drawn. The background has
/// already drawn with no pointer; egui's `Response::clicked` still needs the pass's pointer events
/// to turn the interaction snapshot into a click on a prompt button.
pub(crate) fn restore_prompt_pointer(app: &LightcraftApp, ctx: &egui::Context) {
    if let Some(pointer) = &app.notice_input.pointer {
        ctx.input_mut(|input| input.pointer = pointer.clone());
    }
}

/// Hide pointer state again after the prompt has drawn, so a dialog or overlay drawn later in the
/// same pass cannot act on the same release that dismissed the prompt.
pub(crate) fn hide_background_pointer(ctx: &egui::Context) {
    ctx.input_mut(|input| {
        input.pointer = egui::PointerState::default();
        input.smooth_scroll_delta = egui::Vec2::ZERO;
    });
    ctx.stop_dragging();
}

/// Apply the prompt barrier after synthetic events have been appended to `raw`.
pub(crate) fn filter_raw_input(app: &LightcraftApp, raw: &mut egui::RawInput) {
    filter_prompt_events(app, raw);
}

/// Note a prompt transition before egui sees the host input. Returns true when this host frame
/// first sees a new prompt (its synthetic gestures must be canceled and its pointer state reset).
pub(crate) fn prepare_raw_input(app: &mut LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) -> bool {
    let current = prompt_key(app);
    let started = current.is_some() && app.notice_input.key != current;
    if app.notice_input.key != current {
        app.notice_input.reset_to(current);
        clear_prompt_focus(ctx);
    }
    filter_prompt_events(app, raw);
    started
}

/// Apply the same barrier to the live input after `begin_pass`. A prompt can be created by this
/// frame's logic after `raw_input_hook` already ran; this captures its keys before panels read
/// them, drops the rest, and reports whether the prompt was first discovered here (so its
/// pre-existing gesture queue must be canceled). The draw pass itself uses [`shield_pass`].
pub(crate) fn prepare_ui_pass(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    let current = prompt_key(app);
    let has_prompt = current.is_some();
    let started = has_prompt && app.notice_input.key != current;
    if app.notice_input.key != current {
        app.notice_input.reset_to(current);
        clear_prompt_focus(ctx);
    }
    if !has_prompt {
        return false;
    }
    let shield = ctx.current_pass_index() == 0 && app.notice_input.transition;
    let laid_out = app.notice_input.laid_out && !shield;
    // The prompt's own keys and AccessKit actions were routed by the framework from the host input
    // (`prompt_allows_event` let only those through); none is left here for a covered panel.
    if laid_out {
        app.notice_input.pointer = Some(ctx.input(|input| input.pointer.clone()));
        app.notice_input.events = ctx.input(|input| input.events.iter().filter(|event| prompt_event(event)).cloned().collect());
    } else {
        app.notice_input.events.clear();
    }
    ctx.input_mut(|input| {
        if shield || !laid_out {
            // The pass is discarded. Clear held keys too: the background must not keep a key down
            // merely because its release arrived in the prompt's creation frame.
            input.keys_down.clear();
        }
        // The interaction snapshot was computed at begin_pass, before this reset: a prompt
        // button's `Response::clicked` still reflects this pass's click. Removing the pointer from
        // the live input stops panels that read `ctx.input().pointer` directly from starting a
        // drag, scrolling or completing a click underneath the prompt.
        input.pointer = egui::PointerState::default();
        input.smooth_scroll_delta = egui::Vec2::ZERO;
        input.events.retain(|event| match event {
            egui::Event::ModifiersChanged(_) | egui::Event::WindowFocused(_) => true,
            egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Ime(_) => false,
            egui::Event::Cut
            | egui::Event::Copy
            | egui::Event::Paste(_)
            | egui::Event::PasteImage(_)
            | egui::Event::MiddleClickPaste { .. }
            | egui::Event::MouseWheel { .. }
            | egui::Event::Zoom(_)
            | egui::Event::Rotate(_) => false,
            // The allowed Focus/Click was already routed by the framework to the prompt's own
            // button; dropping every AccessKit request here leaves no residual for a covered panel
            // to act on in this pass (including a request that targeted a background node).
            egui::Event::AccessKitActionRequest(_) => false,
            egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::PointerGone => false,
            // A touch End/Cancel must reach egui even in this creation pass; Start/Move is
            // background input like a new pointer gesture.
            touch @ egui::Event::Touch { .. } if touch_release(touch) => true,
            egui::Event::Touch { .. } => false,
            _ => true,
        });
    });
    ctx.stop_dragging();
    started
}

/// Whether `draw_window` must render only the new prompt for this first pass. The second pass
/// (after the discard) draws the whole window with empty raw input, so the new prompt's first
/// frame cannot activate a panel underneath it.
pub(crate) fn shield_pass(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    ctx.current_pass_index() == 0 && app.notice_input.transition && prompt_key(app).is_some()
}

/// A completed, nondiscarded pass has laid out and focused the prompt: input may reach it from the
/// next host frame. A changed/dismissed prompt is reset here as well, so a queued next notice is
/// treated as a new transition.
pub(crate) struct PromptCompletion(Option<PromptKey>, bool);
pub(crate) fn begin_draw(app: &mut LightcraftApp) {
    app.notice_input.drawn = false;
}
pub(crate) fn capture_completion(app: &LightcraftApp) -> PromptCompletion {
    PromptCompletion(prompt_key(app), app.notice_input.drawn)
}
pub(crate) fn apply_completion(app: &mut LightcraftApp, completion: PromptCompletion) {
    let PromptCompletion(current, drawn) = completion;
    if prompt_key(app) != current {
        return;
    }
    if app.notice_input.key != current {
        // A prompt can change during the draw itself (Tasks -> Unsaved, or OK -> next notice).
        // Leave it in its transition state so the next host frame shields the new prompt too.
        app.notice_input.reset_to(current);
        return;
    }
    if current.is_some() && drawn {
        app.notice_input.laid_out = true;
        app.notice_input.transition = false;
    }
}

/// Draw one modal prompt, a framework alert dialog over a scrim, and return the index of the chosen
/// button. The safe Cancel/OK takes the keyboard focus, so Return and Space press it; Escape gives
/// it too. A sizing pass is discarded so the first interactive pass has settled geometry.
fn window(ctx: &egui::Context, id: &str, title: &str, text: &str, buttons: &[(&str, &str, Choice)], input: &mut PromptInput) -> Option<usize> {
    use craft::ui::contract::{Bind, Props as _, ShowContainer as _};
    use craft::ui::dialog::Dialog;
    use craft::ui::runtime::focus::{self, FocusTarget};
    use craft::ui::runtime::overlay::Backdrop;
    use std::cell::{Cell, RefCell};
    let t = Tokens::get(ctx);
    let last = buttons.len().checked_sub(1)?;
    input.drawn = true;
    let cancel_index = buttons.iter().position(|(_, _, choice)| matches!(choice, Choice::Cancel | Choice::Ok)).unwrap_or(last);
    let mut chosen = input.activate.take().filter(|index| *index <= last);
    let specs: Vec<crate::dialogs::FooterSpec> = buttons
        .iter()
        .map(|(bid, label, _)| crate::dialogs::FooterSpec {
            label: crate::i18n::tr(label).to_string(),
            name: format!("button:{bid}"),
            enabled: true,
            primary: false,
        })
        .collect();
    let picked = Cell::new(None);
    let shown_layer: Cell<Option<egui::LayerId>> = Cell::new(None);
    let responses: RefCell<Vec<egui::Response>> = RefCell::new(Vec::new());
    // The prompt's own input of this pass, taken from the background, is the prompt's while it draws.
    let restored = std::mem::take(&mut input.events);
    let gave_back = !restored.is_empty();
    if gave_back {
        ctx.input_mut(|live| live.events.extend(restored));
    }
    // The prompt is the top of the dialog stack (`STACK_PROMPT`), above a dialog or library window under it, however
    // the layers appeared.
    let dialog = egui::Id::unique(id);
    crate::dialogs::host_ui(ctx, egui::Id::unique((id, "host")), |ui| {
        craft::ui::runtime::overlay::stack_place(ui, crate::dialogs::STACK_PROMPT, dialog, dialog, |ui| {
            let output = Dialog::new(crate::i18n::tr(title).to_owned())
                .id(egui::Id::unique(id))
                .opened(Bind::given(true))
                .closable(false)
                .backdrop(Backdrop::Scrim)
                .footer(|ui, _| {
                    let (clicked, shown) = crate::dialogs::footer_button_responses(ui, id, &specs);
                    if clicked.is_some() {
                        picked.set(clicked);
                    }
                    if !shown.is_empty() {
                        *responses.borrow_mut() = shown;
                    }
                })
                .show(ui, |ui, _| {
                    // The first layout of a new layer is a sizing pass: finish its real hit areas in this same frame.
                    if ui.is_sizing_pass() {
                        ctx.request_discard("notice prompt: settle its buttons before input");
                    } else if !craft::ui::runtime::measure::active(ui.ctx()) {
                        shown_layer.set(Some(ui.layer_id()));
                    }
                    // a fixed width: a wrapped label in an auto-sized, centred window would move it every frame
                    ui.set_width(420.0);
                    ui.spacing_mut().item_spacing.y = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.item;
                    ui.add(egui::Label::new(RichText::new(text).color(t.text_label)).wrap());
                })
                .output;
            if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ctx) {
                return;
            }
            if let Some(layer) = shown_layer.get() {
                input.layer = Some(layer);
            }
            let responses = responses.borrow();
            // The real response ids are the AccessKit nodes a screen reader targets.
            input.button_ids = specs.iter().zip(responses.iter()).map(|(spec, response)| (spec.name.clone(), response.id)).collect();
            // The safe Cancel/OK starts focused, and takes the focus back while nothing in the prompt has it.
            if let Some(safe) = responses.get(cancel_index)
                && !responses.iter().any(egui::Response::has_focus)
            {
                focus::request(ctx, FocusTarget::Id(safe.id));
            }
            crate::widgets::announce_dialog(ctx, &output.response, crate::widgets::Modal::Alert);
            crate::widgets::describe_dialog(ctx, &output.response, text);
            if chosen.is_none() {
                chosen = picked.get().filter(|index| *index <= last).or(output.closed.map(|_| cancel_index));
            }
        })
    });
    if gave_back {
        // and nothing drawn after the prompt sees it
        ctx.input_mut(|live| live.events.retain(|event| !prompt_event(event)));
    }
    if chosen.is_some() {
        // The focused prompt button is about to disappear. Drop its focus now so this pass's
        // `egui_wants_keyboard_input` (and `text_focus`) does not make the next Esc look like it
        // belongs to a text field/dialog still underneath.
        clear_prompt_focus(ctx);
    }
    chosen
}

/// The notice the window shows now, if any: none while a quit prompt is up (it is drawn instead), nor a
/// low-disk notice of the library open before, which [`show`] leaves undrawn until [`logic`] drops it.
pub(crate) fn shown_notice(app: &LightcraftApp) -> Option<&Notice> {
    if app.quit_prompt.is_some() {
        return None;
    }
    let notice = app.notices.first()?;
    let stale = app.disk_notice.as_ref().is_some_and(|(generation, text)| *text == notice.text && *generation != app.session.library_generation());
    (!stale).then_some(notice)
}

/// Draw the prompt owning input and act on its answer.
pub fn show(app: &mut LightcraftApp, ctx: &egui::Context) {
    if let Some(QuitPrompt::TrashStalled(text)) = app.quit_prompt.clone() {
        let buttons = [("quitForce", "Force Quit", Choice::QuitAnyway), ("quitCancel", "Cancel Quit", Choice::Cancel)];
        let Some(i) = window(ctx, "quit-trash-stalled", "Waiting for Trash to finish", &text, &buttons, &mut app.notice_input) else {
            return;
        };
        app.quit_prompt = None;
        app.quit_waiting_for_trash = None;
        if buttons.get(i).is_some_and(|(_, _, choice)| *choice == Choice::QuitAnyway) {
            app.quit_force_trash = true;
            app.ui.quit = true;
            ctx.request_repaint();
        } else {
            app.quit_confirmed = false;
            app.quit_tasks_confirmed = false;
            app.quit_force_trash = false;
            GivenUp::restore(app);
        }
        return;
    }
    if let Some(QuitPrompt::Tasks(text)) = app.quit_prompt.clone() {
        let buttons = [("quitAnyway", "Quit Anyway", Choice::QuitAnyway), ("quitCancel", "Cancel", Choice::Cancel)];
        let Some(i) = window(ctx, "quit-tasks", "Quit while tasks are running?", &text, &buttons, &mut app.notice_input) else {
            return;
        };
        app.quit_prompt = None;
        if buttons.get(i).is_some_and(|(_, _, choice)| *choice == Choice::QuitAnyway) {
            app.quit_tasks_confirmed = true;
            app.session.cancel_tasks_for_quit();
            // files waiting for an import, and one handed its files but not started, are given up
            // too, or `may_close` would ask about them again
            GivenUp::take(app);
            // unsaved changes still get their own question; the task warning was just accepted
            if may_close_after_tasks(app) {
                app.ui.quit = true;
            }
        } else {
            app.quit_tasks_confirmed = false;
            app.quit_force_trash = false;
            GivenUp::restore(app);
        }
        return;
    }
    if let Some(QuitPrompt::Unsaved(text)) = app.quit_prompt.clone() {
        let buttons = [
            ("quitRetry", "Try Saving Again", Choice::Retry),
            ("quitAnyway", "Quit Anyway", Choice::QuitAnyway),
            ("quitCancel", "Cancel", Choice::Cancel),
        ];
        let Some(i) = window(ctx, "quit-unsaved", "Quit with unsaved changes?", &text, &buttons, &mut app.notice_input) else {
            return;
        };
        match buttons.get(i).map(|(_, _, choice)| *choice) {
            Some(Choice::Retry) => {
                app.quit_prompt = None;
                // A retry that fails again recreates the same notice text, so its `PromptKey`
                // would otherwise look unchanged: keep the old layout, focus and button ids from
                // the Retry press. Start a fresh prompt so the next frame shields it and resets
                // focus to the safe Cancel/OK choice.
                app.notice_input.reset_to(None);
                clear_prompt_focus(ctx);
                // a task warning accepted earlier in this quit sequence stays accepted
                let accepted = app.quit_tasks_confirmed;
                if may_close_with(app, !accepted) {
                    app.ui.quit = true;
                }
            }
            Some(Choice::QuitAnyway) => {
                app.quit_prompt = None;
                app.quit_confirmed = true;
                GivenUp::take_from_host(app);
                app.ui.quit = true;
            }
            Some(Choice::Cancel | Choice::Ok | Choice::Settings) | None => {
                app.quit_tasks_confirmed = false;
                app.quit_prompt = None;
                app.quit_force_trash = false;
                GivenUp::restore(app);
            }
        }
        return;
    }
    if let Some(Notice { heading, text }) = app.notices.first().cloned() {
        let disk = app.disk_notice.as_ref().filter(|(_, t)| *t == text).map(|(generation, _)| *generation);
        if let Some(generation) = disk {
            // another library opened since `logic` ran this frame: the notice is the previous library's,
            // and the next `logic` takes it away
            if generation != app.session.library_generation() {
                return;
            }
            let buttons = [("noticeSettings", "Open Performance Settings", Choice::Settings), ("noticeOk", "OK", Choice::Ok)];
            let Some(i) = window(ctx, "settings-notice", heading, &text, &buttons, &mut app.notice_input) else { return };
            app.notices.remove(0);
            app.disk_notice = None;
            if buttons.get(i).is_some_and(|(_, _, choice)| *choice == Choice::Settings) {
                app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "performance".into() });
            }
            return;
        }
        let buttons = [("noticeOk", "OK", Choice::Ok)];
        if window(ctx, "settings-notice", heading, &text, &buttons, &mut app.notice_input).is_some() {
            app.notices.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DRIVE_ALMOST_FULL, Notice, PromptKey, gpu_notice, prepare_ui_pass, prompt_allows_event, prompt_key};

    /// A cancelled Immich run stays unfinished until its last poll. Quit Anyway must not meet the
    /// same warning again on the close-request frames that follow the accepted task warning.
    #[test]
    fn quit_anyway_does_not_ask_twice_about_a_cancelled_immich_import() {
        let lib = std::env::temp_dir().join(format!("lightcraft-notices-quit-immich-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        std::fs::create_dir_all(&lib).unwrap();
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.immich_store = Some(lib.join("immich.json"));
        session.open_library(&lib, false).unwrap();
        session.execute("immich.servers", &serde_json::json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
        session.execute("immich.import", &serde_json::json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
        session.cancel_immich_import();
        assert!(session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()));
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        let ctx = egui::Context::default();
        app.install_framework(&ctx);
        assert!(!super::may_close(&mut app));
        assert!(matches!(app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))));
        // the prompt's first button: Quit Anyway
        app.notice_input.activate = Some(0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| super::show(&mut app, ui.ctx()));
        out.textures_delta.clear();
        assert!(app.quit_tasks_confirmed);
        assert!(app.ui.quit, "the accepted task warning reaches the unsaved-data check and quits");
        assert!(super::may_close(&mut app), "a following close-request frame keeps the accepted warning");
        assert!(app.quit_prompt.is_none());
        let _ = std::fs::remove_dir_all(&lib);
    }

    /// Cancelling the Trash-wait prompt gives up the accepted task warning: a later quit must ask
    /// about a new running task again.
    #[test]
    fn cancelling_the_trash_wait_prompt_asks_about_running_tasks_again() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.install_framework(&ctx);
        app.quit_tasks_confirmed = true;
        app.quit_confirmed = true;
        app.quit_prompt = Some(crate::QuitPrompt::TrashStalled("waiting".into()));
        // the prompt's second button: Cancel Quit
        app.notice_input.activate = Some(1);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| super::show(&mut app, ui.ctx()));
        out.textures_delta.clear();
        assert!(!app.quit_tasks_confirmed, "the accepted task warning is cleared");
        assert!(!app.quit_confirmed);
        assert!(app.quit_prompt.is_none());
        let _task = app.session.activity.start("export", "Exporting", lightcraft_engine::activity::Cancel::Yes);
        assert!(!super::may_close(&mut app));
        assert!(matches!(app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "the running task is asked about again");
    }

    /// After Quit Anyway on the Tasks prompt, an open that reaches the host while the Unsaved prompt
    /// shows is asked about again: the Unsaved prompt's Quit Anyway would drop it unasked.
    #[test]
    fn an_open_raised_after_the_task_warning_was_accepted_is_asked_about() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.install_framework(&ctx);
        app.quit_tasks_confirmed = true;
        app.quit_prompt = Some(crate::QuitPrompt::Unsaved("unsaved".into()));
        app.quit_warned_of_opens = false;
        app.host_import = super::HostImport::Pending;
        super::logic(&mut app, &ctx);
        assert!(matches!(app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "the open is listed again");
        assert!(app.quit_warned_of_opens);
        // without a waiting open the accepted warning stays accepted
        app.quit_prompt = None;
        app.host_import = super::HostImport::Idle;
        assert!(super::may_close(&mut app));
    }

    /// A library switch between `logic` and drawing leaves the previous library's low-disk notice queued for
    /// that frame: it is not drawn, nor answered (CodeRabbit on #3577).
    #[test]
    fn a_low_disk_notice_of_the_library_before_is_not_drawn() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        // the prompt is a framework dialog
        app.install_framework(&ctx);
        let text = "Drive almost full".to_string();
        app.notices.push(Notice::new(DRIVE_ALMOST_FULL, text.clone()));
        app.disk_notice = Some((app.session.library_generation().wrapping_add(1), text));
        // the prompt's first button pressed, as Enter would
        app.notice_input.activate = Some(0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| super::show(&mut app, ui.ctx()));
        out.textures_delta.clear();
        assert_eq!(app.notices.len(), 1, "not answered");
        assert!(app.ui.dialog.is_none(), "Settings didn't open");
        // nor reported as the notice on screen (`ui.inspect`'s `noticeHeading`, CodeRabbit on #5706)
        assert!(super::shown_notice(&app).is_none(), "not on screen");
        // the current library's: drawn and answered
        app.disk_notice = app.disk_notice.take().map(|(_, t)| (app.session.library_generation(), t));
        assert!(super::shown_notice(&app).is_some(), "on screen");
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| super::show(&mut app, ui.ctx()));
        out.textures_delta.clear();
        assert!(app.notices.is_empty(), "answered");
    }

    /// The window wakes four times a second while a free-space read runs, then every few seconds once it hangs
    /// (CodeRabbit on #3577: it asked for 250 ms passes for as long as the drive hung).
    #[test]
    fn a_hanging_free_space_read_is_looked_at_less_often() {
        use lightcraft_engine::disk_space::{CHECK_EVERY, RETRY_AFTER};
        use std::time::Duration;
        assert_eq!(super::disk_check_wait(Some(Duration::ZERO), None), Duration::from_millis(250));
        assert_eq!(super::disk_check_wait(Some(Duration::from_secs(60)), None), Duration::from_secs(5));
        assert_eq!(super::disk_check_wait(Some(Duration::MAX), None), Duration::from_secs(5));
        assert_eq!(super::disk_check_wait(None, None), CHECK_EVERY);
        // after a read that couldn't start: at the retry, not five minutes on (CodeRabbit on #3077)
        assert_eq!(super::disk_check_wait(None, Some(RETRY_AFTER)), RETRY_AFTER);
    }

    /// The prompt barrier keeps its own keys and pointer input, drops text/wheel input, and drops
    /// the start/move half of a new touch gesture while keeping End/Cancel to clear egui's private
    /// touch state. No prompt means everything survives.
    #[test]
    fn a_settled_prompt_allows_its_keys_and_pointer_but_not_text_wheel_or_new_touches() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.notice_input.key = Some(PromptKey {
            layer: egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("test-prompt")),
            text: "prompt".into(),
            queue_len: 1,
        });
        app.notice_input.laid_out = true;
        let key = |key, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        assert!(prompt_allows_event(&app, &key(egui::Key::Tab, egui::Modifiers::NONE)));
        assert!(prompt_allows_event(&app, &key(egui::Key::Escape, egui::Modifiers::NONE)));
        assert!(!prompt_allows_event(&app, &key(egui::Key::A, egui::Modifiers::NONE)));
        assert!(!prompt_allows_event(&app, &egui::Event::Text("x".into())));
        assert!(!prompt_allows_event(
            &app,
            &egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 10.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }
        ));
        let touch =
            |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos: egui::pos2(10.0, 10.0), force: None };
        assert!(!prompt_allows_event(&app, &touch(egui::TouchPhase::Start)));
        assert!(!prompt_allows_event(&app, &touch(egui::TouchPhase::Move)));
        assert!(prompt_allows_event(&app, &touch(egui::TouchPhase::End)));
        assert!(prompt_allows_event(&app, &touch(egui::TouchPhase::Cancel)));
        assert!(prompt_allows_event(&app, &egui::Event::PointerMoved(egui::pos2(10.0, 10.0))));
        app.notice_input.key = None;
        assert!(prompt_allows_event(&app, &egui::Event::Text("x".into())));
        assert!(prompt_allows_event(&app, &touch(egui::TouchPhase::Start)));
    }

    /// A touch that began before a prompt must still get its End/Cancel while the prompt is in its
    /// creation/transition frames (`laid_out` false). Start/Move remains background input. egui's
    /// private touch state is not cleared by the pointer cleanup, so dropping the release would
    /// leave the finger pressed after the prompt goes away.
    #[test]
    fn a_prompt_in_its_creation_frames_still_releases_touches() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.notice_input.key = Some(PromptKey {
            layer: egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("test-prompt")),
            text: "prompt".into(),
            queue_len: 1,
        });
        app.notice_input.laid_out = false;
        let touch =
            |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos: egui::pos2(10.0, 10.0), force: None };
        assert!(!prompt_allows_event(&app, &touch(egui::TouchPhase::Start)), "a new touch must not start on the background");
        assert!(!prompt_allows_event(&app, &touch(egui::TouchPhase::Move)), "a touch move is still background input");
        assert!(prompt_allows_event(&app, &touch(egui::TouchPhase::End)), "the release must clear egui's touch state");
        assert!(prompt_allows_event(&app, &touch(egui::TouchPhase::Cancel)), "a canceled touch must clear egui's touch state");
        app.notice_input.laid_out = true;
        assert!(!prompt_allows_event(&app, &touch(egui::TouchPhase::Start)), "settling does not let a new touch reach the background");
        assert!(prompt_allows_event(&app, &touch(egui::TouchPhase::End)), "settled prompts still release existing touches");
    }

    /// `prepare_ui_pass` dispatches the prompt's own AccessKit action manually; no AccessKit
    /// request may survive that pass for a covered background widget (or be dispatched twice).
    #[test]
    fn manual_prompt_dispatch_drops_all_accesskit_requests() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.quit_prompt = Some(crate::QuitPrompt::Tasks("tasks".into()));
        app.notice_input.key = prompt_key(&app);
        app.notice_input.laid_out = true;
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: egui::accesskit::NodeId::from(42_u64),
            data: None,
        }));
        let mut output = ctx.run_ui(raw, |ui| {
            assert!(!prepare_ui_pass(&mut app, ui.ctx()), "the prompt was already known");
            let events = ui.ctx().input(|input| input.events.clone());
            assert!(events.is_empty(), "an AccessKit action survived manual prompt dispatch: {events:?}");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn the_gpu_notice_is_only_for_a_missing_adapter() {
        let none = "no GPU adapter among Backends(VULKAN | GL) (No suitable graphics adapter found)";
        let text = gpu_notice(Some(none), true).expect("no adapter: say so");
        assert!(text.starts_with("No graphics processor found") && text.contains("System Info"), "{text}");
        assert_eq!(text.contains("nix develop"), cfg!(target_os = "linux"), "{text}");
        assert_eq!(gpu_notice(Some(none), false), None, "the preference is off");
        for reason in [
            "disabled by LIGHTCRAFT_GPU=0",
            "disabled by LIGHTCRAFT_GPU_BACKEND=off",
            "disabled by the GPU rendering preference (app.gpu)",
            "software adapter (llvmpipe (LLVM 19.1.7, 256 bits)) skipped: the CPU pipeline is faster",
            "stopped after a GPU failure: device lost",
        ] {
            assert_eq!(gpu_notice(Some(reason), true), None, "{reason}");
        }
        assert_eq!(gpu_notice(None, true), None, "the GPU is in use");
    }

    #[test]
    fn late_output_completion_settles_only_its_actual_unchanged_prompt_draw() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.install_framework(&ctx);
        app.notices.push(Notice::new(super::SETTINGS_FILE_PROBLEM, "own prompt"));
        ctx.run_ui(egui::RawInput::default(), |ui| {
            super::begin_draw(&mut app);
            super::prepare_ui_pass(&mut app, ui.ctx());
            super::show(&mut app, ui.ctx());
            app.capture_ui_completion(ui.ctx());
        })
        .drop_without_applying_deltas();
        assert!(!app.notice_input.laid_out);
        app.drain_ui_completions(&ctx);
        assert!(app.notice_input.laid_out);
        let old = super::capture_completion(&app);
        app.notices.push(Notice::new(super::SETTINGS_FILE_PROBLEM, "next"));
        super::prepare_ui_pass(&mut app, &ctx);
        super::apply_completion(&mut app, old);
        assert!(!app.notice_input.laid_out, "new notice must retain its shield");
    }
}
