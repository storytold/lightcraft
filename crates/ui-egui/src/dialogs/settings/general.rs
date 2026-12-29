use super::widgets::{check, choices, field, heading, hint, path_label, row};
use super::{LightcraftApp, RichText, StartupView, Tokens, json};

// ------------------------------------------------------------------------------------- General

pub(super) fn general_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    row(ui, t, "Language", |ui| {
        // "Sync with System" first (as Appearance has it), then each language by its own name (the
        // catalogs keep the names as they are), keyed by its code
        let languages: Vec<_> = std::iter::once((None, "Sync with System", "system"))
            .chain(crate::i18n::Locale::for_picker().into_iter().map(|language| (Some(language), language.name(), language.code())))
            .collect();
        let chosen = (!app.ui.follow_system_language).then_some(app.ui.language);
        if let Some(choice) = crate::widgets::boxed_menu_dropdown(ui, "settingsLanguage", "Language", &languages, chosen, 150.0) {
            app.ui.follow_system_language = choice.is_none();
            match choice {
                Some(language) => app.ui.language = language,
                None => app.ui.resolve_language(),
            }
            crate::i18n::set_language(app.ui.language);
        }
    });
    library_launch_section(app, ui, t);
    // File ▸ Import Lightroom Catalog… (#2672): the window that asks where a catalog goes, or not
    let policy_label = "When importing a Lightroom catalog";
    ui.label(RichText::new(crate::i18n::tr(policy_label)).color(t.text_label));
    row(ui, t, "", |ui| {
        use crate::state::LightroomImport;
        let modes = [
            (LightroomImport::Ask, "Ask where to import it", "ask"),
            (LightroomImport::AlwaysMerge, "Always merge into the open library", "alwaysMerge"),
        ];
        if let Some(mode) = crate::widgets::menu_dropdown(ui, "settingsLightroomImport", policy_label, "", &modes, app.ui.settings.lightroom_import) {
            app.ui.settings.lightroom_import = mode;
        }
    });
    heading(ui, t, "Startup");
    row(ui, t, crate::i18n::tr("Open in"), |ui| {
        choices(
            ui,
            "settingsStartup",
            &[(StartupView::Last, "Last view"), (StartupView::Grid, "Grid"), (StartupView::Detail, "Detail View")],
            &mut app.ui.settings.startup_view,
        );
    });
    #[cfg(not(target_arch = "wasm32"))]
    if !crate::channel::is_nightly() {
        check(ui, "settings.checkForUpdatesAtStart", &mut app.ui.settings.check_for_updates_at_start, "Check for updates at start");
    }
    heading(ui, t, "Culling");
    check(ui, "settings.autoAdvance", &mut app.ui.auto_advance, "Auto Advance: move to the next photo after rating or flagging");
    check(ui, "settings.confirmDelete", &mut app.ui.settings.confirm_delete, "Confirm before moving photos to Recently Deleted");
    check(ui, "settings.askBeforeMove", &mut app.ui.settings.ask_before_move, "Confirm before moving photos to another folder on disk");
    heading(ui, t, "Dialogs");
    check(ui, "settings.closeDialogsOutside", &mut app.ui.settings.close_dialogs_outside, "Close a dialog by clicking outside it");
    heading(ui, t, "External Editing");
    row(ui, t, crate::i18n::tr("PhotoCraft"), |ui| {
        program_field(app, ui, "field:photocraftPath", crate::i18n::tr("Found automatically"), |s| &mut s.photocraft_path);
    });
    edit_file_rows(ui, t, "photocraftFile", &mut app.ui.settings.photocraft_file);
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Photo → Edit In → Edit in PhotoCraft (⇧⌘E, or right-click a photo) renders a copy with your edits, stacks it with the original and opens it in PhotoCraft. Save there and the copy updates here. As PSD, PhotoCraft saves straight back to it. Leave the location empty unless you use a portable copy.",
        ),
    );
    row(ui, t, crate::i18n::tr("Other editor"), |ui| {
        program_field(app, ui, "field:externalEditor", crate::i18n::tr("System default"), |s| &mut s.external_editor);
    });
    edit_file_rows(ui, t, "externalFile", &mut app.ui.settings.external_file);
    hint(ui, t, crate::i18n::tr("Edit in Other Editor (⌥⌘E) opens the copy in this application (an app name on macOS, a program path elsewhere)."));
    hint(
        ui,
        t,
        crate::i18n::tr(
            "To hand this editor the original file itself instead (the raw, without a copy: DxO PhotoLab, for example), right-click a photo → Edit In → Open Original in Other Editor (RAW, no copy).",
        ),
    );
    if app.services.open_all_with.is_some() {
        export_applications(app, ui, t);
    }
    #[cfg(not(target_arch = "wasm32"))]
    lens_profiles(app, ui, t);
    // (last, so the sections above keep their places)
    heading(ui, t, "Missing photos");
    check(
        ui,
        "settings.missingOtherDrivesAuto",
        &mut app.ui.settings.missing_other_drives_auto,
        "After a Lightroom catalog import, look for its missing photos on the other drives",
    );
    check(
        ui,
        "settings.missingOtherDrivesHash",
        &mut app.ui.settings.missing_other_drives_hash,
        "On other drives, also compare the whole file when the library knows its content (slower)",
    );
    hint(
        ui,
        t,
        "A missing photo is looked for at the same path on the other drives (another drive letter, or another disk under /media or /Volumes). A file there is relinked when its size and the capture time in its header match, or, with the whole-file comparison, when its content is the one the library knows. A file that can't be confirmed (taken at another time, on several drives, or for a photo from a Lightroom catalog that gave no size or content) is left for you to check with Locate. File → Find Missing Photos on Other Drives runs it any time.",
    );
}

