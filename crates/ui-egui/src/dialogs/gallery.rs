//! Choose which photos and public text a static gallery should contain. The original
//! export preset and the previous regular export are left untouched.

use super::{Dialog, LightcraftApp, album_entries, dialog_button, dialog_check, field};
use crate::i18n::tr;
use crate::text_field::TextField;

fn text(ui: &mut egui::Ui, widget: &str, label: &str, value: &mut String, hint: &str) {
    field(ui, label, |ui| {
        TextField::singleline(widget, value).label(tr(label)).hint(tr(hint)).width(ui.available_width()).show(ui);
    });
}

fn source(app: &LightcraftApp, ui: &mut egui::Ui, album: &mut Option<u64>) {
    let entries = album_entries(&app.session.catalog, None);
    field(ui, "Photos", |ui| {
        let mut selection = false;
        crate::album_picker::AlbumPicker::new("gallery", album, &entries)
            .width(ui.available_width())
            .empty_text(tr("Selected photos"))
            .show_with_choices(ui, |ui| {
                selection = dialog_button(ui, "button:gallerySelection", "Selected photos");
                selection
            });
        if selection {
            *album = None;
        }
    });
}

pub(super) fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, dlg: &mut Dialog) {
    let Dialog::Gallery { path, album, preset, title, description, watermark, titles, captions, keywords, download, .. } = dlg else { return };
    source(app, ui, album);
    field(ui, "Export preset", |ui| {
        let entries =
            app.session.all_export_presets().into_iter().map(|(p, _)| craft::ui::contract::Entry::new(p.name.clone(), p.name)).collect::<Vec<_>>();
        if let Some(name) =
            crate::widgets::select(ui, "combo:galleryPreset", tr("Export preset"), preset.clone(), &entries, Some(preset.clone()), None)
        {
            *preset = name;
        }
    });
    ui.label(tr("Use an SDR JPEG, PNG, WebP or AVIF preset. Its metadata settings apply to the image files."));
    text(ui, "field:galleryTitle", "Gallery title", title, "Photo Gallery");
    text(ui, "field:galleryDescription", "Description", description, "Optional introduction");
    text(ui, "field:galleryWatermark", "Text watermark", watermark, "Leave blank to use the preset");
    ui.label(tr("Show these fields on the pages, even if the preset omits them from the image files."));
    ui.horizontal_wrapped(|ui| {
        dialog_check(ui, "check:galleryTitles", "Photo titles", titles);
        dialog_check(ui, "check:galleryCaptions", "Captions", captions);
        dialog_check(ui, "check:galleryKeywords", "Exportable keywords", keywords);
    });
    dialog_check(ui, "check:galleryDownload", "Link to download each exported photo", download);
    text(ui, "field:galleryPath", "New folder", path, "Path to a new gallery folder");
    if app.services.pick_folder.is_some()
        && dialog_button(ui, "button:galleryParent", "Choose Parent Folder…")
        && let Some(parent) = app.services.pick_folder.as_mut().and_then(|pick| pick())
    {
        *path = std::path::Path::new(&parent).join("Gallery").to_string_lossy().into_owned();
    }
    ui.label(tr("A new folder will contain index.html, photo pages and numbered images. Existing folders are never replaced."));
}
