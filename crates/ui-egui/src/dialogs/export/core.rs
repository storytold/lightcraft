//! Export settings over SDK controls; the engine still owns validation and starting work.

use craft::behavior::Proposal;
use craft::ui::buttons::Button;
use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::pickers::Select;
use craft::ui::text::{NumberField, TextField};
use craft::ui::value_drag::Slider;
use lightcraft_catalog::PhotoId;
use lightcraft_engine::export::{ExportOptions, PreviewOnlyPhotos, Resize};
use serde_json::json;

use super::{ALLOW_PREVIEW_ONLY_LABEL, checking_preview_only_files, note_preview_only_files, preview_only_names, settle_preview_only};
use super::{LIMIT_KB, QUALITY, START_NUMBER, WM_IMAGE_WIDTH, WM_INSET_X, WM_INSET_Y, WM_OPACITY, WM_POSITIONS, WM_SIZE};
use super::{LightcraftApp, Tokens, export_dialog_params, export_size, preset_lzw_note, size_limit_tight, tiff_lzw_note, watermark_preview};
use crate::dialogs::frame::trailing_button_row;
use crate::state::Dialog;

/// Never publish automation hits from a speculative layout pass.
fn register(id: impl Into<String>, response: &egui::Response) {
    if !craft::ui::runtime::measure::active(&response.ctx) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

pub(super) fn field<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    const LABEL_H: f32 = 24.0;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(super::LABEL_W, LABEL_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(super::LABEL_W);
            // The cell otherwise keeps only its text's height, so a row with a shorter control measured less than
            // it draws and the dialog's scroll ended before its last row (#6664).
            ui.set_min_height(LABEL_H);
            Text::new(crate::i18n::tr(label).to_owned()).shade(Shade::Muted).show(ui);
        });
        add(ui)
    })
    .inner
}

/// Each radio option remains independently addressable, with one roving keyboard group.
pub(super) fn choices<V: PartialEq + Copy + Send + Sync + 'static>(ui: &mut egui::Ui, label: &str, id: &str, options: &[(V, &str)], value: &mut V) {
    choices_with_disabled(ui, label, id, options, value, None);
}

fn choices_with_disabled<V: PartialEq + Copy + Send + Sync + 'static>(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    options: &[(V, &str)],
    value: &mut V,
    disabled: Option<(V, &str)>,
) {
    let body = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        let columns = if id == "exportWmAnchor" { 3 } else { options.len().max(1) };
        ui.vertical(|ui| {
            for (row, options) in options.chunks(columns).enumerate() {
                ui.horizontal_wrapped(|ui| {
                    for (col, (value, label)) in options.iter().enumerate() {
                        let i = row * columns + col;
                        let mut radio = Radio::new(*value).id_salt((id, i)).label(crate::i18n::tr(label).to_owned());
                        if let Some((_, reason)) = disabled.filter(|(option, _)| option == value) {
                            radio = radio.enabled(false).tooltip(reason.to_owned()).description(reason);
                        }
                        let response = radio.show(ui);
                        register(format!("button:{id}-{i}"), &response);
                    }
                });
            }
        });
    };
    field(ui, label, |ui| {
        // Native labelled rows have already spent LABEL_W. A flow-mounted SDK container
        // still sees the enclosing Stack column; measure and mount in the actual remainder.
        let measure = |ui: &mut egui::Ui, width: f32| {
            let mut measuring = *value;
            let child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, f32::INFINITY)))
                    .sizing_pass()
                    .invisible(),
            );
            RadioGroup::new(crate::i18n::tr(label).to_owned(), Bind::bound(&mut measuring)).id_salt(id).measure_in(&child, Proposal::Ideal, body)
        };
        // A short group keeps to one line, as main's chips did. A long one (the watermark's positions) wraps in the room.
        let one_line = measure(&mut *ui, 10_000.0).x.ceil();
        let width = if one_line <= 560.0 { ui.available_width().max(one_line) } else { ui.available_width() }.max(1.0);
        let size = measure(&mut *ui, width);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, size.y.max(24.0)), egui::Sense::hover());
        let nav = if id == "exportWmAnchor" { craft::behavior::NavShape::bounded_grid(3) } else { craft::behavior::NavShape::Flat };
        RadioGroup::new(crate::i18n::tr(label).to_owned(), Bind::bound(value)).id_salt(id).nav(nav).show_at(ui, rect, body);
    });
}

fn choice_menu<V: PartialEq + Copy>(ui: &mut egui::Ui, label: &str, id: &str, options: &[(V, &str, &str)], value: &mut V) {
    if let Some(chosen) = field(ui, label, |ui| crate::widgets::menu_dropdown(ui, id, label, "", options, *value)) {
        *value = chosen;
    }
}

pub(super) fn choice_combo<V: PartialEq + Copy>(ui: &mut egui::Ui, label: &str, id: &str, options: &[(V, &str, &str)], value: &mut V) {
    if let Some(chosen) = field(ui, label, |ui| crate::widgets::boxed_menu_dropdown(ui, id, label, options, *value, 150.0)) {
        *value = chosen;
    }
}

pub(super) fn check(ui: &mut egui::Ui, id: &str, label: &str, value: &mut bool) -> egui::Response {
    let before = *value;
    let shown = Checkbox::new(Bind::bound(value)).id_salt(id).label(crate::i18n::tr(label).to_owned()).show(ui);
    let mut response = shown.response;
    if *value != before {
        response.mark_changed();
    }
    register(id, &response);
    response
}

/// A slider row as main's Export had it: the caption and the typed value on one line over a full-width track, with
/// exact typed entry (one-pixel sizes too) and the existing `slider:` / `sliderValue:` / `sliderField:` ids. Every part
/// is placed at a rect of the row, so the row is as wide as the dialog's room (a flow-mounted framework row measured to
/// its content and came out a short track with its caption cut).
pub(super) fn num(ui: &mut egui::Ui, spec: &lightcraft_develop::ControlSpec, value: &mut f64) -> bool {
    const INDENT: f32 = 24.0;
    const END: f32 = 22.0;
    const VALUE_W: f32 = 72.0;
    let before = *value;
    let room = ui.available_width();
    let width = if room.is_finite() { room } else { 400.0 }.max(INDENT + END + VALUE_W + 40.0);
    // one allocation for the caption line and the track, as compact as main's rows (about 50 points with the gap)
    let (row, _) = ui.allocate_exact_size(egui::vec2(width, 22.0 + 18.0), egui::Sense::hover());
    let line = egui::Rect::from_min_size(row.min, egui::vec2(width, 22.0));
    let number_rect = egui::Rect::from_min_size(egui::pos2(line.right() - END - VALUE_W, line.top()), egui::vec2(VALUE_W, 22.0));
    let caption = egui::Rect::from_min_max(egui::pos2(line.left() + INDENT, line.top()), egui::pos2(number_rect.left() - 8.0, line.bottom()));
    Text::new(crate::i18n::tr(spec.label).to_owned()).shade(Shade::Muted).show_at(ui, caption);
    let mut typed = Some(*value);
    let field = NumberField::new(crate::i18n::tr(spec.label), Bind::bound(&mut typed))
        .id_salt(("export-number", spec.id))
        .range(spec.min..=spec.max)
        .step(spec.step)
        .snap_typed(true)
        .commit_decimals(spec.decimals as usize)
        .fixed_decimals(spec.decimals as usize)
        .show_at(ui, number_rect);
    register(format!("sliderValue:{}", spec.id), &field.response);
    register(format!("sliderField:{}", spec.id), &field.response);
    if let Some(number) = typed.filter(|v| v.is_finite()) {
        *value = number;
    }
    let track = egui::Rect::from_min_max(egui::pos2(row.left(), line.bottom()), row.max);
    let slider_rect = egui::Rect::from_min_max(egui::pos2(track.left() + INDENT, track.top()), egui::pos2(track.right() - END, track.bottom()));
    let slider = Slider::new(Bind::bound(value), spec.min..=spec.max)
        .id_salt(("export-slider", spec.id))
        .label(crate::i18n::tr(spec.label))
        .step(spec.step)
        .show_at(ui, slider_rect);
    register(format!("slider:{}", spec.id), &slider.response);
    *value != before
}

fn text(ui: &mut egui::Ui, id: &str, label: &str, value: &mut String, hint: &str) -> egui::Response {
    // This row's label/trailing buttons are placed by egui, not the SDK Stack. FillWidth
    // would fill the enclosing SDK column again and widen the auto-sized dialog by LABEL_W
    // every frame. Mount at the actual remaining native-row rect instead.
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().max(1.0), 24.0), egui::Sense::hover());
    let shown = TextField::new(crate::i18n::tr(label).to_owned(), Bind::bound(value))
        .id_salt(id)
        .placeholder(crate::i18n::tr(hint).to_owned())
        .limit(None)
        .submits()
        .show_at(ui, rect);
    register(id, &shown.response);
    shown.response
}

fn button(ui: &mut egui::Ui, id: &str, label: &str, enabled: bool) -> bool {
    let shown = Button::new(crate::i18n::tr(label).to_owned()).id_salt(id).enabled(enabled).show(ui);
    register(format!("button:{id}"), &shown.response);
    !craft::ui::runtime::measure::active(ui.ctx()) && shown.clicked()
}

/// The template editor keeps its shared cursor-based insertion helper, but its toggle is SDK-owned.
fn naming_tags(ui: &mut egui::Ui) -> bool {
    let key = egui::Id::unique(("exportNaming", "tags-open"));
    let mut open = ui.ctx().data(|data| data.get_temp::<bool>(key)).unwrap_or(false);
    let shown = Button::new(crate::i18n::tr("Tags")).id_salt("export-naming-tags").selected(open).show(ui);
    register("button:exportNamingTags", &shown.response);
    if !craft::ui::runtime::measure::active(ui.ctx()) && shown.clicked() {
        open = !open;
        ui.ctx().data_mut(|data| data.insert_temp(key, open));
    }
    open
}

/// The body of the Export dialog.
pub(super) fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, dlg: &mut Dialog) {
    if craft::ui::runtime::measure::active(ui.ctx()) {
        ui.disable();
    }
    let Dialog::Export { opts, photos, .. } = &mut *dlg else { return };
    let measuring = craft::ui::runtime::measure::active(ui.ctx());
    let found = settle_preview_only(app, measuring, opts, photos.as_ref().map(|(_, ids)| ids.as_slice()));
    if found.ids.is_empty() {
        settings_rows(app, ui, t, dlg);
        return;
    }
    // The question about embedded previews stays beside the export buttons: in a window too short for the whole dialog
    // the settings above it scroll on their own.
    let height_id = egui::Id::unique("lightcraft.export.settings-height");
    let max_height = ui.data(|d| d.get_temp::<f32>(height_id)).map_or(f32::INFINITY, |h| crate::dialogs::list_height(ui, h));
    let settings = egui::ScrollArea::vertical().id_salt("exportSettings").max_height(max_height).auto_shrink([false, true]);
    let height = settings.show(ui, |ui| settings_rows(app, ui, t, dlg)).content_size.y;
    if !measuring && !ui.is_sizing_pass() {
        ui.data_mut(|d| d.insert_temp(height_id, height));
    }
    if let Dialog::Export { opts, .. } = dlg {
        if !measuring && opts.format.is_rendered() && app.caches.export_preview_only_files.is_none() {
            note_preview_only_files(app, ui.ctx(), &found);
        }
        let checking = checking_preview_only_files(app, &found);
        export_preview_only_rows(ui, t, opts, &found, checking);
    }
}