/// All program paths share the same protection against client input, clipboard replies and accessibility actions.
const PROGRAM_FIELDS: [&str; 3] = ["field:photocraftPath", "field:externalEditor", "field:exportProgram"];

fn export_applications(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, "After export");
    hint(ui, t, crate::i18n::tr("Enter the full path to an application, such as an .exe on Windows. Choose it in Export for each batch."));
    row(ui, t, crate::i18n::tr("Application"), |ui| {
        program_field(app, ui, "field:exportProgram", crate::i18n::tr("Application path"), |s| &mut s.export_program_draft);
    });
    row(ui, t, "", |ui| {
        let path = app.ui.settings.export_program_draft.trim();
        let can_add = !path.is_empty() && !app.ui.settings.export_applications.iter().any(|saved| saved == path);
        if library_launch_button(ui, "button:exportAddProgram", "Add application", can_add) && !app.synthetic_in_flight {
            if let Err(e) = crate::export_task::post_export::check_program(path) {
                app.toast_error(ui.ctx(), e);
            } else {
                app.ui.settings.export_applications.push(path.to_owned());
                app.ui.settings.export_program_draft.clear();
            }
        }
    });
    let mut remove = None;
    for (i, program) in app.ui.settings.export_applications.iter().enumerate() {
        row(ui, t, "", |ui| {
            let id = format!("exportProgram{i}");
            path_label(ui, &id, program, egui::TextStyle::Body.resolve(ui.style()), t.text, 90.0);
            if library_launch_button(ui, &format!("button:removeExportProgram{i}"), "Remove", true) && !app.synthetic_in_flight {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        app.ui.settings.export_applications.remove(i);
    }
}

/// The field naming a program Edit In starts (`widget`, holding the setting `value` picks). Only
/// the user's own typing sets it, since a client must not choose what runs (#2551): what a pass
/// carrying synthetic input (the control channel, MCP) that may edit text changes is taken back,
/// and so is a cut or paste for the rest of an edit it took part in (the field's menu does those a
/// pass or two after the click, the host answering a paste with the clipboard's text). Input that
/// only moves the pointer, scrolls or zooms edits nothing and takes no part. The user's typing in
/// that edit stays: it never shares a pass with input that may edit ([`LightcraftApp::raw_input_hook`]).
/// The host's pastes that answer a client's requests for the system clipboard (`ui.clipboard`
/// paste without text, or any paste the host is asked for in a pass carrying a client's input
/// that may edit, such as a pick from a field's menu, in another field) are taken back too, one
/// host paste per outstanding request, since the user's click may have moved the focus here
/// before the answers came. Both fail closed: when no answer comes (nothing on the clipboard, or
/// a prompt's input barrier drops it), the user's own next paste here is the one taken back, the
/// one after that stays; a paste the user asks for in such a pass, or a `ui.clipboard` paste
/// asked for in one, counts as one more of the client's.
/// A batch injected on a hidden logic tick reaches the next UI pass with the input that came since;
/// the user's typing there waits for the pass after it. Giving back the text the edit began with
/// (Esc) is not choosing a program, so that stays too.
fn program_field(app: &mut LightcraftApp, ui: &mut egui::Ui, widget: &str, hint: &str, value: fn(&mut crate::state::AppSettings) -> &mut String) {
    let id = crate::text_field::id(widget);
    // a batch that only moves the pointer, scrolls or zooms edits nothing, so it is no client's part in the edit
    let synthetic = app.synthetic_in_flight && app.synthetic_edits;
    // what the last edit noted counts only while that edit goes on: one left when Settings closed
    // or its tab changed is not this one's
    let going_on = crate::text_field::was_editing(ui.ctx(), widget);
    let client = synthetic || going_on && ui.data(|d| d.get_temp::<bool>(id.with("client"))).unwrap_or(false);
    let before = value(&mut app.ui.settings).clone();
    let r = field(ui, crate::text_field::TextField::singleline(widget, value(&mut app.ui.settings)).hint(hint).width(220.0));
    let live = super::controls::live(ui);
    let began = going_on.then(|| ui.data(|d| d.get_temp::<String>(id.with("began")))).flatten().unwrap_or_else(|| before.clone());
    if live {
        ui.data_mut(|d| {
            d.insert_temp(id.with("client"), client && r.editing);
            if r.editing {
                d.insert_temp(id.with("began"), began.clone());
            } else {
                d.remove::<String>(id.with("began"));
            }
        });
    }
    let now = value(&mut app.ui.settings).clone();
    if (synthetic || client && app.host_clipboard || app.client_pastes_asked > 0 && app.host_pastes > 0) && now != before && now != began {
        *value(&mut app.ui.settings) = before;
        // nor can the field's undo bring it back
        let text = crate::text_field::text_id(id);
        if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), text) {
            state.set_undoer(Default::default());
            state.store(ui.ctx(), text);
        }
        if live {
            app.toast(ui.ctx(), crate::i18n::tr("Only you can set the editor: type it here yourself"));
        }
    }
}

