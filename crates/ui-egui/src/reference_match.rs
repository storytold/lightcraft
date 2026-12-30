//! Background reference-color matching and the temporary edit shown in Reference View.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use lightcraft_catalog::PhotoId;
use lightcraft_develop::DevelopSettings;
use lightcraft_engine::{Selection, cmd::reference_match as engine};
use serde_json::{Value, json};

use crate::{LightcraftApp, i18n::tr, state::ViewMode, widgets::button::Button};

pub(crate) const LABEL: &str = "Matching reference colors";
const SUPPORTED: bool = cfg!(not(target_arch = "wasm32"));
pub(crate) const BROWSER: &str = "Color matching needs the desktop app.";

struct Scope {
    library: u64,
    selection: Selection,
    reference: PhotoId,
}

impl Scope {
    fn current(&self, app: &LightcraftApp) -> bool {
        app.ui.view == ViewMode::Reference
            && app.ui.reference == Some(self.reference.0)
            && app.session.library_generation() == self.library
            && app.session.selection == self.selection
    }
}

struct Ready {
    proposal: engine::Proposal,
    strength: f64,
    settings: DevelopSettings,
}

enum Stage {
    Working(Arc<AtomicBool>),
    Ready(Box<Ready>),
}

pub(crate) struct Preview {
    scope: Scope,
    stage: Stage,
    focus: bool,
}

impl Preview {
    pub(crate) fn settings(&self, photo: PhotoId) -> Option<&DevelopSettings> {
        match &self.stage {
            Stage::Ready(ready) if ready.proposal.target() == photo && ready.strength > 0.0 => Some(&ready.settings),
            _ => None,
        }
    }
}

fn stop(app: &mut LightcraftApp) {
    match app.reference_match.take().map(|preview| preview.stage) {
        Some(Stage::Working(cancel)) => cancel.store(true, Ordering::Relaxed),
        Some(Stage::Ready(_)) => app.renderer.release(crate::render::Slot::Compare(1)),
        None => {}
    }
}

pub(crate) fn retain_current(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(preview) = &app.reference_match else { return };
    if !preview.scope.current(app) {
        stop(app);
    } else if let Stage::Ready(ready) = &preview.stage
        && let Err(error) = ready.proposal.validate(&mut app.session)
    {
        stop(app);
        report_error(app, ctx, &engine::message(&error));
    }
}

fn spawn(
    app: &mut LightcraftApp,
    request: engine::Request,
    cancel: Arc<AtomicBool>,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<engine::Proposal, String>) + Send + 'static,
) -> Result<(), String> {
    if !SUPPORTED {
        return Err(tr(BROWSER).into());
    }
    if app.tasks.is_running(LABEL) {
        return Err(tr("Color matching is already running.").into());
    }
    let prepared = request.prepare(&mut app.session).map_err(|e| tr(&engine::message(&e)).to_string())?;
    crate::tasks::spawn_tracked(
        app,
        LABEL,
        "referenceMatch",
        cancel.clone(),
        move |progress| {
            progress.progress(0, 2);
            prepared.run(Some(&progress))
        },
        move |app, ctx, result| {
            let result = if cancel.load(Ordering::Relaxed) { Err(engine::CANCELLED.into()) } else { result.map_err(|e| engine::message(&e)) };
            done(app, ctx, result);
        },
    )
}

fn report_error(app: &mut LightcraftApp, ctx: &egui::Context, error: &str) {
    let text = tr(error);
    app.ui.status = text.into();
    if error == engine::CANCELLED {
        app.toast(ctx, text);
    } else {
        app.toast_error(ctx, text);
    }
}

fn report_apply(app: &mut LightcraftApp, ctx: &egui::Context, result: Result<Value, String>) {
    match result {
        Ok(value) => {
            let text = if value["changed"] == true { tr("Reference colors matched.") } else { tr("No Color Grading changes were needed.") };
            app.ui.status = text.into();
            app.toast(ctx, text);
        }
        Err(error) => report_error(app, ctx, &error),
    }
}

fn apply(app: &mut LightcraftApp, proposal: &engine::Proposal, strength: f64, params: Value) -> Result<Value, String> {
    let result = app.session.execute_fn(engine::COMMAND, |s| proposal.apply(s, strength)).map_err(|e| engine::message(&e))?;
    app.session.record_call(engine::COMMAND, params);
    Ok(result)
}

/// Automation against an open window uses the same worker as the interactive preview.
pub(crate) fn command(app: &mut LightcraftApp, params: &Value) -> Result<Value, String> {
    let request = engine::Request::parse(&app.session, params).map_err(|e| tr(&engine::message(&e)).to_owned())?;
    if request.strength == 0.0 {
        return app.session.execute(engine::COMMAND, params).map_err(|e| tr(&engine::message(&e)).to_owned());
    }
    let params = params.clone();
    spawn(app, request, Arc::new(AtomicBool::new(false)), move |app, ctx, result| {
        let result = result.and_then(|proposal| apply(app, &proposal, request.strength, params));
        report_apply(app, ctx, result);
    })?;
    Ok(json!({"id": request.target.0, "referenceId": request.reference.0, "pending": true}))
}