/// The settings of the Export dialog.
fn settings_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, dlg: &mut Dialog) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let Dialog::Export { opts, full_size, resize, preset_name, limit_kb, dir, photos } = dlg else { return };
    let held = photos.as_ref().map(|(_, ids)| ids.as_slice());
    let n = photos.as_ref().map_or_else(|| app.session.selection.ids.len().max(1), |(_, ids)| ids.len());
    let count = crate::i18n::tr_format!("{n} photo{}", if n == 1 { "" } else { "s" }, n = n);
    // (photos of a library that is no longer open: their ids name others now, or none)
    let here = app.session.library_generation();
    let sized: Option<&[PhotoId]> = photos.as_ref().map(|(library, ids)| if *library == here { ids.as_slice() } else { &[] });
    let mut params = export_dialog_params(opts, *full_size, resize, *limit_kb);
    // (as for the export itself; while the files are still checked the permission can't be given)
    if let Ok(approved) = super::preview_only_approved(app, opts, held)
        && !approved.is_empty()
    {
        params[lightcraft_engine::export::ALLOW_PREVIEW_ONLY] = json!(approved);
    }
    super::size_estimate::show(app, ui, t, count, &params, sized);
    export_preset_row(app, ui, opts, full_size, resize, limit_kb);
    ui.add_space(gap.row);
    export_format_rows(app, ui, t, opts, held);
    export_color_rows(ui, t, opts);
    export_quality_rows(ui, t, opts, limit_kb);
    if opts.format.is_rendered() {
        export_size(ui, full_size, resize, &mut opts.ppi);
        if opts.format == lightcraft_engine::export::ExportFormat::Jpeg && *limit_kb > 0 && size_limit_tight(app, held, *full_size, resize, *limit_kb)
        {
            export_limit_warning(ui, t);
        }
        export_output_rows(app, ui, opts, (!*full_size).then_some(*resize), held);
    } else {
        // an original, or a DNG of it, still leaves its location out when this is on (and is refused
        // when its file holds one): the setting stays in view, so it can be seen and turned off
        check(ui, "check:exportRemoveLocation", "Remove location info", &mut opts.remove_location);
    }
    ui.add_space(gap.row);
    export_naming_rows(ui, opts);
    export_destination_rows(app, ui, t, opts, dir);
    export_save_preset_row(app, ui, opts, *full_size, resize, *limit_kb, preset_name);
}

/// Export dialog: which photos would be exported from the camera's embedded JPEG because their raw data can't be
/// decoded, and the choice to do so, off each time the dialog opens. Nothing for an export that doesn't render or has
/// no such photo; a choice made for other photos doesn't hold ([`settle_preview_only`]). While `checking` which files it
/// would be for ([`checking_preview_only_files`]) it can't be made.
fn export_preview_only_rows(ui: &mut egui::Ui, t: &Tokens, opts: &mut ExportOptions, found: &PreviewOnlyPhotos, checking: bool) {
    if !opts.format.is_rendered() {
        return;
    }
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.add_space(gap.tight);
    let text = crate::i18n::tr_format!(
        "Only the camera's embedded JPEG preview can be read from {names}, not the raw data. An export is made from that JPEG, which already includes the camera's picture style (e.g. Monochrome) and white balance.",
        names = preview_only_names(found)
    );
    let shown = caution_note(ui, t, &text);
    register("notice:previewOnly:export", &shown);
    let id = "check:exportAllowPreviewOnly";
    let choice = Checkbox::new(Bind::bound(&mut opts.allow_preview_only)).id_salt(id).label(crate::i18n::tr(ALLOW_PREVIEW_ONLY_LABEL).to_owned());
    register(id, &choice.enabled(!checking).show(ui).response);
    if checking {
        let line = ui.label(egui::RichText::new(crate::i18n::tr("Checking original files…")).color(t.text_dim));
        if crate::panels::detail::host::live(ui) {
            crate::widgets::announce_live(&line);
        }
    }
}

/// Export dialog: load a built-in or saved set of options.
fn export_preset_row(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    opts: &mut ExportOptions,
    full_size: &mut bool,
    resize: &mut Resize,
    limit_kb: &mut u32,
) {
    // Preset: load a built-in or saved set of options into the dialog
    field(ui, "Preset", |ui| {
        if craft::ui::runtime::measure::active(ui.ctx()) {
            // Registering a disabled native combo would clear its real keyboard focus.
            ui.allocate_space(egui::vec2(220.0, 24.0));
            return;
        }
        let mut chosen = None;
        let presets = app.session.all_export_presets();
        // the closed box of a dropdown (the value at the start, the chevron at the end), as main's preset combo was
        let (rect, _) = ui.allocate_exact_size(egui::vec2(220.0_f32.min(ui.available_width().max(1.0)), 24.0), egui::Sense::hover());
        let face = crate::widgets::menu_field(ui, rect, "exportPreset", crate::i18n::tr("Preset"), crate::i18n::tr("Choose…"));
        register("combo:exportPreset", &face);
        let menu = craft::ui::menu::Menu::new(crate::i18n::tr("Preset").to_owned()).id_salt(("lc-dropdown-menu", "combo:exportPreset")).values();
        menu.opened_by(&face, craft::ui::contract::Trigger::Click).show(ui, |ui, _| {
            let mut builtin = true;
            for (at, (p, b)) in presets.iter().enumerate() {
                if builtin && !*b {
                    crate::widgets::menu_divider(ui);
                }
                builtin = *b;
                let note = preset_lzw_note(&p.params).map(crate::i18n::tr);
                if crate::widgets::menu_row(ui, ("exportPreset", at), None, crate::i18n::builtin_label(&p.name, *b), note, false, true) {
                    chosen = Some(p.name.clone());
                }
            }
        });
        if let Some(name) = chosen
            && let Ok(params) = app.session.export_params(&json!({"preset": name}))
        {
            let o = lightcraft_engine::export::ExportOptions::from_json(&params);
            *full_size = o.resize.is_none();
            *resize = o.resize.unwrap_or_default();
            *limit_kb = o.limit_kb.unwrap_or(0);
            // about these photos, not a setting: a preset leaves it as it is
            *opts = ExportOptions { allow_preview_only: opts.allow_preview_only, ..o };
        }
    });
}

/// Export dialog: the format, its variants and the bit depth.
fn export_format_rows(app: &LightcraftApp, ui: &mut egui::Ui, t: &Tokens, opts: &mut ExportOptions, held: Option<&[PhotoId]>) {
    use lightcraft_engine::export::ExportFormat as F;
    let before = opts.format;
    // "Rendered DNG" is a DNG option (below), not a format of its own in this list
    let mut shown = if opts.format == F::RenderedDng { F::Dng } else { opts.format };
    choice_menu(
        ui,
        "Format",
        "exportFormat",
        &[
            (F::Jpeg, "JPEG", "jpeg"),
            (F::Png, "PNG", "png"),
            (F::Tiff, "TIFF", "tiff"),
            (F::Psd, "PSD", "psd"),
            (F::Webp, "WebP", "webp"),
            (F::Avif, "AVIF", "avif"),
            (F::Jxl, "JPEG XL", "jxl"),
            (F::Dng, "DNG", "dng"),
            (F::Original, "Original files", "original"),
        ],
        &mut shown,
    );
    if shown != opts.format && !(shown == F::Dng && opts.format == F::RenderedDng) {
        opts.format = shown;
    }
    if matches!(opts.format, F::Dng | F::RenderedDng) {
        let selection = &app.session.selection;
        let ids = held.unwrap_or(if selection.ids.is_empty() { selection.active.as_slice() } else { &selection.ids });
        let mut targets = ids.iter().filter_map(|id| app.session.catalog.photo(*id)).peekable();
        let reason = if targets.peek().is_none() {
            Some(crate::i18n::tr("Rendered photo is selected. There are no export photos in the catalog."))
        } else if targets.all(|photo| photo.develops_raw()) {
            None
        } else {
            Some(crate::i18n::tr("Rendered photo is selected. Raw data requires readable RAW sensor data for every photo in the batch."))
        };
        let disabled = reason.map(|reason| (F::Dng, reason));
        if disabled.is_some() {
            opts.format = F::RenderedDng;
        }
        choices_with_disabled(ui, "DNG of", "exportDngKind", &[(F::Dng, "Raw data"), (F::RenderedDng, "Rendered photo")], &mut opts.format, disabled);
        if let Some((_, reason)) = disabled {
            let note = ui.label(egui::RichText::new(reason).color(t.text_dim));
            crate::widgets::announce_live(&note);
        }
    }
    if !opts.format.is_rendered() {
        let note = if opts.format == F::Dng {
            "Raw photos as DNG, with the edits embedded. Size, color and output options don't apply."
        } else {
            "The original files, unchanged, each with an XMP sidecar holding its edits."
        };
        ui.label(egui::RichText::new(crate::i18n::tr(note)).color(t.text_dim));
    }
    if opts.format != before {
        // each format starts at its own default depth (TIFF 16-bit, others 8-bit)
        opts.bit_depth = None;
    }
    let rendered = opts.format.is_rendered();
    let depths = lightcraft_engine::export::ExportOptions::bit_depths(opts.format);
    if rendered && depths.len() > 1 {
        let mut bd = opts.bit_depth.filter(|b| depths.iter().any(|d| d.0 == *b)).unwrap_or(depths[0].0);
        choices(ui, "Bit depth", "exportBitDepth", depths, &mut bd);
        opts.bit_depth = Some(bd);
    }
}

/// Export dialog: HDR output and the color space it implies (or the choice of one).
fn export_color_rows(ui: &mut egui::Ui, t: &Tokens, opts: &mut ExportOptions) {
    use lightcraft_engine::export::ExportFormat as F;
    let rendered = opts.format.is_rendered();
    if matches!(opts.format, F::Jpeg | F::Tiff | F::Avif | F::Png | F::Jxl) {
        let tip = crate::i18n::tr(
            "Photos edited in HDR: JPEG with an HDR gain map (looks right everywhere, brighter highlights on HDR displays), AVIF as 10-bit, PNG and JPEG XL as 16-bit Rec. 2020 PQ; TIFF needs 32-bit float",
        );
        check(ui, "check:exportHdr", "HDR output", &mut opts.hdr).on_hover_text(tip);
        if opts.hdr && !opts.hdr_output() {
            ui.label(egui::RichText::new(crate::i18n::tr("HDR TIFF needs 32-bit float.")).color(t.text_dim));
        }
        if opts.hdr && opts.format == F::Avif {
            use lightcraft_engine::export::HdrCurve as H;
            choices(ui, "HDR curve", "exportHdrCurve", &[(H::Pq, "PQ"), (H::Hlg, "HLG")], &mut opts.hdr_transfer);
        }
    }
    if !rendered {
    } else if opts.format == F::Avif && opts.hdr {
        let label = if opts.hdr_transfer == lightcraft_engine::export::HdrCurve::Hlg {
            crate::i18n::tr("Color space: Rec. 2020 HLG (HDR AVIF)")
        } else {
            crate::i18n::tr("Color space: Rec. 2020 PQ (HDR AVIF)")
        };
        ui.label(egui::RichText::new(label).color(t.text_dim));
    } else if opts.format == F::Png && opts.hdr {
        ui.label(egui::RichText::new(crate::i18n::tr("Color space: Rec. 2020 PQ, 16-bit (HDR PNG)")).color(t.text_dim))
            .on_hover_text(crate::i18n::tr("Viewers that don't read the PNG cICP chunk show PQ values as sRGB: flat and washed out. For a picture that looks right everywhere, use JPEG (gain map)."));
    } else if opts.format == F::Jxl && opts.hdr {
        ui.label(egui::RichText::new(crate::i18n::tr("Color space: Rec. 2020 PQ (HDR JPEG XL)")).color(t.text_dim));
    } else if opts.format == F::Avif {
        ui.label(egui::RichText::new(crate::i18n::tr("Color space: sRGB (AVIF)")).color(t.text_dim));
    } else {
        use lightcraft_engine::export::OutputSpace as C;
        choice_combo(
            ui,
            "Color space",
            "exportColorSpace",
            &[
                (C::Srgb, "sRGB", "srgb"),
                (C::DisplayP3, "P3", "p3"),
                (C::AdobeRgb, "Adobe RGB", "adobeRgb"),
                (C::ProPhoto, "ProPhoto", "proPhoto"),
                (C::Rec2020, "Rec.2020", "rec2020"),
            ],
            &mut opts.color_space,
        );
        if opts.effective_space() != opts.color_space {
            let note = "Lossy JPEG XL writes Adobe RGB and ProPhoto as Rec. 2020; choose Lossless to keep them.";
            ui.label(egui::RichText::new(crate::i18n::tr(note)).color(t.text_dim));
        }
    }
}