/// The keyboard focus is on a field naming a program Edit In starts ([`program_field`]).
pub(crate) fn program_field_focused(ctx: &egui::Context) -> bool {
    PROGRAM_FIELDS.iter().any(|w| crate::text_field::focused(ctx, w))
}

/// `event` is an assistive technology's request to a field naming a program Edit In starts
/// ([`program_field`]): it sets that field's value without giving it the focus first.
pub(crate) fn program_field_targeted(event: &egui::Event) -> bool {
    let egui::Event::AccessKitActionRequest(request) = event else { return false };
    PROGRAM_FIELDS.iter().any(|w| {
        let id = crate::text_field::id(w);
        [id, crate::text_field::text_id(id)].iter().any(|id| id.accesskit_id() == request.target_node)
    })
}

/// The live General Library/launch section. Host UI state still owns the launch preference.
fn library_launch_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, "Library");
    let location = match &app.session.library {
        Some(l) => l.dir.display().to_string(),
        None => crate::i18n::tr("In memory — nothing is saved").to_string(),
    };
    row(ui, t, crate::i18n::tr("Location"), |ui| {
        path_label(ui, "settingsLocation", &location, egui::TextStyle::Body.resolve(ui.style()), t.text, 0.0);
    });
    row(ui, t, "", |ui| {
        let switch = if app.services.pick_folder.is_some() { super::can_switch_library(app) } else { Err("not available here".into()) };
        let can = switch.is_ok();
        if library_launch_button(ui, "button:settingsOpenLibrary", "Open Library…", can) {
            let _ = app.run("app.openLibrary", json!({}));
        }
        if library_launch_button(ui, "button:settingsNewLibrary", "New Library…", can) {
            let _ = app.run("app.newLibrary", json!({}));
        }
        if let Err(reason) = switch {
            hint(ui, t, &reason);
        }
    });
    // Preserve the host's existing capability rule, including the whole native Settings route.
    if app.services.pick_folder.is_some() {
        use crate::state::LaunchLibrary;
        row(ui, t, crate::i18n::tr("At launch"), |ui| {
            let mut at_launch = app.ui.settings.at_launch;
            // Measurement/sizing may consume a native button result, but cannot change host UI state.
            if choices(ui, "settingsAtLaunch", &[(LaunchLibrary::Last, "Open the last library"), (LaunchLibrary::Ask, "Ask me")], &mut at_launch)
                && library_launch_input(ui)
            {
                app.ui.settings.at_launch = at_launch;
            }
        });
        hint(ui, t, crate::i18n::tr("Ask me lists your recent libraries at launch. Holding Alt (Option on a Mac) as the window appears asks once."));
    }
}

