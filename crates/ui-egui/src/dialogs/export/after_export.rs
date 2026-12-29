use super::core::{choices, field};
use crate::LightcraftApp;
use crate::export_task::OpenWith;

/// Only trusted Settings entries are offered. The draft stores a path rather than a list
/// position: removing an entry cannot silently retarget a waiting export.
pub(super) fn row(app: &LightcraftApp, ui: &mut egui::Ui, choice: &mut Option<OpenWith>) {
    if app.services.open_all_with.is_none() {
        return;
    }
    let programs = &app.ui.settings.export_applications;
    if programs.is_empty() && choice.is_none() {
        field(ui, "Open with", |ui| {
            ui.label(crate::i18n::tr("Off. Add applications in Settings → External Editing."));
        });
        return;
    }
    let local = ui.is_enabled() && !app.synthetic_in_flight && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let mut mode = choice.as_ref().map(|c| c.folders);
    choices(ui, "Open with", "exportOpenWith", &[(None, "Off"), (Some(false), "Images"), (Some(true), "Folder")], &mut mode);
    let Some(folders) = mode else {
        if local {
            *choice = None;
        }
        return;
    };
    let mut selected = choice.as_ref().map_or(0, |c| programs.iter().position(|path| *path == c.application).unwrap_or(programs.len()));
    field(ui, "Application", |ui| {
        let mut options: Vec<_> = programs.iter().enumerate().map(|(i, path)| (i, path.as_str(), "")).collect();
        if selected == programs.len() {
            options.push((selected, "Unavailable", ""));
        }
        if let Some(index) = crate::widgets::boxed_menu_dropdown(ui, "exportDestinationApp", "Application", &options, selected, 310.0) {
            selected = index;
        }
    });
    if local && let Some(application) = programs.get(selected) {
        *choice = Some(OpenWith { application: application.clone(), folders });
    }
}