/// Export dialog: quality and the other options of a lossy or JPEG XL file.
fn export_quality_rows(ui: &mut egui::Ui, t: &Tokens, opts: &mut ExportOptions, limit_kb: &mut u32) {
    use lightcraft_engine::export::ExportFormat as F;
    if opts.format == F::Jxl {
        let tip = "Mathematically lossless: every pixel is kept exactly (larger files)";
        check(ui, "check:exportJxlLossless", "Lossless", &mut opts.jxl_lossless).on_hover_text(crate::i18n::tr(tip));
    }
    if matches!(opts.format, F::Jpeg | F::Avif) || (opts.format == F::Jxl && !opts.jxl_lossless) {
        let mut q = opts.quality as f64;
        if num(ui, &QUALITY, &mut q) {
            opts.quality = q as u8;
        }
    }
    if opts.format == F::Jxl {
        use lightcraft_engine::export::JxlEffort as E;
        choices(ui, "Effort", "exportJxlEffort", &[(E::Fast, "Fast"), (E::Normal, "Normal")], &mut opts.jxl_effort);
        let tip = "Shows a coarse version first and refines it as the file loads";
        check(ui, "check:exportJxlProgressive", "Progressive", &mut opts.jxl_progressive).on_hover_text(crate::i18n::tr(tip));
    }
    if opts.format == F::Jpeg {
        let mut k = *limit_kb as f64;
        if num(ui, &LIMIT_KB, &mut k) {
            *limit_kb = k as u32;
        }
        if *limit_kb > 0 {
            let note = "The limit picks the highest quality, up to Quality, whose file fits.";
            ui.label(egui::RichText::new(crate::i18n::tr(note)).color(t.text_dim));
        }
    }
}

/// Export dialog: the caution when a JPEG size limit is tight at the chosen size. Issue #3033: too
/// few bytes per pixel break skies into flat blocks.
fn export_limit_warning(ui: &mut egui::Ui, t: &Tokens) {
    let warn = "At this size the limit leaves little data per pixel, so skies and other smooth areas can turn blotchy. A smaller size or a larger limit keeps more quality.";
    caution_note(ui, t, crate::i18n::tr(warn));
}

/// A caution of the Export dialog, announced to screen readers when it appears. The sentence is in the text colour (the
/// caution colour is under 4.5:1 on the light themes); the mark in front of it carries the caution colour.
fn caution_note(ui: &mut egui::Ui, t: &Tokens, text: &str) -> egui::Response {
    let mut job = egui::text::LayoutJob::default();
    egui::RichText::new("⚠ ").color(t.caution).append_to(&mut job, ui.style(), egui::FontSelection::Default, egui::Align::LEFT);
    egui::RichText::new(text).color(t.text).append_to(&mut job, ui.style(), egui::FontSelection::Default, egui::Align::LEFT);
    let shown = ui.add(egui::Label::new(job).wrap());
    if crate::panels::detail::host::live(ui) {
        crate::widgets::announce_live(&shown);
    }
    shown
}

/// Export dialog: sharpening, metadata and the watermark of a rendered photo.
fn export_output_rows(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    opts: &mut ExportOptions,
    resize: Option<Resize>,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
) {
    use lightcraft_engine::export::{MetadataPolicy as M, SharpenAmount as A, SharpenFor as S};
    choice_combo(
        ui,
        "Sharpen",
        "exportSharpen",
        &[(S::None, "None", "none"), (S::Screen, "Screen", "screen"), (S::Matte, "Matte", "matte"), (S::Glossy, "Glossy", "glossy")],
        &mut opts.sharpen,
    );
    if opts.sharpen != S::None {
        let amounts = [(A::Low, "Low", "low"), (A::Standard, "Standard", "standard"), (A::High, "High", "high")];
        choice_menu(ui, "Amount", "exportSharpenAmount", &amounts, &mut opts.sharpen_amount);
    }
    choice_menu(
        ui,
        "Metadata",
        "exportMetadata",
        &[(M::All, "All", "all"), (M::AllExceptCamera, "No camera", "noCamera"), (M::Copyright, "Copyright", "copyright"), (M::None, "None", "none")],
        &mut opts.metadata,
    );
    // (on one row: the dialog's height is the room it has)
    ui.horizontal_wrapped(|ui| {
        if !matches!(opts.metadata, M::None | M::Copyright) {
            check(ui, "check:exportRemoveLocation", "Remove location info", &mut opts.remove_location);
        }
        // the camera's Model and LensModel name the device that made the file unless this is on; only the `All` policy writes
        // them, and only a format with XMP keeps the device they replace (this block is for rendered formats only)
        if opts.metadata == M::All && opts.format.carries_xmp() {
            check(ui, "check:exportFilmCameraAsExif", "Film camera and lens in Exif", &mut opts.film_camera_as_exif);
        }
    });
    export_watermark(app, ui, opts, resize, photos);
}

/// A batch follows grid order. Avoid rebuilding the ordered selection on every
/// paint and layout pass of the dialog, especially for a large library.
fn first_export_photo(app: &mut LightcraftApp, ui: &egui::Ui) -> Option<lightcraft_catalog::PhotoId> {
    use std::sync::Arc;
    match app.session.selection.ids.as_slice() {
        [] => return app.session.active(),
        [id] => return Some(*id),
        _ => {}
    }
    let generation = app.session.visible_shared().0;
    let key = egui::Id::unique("export-watermark-first-photo");
    type First = (u64, Arc<[PhotoId]>, PhotoId);
    if let Some((grid, ids, first)) = ui.data(|d| d.get_temp::<First>(key))
        && grid == generation
        && ids.as_ref() == app.session.selection.ids.as_slice()
    {
        return Some(first);
    }
    let first = *crate::control::export_selection(app).first()?;
    let ids = Arc::<[PhotoId]>::from(app.session.selection.ids.as_slice());
    ui.data_mut(|d| d.insert_temp(key, (generation, ids, first)));
    Some(first)
}

/// Export dialog: the watermark switch, its preview and its settings.
fn export_watermark(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    opts: &mut ExportOptions,
    resize: Option<Resize>,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
) {
    let mut wm_on = opts.watermark.is_some();
    if check(ui, "check:exportWatermark", "Watermark", &mut wm_on).changed() {
        opts.watermark = wm_on.then(|| lightcraft_engine::export::Watermark { text: "© ".into(), ..Default::default() });
    }
    let wm_shown = opts.watermark.clone();
    if wm_shown.is_some()
        && let Some(id) = photos.map_or_else(|| first_export_photo(app, ui), |ids| ids.first().copied())
    {
        watermark_preview(app, ui, opts, resize, id);
    }
    if let Some(wm) = &mut opts.watermark {
        // text, or a graphic (a logo with transparency)
        let mut graphic = !wm.image.is_empty() || ui.data(|d| d.get_temp::<bool>(egui::Id::unique("wm-graphic"))).unwrap_or(false);
        let before = graphic;
        choices(ui, "Style", "exportWmStyle", &[(false, "Text"), (true, "Graphic")], &mut graphic);
        if graphic != before {
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("wm-graphic"), graphic));
            if !graphic {
                wm.image.clear();
            }
        }
        if graphic {
            field(ui, "Graphic", |ui| {
                trailing_button_row(ui, |ui| {
                    if app.services.pick_files.is_some()
                        && button(ui, "exportWmChoose", "Choose…", true)
                        && let Some(f) = app.services.pick_files.as_mut().and_then(|pick| pick().into_iter().next())
                    {
                        wm.image = f;
                    }
                    text(ui, "field:exportWmImage", "Image", &mut wm.image, "logo.png");
                });
            });
            let mut width = wm.image_width as f64 * 100.0;
            if num(ui, &WM_IMAGE_WIDTH, &mut width) {
                wm.image_width = (width / 100.0) as f32;
            }
        } else {
            choices(
                ui,
                app.ui.language.tr("Text direction"),
                "exportWmOrientation",
                &[(false, app.ui.language.tr("Horizontal text")), (true, app.ui.language.tr("Vertical text"))],
                &mut wm.vertical,
            );
            watermark_text(ui, wm);
        }
        choices(ui, "Position", "exportWmAnchor", &WM_POSITIONS, &mut wm.anchor);
        choices(ui, "Rotate", "exportWmRotation", &[(0u16, "0°"), (90, "90°"), (180, "180°"), (270, "270°")], &mut wm.rotation);
        let mut size = wm.size as f64 * 100.0;
        if !graphic && num(ui, &WM_SIZE, &mut size) {
            wm.size = (size / 100.0) as f32;
        }
        let mut op = wm.opacity as f64 * 100.0;
        if num(ui, &WM_OPACITY, &mut op) {
            wm.opacity = (op / 100.0) as f32;
        }
        // like Lightroom Classic: a margin from the side edges and one from the top and bottom
        // edges, each unused (greyed) when the position is centred along that axis
        use lightcraft_engine::export::Anchor as P;
        let across = !matches!(wm.anchor, P::Top | P::Center | P::Bottom);
        let mut x = wm.inset_x as f64 * 100.0;
        if ui.add_enabled_ui(across, |ui| num(ui, &WM_INSET_X, &mut x)).inner {
            wm.inset_x = (x / 100.0) as f32;
        }
        let down = !matches!(wm.anchor, P::Left | P::Center | P::Right);
        let mut y = wm.inset_y as f64 * 100.0;
        if ui.add_enabled_ui(down, |ui| num(ui, &WM_INSET_Y, &mut y)).inner {
            wm.inset_y = (y / 100.0) as f32;
        }
        if !graphic {
            check(ui, "check:exportWmShadow", "Shadow", &mut wm.shadow);
        }
    }
    if opts.watermark != wm_shown {
        // the preview above was drawn with the old settings
        ui.ctx().request_repaint();
    }
}

