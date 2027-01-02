use craft::theme::TypeRole;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _};

use super::general::{cameras, preset_combo};
use super::widgets::{button_width, check, choices, field, heading, hint, path_label, row};
use super::{LightcraftApp, RichText, Tokens, json};
use crate::dialogs::import::{DEFAULT_FOLDER_TEMPLATE, folder_param, missing_date_picker, organize_picker};
use lightcraft_engine::import::Organize;

fn auto_import_measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

fn auto_import_button(ui: &mut egui::Ui, id: &str, label: &str, enabled: bool) -> bool {
    let shown = Button::new(crate::i18n::tr(label).to_owned()).id_salt(id).enabled(enabled).show(ui);
    if auto_import_measuring(ui) {
        return false;
    }
    crate::widgets::register_response(id, shown.response.rect, &shown.response);
    ui.is_enabled() && enabled && shown.clicked()
}

fn auto_import_check(ui: &mut egui::Ui, id: &str, label: &str, value: bool) -> Option<bool> {
    let shown = Checkbox::new(Bind::given(value)).id_salt(id).label(crate::i18n::tr(label).to_owned()).show(ui);
    if auto_import_measuring(ui) {
        return None;
    }
    crate::widgets::register_response(id, shown.response.rect, &shown.response);
    shown.events.committed().copied().filter(|next| ui.is_enabled() && *next != value)
}

/// The choices of a camera's default, the same for every camera: the raw default (`raw_default`), LightCraft's
/// (`None`), then the presets under their group headings. Kept until the presets or the language change, since a
/// library can hold thousands of presets.
fn camera_entries(app: &LightcraftApp, ui: &egui::Ui, raw_default: &str) -> std::sync::Arc<Vec<craft::ui::contract::Entry<Option<String>>>> {
    use craft::ui::contract::Entry;
    use std::sync::Arc;
    type Cached = (u64, crate::i18n::Locale, Arc<Vec<Entry<Option<String>>>>);
    let generation = app.session.presets.generation();
    let language = crate::i18n::language();
    let cache = egui::Id::unique("settings-camera-entries");
    if let Some((_, _, entries)) = ui.data(|data| data.get_temp::<Cached>(cache)).filter(|(old, locale, _)| *old == generation && *locale == language)
    {
        return entries;
    }
    let mut entries = vec![
        Entry::new(Some(raw_default.to_owned()), crate::i18n::tr("Same as raw default").to_owned()),
        Entry::new(None, crate::i18n::tr("LightCraft Default").to_owned()),
    ];
    let mut group = None;
    for preset in app.session.presets.iter() {
        if group != Some(preset.group.as_str()) {
            group = Some(preset.group.as_str());
            entries.push(Entry::heading(crate::i18n::builtin_label(&preset.group, preset.builtin).to_owned()));
        }
        entries.push(Entry::new(Some(preset.id.clone()), crate::i18n::builtin_label(&preset.name, preset.builtin).to_owned()));
    }
    let entries = Arc::new(entries);
    ui.data_mut(|data| data.insert_temp(cache, (generation, language, Arc::clone(&entries))));
    entries
}