fn start_preview(app: &mut LightcraftApp, ctx: &egui::Context, reference: PhotoId, target: PhotoId) {
    let request = engine::Request { target, reference, strength: 100.0 };
    let cancel = Arc::new(AtomicBool::new(false));
    let scope = Scope { library: app.session.library_generation(), selection: app.session.selection.clone(), reference };
    match spawn(app, request, cancel.clone(), finish_preview) {
        Ok(()) => app.reference_match = Some(Preview { scope, stage: Stage::Working(cancel), focus: true }),
        Err(error) => report_error(app, ctx, &error),
    }
}

fn finish_preview(app: &mut LightcraftApp, ctx: &egui::Context, result: Result<engine::Proposal, String>) {
    let Some(mut preview) = app.reference_match.take().filter(|p| p.scope.current(app)) else { return };
    let ready = result.and_then(|proposal| {
        proposal.validate(&mut app.session).map_err(|e| engine::message(&e))?;
        let strength = 100.0;
        let settings = proposal.settings(strength).map_err(|e| engine::message(&e))?;
        Ok(Ready { proposal, strength, settings })
    });
    match ready {
        Ok(ready) if ready.proposal.has_changes() => {
            preview.stage = Stage::Ready(Box::new(ready));
            preview.focus = true;
            app.reference_match = Some(preview);
            let text = tr("Color match preview ready.");
            app.ui.status = text.into();
            app.toast(ctx, text);
        }
        Ok(_) => report_apply(app, ctx, Ok(json!({"changed": false}))),
        Err(error) => report_error(app, ctx, &error),
    }
    if app.reference_match.is_none() {
        restore_focus(ctx);
    }
}

const ACTION_FOCUS: &str = "match-reference-colors-focus";

fn restore_focus(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(ACTION_FOCUS), true));
}

pub(crate) fn controls(app: &mut LightcraftApp, ui: &mut egui::Ui, reference: PhotoId, target: PhotoId) {
    // The filmstrip can change the selection in the same pass as this toolbar.
    if app.reference_match.as_ref().is_some_and(|preview| !preview.scope.current(app)) {
        stop(app);
    }
    let Some(preview) = &mut app.reference_match else {
        let still = |id| app.session.catalog.photo(id).is_some_and(|p| !p.deleted && !p.is_video());
        let enabled = SUPPORTED && reference != target && still(reference) && still(target);
        let button = Button::new(tr("Match Reference Colors…"))
            .small()
            .enabled(enabled)
            .busy(enabled && app.tasks.is_running(LABEL))
            .widget("button:matchReferenceColors")
            .show(ui);
        if ui.ctx().data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(ACTION_FOCUS))).unwrap_or(false) {
            button.request_focus();
        }
        if !SUPPORTED {
            ui.label(tr(BROWSER));
        }
        if button.clicked() {
            start_preview(app, ui.ctx(), reference, target);
        }
        return;
    };

    let mut apply_now = false;
    let mut cancel_now = false;
    ui.horizontal_wrapped(|ui| {
        if let Stage::Ready(ready) = &mut preview.stage {
            let mut strength = ready.strength;
            let slider = ui.add(egui::Slider::new(&mut strength, 0.0..=100.0).text(tr("Strength")).integer().suffix("%"));
            crate::widgets::register(ui, "slider:referenceMatchStrength", slider.rect);
            if std::mem::take(&mut preview.focus) {
                slider.request_focus();
            }
            if slider.changed()
                && let Ok(settings) = ready.proposal.settings(strength)
            {
                ready.strength = strength;
                ready.settings = settings;
            }
            apply_now = Button::new(tr("Apply")).small().primary().widget("button:applyReferenceMatch").show(ui).clicked();
        }
        let cancel = Button::new(tr("Cancel")).small().widget("button:cancelReferenceMatch").show(ui);
        if std::mem::take(&mut preview.focus) {
            cancel.request_focus();
        }
        cancel_now = cancel.clicked();
    });
    if matches!(preview.stage, Stage::Ready(_)) {
        ui.label(tr("To reuse this match, choose Color Grading in Create Preset… after applying."));
    }
    if cancel_now {
        stop(app);
        restore_focus(ui.ctx());
        report_error(app, ui.ctx(), engine::CANCELLED);
    } else if apply_now && let Some(Preview { stage: Stage::Ready(ready), .. }) = app.reference_match.take() {
        let params = json!({"id": target.0, "referenceId": reference.0, "strength": ready.strength});
        let result = apply(app, &ready.proposal, ready.strength, params);
        report_apply(app, ui.ctx(), result);
        restore_focus(ui.ctx());
    }
}