/// Insert a tag at the caret in the template. The preview and each export resolve their own copy.
fn watermark_text(ui: &mut egui::Ui, wm: &mut lightcraft_engine::export::Watermark) {
    let entries = [
        ("{caption}", "Caption"),
        ("{title}", "Title"),
        ("{date}", "Capture date"),
        ("{creator}", "Creator"),
        ("{copyright}", "Copyright"),
        ("{filename}", "File name without extension"),
        ("{file}", "File name with extension"),
    ]
    .map(|(tag, label)| Entry::new(tag, crate::i18n::tr(label)).stepped(false).description(tag));
    field(ui, "Text", |ui| {
        let height = 48.0;
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), height), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut chosen = "";
            let (rect, _) = ui.allocate_exact_size(egui::vec2(90.0, 24.0), egui::Sense::hover());
            let shown = Select::new(crate::i18n::tr("Insert photo information"), Bind::bound(&mut chosen), &entries)
                .id_salt("exportWmTags")
                .placeholder(crate::i18n::tr("Insert…"))
                .show_at(ui, rect);
            register("combo:exportWmTags", &shown.response);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().max(1.0), height), egui::Sense::hover());
            let mut field = TextField::new(crate::i18n::tr("Text"), Bind::bound(&mut wm.text))
                .id_salt("export-watermark-text")
                .lines(2)
                .limit(None)
                .placeholder(crate::i18n::tr("© Your Name"));
            if !craft::ui::runtime::measure::active(ui.ctx()) && ui.is_enabled() && !chosen.is_empty() {
                wm.photo_tags = true;
                field = field.replace_selection(chosen);
            }
            register("field:exportWmText", &field.show_at(ui, rect).response);
        });
    });
    check(ui, "check:exportWmPhotoTags", "Use photo tags", &mut wm.photo_tags);
    Text::new(crate::i18n::tr("Insert turns on photo tags. Tags appear in the image even when metadata is removed. Missing values are blank."))
        .shade(Shade::Muted)
        .show(ui);
}

/// Export dialog: compression and the file name.
fn export_naming_rows(ui: &mut egui::Ui, opts: &mut ExportOptions) {
    use lightcraft_engine::export::ExportFormat as F;
    if opts.format == F::Png {
        use lightcraft_engine::export::PngCompression as Z;
        choices(
            ui,
            "Compression",
            "exportPngCompression",
            &[(Z::None, "None"), (Z::Fast, "Fast"), (Z::Default, "Normal"), (Z::Best, "Smallest")],
            &mut opts.png_compression,
        );
    }
    if opts.format == F::Tiff {
        use lightcraft_engine::export::TiffCompression as Z;
        choices(ui, "Compression", "exportTiffCompression", &[(Z::None, "None"), (Z::Lzw, "LZW"), (Z::Deflate, "ZIP")], &mut opts.tiff_compression);
        // issue #2882: LZW stays as picked, with a note on what it costs
        if let Some(note) = tiff_lzw_note(opts) {
            let t = Tokens::get(ui.ctx());
            let r = ui.label(egui::RichText::new(crate::i18n::tr(note)).color(t.text_dim));
            register("note:exportTiffLzw", &r);
        }
    }
    if opts.format == F::Dng {
        use lightcraft_engine::export::DngCompression as Z;
        choices(
            ui,
            "Compression",
            "exportDngCompression",
            &[(Z::Lossless, "Lossless"), (Z::Deflate, "ZIP"), (Z::Uncompressed, "None"), (Z::Lossy, "Lossy")],
            &mut opts.dng_compression,
        );
    }
    // The shared template/tag helper owns this egui TextEdit cursor id. Retain it until that
    // editor is ported as one unit; replacing only its field would break insertion at the caret.
    let naming_id = egui::Id::unique("export-naming");
    let tags_open = field(ui, "File name", |ui| {
        ui.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline;
        // the room the SDK Tags button actually takes (the old reserve was for a smaller native button, which cut
        // the SDK one down to an ellipsis)
        let tags = Button::new(crate::i18n::tr("Tags")).measure_in(ui, Proposal::Ideal).x.ceil();
        let w = (ui.available_width() - tags - 2.0 * ui.spacing().item_spacing.x).floor().max(80.0);
        if craft::ui::runtime::measure::active(ui.ctx()) {
            // A disabled native TextEdit calls ignore_focus. Measure only its allocation so
            // the real pass keeps the active caret, selection, and multi-frame typing stream.
            ui.allocate_space(egui::vec2(w, 24.0));
        } else {
            let response = crate::widgets::named(
                ui.add(
                    egui::TextEdit::singleline(&mut opts.naming)
                        .id(naming_id)
                        .hint_text("{name}-{seq}  ·  {date}  ·  {title}  ·  {folder}")
                        .desired_width(w),
                ),
                crate::i18n::tr("File name"),
            );
            register("field:exportNaming", &response);
        }
        naming_tags(ui)
    });
    if tags_open {
        // The shared helper is an egui editor: never run its interactive body speculatively.
        let key = egui::Id::unique("export-tag-help-height");
        if craft::ui::runtime::measure::active(ui.ctx()) {
            let height = ui.ctx().data(|data| data.get_temp::<f32>(key)).unwrap_or(170.0);
            ui.allocate_space(egui::vec2(ui.available_width(), height));
        } else {
            let top = ui.cursor().top();
            crate::import::tag_help(ui, "exportNaming", &mut opts.naming, naming_id);
            let height = (ui.cursor().top() - top).max(0.0);
            ui.ctx().data_mut(|data| data.insert_temp(key, height));
        }
    }
    crate::import::unknown_tags_warning(ui, &opts.naming);
    if opts.naming.contains("{seq") {
        let mut v = opts.start_number as f64;
        if num(ui, &START_NUMBER, &mut v) {
            opts.start_number = v as u32;
        }
    }
}

/// Export dialog: where the files go and what happens when one exists.
fn export_destination_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, opts: &mut ExportOptions, dir: &mut String) {
    // like Lightroom Classic's Export To: one folder, or each photo's own folder (not on
    // the web, where originals live in the browser's storage, not in folders)
    use lightcraft_engine::export::DestinationMode as D;
    if !cfg!(target_arch = "wasm32") || opts.destination_mode != D::SpecificFolder {
        choices(
            ui,
            "Export to",
            "exportDestinationMode",
            &[(D::SpecificFolder, "Specific folder"), (D::SameAsOriginal, "Same folder as original photo")],
            &mut opts.destination_mode,
        );
    }
    if opts.destination_mode == D::SpecificFolder {
        field(ui, "Folder", |ui| {
            trailing_button_row(ui, |ui| {
                if app.services.pick_folder.is_some()
                    && button(ui, "exportChooseFolder", "Choose…", true)
                    && let Some(pick) = app.services.pick_folder.as_mut()
                    && let Some(d) = pick()
                {
                    *dir = d;
                }
                text(ui, "field:exportFolder", "Folder", dir, "");
            });
        });
    }
    let subfolder_widget = "field:exportSubfolder";
    let subfolder_id = crate::text_field::id(subfolder_widget);
    field(ui, "Subfolder", |ui| {
        trailing_button_row(ui, |ui| {
            let entries = [
                Entry::new("{album}", "{album}").stepped(false).description(crate::i18n::tr("Album name (empty outside an album view)")),
                Entry::new("{date}", "{date}").stepped(false).description(crate::i18n::tr("Export date (YYYYMMDD)")),
                Entry::new("{hour}", "{hour}").stepped(false).description(crate::i18n::tr("Export time (HHMM)")),
            ];
            let mut chosen = "";
            let (rect, _) = ui.allocate_exact_size(egui::vec2(90.0, 24.0), egui::Sense::hover());
            let shown = Select::new(crate::i18n::tr("Insert variable"), Bind::bound(&mut chosen), &entries)
                .id_salt("exportSubfolderTags")
                .placeholder(crate::i18n::tr("Insert…"))
                .show_at(ui, rect);
            register("combo:exportSubfolderTags", &shown.response);
            if !craft::ui::runtime::measure::active(ui.ctx()) && ui.is_enabled() && !chosen.is_empty() {
                crate::import::insert_at_cursor(ui.ctx(), subfolder_id, &mut opts.subfolder, chosen);
            }
            crate::import::template_field(
                ui,
                subfolder_widget,
                crate::i18n::tr("Subfolder"),
                &mut opts.subfolder,
                subfolder_id,
                crate::i18n::tr("none  ({album}, {date}, {hour})"),
                ui.available_width(),
            );
        });
    });
    export_subfolder_warning_row(app, ui, t, opts);
    use lightcraft_engine::export::Conflict as K;
    choices(ui, "If file exists", "exportConflict", &[(K::Unique, "Add number"), (K::Overwrite, "Overwrite"), (K::Skip, "Skip")], &mut opts.conflict);
    export_apple_photos_rows(ui, t, opts);
}

/// Export dialog: `{album}` outside an album view expands to nothing, so say so rather than write there silently.
/// While a subfolder is entered the row is held, as tall as the longest warning, so completing `{album}` or changing
/// Export to doesn't move the rows below. With no subfolder there is no row.
fn export_subfolder_warning_row(app: &LightcraftApp, ui: &mut egui::Ui, t: &Tokens, opts: &ExportOptions) {
    if opts.subfolder.trim().is_empty() {
        return;
    }
    let warning = lightcraft_engine::export::subfolder_album_warning(&app.session, opts, None, 0);
    let warning = warning.as_deref().map(crate::i18n::tr).unwrap_or_default();
    let width = ui.available_width();
    let font = egui::FontSelection::Default.resolve(ui.style());
    let tallest = lightcraft_engine::export::SUBFOLDER_ALBUM_WARNINGS
        .iter()
        .map(|w| ui.painter().layout(crate::i18n::tr(w).to_string(), font.clone(), t.caution, width).size().y)
        .fold(0.0, f32::max);
    ui.allocate_ui(egui::vec2(width, tallest), |ui| {
        ui.set_min_height(tallest);
        // an empty label takes no clicks: it would be an unnamed control to a screen reader
        let label = egui::Label::new(egui::RichText::new(warning).color(t.caution)).wrap().selectable(!warning.is_empty());
        let shown = ui.add(label);
        if crate::panels::detail::host::live(ui) {
            crate::widgets::announce_live(&shown);
        }
    });
}

/// Export dialog, after export: Apple Photos imports the files written (macOS only).
#[cfg(target_os = "macos")]
fn export_apple_photos_rows(ui: &mut egui::Ui, t: &Tokens, opts: &mut ExportOptions) {
    check(ui, "exportAddToPhotos", "Add to Apple Photos", &mut opts.add_to_photos);
    if opts.add_to_photos {
        field(ui, "Album", |ui| {
            text(ui, "field:exportPhotosAlbum", "Album", &mut opts.photos_album, "none");
        });
        ui.label(
            egui::RichText::new(crate::i18n::tr("The first time, macOS asks whether LightCraft may control Photos."))
                .font(Tokens::role(ui, craft::theme::TypeRole::Caption))
                .color(t.text_dim),
        );
    }
}

/// Nowhere to add them: a setting carried over from a Mac is dropped, not refused.
#[cfg(not(target_os = "macos"))]
fn export_apple_photos_rows(_ui: &mut egui::Ui, _t: &Tokens, opts: &mut ExportOptions) {
    opts.add_to_photos = false;
}