fn auto_layout(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let d = &app.session.import_defaults;
    let mut missing = d.auto_missing_date;
    let mut layout = d.auto_organize.as_deref().and_then(Organize::parse).unwrap_or_default();
    let key = match layout {
        Organize::ByDay => "date",
        Organize::ByMonth => "month",
        Organize::YearMonth => "yearMonth",
        Organize::Flat => "flat",
        Organize::Template(_) => "custom",
    };
    let draft = egui::Id::unique(("auto-template", app.session.library.as_ref().map(|l| &l.dir)));
    // (the last saved custom template: picking a preset and then Custom again brings it back)
    let last = egui::Id::unique(("auto-last-template", app.session.library.as_ref().map(|l| &l.dir)));
    if let Organize::Template(saved) = &layout
        && !auto_import_measuring(ui)
    {
        ui.data_mut(|m| m.insert_temp(last, saved.clone()));
    }
    let picked = row(ui, t, "Folders", |ui| organize_picker(ui, "settingsAutoOrganize", key));
    if let Some(next) = picked.filter(|next| next != key) {
        let value =
            if next == "custom" { ui.data(|m| m.get_temp::<String>(last)).unwrap_or_else(|| DEFAULT_FOLDER_TEMPLATE.to_owned()) } else { next };
        if let Err(e) = app.run("library.autoImport", json!({"organize":value})) {
            app.toast(ui.ctx(), e);
            return;
        }
        ui.data_mut(|m| m.remove::<(String, String)>(draft));
        layout = Organize::parse(&value).unwrap_or_default();
    }
    if let Organize::Template(saved) = &layout {
        let mut template =
            ui.data(|m| m.get_temp::<(String, String)>(draft)).filter(|(base, _)| base == saved).map_or_else(|| saved.clone(), |(_, edit)| edit);
        let shown = row(ui, t, "Template", |ui| {
            let edit = crate::text_field::TextField::singleline("field:settingsAutoTemplate", &mut template)
                .label(crate::i18n::tr("Template"))
                .hint(DEFAULT_FOLDER_TEMPLATE)
                .width(ui.available_width());
            field(ui, edit)
        });
        if !auto_import_measuring(ui) {
            ui.data_mut(|m| {
                if &template == saved {
                    m.remove::<(String, String)>(draft);
                } else {
                    m.insert_temp(draft, (saved.clone(), template.clone()));
                }
            });
        }
        let valid = if lightcraft_engine::import::folder_substitutes_event(&template, "") {
            Err(crate::i18n::tr("The {event} tag needs a manual import.").to_owned())
        } else {
            folder_param(&template)
        };
        let value = match valid {
            Ok(value) => value,
            Err(e) => {
                ui.label(RichText::new(crate::i18n::tr_format!("Template not saved. {}", e)).color(t.caution));
                return;
            }
        };
        if shown.committed() && !auto_import_measuring(ui) {
            ui.data_mut(|m| m.remove::<(String, String)>(draft));
            if &value != saved
                && let Err(e) = app.run("library.autoImport", json!({"organize":value}))
            {
                app.toast(ui.ctx(), e);
                return;
            }
        }
        layout = Organize::Template(value);
        hint(ui, t, "Each / starts a folder level. Use tags such as {date:%Y-%m}, {camera} or {folder}.");
    }
    if layout != Organize::Flat
        && let Some(next) = row(ui, t, "No capture date", |ui| missing_date_picker(ui, "settingsAutoMissingDate", missing))
    {
        if let Err(e) = app.run("library.autoImport", json!({"missingDate":next})) {
            app.toast(ui.ctx(), e);
        } else {
            missing = next;
        }
    }
    let path = auto_example(app, &layout, missing, true);
    let r = ui.add(egui::Label::new(RichText::new(crate::i18n::tr_format!("Example: {example}", example = path)).color(t.text_dim)).wrap());
    if !auto_import_measuring(ui) {
        crate::widgets::register_response("label:settingsAutoExample", r.rect, &r);
    }
    if layout != Organize::Flat && missing != lightcraft_engine::import::MissingDate::File {
        let fallback = auto_example(app, &layout, missing, false);
        let text = crate::i18n::tr_format!("Without a capture date: {example}", example = fallback);
        ui.add(egui::Label::new(RichText::new(text).color(t.text_dim)).wrap());
    }
}

/// Use a sample photo so opening Settings never needs to scan the watched folder.
fn auto_example(app: &LightcraftApp, layout: &Organize, missing: lightcraft_engine::import::MissingDate, has_capture: bool) -> String {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    use std::path::PathBuf;
    let file = "IMG_0001.jpg";
    let dir = app.session.import_defaults.auto_folder.as_deref().unwrap_or_default();
    let path = PathBuf::from(dir).join(file).to_string_lossy().into_owned();
    let mut photo = Photo::new(PhotoId(0), Source::File { path }, file, "JPEG", 0, 0, &(app.session.clock)());
    photo.captured = has_capture.then(|| photo.imported.clone());
    photo.meta.camera = crate::i18n::tr("Camera").to_owned();
    let mut root = app.session.library.as_ref().map(|l| l.dir.clone()).unwrap_or_default().join("Originals");
    root.extend(layout.import_folders(&photo, "", has_capture, missing));
    root.push(file);
    root.to_string_lossy().into_owned()
}