fn library_launch_input(ui: &egui::Ui) -> bool {
    ui.is_enabled() && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx())
}

/// Native buttons in General. Sizing passes can't change the application list or open a picker.
fn library_launch_button(ui: &mut egui::Ui, alias: &str, label: &str, can: bool) -> bool {
    use craft::ui::contract::{Props as _, Show as _};
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let (response, clicked) = {
        let shown = craft::ui::buttons::Button::new(crate::i18n::tr(label).to_owned()).id_salt(alias).enabled(can && real).show(ui);
        let clicked = shown.clicked();
        (shown.response, clicked)
    };
    if real {
        crate::widgets::register_response(alias, response.rect, &response);
    }
    #[cfg(test)]
    general_library_launch_flow_tests::observe(ui, alias, &response, false, clicked);
    can && library_launch_input(ui) && clicked
}

#[cfg(test)]
#[path = "general_library_launch_flow_tests.rs"]
mod general_library_launch_flow_tests;

/// Lens profiles: whether the lens database is here, a button that downloads it (nothing is fetched without a
/// click: the first launch offers it once, [`crate::lens_db`]), and the startup offer turned back on or off.
#[cfg(not(target_arch = "wasm32"))]
fn lens_profiles(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use lightcraft_engine::lensfun_download::{self, Offer};
    heading(ui, t, "Lens profiles");
    let running = app.session.lensfun.running();
    // (the user's own folder, LIGHTCRAFT_LENSFUN_DIR, is read instead and never replaced)
    let own = std::env::var_os(lightcraft_engine::lens_profiles::ENV).is_some_and(|v| !v.is_empty());
    let installed = lensfun_download::default_dir().is_some_and(|d| lensfun_download::installed(&d));
    let status = if own {
        crate::i18n::tr("Lens profiles are read from the folder LIGHTCRAFT_LENSFUN_DIR names.").to_string()
    } else if running {
        crate::i18n::tr("Downloading the lens database…").to_string()
    } else if installed {
        crate::i18n::tr("The lens database is installed.").to_string()
    } else {
        crate::i18n::tr_format!("The lens database is not installed (about {size} MB).", size = lensfun_download::download_megabytes())
    };
    row(ui, t, crate::i18n::tr("Lens database"), |ui| {
        ui.label(RichText::new(status).color(t.text));
        if super::controls::button(ui, "settingsLensDatabase", "Download Lens Database", !own && !running && !installed)
            && let Err(e) = crate::lens_db::download_default(app)
        {
            app.toast(ui.ctx(), e);
        }
    });
    let mut offer = app.ui.settings.lens_database != Offer::Declined;
    if check(ui, "settings.lensDatabaseOffer", &mut offer, "Offer the lens database download when LightCraft starts") {
        app.ui.settings.lens_database = if offer { Offer::Ask } else { Offer::Declined };
    }
    row(ui, t, crate::i18n::tr("Lens list order"), |ui| {
        use lightcraft_engine::lens_profiles::LensOrder;
        let mut order = app.ui.settings.lens_order;
        if choices(ui, "settingsLensOrder", &[(LensOrder::Name, "By name"), (LensOrder::MakerFocal, "By make and focal length")], &mut order)
            && library_launch_input(ui)
        {
            app.ui.settings.lens_order = order;
        }
    });
    hint(
        ui,
        t,
        crate::i18n::tr(
            "lensfun's open lens database (CC BY-SA 3.0) corrects distortion and vignetting for many lenses. It is only downloaded when you choose to.",
        ),
    );
}