/// Export dialog: save the options as a preset.
fn export_save_preset_row(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    opts: &ExportOptions,
    full_size: bool,
    resize: &Resize,
    limit_kb: u32,
    preset_name: &mut String,
) {
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.row);
    field(ui, "Save preset", |ui| {
        trailing_button_row(ui, |ui| {
            let named = !preset_name.trim().is_empty();
            if button(ui, "exportSavePreset", "Save", named) {
                let params = export_dialog_params(opts, full_size, resize, limit_kb);
                match app.run("export.savePreset", json!({"name": preset_name.trim(), "params": params})) {
                    Ok(_) => {
                        app.toast(ui.ctx(), crate::i18n::tr_format!("Saved export preset “{}”", preset_name.trim()));
                        preset_name.clear();
                    }
                    Err(e) => app.toast(ui.ctx(), e),
                }
            }
            text(ui, "field:exportPresetName", "Preset name", preset_name, "Preset name");
        });
    });
}

#[cfg(test)]
mod sdk_export_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use lightcraft_engine::export::{DestinationMode, ExportFormat, Resize};
    use serde_json::{Value, json};

    use crate::headless::{Headless, HeadlessView};
    use crate::state::Dialog;
    use crate::{LightcraftApp, Services};

    const T: Duration = Duration::from_secs(20);
    type Writes = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    fn fixture() -> (Headless, Writes) {
        fixture_of(lightcraft_engine::Session::with_demo())
    }

    fn fixture_of(session: lightcraft_engine::Session) -> (Headless, Writes) {
        let writes: Writes = Arc::default();
        let output = writes.clone();
        let services = Services {
            png: None,
            // In-memory sink only. No file, directory or real host picker is ever opened.
            write_shared: Some(Arc::new(move |path, bytes| {
                output.lock().unwrap().push((path.to_owned(), bytes.to_vec()));
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = LightcraftApp::new(session, services);
        app.ui.view = crate::state::ViewMode::PhotoGrid;
        let mut h = Headless::new(app, [1600.0, 1500.0], 1.0);
        h.settle(T);
        ask(&mut h, "engine.execute", json!({"command": "dialog.export", "params": {}}));
        if let Some(Dialog::Export { full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
            *full_size = false;
            *resize = Resize::long_edge(16);
            *dir = "/lc-sdk-export-fixture".into();
        }
        h.settle(T);
        (h, writes)
    }

    fn ask(h: &mut Headless, method: &str, params: Value) -> Value {
        let target = params.get("id").and_then(Value::as_str).map(str::to_owned);
        let rects =
            |h: &Headless| h.app.widgets.iter().filter(|(id, _)| Some(id) == target.as_ref() || id == "dialog:window").cloned().collect::<Vec<_>>();
        let before = rects(h);
        let response = h.request(method, params, T);
        assert_eq!(response["ok"], true, "{method}: {response}; before={before:?}; after={:?}", rects(h));
        h.step();
        h.step();
        response
    }

    fn click(h: &mut Headless, id: &str) {
        ask(h, "ui.clickWidget", json!({"id": id}));
    }

    /// Wheel the dialog in steps until the widget lies inside its window, settling after each step, as the
    /// import dialog's tests do. One wheel gesture of the dialog's height is not relied on to land.
    fn reveal(h: &mut Headless, id: &str) {
        for _ in 0..30 {
            let widget = h.app.widgets.iter().find(|(key, _)| key == id).unwrap_or_else(|| panic!("missing {id}")).1;
            let window = h.app.widgets.iter().find(|(key, _)| key == "dialog:window").unwrap().1;
            let dy = if widget.bottom() > window.bottom() - 30.0 {
                -300.0
            } else if widget.top() < window.top() + 30.0 {
                300.0
            } else {
                return;
            };
            ask(h, "ui.move", json!({"x": window.center().x, "y": window.center().y}));
            ask(h, "ui.scroll", json!({"dy": dy}));
            assert!(h.settle(T), "the dialog settles after a scroll step");
        }
        panic!("{id} could not be scrolled into its window");
    }

    fn choose_format(h: &mut Headless, key: &str) {
        click(h, "dropdown:exportFormat");
        click(h, &format!("exportFormat:{key}"));
    }

    fn edit(h: &mut Headless, id: &str, text: &str) {
        click(h, id);
        ask(h, "ui.key", json!({"key": "A", "cmd": true, "ctrl": true}));
        if text.is_empty() {
            // An empty text event inserts nothing; a real user clears the selected contents.
            ask(h, "ui.key", json!({"key": "Backspace"}));
        } else {
            ask(h, "ui.text", json!({"text": text}));
        }
        ask(h, "ui.key", json!({"key": "Enter"}));
    }

    fn opts(h: &Headless) -> &lightcraft_engine::export::ExportOptions {
        let Some(Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("export draft closed") };
        opts
    }

    fn preview(h: &Headless, text: &str) -> bool {
        h.view.accesskit.as_ref().is_some_and(|tree| {
            tree.nodes.iter().any(|(_, n)| {
                n.role() == egui::accesskit::Role::Image
                    && n.label().is_some_and(|label| label.starts_with("Watermark preview") && label.contains(text))
            })
        })
    }

    #[test]
    fn watermark_preview_follows_grid_order_when_selection_is_reversed() {
        let (mut h, writes) = fixture();
        let ids = h.app.session.visible()[..3].to_vec();
        h.app.session.execute("photo.setMeta", &json!({"ids":[ids[0].0], "caption":"First in grid"})).unwrap();
        h.app.session.execute("photo.setMeta", &json!({"ids":[ids[1].0], "caption":"First selected"})).unwrap();
        h.app.session.execute("library.select", &json!({"ids":[ids[1].0, ids[0].0]})).unwrap();
        let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog else { panic!("export draft closed") };
        opts.watermark = lightcraft_engine::export::ExportOptions::from_json(&json!({"watermark":{"text":"{caption}","photoTags":true}})).watermark;
        h.view.ctx.enable_accesskit();
        assert!(h.step_until(T, |h| preview(h, "First in grid") || preview(h, "First selected")));
        assert!(preview(&h, "First in grid"));
        h.app.session.execute("library.select", &json!({"ids":[ids[2].0, ids[1].0]})).unwrap();
        assert!(h.step_until(T, |h| preview(h, "First selected")));
        assert!(writes.lock().unwrap().is_empty());
    }

    #[test]
    fn watermark_preview_and_export_keep_only_the_rights_drawn_without_metadata() {
        use lightcraft_engine::export::ExportOptions;
        let (mut h, writes) = fixture();
        let Some(Dialog::Export { opts: draft, .. }) = &mut h.app.ui.dialog else { panic!("export draft closed") };
        *draft = ExportOptions::from_json(&json!({
            "format":"png", "metadata":"none", "watermark":{"text":"{copyright}","photoTags":true},
            "rights":{"copyright":"Studio notice", "creator":"Unused creator", "usageTerms":"Unused terms"}
        }));
        h.view.ctx.enable_accesskit();
        assert!(h.step_until(T, |h| preview(h, "Studio notice")));
        let params = super::export_dialog_params(opts(&h), true, &Resize::long_edge(16), 0);
        assert_eq!(params["rights"], json!({"copyright":"Studio notice"}));
        assert!(ExportOptions::from_params(&params).is_ok());
        assert!(writes.lock().unwrap().is_empty());
    }

    #[test]
    fn watermark_preview_uses_the_exported_album_photo_and_keeps_the_template() {
        let (mut h, writes) = fixture();
        let selected = h.app.session.selected();
        let other = h.app.session.visible().iter().copied().find(|id| !selected.contains(id)).unwrap();
        h.app.session.execute("photo.setMeta", &json!({"ids":[other.0], "caption":"Evening rehearsal"})).unwrap();
        let Some(Dialog::Export { opts, photos, .. }) = &mut h.app.ui.dialog else { panic!("export draft closed") };
        *photos = Some((1, vec![other]));
        opts.watermark = Some(lightcraft_engine::export::Watermark { text: "{caption}".into(), photo_tags: true, ..Default::default() });
        h.view.ctx.enable_accesskit();
        assert!(h.step_until(T, |h| preview(h, "Evening rehearsal")));
        h.app.session.execute("photo.setMeta", &json!({"ids":[other.0], "caption":"First performance"})).unwrap();
        assert!(h.step_until(T, |h| preview(h, "First performance")));
        let Some(Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("export draft closed") };
        assert_eq!(opts.watermark.as_ref().unwrap().text, "{caption}");
        assert!(writes.lock().unwrap().is_empty());
    }

    #[test]
    fn watermark_picker_inserts_a_photo_tag_without_exporting_or_losing_the_prefix() {
        let (mut h, writes) = fixture();
        click(&mut h, "check:exportWatermark");
        // Loading the preview pushes the template into the scrollable part of the dialog.
        assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(id, _)| id == "image:exportWatermarkPreview")));
        h.settle(T);
        reveal(&mut h, "field:exportWmText");
        // The single-line edit helper commits with Enter, which here would insert a line break.
        click(&mut h, "field:exportWmText");
        ask(&mut h, "ui.key", json!({"key":"A", "cmd":true, "ctrl":true}));
        ask(&mut h, "ui.text", json!({"text":"Proof – "}));
        assert_eq!(opts(&h).watermark.as_ref().unwrap().text, "Proof – ");
        click(&mut h, "combo:exportWmTags");
        ask(&mut h, "ui.key", json!({"key":"Home"}));
        ask(&mut h, "ui.key", json!({"key":"Enter"}));
        assert_eq!(opts(&h).watermark.as_ref().unwrap().text, "Proof – {caption}");
        assert!(opts(&h).watermark.as_ref().unwrap().photo_tags);
        click(&mut h, "check:exportWmPhotoTags");
        assert!(!opts(&h).watermark.as_ref().unwrap().photo_tags);
        assert_eq!(opts(&h).watermark.as_ref().unwrap().text, "Proof – {caption}");
        assert!(writes.lock().unwrap().is_empty());
    }

    #[test]
    fn sdk_export_format_and_cancel_are_draft_only() {
        let (mut h, writes) = fixture();
        let ids = h.app.session.selected();
        let undo = h.app.session.undo.len();
        let revision = h.app.session.catalog.revision;
        let last = h.app.session.last_export.clone();
        choose_format(&mut h, "tiff");
        assert_eq!(opts(&h).format, ExportFormat::Tiff);
        click(&mut h, "button:exportBitDepth-2");
        assert_eq!(opts(&h).bit_depth, Some(32));
        choose_format(&mut h, "png");
        assert_eq!(opts(&h).format, ExportFormat::Png);
        assert_eq!(opts(&h).bit_depth, Some(8), "new format starts at its own default");
        edit(&mut h, "field:exportSubfolder", "Proofs");
        assert_eq!(opts(&h).subfolder, "Proofs");
        click(&mut h, "button:dialogCancel");
        assert!(h.app.ui.dialog.is_none());
        assert!(h.app.export.is_none());
        assert!(writes.lock().unwrap().is_empty());
        assert_eq!(h.app.session.last_export, last);
        assert_eq!(h.app.session.selected(), ids);
        assert_eq!(h.app.session.catalog.revision, revision);
        assert_eq!(h.app.session.undo.len(), undo);
        h.settle(T);
    }

    #[test]
    fn sdk_export_folder_picker_cancel_then_choice_and_mode_roundtrip() {
        let (mut h, writes) = fixture();
        let calls = Arc::new(AtomicUsize::new(0));
        let picked = calls.clone();
        h.app.services.pick_folder =
            Some(Box::new(move || (picked.fetch_add(1, Ordering::SeqCst) > 0).then(|| "/lc-sdk-export-fixture/chosen".into())));
        h.settle(T);
        click(&mut h, "button:exportChooseFolder");
        let dir = |h: &Headless| match &h.app.ui.dialog {
            Some(Dialog::Export { dir, .. }) => dir.clone(),
            _ => panic!("no draft"),
        };
        assert_eq!(dir(&h), "/lc-sdk-export-fixture");
        click(&mut h, "button:exportChooseFolder");
        assert_eq!(dir(&h), "/lc-sdk-export-fixture/chosen");
        click(&mut h, "button:exportDestinationMode-1");
        assert_eq!(opts(&h).destination_mode, DestinationMode::SameAsOriginal);
        assert!(!h.app.widgets.iter().any(|(id, _)| id == "field:exportFolder"));
        click(&mut h, "button:exportDestinationMode-0");
        assert_eq!(opts(&h).destination_mode, DestinationMode::SpecificFolder);
        assert_eq!(dir(&h), "/lc-sdk-export-fixture/chosen");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(writes.lock().unwrap().is_empty());
        click(&mut h, "button:dialogCancel");
        h.settle(T);
    }

    #[test]
    fn sdk_export_keyboard_settings_and_exact_pixels_never_start() {
        let (mut h, writes) = fixture();
        let undo = h.app.session.undo.len();
        choose_format(&mut h, "jpeg");
        assert_eq!(opts(&h).format, ExportFormat::Jpeg);
        // Reach the actual SDK dropdown through Tab, not a direct focus request.
        let opener = crate::control::widget_hit(&h.app, "dropdown:exportFormat").expect("real Format dropdown hit");
        let mut visited = Vec::new();
        for _ in 0..48 {
            ask(&mut h, "ui.key", json!({"key": "Tab"}));
            let focused = craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|record| record.stop.id);
            visited.push(focused);
            if focused == Some(opener.id) {
                break;
            }
        }
        assert_eq!(visited.last(), Some(&Some(opener.id)), "Tab must reach Format, visited {visited:?}");
        ask(&mut h, "ui.key", json!({"key": "Enter"}));
        assert!(crate::control::widget_hit(&h.app, "exportFormat:png").is_some(), "Enter opens the Format menu");
        ask(&mut h, "ui.key", json!({"key": "Home"}));
        ask(&mut h, "ui.key", json!({"key": "ArrowDown"}));
        ask(&mut h, "ui.key", json!({"key": "Space"}));
        assert_eq!(opts(&h).format, ExportFormat::Png, "roving menu keyboard selection");
        assert!(!crate::dialogs::popup_open(&h.view.ctx), "Space closes the Format menu");
        assert_eq!(craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|record| record.stop.id), Some(opener.id));
        edit(&mut h, "sliderValue:export.sizePx", "3000");
        let Some(Dialog::Export { resize, .. }) = &h.app.ui.dialog else { panic!("no draft") };
        assert_eq!(resize.value, 3000.0, "no snapping to multiples of sixteen");
        click(&mut h, "combo:exportResizeMode");
        ask(&mut h, "ui.key", json!({"key": "Home"}));
        for _ in 0..4 {
            ask(&mut h, "ui.key", json!({"key": "ArrowDown"}));
        }
        ask(&mut h, "ui.key", json!({"key": "Enter"}));
        edit(&mut h, "sliderValue:export.sizeW", "1080");
        edit(&mut h, "sliderValue:export.sizeH", "1350");
        let Some(Dialog::Export { resize, .. }) = &h.app.ui.dialog else { panic!("no draft") };
        assert_eq!((resize.value, resize.height), (1080.0, 1350));
        assert!(h.app.export.is_none(), "Enter in settings is not Start");
        assert!(writes.lock().unwrap().is_empty());
        assert_eq!(h.app.session.undo.len(), undo);
        ask(&mut h, "ui.key", json!({"key": "Escape"}));
        assert!(h.app.ui.dialog.is_none(), "Escape keeps existing cancel semantics");
        h.settle(T);
    }

    #[test]
    fn sdk_export_start_uses_selected_batch_format_and_destination() {
        let (mut h, writes) = fixture();
        let ids: Vec<_> = h.app.session.visible_cloned().iter().take(2).map(|id| id.0).collect();
        assert_eq!(ids.len(), 2);
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": ids}}));
        let undo = h.app.session.undo.len();
        let revision = h.app.session.catalog.revision;
        choose_format(&mut h, "png");
        edit(&mut h, "field:exportSubfolder", "Proofs");
        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_none(), "Start accepted the draft");
        assert!(h.app.export.is_some() || h.app.last_export_result.is_some());
        assert!(h.step_until(T, |h| h.app.export.is_none()), "batch finishes");
        let written = writes.lock().unwrap();
        assert_eq!(written.len(), 2);
        for (path, bytes) in written.iter() {
            assert!(path.starts_with("/lc-sdk-export-fixture/Proofs/"), "{path}");
            assert!(path.ends_with(".png"), "{path}");
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "real PNG bytes, not a mocked render");
        }
        assert_eq!(h.app.session.undo.len(), undo);
        assert_eq!(h.app.session.catalog.revision, revision);
        assert_eq!(h.app.session.selected().iter().map(|id| id.0).collect::<Vec<_>>(), ids);
        assert_eq!(h.app.session.last_export.as_ref().unwrap()["format"], "png");
        drop(written);
        h.settle(T);
    }

    #[test]
    fn sdk_export_engine_refusal_keeps_empty_destination_and_writes_nothing() {
        let (mut h, writes) = fixture();
        edit(&mut h, "field:exportFolder", "");
        let Some(Dialog::Export { dir, .. }) = &h.app.ui.dialog else { panic!("draft closed while editing") };
        assert!(dir.is_empty(), "clear must actually remove the destination before checking engine refusal");
        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_some(), "missing destination remains correctable");
        assert!(h.app.export.is_none());
        assert!(writes.lock().unwrap().is_empty());
        assert!(h.app.session.last_export.is_none());
        edit(&mut h, "field:exportFolder", "/lc-sdk-export-fixture/corrected");
        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_none());
        assert!(h.step_until(T, |h| h.app.export.is_none()));
        let written = writes.lock().unwrap();
        assert!(!written.is_empty(), "corrected draft starts normally");
        assert!(written.iter().all(|(path, _)| path.starts_with("/lc-sdk-export-fixture/corrected/")));
        drop(written);
        h.settle(T);
    }

    /// Issue #7062: a raw shown only from its embedded JPEG isn't exported until its checkbox is turned on, alone or in
    /// a batch, and the choice is for that one export: the next one, with the same settings, starts without it,
    /// also Export with Previous.
    #[test]
    fn a_preview_only_raw_is_exported_only_when_the_checkbox_is_on() {
        let (mut h, writes) = fixture();
        let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(2).collect();
        let p = h.app.session.catalog.photo(ids[1]).unwrap().clone();
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0, ids[1].0]}}));
        h.settle(T);
        let shown = |h: &Headless, id: &str| h.app.widgets.iter().any(|(key, _)| key == id);
        assert!(!shown(&h, "check:exportAllowPreviewOnly"), "nothing to ask about photos that are developed from their own data");
        let preview_only = |h: &mut Headless, id: lightcraft_catalog::PhotoId, file: &str| {
            let p = h.app.session.catalog.photo(id).unwrap().clone();
            let op = lightcraft_catalog::Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: Some(file.into()),
                preview_only: Some("Nikon High Efficiency NEF".into()),
                preview_checked: lightcraft_catalog::APP_VERSION.into(),
            };
            h.app.session.catalog.apply(op).unwrap();
        };
        preview_only(&mut h, ids[1], "a");
        h.settle(T);
        assert!(shown(&h, "notice:previewOnly:export") && !opts(&h).allow_preview_only);

        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_some(), "the refused export leaves the dialog open, to choose");
        assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains(&p.file_name)), "{:?}", h.app.ui.toast);
        assert!(h.app.export.is_none() && writes.lock().unwrap().is_empty() && h.app.session.last_export.is_none());

        let refused = h.request("ui.dialog.confirm", json!({}), T);
        assert!(!refused["error"].is_null() && h.app.ui.dialog.is_some(), "over the control channel too: {refused}");

        click(&mut h, "check:exportAllowPreviewOnly");
        assert!(opts(&h).allow_preview_only);
        // the permission is for this photo: with another one beside it the question is asked again
        preview_only(&mut h, ids[0], "b");
        h.settle(T);
        assert!(!opts(&h).allow_preview_only);
        click(&mut h, "check:exportAllowPreviewOnly");
        // and for the files it was asked about: not for another one put in place of one of them and read
        preview_only(&mut h, ids[1], "c");
        let refused = h.request("ui.dialog.confirm", json!({}), T);
        assert!(!refused["error"].is_null() && h.app.ui.dialog.is_some(), "{refused}");
        h.settle(T);
        assert!(!opts(&h).allow_preview_only);
        click(&mut h, "check:exportAllowPreviewOnly");
        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_none());
        assert!(h.step_until(T, |h| h.app.export.is_none()));
        assert_eq!(writes.lock().unwrap().len(), 2);

        // (a folder that exists, so that the command doesn't ask for another one; the writer is in memory)
        h.app.session.last_export.as_mut().unwrap()["dir"] = json!(std::env::temp_dir().to_string_lossy());
        let refused = h.request("engine.execute", json!({"command": "app.exportPrevious", "params": {}}), T);
        assert!(refused["error"].to_string().contains(&p.file_name), "{refused}");
        ask(&mut h, "engine.execute", json!({"command": "dialog.export", "params": {}}));
        assert!(!opts(&h).allow_preview_only);
        assert_eq!(writes.lock().unwrap().len(), 2);
        h.settle(T);
    }

    /// A CR3 without raw data LightCraft can read: only its embedded `w` × `h` JPEG.
    fn cr3_with_preview(w: u16, h: u16) -> Vec<u8> {
        use lightcraft_codecs::{ChromaSubsampling, EncodeImage, Samples, encode_jpeg};
        let px: Vec<u8> = (0..u32::from(w) * u32::from(h)).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
        let jpeg = encode_jpeg(&EncodeImage::new(w.into(), h.into(), 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &Default::default()).unwrap();
        let mut b = b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec();
        b.extend_from_slice(&((24 + jpeg.len()) as u32).to_be_bytes());
        b.extend_from_slice(b"PRVW\0\0\0\0\0\x01");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(b"\0\x01");
        b.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
        b.extend_from_slice(&jpeg);
        b
    }

    /// A library of two raws that have only their embedded JPEG: one listed as such, and one it takes for a raw that can be
    /// decoded.
    fn named_and_unlisted(dir: &std::path::Path) -> (lightcraft_engine::Session, [lightcraft_catalog::PhotoId; 2]) {
        let mut session = lightcraft_engine::Session::new().with_fs();
        let mut import = |name: &str, width: u16| {
            let path = dir.join(name);
            std::fs::write(&path, cr3_with_preview(width, 64)).unwrap();
            let r = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
            lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap())
        };
        let (named, unlisted) = (import("named.cr3", 96), import("unlisted.cr3", 80));
        let p = session.catalog.photo(unlisted).unwrap().clone();
        let op = lightcraft_catalog::Op::SetContent {
            id: unlisted,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: None,
            preview_checked: String::new(),
        };
        session.catalog.apply(op).unwrap();
        (session, [named, unlisted])
    }

    /// One of a few files of the same size and dates, which differ in a byte outside the picture: each can be exported.
    fn write_one_of(path: &std::path::Path, last: u8) {
        let mut raw = cr3_with_preview(96, 64);
        raw.extend_from_slice(b"\0\0\0\x0cmdat\0\0\0");
        raw.push(last);
        std::fs::write(path, raw).unwrap();
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    /// The Export dialog for the raw at `path`, of which the library has no hash.
    fn fixture_without_a_hash(path: &std::path::Path) -> (Headless, Writes) {
        let mut session = lightcraft_engine::Session::new().with_fs();
        let r = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let p = session.catalog.photo(id).unwrap().clone();
        assert!(p.preview_only.is_some());
        let op = lightcraft_catalog::Op::SetContent {
            id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: None,
            preview_only: p.preview_only.clone(),
            preview_checked: lightcraft_catalog::APP_VERSION.into(),
        };
        session.catalog.apply(op).unwrap();
        let (mut h, writes) = fixture_of(session);
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}));
        h.settle(T);
        (h, writes)
    }

    /// The library may have no hash of a raw's file (a Lightroom import reads its headers only). The permission is for the
    /// file there when the checkbox is turned on: another one of the same size and dates, put at its place or written into
    /// it before the export is confirmed, isn't exported.
    #[test]
    fn a_file_replaced_after_the_checkbox_is_turned_on_is_not_exported() {
        for replaced in [None, Some("another file"), Some("written into")] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("headers.cr3");
            write_one_of(&path, 0);
            let (mut h, writes) = fixture_without_a_hash(&path);
            click(&mut h, "check:exportAllowPreviewOnly");
            assert!(h.settle(T) && opts(&h).allow_preview_only);
            // (as if confirmed before the worker had looked at the file: it has to wait)
            let noted = h.app.caches.export_preview_only_files.replace(Arc::default());
            let early = h.request("ui.dialog.confirm", json!({}), T);
            assert!(!early["error"].is_null() && h.app.ui.dialog.is_some(), "{early}");
            h.app.caches.export_preview_only_files = noted;
            match replaced {
                Some("another file") => {
                    std::fs::rename(&path, dir.path().join("aside.cr3")).unwrap();
                    write_one_of(&path, 1);
                }
                Some(_) => write_one_of(&path, 1),
                None => {}
            }
            click(&mut h, "button:dialogOk");
            assert!(h.app.ui.dialog.is_none(), "{:?}", h.app.ui.toast);
            assert!(h.step_until(T, |h| h.app.export.is_none()));
            let result = h.app.last_export_result.clone().unwrap();
            assert_eq!(writes.lock().unwrap().len(), usize::from(replaced.is_none()), "{replaced:?}: {result}");
            assert_eq!(result["files"][0]["error"].is_string(), replaced.is_some(), "{replaced:?}: {result}");
        }
    }

    /// Reload from Disk of a file replaced by another of the same size and date can change nothing in a library that has no
    /// hash of it. The permission was for the file before: it is asked for again, and then holds for the new one.
    #[test]
    fn a_reloaded_file_is_asked_about_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("headers.cr3");
        write_one_of(&path, 0);
        let (mut h, writes) = fixture_without_a_hash(&path);
        // (as a Lightroom import leaves it: a reload that finds the same size and date gives it no hash)
        let mut p = (**h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap()).clone();
        let id = h.app.session.catalog.alloc_photo_id();
        p.id = id;
        let lightcraft_catalog::Source::File { path: file } = p.source.clone() else { panic!("a file") };
        let modified = Duration::from_secs(1_700_000_000);
        p.header_probe_source = Some(Box::new(lightcraft_catalog::HeaderProbeSource { path: file, modified }));
        h.app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}));
        h.settle(T);
        click(&mut h, "check:exportAllowPreviewOnly");
        assert!(h.settle(T) && opts(&h).allow_preview_only);

        std::fs::rename(&path, dir.path().join("aside.cr3")).unwrap();
        write_one_of(&path, 1);
        h.app.run("photo.reload", json!({"ids": [id.0]})).unwrap();
        assert!(h.settle(T));
        assert!(h.app.session.catalog.photo(id).unwrap().content_hash.is_none(), "the library can't tell the files apart");
        assert!(!opts(&h).allow_preview_only);

        click(&mut h, "check:exportAllowPreviewOnly");
        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_none(), "{:?}", h.app.ui.toast);
        assert!(h.step_until(T, |h| h.app.export.is_none()));
        assert_eq!(writes.lock().unwrap().len(), 1, "{:?}", h.app.last_export_result);
    }

    /// The look at the files can read whole raws, also after the dialog is closed: the activity stack lists it meanwhile.
    #[test]
    fn looking_at_the_files_shows_in_the_activity_stack() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("headers.cr3");
        write_one_of(&path, 0);
        let (mut h, _) = fixture_without_a_hash(&path);
        let listed = |h: &Headless| h.app.session.activity.list().iter().any(|t| t.kind == "fileCheck");
        assert!(!listed(&h));
        let (ctx, found) = (h.view.ctx.clone(), h.app.caches.export_preview_only_asked.1.clone());
        super::note_preview_only_files(&mut h.app, &ctx, &found);
        assert!(listed(&h));
        // (closed without a click: the dialog changes its height when the worker ends, which can move the button away)
        h.app.ui.dialog = None;
        assert!(h.settle(T) && !listed(&h));
    }

    /// The checkbox can't be turned on before the worker has looked at the file, and says so: a click doesn't count for
    /// another file put at its place before the worker opens it. A dialog opened later looks again.
    #[test]
    fn the_checkbox_waits_until_the_file_has_been_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("headers.cr3");
        write_one_of(&path, 0);
        let (mut h, writes) = fixture_without_a_hash(&path);
        h.view.ctx.enable_accesskit();
        // (the worker is played here: it has not opened the file yet)
        let looked: Arc<std::sync::OnceLock<_>> = Arc::default();
        h.app.caches.export_preview_only_files = Some(looked.clone());
        let checking = |h: &Headless| {
            h.view.accesskit.as_ref().is_some_and(|tree| {
                tree.nodes.iter().any(|(_, node)| {
                    node.value().or_else(|| node.label()) == Some("Checking original files…") && node.live() == Some(egui::accesskit::Live::Polite)
                })
            })
        };
        assert!(h.step_until(T, checking), "it is announced");
        h.request("ui.clickWidget", json!({"id": "check:exportAllowPreviewOnly"}), T);
        assert!(!opts(&h).allow_preview_only, "too early");

        let replace = |last: u8| {
            std::fs::rename(&path, dir.path().join(format!("aside{last}.cr3"))).unwrap();
            write_one_of(&path, last);
        };
        replace(1);
        looked.set(lightcraft_engine::export::allowed_files(&h.app.caches.export_preview_only_asked.1.unhashed)).unwrap();
        h.settle(T);
        assert!(!checking(&h) && !opts(&h).allow_preview_only, "the click before doesn't count for the file found");
        let refused = h.request("ui.dialog.confirm", json!({}), T);
        assert!(!refused["error"].is_null() && writes.lock().unwrap().is_empty(), "{refused}");

        click(&mut h, "button:dialogCancel");
        replace(2);
        ask(&mut h, "engine.execute", json!({"command": "dialog.export", "params": {}}));
        h.settle(T);
        let now = h.app.caches.export_preview_only_files.as_ref().and_then(|files| files.get());
        assert!(now.is_some() && now != looked.get(), "the dialog looked at the file there now");
        click(&mut h, "check:exportAllowPreviewOnly");
        assert!(opts(&h).allow_preview_only);
    }

    /// The checkbox by keyboard, and as a screen reader is told about it.
    #[test]
    fn the_question_about_embedded_previews_is_answered_by_keyboard() {
        use egui::accesskit::{Node, Role, Toggled};
        let (mut h, _) = fixture();
        let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap().clone();
        let op = lightcraft_catalog::Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("Nikon High Efficiency NEF".into()),
            preview_checked: lightcraft_catalog::APP_VERSION.into(),
        };
        h.app.session.catalog.apply(op).unwrap();
        h.view.ctx.enable_accesskit();
        h.settle(T);
        // whether it has the focus, and its state
        let checkbox = |h: &Headless| {
            let host = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
            let tree = host.update();
            let named = |n: &Node| n.role() == Role::CheckBox && n.label() == Some(super::ALLOW_PREVIEW_ONLY_LABEL);
            let (id, node) = tree.nodes.iter().find(|(_, n)| named(n)).expect("a checkbox of that name");
            (tree.focus == *id, node.toggled())
        };
        for _ in 0..120 {
            if checkbox(&h).0 {
                break;
            }
            ask(&mut h, "ui.key", json!({"key": "Tab"}));
        }
        assert_eq!(checkbox(&h), (true, Some(Toggled::False)), "Tab reaches it");
        for (on, state) in [(true, Toggled::True), (false, Toggled::False)] {
            ask(&mut h, "ui.key", json!({"key": "Space"}));
            assert_eq!((opts(&h).allow_preview_only, checkbox(&h)), (on, (true, Some(state))));
        }
        assert!(h.app.ui.dialog.is_some() && h.app.export.is_none(), "Space answers the question and starts nothing");
    }

    /// The dialog's permission is for the photos it names: another raw of the batch that turns out to have only its
    /// embedded JPEG while it is exported fails, and the photo that was asked about is written.
    #[test]
    fn a_raw_the_dialog_did_not_name_takes_no_permission_from_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let (session, [named, unlisted]) = named_and_unlisted(dir.path());
        let (mut h, writes) = fixture_of(session);
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [named.0, unlisted.0]}}));
        h.settle(T);
        click(&mut h, "check:exportAllowPreviewOnly");
        click(&mut h, "button:dialogOk");
        assert!(h.app.ui.dialog.is_none(), "{:?}", h.app.ui.toast);
        assert!(h.step_until(T, |h| h.app.export.is_none()));

        let written: Vec<_> = writes.lock().unwrap().iter().map(|(path, _)| path.clone()).collect();
        assert!(written.len() == 1 && written[0].contains("named"), "{written:?}");
        let result = h.app.last_export_result.clone().unwrap();
        let failed: Vec<_> = result["files"].as_array().unwrap().iter().filter(|f| f["error"].is_string()).collect();
        assert!(failed.len() == 1 && failed[0]["photo"] == json!(unlisted.0), "{result}");
    }

    /// On a window too short for the dialog the question stays where the export starts, however the settings are scrolled.
    #[test]
    fn the_question_about_embedded_previews_stays_in_view_on_a_short_window() {
        let (mut h, _) = fixture();
        let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap().clone();
        let op = lightcraft_catalog::Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("Nikon High Efficiency NEF".into()),
            preview_checked: lightcraft_catalog::APP_VERSION.into(),
        };
        h.app.session.catalog.apply(op).unwrap();
        h.size = egui::vec2(1000.0, 520.0);
        h.settle(T);
        let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(key, _)| key == id).unwrap_or_else(|| panic!("missing {id}")).1;
        let first = rect(&h, "combo:exportPreset");
        for scroll in [0.0, -2000.0] {
            let at = rect(&h, "dialog:body").center();
            ask(&mut h, "ui.move", json!({"x": at.x, "y": at.y}));
            ask(&mut h, "ui.scroll", json!({"dy": scroll}));
            h.settle(T);
            let (body, ok) = (rect(&h, "dialog:body"), rect(&h, "button:dialogOk"));
            for id in ["notice:previewOnly:export", "check:exportAllowPreviewOnly"] {
                let shown = rect(&h, id);
                assert!(body.expand(1.0).contains_rect(shown) && shown.bottom() <= ok.top(), "{id} {shown:?} in {body:?}, after {scroll}");
            }
        }
        assert!(rect(&h, "combo:exportPreset").top() < first.top(), "the settings scrolled");
    }

    /// Copy Active Photo beside that checkbox: the permission is for the photos the dialog names, and the active one can
    /// be outside the selection it exports.
    #[test]
    fn copy_active_photo_takes_no_permission_given_for_another_photo() {
        let (mut h, _) = fixture();
        let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(2).collect();
        for &id in &ids {
            let p = h.app.session.catalog.photo(id).unwrap().clone();
            let op = lightcraft_catalog::Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: p.content_hash.clone(),
                preview_only: Some("Nikon High Efficiency NEF".into()),
                preview_checked: lightcraft_catalog::APP_VERSION.into(),
            };
            h.app.session.catalog.apply(op).unwrap();
        }
        for (active, copied) in [(ids[1], false), (ids[0], true)] {
            ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0], "active": active.0}}));
            assert_eq!((h.app.session.selected(), h.app.session.active()), (vec![ids[0]], Some(active)));
            h.settle(T);
            if !opts(&h).allow_preview_only {
                click(&mut h, "check:exportAllowPreviewOnly");
            }
            assert!(opts(&h).allow_preview_only);
            h.app.ui.toast = None;
            click(&mut h, "button:exportClipboard");
            h.settle(T);
            assert_eq!(h.view.clipboard_image.take().is_some(), copied, "{:?}", h.app.ui.toast);
        }
    }

    /// Copy Active Photo of a raw that turns out to have only its embedded JPEG while it is rendered: the dialog didn't ask
    /// about it, so it isn't copied. The command by itself copies the photo as it is shown.
    #[test]
    fn copy_active_photo_takes_no_permission_for_a_raw_the_dialog_did_not_name() {
        let dir = tempfile::tempdir().unwrap();
        let (session, [named, unlisted]) = named_and_unlisted(dir.path());
        let (mut h, _) = fixture_of(session);
        let params = json!({"ids": [named.0, unlisted.0], "active": unlisted.0});
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": params}));
        assert_eq!(h.app.session.active(), Some(unlisted));
        h.settle(T);
        click(&mut h, "check:exportAllowPreviewOnly");
        assert!(opts(&h).allow_preview_only);
        let copied = |h: &mut Headless| {
            assert!(h.step_until(T, |h| !crate::export_task::is_copying(&h.app)), "the copy ends");
            h.settle(T);
            let copy = h.app.clipboard_photo.take().expect("a copy was started");
            (copy["status"].clone(), h.view.clipboard_image.take().is_some())
        };
        click(&mut h, "button:exportClipboard");
        assert_eq!(copied(&mut h), (json!("failed"), false), "{:?}", h.app.ui.toast);
        h.app.run("app.copyPhoto", json!({})).unwrap();
        assert_eq!(copied(&mut h), (json!("sent"), true), "{:?}", h.app.ui.toast);
    }

    /// `app.export {id}` sent straight to the app exports that photo, not the selected one, and a list beside it wins.
    /// The next Export with Previous is of the selection again.
    #[test]
    fn an_export_command_with_an_id_takes_that_photo() {
        let (mut h, writes) = fixture();
        click(&mut h, "button:dialogCancel");
        let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(2).collect();
        let p = h.app.session.catalog.photo(ids[1]).unwrap().clone();
        // (the refusal names the photo the export is of)
        let op = lightcraft_catalog::Op::SetContent {
            id: ids[1],
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: Some("Nikon High Efficiency NEF".into()),
            preview_checked: lightcraft_catalog::APP_VERSION.into(),
        };
        h.app.session.catalog.apply(op).unwrap();
        let dir = std::env::temp_dir().to_string_lossy().into_owned();
        let export = |h: &mut Headless, selected: usize, photos: Value| {
            ask(h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[selected].0]}}));
            // (the fixture only has the writer of background exports)
            let mut params = json!({"dir": dir, "longEdge": 16, "background": true});
            params.as_object_mut().unwrap().extend(photos.as_object().unwrap().clone());
            h.request("engine.execute", json!({"command": "app.export", "params": params}), T)
        };
        let (plain, preview) = (ids[0].0, ids[1].0);
        for photos in [json!({"id": preview}), json!({"id": plain, "ids": [preview]})] {
            let refused = export(&mut h, 0, photos.clone());
            assert!(refused["error"].to_string().contains(&p.file_name), "{photos}: {refused}");
        }
        assert!(writes.lock().unwrap().is_empty());
        let exported = export(&mut h, 1, json!({"id": plain}));
        assert_eq!(exported["ok"], true, "{exported}");
        assert!(h.settle(T), "the export ends");
        assert_eq!(writes.lock().unwrap().len(), 1);
        let previous = h.request("engine.execute", json!({"command": "app.exportPrevious", "params": {}}), T);
        assert!(previous["error"].to_string().contains(&p.file_name), "{previous}");
    }

    /// Measuring the dialog for other photos before drawing it for them doesn't use up the question.
    #[test]
    fn a_measuring_pass_does_not_carry_the_permission_over_to_other_photos() {
        let (mut h, _) = fixture();
        let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(2).collect();
        for &id in &ids {
            let p = h.app.session.catalog.photo(id).unwrap().clone();
            let op = lightcraft_catalog::Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: p.content_hash.clone(),
                preview_only: Some("Nikon High Efficiency NEF".into()),
                preview_checked: lightcraft_catalog::APP_VERSION.into(),
            };
            h.app.session.catalog.apply(op).unwrap();
        }
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0]}}));
        h.settle(T);
        click(&mut h, "check:exportAllowPreviewOnly");
        assert!(opts(&h).allow_preview_only);

        // (straight on the session: no frame is drawn in between)
        h.app.session.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
        let mut draft = h.app.ui.dialog.clone().unwrap();
        let view = HeadlessView::new();
        h.app.install_framework(&view.ctx);
        let input = HeadlessView::raw_input(egui::vec2(1000.0, 1400.0), 1.0, 0.0, vec![]);
        let app = &mut h.app;
        let mut rendered = view.ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            let tokens = crate::theme::Tokens::get(&ctx);
            let mut sizing = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
            craft::ui::runtime::measure::run(&ctx, || super::super::export_body(app, &mut sizing, &tokens, &mut draft));
        });
        rendered.textures_delta.clear();
        h.settle(T);
        assert_eq!(h.app.session.selected(), vec![ids[1]]);
        assert!(!opts(&h).allow_preview_only);
    }

    #[test]
    fn sdk_export_pointer_choice_then_single_escape_cancels_without_writes() {
        for id in ["exportFormat:png", "check:exportHdr"] {
            let (mut h, writes) = fixture();
            let undo = h.app.session.undo.len();
            let selected = h.app.session.selected();
            let last_export = h.app.session.last_export.clone();
            if id == "exportFormat:png" {
                choose_format(&mut h, "png");
                assert_eq!(opts(&h).format, ExportFormat::Png);
            } else {
                let before = opts(&h).hdr;
                click(&mut h, id);
                assert_ne!(opts(&h).hdr, before);
            }
            assert!(h.app.ui.dialog.is_some());
            ask(&mut h, "ui.key", json!({"key": "Escape"}));
            assert!(h.app.ui.dialog.is_none(), "single Escape after pointer pick of {id}");
            assert!(h.app.export.is_none());
            assert!(writes.lock().unwrap().is_empty());
            assert_eq!(h.app.session.last_export, last_export);
            assert_eq!(h.app.session.selected(), selected);
            assert_eq!(h.app.session.undo.len(), undo);
            h.settle(T);
        }
    }

    #[test]
    fn sdk_export_filename_typing_keeps_focus_across_frames_and_measure() {
        let (mut h, writes) = fixture();
        if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
            opts.naming.clear();
        }
        h.settle(T);
        let naming_id = egui::Id::unique("export-naming");
        click(&mut h, "field:exportNaming");
        for (character, expected) in [("a", "a"), ("b", "ab"), ("c", "abc")] {
            ask(&mut h, "ui.text", json!({"text": character}));
            assert_eq!(opts(&h).naming, expected);
            assert!(h.view.ctx.memory(|memory| memory.has_focus(naming_id)), "lost focus after {expected}");
            h.step();
        }
        click(&mut h, "button:dialogCancel");
        assert!(h.app.export.is_none());
        assert!(writes.lock().unwrap().is_empty());
        h.settle(T);
    }

    #[test]
    fn sdk_export_measure_pass_preserves_draft_and_skips_picker_and_writer() {
        let writes: Writes = Arc::default();
        let picked = Arc::new(AtomicUsize::new(0));
        let count = picked.clone();
        let output = writes.clone();
        let services = Services {
            pick_folder: Some(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Some("/must-not-be-picked".into())
            })),
            write_shared: Some(Arc::new(move |path, bytes| {
                output.lock().unwrap().push((path.into(), bytes.to_vec()));
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
        let view = HeadlessView::new();
        app.install_framework(&view.ctx);
        let mut draft = Dialog::Export {
            opts: Default::default(),
            full_size: false,
            resize: Resize::long_edge(1080),
            preset_name: "Untouched".into(),
            limit_kb: 0,
            dir: "/fixture/unchanged".into(),
            photos: None,
        };
        let before = draft.clone();
        let undo = app.session.undo.len();
        let input = HeadlessView::raw_input(egui::vec2(1000.0, 1400.0), 1.0, 0.0, vec![]);
        let mut rendered = view.ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            let tokens = crate::theme::Tokens::get(&ctx);
            let naming_id = egui::Id::unique("export-naming");
            ctx.memory_mut(|memory| memory.request_focus(naming_id));
            let mut sizing = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()).sizing_pass().invisible());
            craft::ui::runtime::measure::run(&ctx, || super::super::export_body(&mut app, &mut sizing, &tokens, &mut draft));
            assert!(ctx.memory(|memory| memory.has_focus(naming_id)), "measure must not ignore the real template field's focus");
        });
        rendered.textures_delta.clear();
        assert_eq!(draft, before);
        assert_eq!(picked.load(Ordering::SeqCst), 0);
        assert!(writes.lock().unwrap().is_empty());
        assert!(app.export.is_none());
        assert!(app.session.last_export.is_none());
        assert_eq!(app.session.undo.len(), undo);
        assert!(crate::widgets::take_registry(&view.ctx).is_empty(), "measure must not publish interactive automation hits");
        // A real interaction after the speculative run still reaches the existing picker once.
        // Keep the same egui context so a measurement that consumed input/state cannot hide.
        let mut h = Headless::new(app, [1600.0, 1500.0], 1.0);
        h.view = view;
        h.app.ui.dialog = Some(before);
        h.settle(T);
        click(&mut h, "button:exportChooseFolder");
        assert_eq!(picked.load(Ordering::SeqCst), 1, "the first real picker click is not consumed by measure");
        let Some(Dialog::Export { dir, .. }) = &h.app.ui.dialog else { panic!("real draft closed") };
        assert_eq!(dir, "/must-not-be-picked");
        click(&mut h, "button:dialogCancel");
        assert!(writes.lock().unwrap().is_empty());
        h.settle(T);
    }
}