pub(super) fn import_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let d = app.session.import_defaults.clone();
    heading(ui, t, "Raw defaults");
    hint(ui, t, crate::i18n::tr("Settings new raw photos start from. Changing them doesn't touch photos already in the library."));
    row(ui, t, crate::i18n::tr("Raw photos"), |ui| {
        if let Some(v) = preset_combo(app, ui, "settingsRawPreset", crate::i18n::tr("Raw default"), d.raw_preset.as_deref(), "LightCraft Default") {
            let _ = app.run("library.preferences", json!({"import": {"rawPreset": v}}));
        }
    });
    let mut camera_detail = d.camera_detail;
    row(ui, t, "", |ui| {
        if check(ui, "settings.cameraDetail", &mut camera_detail, "Use the sharpening and noise reduction the camera recorded") {
            let _ = app.run("library.preferences", json!({"import": {"cameraDetail": camera_detail}}));
        }
    });
    let mut per = d.per_camera;
    row(ui, t, "", |ui| {
        if check(ui, "settings.perCamera", &mut per, "Use camera-specific defaults") {
            let _ = app.run("library.preferences", json!({"import": {"perCamera": per}}));
        }
    });
    if per {
        let cams = cameras(app);
        if cams.is_empty() {
            hint(ui, t, crate::i18n::tr("No raw photos yet: cameras appear here once their photos are in the library."));
        }
        egui::ScrollArea::vertical().max_height(150.0).id_salt("settingsCameras").show(ui, |ui| {
            for (i, cam) in cams.iter().enumerate() {
                let entry = d.cameras.iter().find(|c| c.camera.eq_ignore_ascii_case(cam));
                row(ui, t, cam, |ui| {
                    // "Raw default" = no entry; otherwise the entry's preset (None = LightCraft Default)
                    const RAW_DEFAULT: &str = "\u{1}raw";
                    let current = match entry {
                        None => Some(RAW_DEFAULT),
                        Some(e) => e.preset.as_deref(),
                    };
                    // The camera's own default is the raw default (no entry), LightCraft's, or a preset; a preset that
                    // has gone keeps its id as the caption until another is chosen.
                    let missing = current.filter(|pid| *pid != RAW_DEFAULT && !app.session.presets.iter().any(|p| p.id == *pid));
                    let entries = camera_entries(app, ui, RAW_DEFAULT);
                    let id = format!("settingsCamera-{i}");
                    let picked = crate::widgets::select(
                        ui,
                        &format!("combo:{id}"),
                        crate::i18n::tr("Camera"),
                        current.map(str::to_owned),
                        entries.as_slice(),
                        missing.map(str::to_owned),
                        Some(240.0),
                    );
                    let pick = picked.map(|next| match next.as_deref() {
                        Some(RAW_DEFAULT) => json!({"camera": cam, "remove": true}),
                        None => json!({"camera": cam, "preset": null}),
                        Some(pid) => json!({"camera": cam, "preset": pid}),
                    });
                    if let Some(c) = pick {
                        let _ = app.run("library.preferences", json!({"camera": c}));
                    }
                });
            }
        });
    }
    heading(ui, t, "Other images (JPEG, PNG, TIFF, HEIC…)");
    row(ui, t, crate::i18n::tr("Non-raw photos"), |ui| {
        if let Some(v) = preset_combo(app, ui, "settingsOtherPreset", crate::i18n::tr("Other preset"), d.other_preset.as_deref(), "None") {
            let _ = app.run("library.preferences", json!({"import": {"otherPreset": v}}));
        }
    });
    heading(ui, t, "Metadata");
    hint(ui, t, crate::i18n::tr("Added to photos you import that don't already have it."));
    for (key, label, hint_text, value) in
        [("copyright", "Copyright", "© 2026 Your Name", d.copyright.clone()), ("creator", "Creator", "Your Name", d.creator.clone())]
    {
        row(ui, t, label, |ui| {
            let id = egui::Id::unique(("settingsMeta", key, app.session.library_generation()));
            let mut text: String = ui.data(|m| m.get_temp(id)).unwrap_or(value.clone());
            let widget = format!("field:settings.{key}");
            let r = field(
                ui,
                crate::text_field::TextField::singleline(&widget, &mut text).label(crate::i18n::tr(label)).hint(hint_text).width(240.0).saves_with(
                    |typed| {
                        let typed = typed.trim();
                        (typed != value).then(|| crate::text_field::Save::new("library.preferences", json!({"import": {key: typed}})))
                    },
                ),
            );
            if let Some(save) = r.save {
                let _ = app.run(save.command, save.params);
            }
            if r.editing {
                ui.data_mut(|m| m.insert_temp(id, text));
            } else {
                ui.data_mut(|m| m.remove::<String>(id));
            }
        });
    }
    if !app.session.metadata_presets.is_empty() {
        row(ui, t, crate::i18n::tr("Metadata preset"), |ui| {
            // "" is no metadata preset, as the command takes it
            let cur = d.metadata_preset.clone().unwrap_or_default();
            let mut entries = vec![craft::ui::contract::Entry::new(String::new(), crate::i18n::tr("None").to_owned())];
            entries.extend(app.session.metadata_presets.iter().map(|m| craft::ui::contract::Entry::new(m.name.clone(), m.name.clone())));
            let pick = crate::widgets::select(
                ui,
                "combo:settingsMetaPreset",
                crate::i18n::tr("Metadata preset"),
                cur.clone(),
                &entries,
                Some(cur),
                Some(240.0),
            );
            if let Some(n) = pick {
                let _ = app.run("library.preferences", json!({"import": {"metadataPreset": n}}));
            }
        });
    }
    heading(ui, t, "XMP sidecars");
    let mut xmp = app.session.xmp;
    if check(ui, "settings.autoWriteXmp", &mut xmp.auto_write, "Automatically write changes into XMP sidecars") {
        let _ = app.run("library.xmpPreferences", json!({"autoWrite": xmp.auto_write}));
    }
    row(ui, t, crate::i18n::tr("Sidecar names"), |ui| {
        use lightcraft_engine::sidecar::SidecarNaming as N;
        let mut n = xmp.naming;
        if choices(ui, "settingsXmpNaming", &[(N::Stem, "IMG_1.xmp"), (N::Full, "IMG_1.CR3.xmp")], &mut n) {
            let naming = if n == N::Full { "full" } else { "stem" };
            let _ = app.run("library.xmpPreferences", json!({"naming": naming}));
        }
    });
    row(ui, t, crate::i18n::tr("Face regions in files are drawn on"), |ui| {
        use craft::ui::contract::Entry;
        use lightcraft_meta::RegionFrame as F;
        let entries = [
            Entry::new(F::Detect, crate::i18n::tr("Detect from the region size").to_owned()),
            Entry::new(F::Stored, crate::i18n::tr("The photo as stored, before it is turned").to_owned()),
        ];
        let pick = crate::widgets::select(
            ui,
            "combo:settingsRegionFrame",
            crate::i18n::tr("Face regions in files are drawn on"),
            xmp.region_frame,
            &entries,
            None,
            Some(300.0),
        );
        if let Some(frame) = pick {
            let frame = if frame == F::Stored { "stored" } else { "detect" };
            let _ = app.run("library.xmpPreferences", json!({"regionFrame": frame}));
        }
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Applies to photos imported or read from file afterwards. To fix photos already in the library that have an XMP sidecar, or are raw or JPEG files, select them and use Read Metadata from File.",
        ),
    );
    if !cfg!(target_arch = "wasm32") {
        heading(ui, t, "Dropped Files");
        check(ui, "settings.importDropped", &mut app.ui.settings.import_dropped_directly, "Import dropped files without review");
        heading(ui, t, "Cameras and Cards");
        let mut on_card = d.show_on_card;
        if check(ui, "settings.importOnCard", &mut on_card, "Show the import review when a camera or card is connected") {
            let _ = app.run("library.preferences", json!({"import": {"showOnCard": on_card}}));
        }
        heading(ui, t, "Auto Import");
        hint(ui, t, crate::i18n::tr("Photos that arrive in this folder (tethering, a scanner, a sync app) are added as soon as they're complete."));
        row(ui, t, crate::i18n::tr("Watched folder"), |ui| {
            match &d.auto_folder {
                Some(folder) => path_label(
                    ui,
                    "settingsAutoFolder",
                    folder,
                    egui::TextStyle::Body.resolve(ui.style()),
                    t.text,
                    button_width(ui, crate::i18n::tr("Choose…")) + button_width(ui, crate::i18n::tr("Turn Off")),
                ),
                None => drop(ui.label(RichText::new(crate::i18n::tr("Off")).color(t.text))),
            }
            let can = app.services.pick_folder.is_some();
            if auto_import_button(ui, "button:settingsAutoFolder", "Choose…", can)
                && let Some(f) = app.services.pick_folder.as_mut().and_then(|f| f())
                && let Err(e) = app.run("library.autoImport", json!({"folder": f}))
            {
                app.toast(ui.ctx(), e);
            }
            if d.auto_folder.is_some() && auto_import_button(ui, "button:settingsAutoOff", "Turn Off", true) {
                let _ = app.run("library.autoImport", json!({"folder": null}));
            }
        });
        // the last listing of the watched folder failed: say why (it reads "OS error: reason")
        if let (Some(folder), Some((failed, e))) = (&d.auto_folder, &app.ui.auto_import_error)
            && folder == failed
        {
            let reason = e.strip_prefix(folder.as_str()).and_then(|r| r.strip_prefix(": ")).unwrap_or(e);
            row(ui, t, "", |ui| {
                ui.label(
                    RichText::new(crate::i18n::tr_format!("Can't read this folder: {}", reason))
                        .font(Tokens::role(ui, TypeRole::Caption))
                        .color(t.caution),
                );
            });
        }
        if d.auto_folder.is_some() {
            row(ui, t, "", |ui| {
                if let Some(subfolders) = auto_import_check(ui, "check:settingsAutoSubfolders", "Include subfolders", d.auto_subfolders) {
                    let _ = app.run("library.autoImport", json!({"subfolders": subfolders}));
                }
            });
            // the first few: all of them are in the log
            for warning in app.ui.auto_import_warnings.iter().filter(|_| d.auto_subfolders).take(3) {
                row(ui, t, "", |ui| {
                    let text = crate::dialogs::import::auto_warning_text(warning);
                    ui.label(RichText::new(text).font(Tokens::role(ui, TypeRole::Caption)).color(t.caution));
                });
            }
            row(ui, t, "", |ui| {
                if let Some(copy) =
                    auto_import_check(ui, "check:settingsAutoCopy", "Copy into the library (else use the files where they are)", d.auto_copy)
                {
                    let _ = app.run("library.autoImport", json!({"copy": copy}));
                }
            });
            if d.auto_copy {
                auto_layout(app, ui, t);
            }
            row(ui, t, crate::i18n::tr("Album"), |ui| {
                let id = egui::Id::unique(("auto-album", app.session.library_generation()));
                let current = d.auto_album.as_deref().unwrap_or_default();
                let mut name = ui.data(|m| m.get_temp::<String>(id)).unwrap_or_else(|| current.to_owned());
                let r = field(
                    ui,
                    crate::text_field::TextField::singleline("field:settingsAutoAlbum", &mut name)
                        .label(crate::i18n::tr("Album"))
                        .hint(crate::i18n::tr("None"))
                        .width(180.0)
                        .saves_with(|typed| {
                            let typed = typed.trim();
                            (typed != current).then(|| crate::text_field::Save::new("library.autoImport", json!({"album": typed})))
                        }),
                );
                if let Some(save) = r.save {
                    let _ = app.run(save.command, save.params);
                }
                if r.editing {
                    ui.data_mut(|m| m.insert_temp(id, name));
                } else {
                    ui.data_mut(|m| m.remove::<String>(id));
                }
            });
        }
    }
    if app.session.library.is_none() {
        hint(ui, t, crate::i18n::tr("In-memory session: these settings last until LightCraft quits."));
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[path = "auto_import_controls_port_tests.rs"]
mod auto_import_controls_port_tests;