/// The file Edit In hands an editor: format, colour space and bit depth (`button:{id}Format-…`).
fn edit_file_rows(ui: &mut egui::Ui, t: &Tokens, id: &str, file: &mut crate::state::EditFile) {
    use crate::state::{EditFormat, EditSpace};
    row(ui, t, "", |ui| {
        choices(ui, &format!("{id}Format"), &[(EditFormat::Psd, "PSD"), (EditFormat::Tiff, "TIFF")], &mut file.format);
        ui.separator();
        choices(ui, &format!("{id}Depth"), &[(16u8, "16-bit"), (8, "8-bit")], &mut file.bit_depth);
    });
    row(ui, t, "", |ui| {
        choices(
            ui,
            &format!("{id}Space"),
            &[(EditSpace::AdobeRgb, "Adobe RGB"), (EditSpace::ProPhoto, "ProPhoto"), (EditSpace::DisplayP3, "P3"), (EditSpace::Srgb, "sRGB")],
            &mut file.color_space,
        );
    });
}

// -------------------------------------------------------------------------------------- Import

/// A preset picker: `None` = `none_label`. Returns the new choice when it changed.
pub(super) fn preset_combo(
    app: &LightcraftApp,
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    current: Option<&str>,
    none_label: &str,
) -> Option<Option<String>> {
    let name = |pid: &str| {
        app.session
            .presets
            .iter()
            .find(|p| p.id == pid)
            .map(|p| crate::i18n::builtin_label(&p.name, p.builtin).to_string())
            .unwrap_or_else(|| crate::i18n::tr_format!("{pid} (missing)", pid = pid))
    };
    let text = current.map(name).unwrap_or_else(|| crate::i18n::tr(none_label).to_string());

    use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
    use craft::ui::pickers::Select;
    use std::sync::Arc;

    let (rect, _) = ui.allocate_exact_size(egui::vec2(240.0, 24.0), egui::Sense::hover());
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return None;
    }
    // Preserve the virtualized picker's input order and headers at each group transition.
    // Imported collections can contain thousands of presets: cache captions by generation
    // and language, rather than allocating the entire entry list on every idle frame.
    type Cached = (u64, crate::i18n::Locale, String, Arc<Vec<Entry<Option<String>>>>);
    let generation = app.session.presets.generation();
    let language = crate::i18n::language();
    let none = crate::i18n::tr(none_label).to_owned();
    let cache = ui.scope_id().with(("settings-preset-entries", id));
    let entries = ui
        .data(|data| data.get_temp::<Cached>(cache))
        .filter(|(old, locale, caption, _)| *old == generation && *locale == language && *caption == none)
        .map(|(_, _, _, entries)| entries)
        .unwrap_or_else(|| {
            let mut entries = vec![Entry::new(None, none.clone())];
            let mut group = None;
            for preset in app.session.presets.iter() {
                if group != Some(preset.group.as_str()) {
                    group = Some(preset.group.as_str());
                    entries.push(Entry::heading(crate::i18n::builtin_label(&preset.group, preset.builtin).to_owned()));
                }
                entries.push(Entry::new(Some(preset.id.clone()), crate::i18n::builtin_label(&preset.name, preset.builtin).to_owned()));
            }
            let entries = Arc::new(entries);
            ui.data_mut(|data| data.insert_temp(cache, (generation, language, none, Arc::clone(&entries))));
            entries
        });
    // Option<String> is the actual value (including explicit None), not a mixed binding.
    // A missing id stays visible as the original "{id} (missing)" caption until chosen over.
    let shown = Select::new(label.to_owned(), Bind::given(current.map(str::to_owned)), entries.as_slice())
        .id_salt(("settings-preset", id))
        .placeholder(text)
        .show_at(ui, rect);
    crate::widgets::register_response(format!("combo:{id}"), rect, &shown.response);
    if ui.is_enabled() { shown.events.committed().cloned().filter(|next| next.as_deref() != current) } else { None }
}

#[cfg(test)]
#[path = "import_default_preset_flow_tests.rs"]
mod import_default_preset_flow_tests;

/// Cameras of the raws in the library plus those with a stored default, sorted.
pub(super) fn cameras(app: &LightcraftApp) -> Vec<String> {
    let mut v: Vec<String> = app
        .session
        .catalog
        .photos()
        .filter(|p| p.kind == lightcraft_catalog::MediaKind::Raw && !p.meta.camera.is_empty())
        .map(|p| p.meta.camera.clone())
        .chain(app.session.import_defaults.cameras.iter().map(|c| c.camera.clone()))
        .collect();
    v.sort_by_key(|c| c.to_lowercase());
    v.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    v
}
