use self::core::{check, choice_combo, num};
use super::{ControlSpec, LightcraftApp, Section, SettingsGroup, Tokens, Track};

mod core;
pub(crate) mod size_estimate;

/// Copy the active photo with the current draft. Leave the file export open and unchanged.
pub(super) fn copy_photo(app: &mut LightcraftApp, ctx: &egui::Context, dlg: &super::Dialog) {
    use lightcraft_engine::export::{ExportOptions, MetadataPolicy};

    let super::Dialog::Export { opts, full_size, resize, photos: None, .. } = dlg else { return };
    if !opts.format.is_rendered() {
        return;
    }
    // `app.copyPhoto` copies the photo as it is shown; this button stands beside the dialog's question, so it follows it.
    // The answer is for the photos the dialog names: the active one may be outside the selection
    let active: Vec<_> = app.session.active().into_iter().collect();
    let asked = preview_only_photos(app, None);
    let allow_preview_only = preview_only_allowed(app, opts, None) && active.iter().all(|id| asked.ids.contains(id));
    if let Err(e) = check_preview_only(&app.session.catalog, &active, &ExportOptions { allow_preview_only, ..opts.clone() }) {
        return app.toast_error(ctx, e);
    }
    let allowed: Result<Vec<_>, _> = active.iter().filter(|_| allow_preview_only).map(|id| preview_only_permission(app, &asked, *id)).collect();
    let allowed = match allowed {
        Ok(allowed) => allowed,
        Err(e) => return app.toast_error(ctx, e),
    };
    // The clipboard never receives file metadata, destinations or naming preferences.
    let pixels = ExportOptions { metadata: MetadataPolicy::None, ..opts.clone() };
    let mut params = export_dialog_params(&pixels, *full_size, resize, 0);
    if let Some(fields) = params.as_object_mut() {
        fields.retain(|key, _| crate::export_task::clipboard_option(key));
        // (a raw the check above knows nothing about can turn out to have only its embedded JPEG while it is rendered)
        fields.insert(lightcraft_engine::export::ALLOW_PREVIEW_ONLY.into(), allowed.into());
    }
    if let Err(e) = app.run("app.copyPhoto", params) {
        app.toast_error(ctx, e);
    }
}

/// How many watermark previews for `ctx` are still rendering on their worker threads. The headless
/// harness waits for them ([`crate::headless::Headless::busy`]): a render that lands after a test has
/// scrolled to a field moves every row under the preview, and the field is no longer where the test clicks.
/// Counted per context, so one harness's preview does not hold up another harness running in the same process.
pub(crate) fn previews_rendering(ctx: &egui::Context) -> bool {
    previews_counter(ctx).load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// The counter behind [`previews_rendering`], kept in `ctx`'s temporary data.
fn previews_counter(ctx: &egui::Context) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<std::sync::Arc<std::sync::atomic::AtomicUsize>>(egui::Id::unique("watermark-previews-rendering")).clone()
    })
}

/// One preview render on its worker, counted from the start of the render until the worker
/// ends. A thread that fails to start drops the closure unrun, which ends the count too.
struct PreviewRender(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl PreviewRender {
    fn start(ctx: &egui::Context) -> Self {
        let counter = previews_counter(ctx);
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for PreviewRender {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod preview_rendering_tests {
    use super::{PreviewRender, previews_rendering};

    #[test]
    fn a_preview_rendering_in_one_context_is_not_pending_work_in_another() {
        let (rendering_ctx, other_ctx) = (egui::Context::default(), egui::Context::default());
        let rendering = PreviewRender::start(&rendering_ctx);
        assert!(previews_rendering(&rendering_ctx), "the preview's own context sees its render");
        assert!(!previews_rendering(&other_ctx), "another context's harness is not held up by it");
        drop(rendering);
        assert!(!previews_rendering(&rendering_ctx), "the render is no longer pending once it ends");
    }
}

/// SDK export settings over the existing dialog draft. Measuring never mutates the live draft.
pub(super) fn export_body(app: &mut LightcraftApp, ui: &mut egui::Ui, tokens: &Tokens, dialog: &mut super::Dialog) {
    // The host already supplies the SDK theme mode in app::shell::prepare. This legacy
    // dialog owns its egui labelled rows; wrapping them in an SDK Stack supplies an
    // inherited `offered` width to each native child Ui and counts LABEL_W twice
    // (`layout::open_room` restores the parent's offered width). Keep one layout owner.
    // The controls themselves remain real SDK components, mounted in those row rects.
    let popup = craft::ui::runtime::overlay::top(ui.ctx())
        .and_then(|id| craft::ui::runtime::overlay::entry(ui.ctx(), id))
        .is_some_and(|entry| entry.rank == craft::ui::runtime::overlay::Rank::Popup);
    if popup && ui.is_enabled() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        crate::widgets::take_escape(ui.ctx());
    }
    let measuring = craft::ui::runtime::measure::active(ui.ctx());
    let mut draft = dialog.clone();
    core::body(app, ui, tokens, &mut draft);
    if !measuring {
        *dialog = draft;
    }
}

/// The Export dialog's watermark preview: the first exported photo, as wide as the dialog whatever
/// its shape, with the watermark drawn on it as the file will have it at size `resize` (`None` =
/// full size). On a worker thread, once per photo, catalog change and size step, the cached
/// thumbnail comes first (at once, a little soft) and then a render at the preview's own pixel size
/// replaces it. The watermark is redrawn on a copy only when it, the output size or the picture
/// changes, which is quick at this size, so the preview follows the sliders.
pub(super) fn watermark_preview(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    opts: &lightcraft_engine::export::ExportOptions,
    resize: Option<lightcraft_engine::export::Resize>,
    id: lightcraft_catalog::PhotoId,
) {
    use std::hash::{Hash, Hasher};
    // (pictures received so far: 1 the thumbnail, 2 the sharp render; the latest, or why none came)
    type Base = std::sync::Arc<std::sync::Mutex<(u8, Option<Result<lightcraft_raster::Rgba8, String>>)>>;
    type Shown = (u64, u8, lightcraft_engine::export::Watermark, usize, egui::TextureHandle);
    let t = Tokens::get(ui.ctx());
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return };
    let (base_id, shown_id) = (egui::Id::unique("export-wm-preview-base"), egui::Id::unique("export-wm-preview-shown"));
    // The measuring pass starts no render and draws nothing, but takes the room the real pass will: the picture
    // last shown, at this width, or a line of text while none has come. Without it the rows under the preview
    // ran past the end of the dialog's scroll (#5663).
    if craft::ui::runtime::measure::active(ui.ctx()) {
        let width = ui.available_width();
        let height = match ui.ctx().data(|d| d.get_temp::<Shown>(shown_id)) {
            Some((.., tex)) => tex.size_vec2().y * width / tex.size_vec2().x.max(1.0),
            None => ui.text_style_height(&egui::TextStyle::Body),
        };
        ui.allocate_space(egui::vec2(width, height));
        return;
    }
    let Some(mut wm) = opts.watermark.clone() else { return };
    wm.expand_text(&photo, opts.rights.as_deref());
    let label = if !wm.image.trim().is_empty() {
        crate::i18n::tr("Watermark preview with graphic").to_owned()
    } else if wm.text.trim().is_empty() {
        crate::i18n::tr("Watermark preview without text for this photo").to_owned()
    } else {
        crate::i18n::tr_format!("Watermark preview with “{}”", wm.text.trim())
    };
    let (out_w, out_h) = lightcraft_engine::export::output_size(&photo, &lightcraft_engine::export::ExportOptions { resize, ..Default::default() });
    let export_short = out_w.min(out_h);
    // pixels across the dialog, in steps so a scroll bar or a point of layout doesn't re-render
    let step = 128.0;
    let px = ((ui.available_width() * ui.ctx().pixels_per_point() / step).ceil() * step).clamp(step, 2048.0) as usize;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (id, app.session.catalog.revision, px).hash(&mut h);
    let key = h.finish();
    let ctx = ui.ctx().clone();
    let base = match ctx.data(|d| d.get_temp::<(u64, Base)>(base_id)) {
        Some((k, base)) if k == key => base,
        _ => {
            let base: Base = Default::default();
            // the thumbnail, then as wide as the dialog (a tall photo up to three times that high)
            let jobs: Vec<_> = [app.session.thumb_job(id, 512), app.session.render_job(id, px, px * 3, false, true)].into_iter().flatten().collect();
            // the web build has no worker thread: a full render there would hold up the page
            #[cfg(target_arch = "wasm32")]
            let jobs: Vec<_> = jobs.into_iter().take(1).collect();
            if jobs.is_empty() {
                *base.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = (1, Some(Err("no such photo".into())));
            } else {
                let (out, repaint) = (base.clone(), ctx.clone());
                let rendering = PreviewRender::start(&ctx);
                let work = move || {
                    // (counted until the last picture is stored, or the thread never starts)
                    let _rendering = rendering;
                    for job in jobs {
                        // (a panic in the render is its failure: `RenderJob::run`)
                        let r = job.run().rendered.map(|r| r.image);
                        let mut got = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        // a failed sharp render keeps the thumbnail
                        if r.is_ok() || !matches!(got.1, Some(Ok(_))) {
                            *got = (got.0.saturating_add(1), Some(r));
                            repaint.request_repaint();
                        }
                    }
                };
                #[cfg(not(target_arch = "wasm32"))]
                if let Err(e) = std::thread::Builder::new().name("lc-watermark-preview".into()).spawn(work) {
                    log::warn!("watermark preview: {e}");
                }
                #[cfg(target_arch = "wasm32")]
                work();
            }
            ctx.data_mut(|d| d.insert_temp(base_id, (key, base.clone())));
            base
        }
    };
    let shown = ctx.data(|d| d.get_temp::<Shown>(shown_id));
    let stage = base.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0;
    let tex = match shown {
        Some((k, g, w, s, tex)) if k == key && g == stage && w == wm && s == export_short => tex,
        _ => {
            let photo_px = match &base.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1 {
                Some(Ok(img)) => Ok(img.clone()),
                Some(Err(e)) => Err(Some(e.clone())),
                None => Err(None),
            };
            let mut img = match photo_px {
                Ok(img) => img,
                Err(e) => {
                    let note = if e.is_some() { "Preview unavailable" } else { "Loading preview…" };
                    let r = ui
                        .horizontal(|ui| {
                            if e.is_none() {
                                crate::progress::spinner(ui, 12.0);
                            }
                            ui.label(egui::RichText::new(crate::i18n::tr(note)).color(t.text_dim))
                        })
                        .inner;
                    if let Some(e) = e {
                        r.on_hover_text(e);
                    }
                    return;
                }
            };
            lightcraft_engine::export::draw_watermark_preview(&mut img, &wm, export_short);
            // shown through the monitor profile like every other preview
            if let Some(d) = app.renderer.display()
                && let Err(e) = d.profile.from_srgb(&mut img)
            {
                log::warn!("display profile: {e}");
            }
            let color = std::sync::Arc::new(egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes()));
            let tex = match shown {
                Some((.., mut tex)) => {
                    tex.set(color, egui::TextureOptions::LINEAR);
                    tex
                }
                None => ctx.load_texture("export-wm-preview", color, egui::TextureOptions::LINEAR),
            };
            ctx.data_mut(|d| d.insert_temp(shown_id, (key, stage, wm, export_short, tex.clone())));
            tex
        }
    };
    let size = tex.size_vec2();
    let scale = ui.available_width() / size.x.max(1.0);
    let r = ui.vertical_centered(|ui| ui.add(egui::Image::new((tex.id(), size * scale)))).inner;
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &label));
    crate::widgets::register(ui, "image:exportWatermarkPreview", r.rect);
}

/// Whether a `limit_kb` JPEG size limit is tight ([`lightcraft_engine::export::size_limit_is_tight`])
/// for the largest photo being exported at the dialog's size: its cropped size, as
/// [`lightcraft_engine::export::output_size`] gives it to the export. The photos are the dialog's
/// captured `photos` when it holds some (the export writes those), else the selection, else the
/// active photo. The largest size is worked out again only when the catalog, the photos or the size
/// change.
pub(super) fn size_limit_tight(
    app: &mut LightcraftApp,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
    full_size: bool,
    resize: &lightcraft_engine::export::Resize,
    limit_kb: u32,
) -> bool {
    use lightcraft_engine::export::{ExportOptions, output_size, size_limit_is_tight};
    let resize = (!full_size).then_some(*resize);
    let s = &app.session;
    let size = resize.map(|r| (r.mode as u8, r.value.to_bits(), r.height, r.dont_enlarge));
    // the live selection counts only while the dialog holds no photos of its own
    let live = photos.is_none().then_some((&s.selection.ids, s.selection.active));
    let what = ("exportLargestOutput", photos, live, size);
    let pixels = app.caches.dialog_count(&s.catalog, what, || {
        let o = ExportOptions { resize, ..Default::default() };
        let ids = photos.map_or_else(|| s.selected(), <[lightcraft_catalog::PhotoId]>::to_vec);
        let largest = ids.iter().filter_map(|id| s.catalog.photo(*id)).map(|p| output_size(p, &o)).map(|(w, h)| w.saturating_mul(h)).max();
        largest.unwrap_or(0)
    });
    size_limit_is_tight(limit_kb, pixels)
}

/// The photos of this export that have only the camera's embedded JPEG to export from (issue #7062). `photos` are the
/// ones the dialog holds; without them it exports the live selection.
pub(super) fn preview_only_photos(
    app: &mut LightcraftApp,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
) -> std::sync::Arc<lightcraft_engine::export::PreviewOnlyPhotos> {
    let s = &app.session;
    let live = photos.is_none().then_some((&s.selection.ids, s.selection.active));
    // (another library's catalog can be at the same revision, and so can this one after Reload from Disk)
    let reads = lightcraft_engine::cmd::reload::reads(s);
    app.caches.export_preview_only(&s.catalog, (s.library_generation(), reads, photos, live), || {
        let ids = photos.map_or_else(|| s.selected(), <[lightcraft_catalog::PhotoId]>::to_vec);
        lightcraft_engine::export::PreviewOnlyPhotos::to_allow(s, &ids)
    })
}

/// Whether the open dialog's permission to export [`preview_only_photos`] (`opts.allow_preview_only`) is on and holds:
/// not when it was given for other photos (the selection or the library changed under the dialog) or other files (one was
/// replaced and read again), nor when the export doesn't render.
fn preview_only_allowed(
    app: &mut LightcraftApp,
    opts: &lightcraft_engine::export::ExportOptions,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
) -> bool {
    let found = preview_only_photos(app, photos);
    let (library, asked) = &app.caches.export_preview_only_asked;
    let same_photos = *library == app.session.library_generation() && asked.same_files(&found);
    same_photos && opts.allow_preview_only && opts.format.is_rendered()
}

/// The photos the open dialog's permission is for, as `allowPreviewOnly` lists them: [`preview_only_photos`] while it
/// holds ([`preview_only_allowed`]).
pub(crate) fn preview_only_approved(
    app: &mut LightcraftApp,
    opts: &lightcraft_engine::export::ExportOptions,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
) -> Result<Vec<serde_json::Value>, String> {
    if !preview_only_allowed(app, opts, photos) {
        return Ok(Vec::new());
    }
    let found = preview_only_photos(app, photos);
    found.ids.iter().map(|id| preview_only_permission(app, &found, *id)).collect()
}

/// The permission given for photo `id` of `found`, as `allowPreviewOnly` lists it: with the file it was given for
/// ([`note_preview_only_files`]) when the library has no hash to tell that by.
fn preview_only_permission(
    app: &LightcraftApp,
    found: &lightcraft_engine::export::PreviewOnlyPhotos,
    id: lightcraft_catalog::PhotoId,
) -> Result<serde_json::Value, String> {
    if !found.unhashed.contains_key(&id) {
        return Ok(serde_json::json!(id));
    }
    let Some(files) = app.caches.export_preview_only_files.as_ref().and_then(|files| files.get()) else {
        return Err(crate::i18n::tr("The original files are still being checked. Try again in a moment.").to_string());
    };
    Ok(serde_json::json!({"id": id, "file": files.get(&id).map_or("", String::as_str)}))
}

/// Before the permission can be given: a worker notes which files the photos have that the library has no hash of, so
/// that another one put in place of one of them from then on isn't taken for it.
fn note_preview_only_files(app: &mut LightcraftApp, ctx: &egui::Context, found: &lightcraft_engine::export::PreviewOnlyPhotos) {
    // (a new one each time: what a worker still finds for other photos isn't for these)
    let noted = std::sync::Arc::new(std::sync::OnceLock::new());
    app.caches.export_preview_only_files = Some(noted.clone());
    if found.unhashed.is_empty() {
        return;
    }
    let (paths, looked) = (found.unhashed.clone(), noted.clone());
    let look = move || {
        let _ = looked.set(lightcraft_engine::export::allowed_files(&paths));
    };
    if let Err(e) = crate::tasks::spawn(app, "Checking original files", Some("fileCheck"), look, |_, _, ()| {}) {
        // (no file is known, so the export refuses each of them)
        let _ = noted.set(Default::default());
        app.toast_error(ctx, e);
    }
}

/// Whether the permission has to wait: it is for the files [`note_preview_only_files`] finds, and it hasn't yet.
fn checking_preview_only_files(app: &LightcraftApp, found: &lightcraft_engine::export::PreviewOnlyPhotos) -> bool {
    !found.unhashed.is_empty() && app.caches.export_preview_only_files.as_ref().is_none_or(|files| files.get().is_none())
}

/// [`preview_only_photos`] for the dialog to show, with a permission that doesn't hold ([`preview_only_allowed`]) taken
/// back: from here on it is asked for these photos. A `measuring` pass works on a copy of `opts` that is thrown away, so
/// it doesn't count as having asked: the pass that follows would take the old permission for one given for these photos.
fn settle_preview_only(
    app: &mut LightcraftApp,
    measuring: bool,
    opts: &mut lightcraft_engine::export::ExportOptions,
    photos: Option<&[lightcraft_catalog::PhotoId]>,
) -> std::sync::Arc<lightcraft_engine::export::PreviewOnlyPhotos> {
    opts.allow_preview_only = preview_only_allowed(app, opts, photos);
    let found = preview_only_photos(app, photos);
    let library = app.session.library_generation();
    let (asked_library, asked) = &app.caches.export_preview_only_asked;
    if !measuring && (*asked_library != library || !asked.same_files(&found)) {
        app.caches.export_preview_only_asked = (library, found.clone());
        app.caches.export_preview_only_files = None;
    }
    found
}

/// The photos of `found`, as many as a message has room for: "A.NEF, B.NEF and 3 more".
fn preview_only_names(found: &lightcraft_engine::export::PreviewOnlyPhotos) -> String {
    let names = found.names.join(", ");
    match found.unnamed() {
        0 => names,
        more => crate::i18n::tr_format!("{names} and {more} more", names = names, more = more),
    }
}

/// The checkbox that allows an export from embedded previews; the refusal names it.
const ALLOW_PREVIEW_ONLY_LABEL: &str = "Export from the embedded JPEG preview";

/// Refuse an export from embedded previews that wasn't allowed, in the user's language. (The engine refuses it too, for
/// every other way to export.)
pub(crate) fn check_preview_only(
    cat: &lightcraft_catalog::Catalog,
    ids: &[lightcraft_catalog::PhotoId],
    opts: &lightcraft_engine::export::ExportOptions,
) -> Result<(), String> {
    let Some(found) = lightcraft_engine::export::PreviewOnlyPhotos::refused(cat, ids, opts) else { return Ok(()) };
    Err(crate::i18n::tr_format!(
        "Nothing was exported: only the camera's embedded JPEG preview can be read from {names}, not the raw data. To export from the preview, turn on “{option}” in the Export dialog (`allowPreviewOnly`). If the file can be read by now, use Reload from Disk first.",
        names = preview_only_names(&found),
        option = crate::i18n::tr(ALLOW_PREVIEW_ONLY_LABEL)
    ))
}

/// The 16-bit note: LZW's byte dictionary does worse on 16-bit samples than storing them, so
/// 16-bit LZW TIFFs came out 10-33 % larger than uncompressed ones (issue #2882).
pub(crate) const TIFF_LZW_NOTE_16: &str =
    "At 16 bit, LZW is often larger than no compression, and larger and slower than ZIP. Use it only if other software needs LZW.";
/// The note at 8 bit and 32-bit float: one 8-bit file in #2882 was larger with LZW too.
pub(crate) const TIFF_LZW_NOTE: &str =
    "LZW is usually larger and slower than ZIP, and can be larger than no compression. Use it only if other software needs LZW.";

/// The note shown under Compression when a TIFF export uses LZW (none otherwise). The export
/// keeps LZW: some software reads only LZW TIFFs.
pub(crate) fn tiff_lzw_note(o: &lightcraft_engine::export::ExportOptions) -> Option<&'static str> {
    use lightcraft_engine::export::{ExportFormat, OutputDepth, TiffCompression};
    if o.format != ExportFormat::Tiff || o.tiff_compression != TiffCompression::Lzw {
        return None;
    }
    Some(if o.effective_depth() == OutputDepth::U16 { TIFF_LZW_NOTE_16 } else { TIFF_LZW_NOTE })
}

/// [`tiff_lzw_note`] for an export preset's params: the hint on presets that write LZW TIFFs.
pub(crate) fn preset_lzw_note(params: &serde_json::Value) -> Option<&'static str> {
    tiff_lzw_note(&lightcraft_engine::export::ExportOptions::from_json(params))
}

/// The Export dialog's choices as `app.export` params (without the folder).
pub(super) fn export_dialog_params(
    opts: &lightcraft_engine::export::ExportOptions,
    full_size: bool,
    resize: &lightcraft_engine::export::Resize,
    limit_kb: u32,
) -> serde_json::Value {
    // With no embedded metadata, a preset can still supply the visible attribution.
    let rights = if opts.format.is_rendered() && opts.metadata == lightcraft_engine::export::MetadataPolicy::None {
        opts.watermark_rights()
    } else {
        opts.rights.clone()
    };
    let o = lightcraft_engine::export::ExportOptions {
        resize: (!full_size).then_some(*resize),
        limit_kb: (limit_kb > 0).then_some(limit_kb),
        rights,
        ..opts.clone()
    };
    o.to_json()
}

// ------------------------------------------------------------------------------------------ dialog widgets

/// Two columns of settings-group checkboxes (Copy Settings, Create Preset) plus All / None.
pub(super) fn group_checklist(ui: &mut egui::Ui, tag: &str, groups: &mut Vec<String>) {
    use craft::behavior::Proposal;
    use craft::ui::buttons::Button;
    use craft::ui::choice::Checkbox;
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Sizing};
    use craft::ui::layout_components::Row;

    let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
    let enabled = ui.is_enabled();
    let key_of = |g: &SettingsGroup| serde_json::to_value(g).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    ui.columns(2, |cols| {
        for (i, g) in SettingsGroup::ALL.iter().enumerate() {
            let key = key_of(g);
            let current = groups.contains(&key);
            let item = || {
                Checkbox::new(Bind::given(current))
                    .id_salt(("settings-group-checklist", tag, *g))
                    .label(crate::i18n::tr(g.label()).to_owned())
                    .sizing(Sizing::FillWidth)
            };
            let column = &mut cols[i % 2];
            if measuring {
                // Measure the labelled flow, not just the Checkbox's indicator. This is an ordinary invisible
                // public sizing run: no live target, draft edit or deferred gesture is published here.
                let child = column.new_child(egui::UiBuilder::new().max_rect(column.available_rect_before_wrap()).sizing_pass().invisible());
                let size = Row::new().measure_in(&child, Proposal::Ideal, |ui, _| item().show(ui));
                column.allocate_exact_size(size, egui::Sense::hover());
                continue;
            }
            let out = item().show(column);
            // The whole labelled row is the checkbox's hit (box and label): register that, not the box alone.
            crate::widgets::register_response(format!("{tag}:{key}"), out.response.interact_rect, &out.response);
            if let Some(&on) = out.events.committed()
                && enabled
                && on != current
            {
                if on {
                    groups.push(key);
                } else {
                    groups.retain(|x| *x != key);
                }
            }
        }
    });
    ui.horizontal(|ui| {
        let all = Button::new(crate::i18n::tr("All").to_owned()).id_salt(("settings-group-checklist-action", tag, "all")).show(ui);
        if !measuring {
            crate::widgets::register_response(format!("{tag}:all"), all.response.rect, &all.response);
        }
        if !measuring && enabled && all.clicked() {
            *groups = SettingsGroup::ALL.iter().map(key_of).collect();
        }
        let none = Button::new(crate::i18n::tr("None").to_owned()).id_salt(("settings-group-checklist-action", tag, "none")).show(ui);
        if !measuring {
            crate::widgets::register_response(format!("{tag}:none"), none.response.rect, &none.response);
        }
        if !measuring && enabled && none.clicked() {
            groups.clear();
        }
    });
}

/// Width of the label column in dialogs.
pub(super) const LABEL_W: f32 = 78.0;

const fn spec(id: &'static str, label: &'static str, min: f64, max: f64, default: f64, step: f64) -> ControlSpec {
    ControlSpec { id, label, section: Section::Light, min, max, default, step, decimals: 0, track: Track::Plain }
}

pub(super) const QUALITY: ControlSpec = spec("export.quality", "Quality", 1.0, 100.0, 90.0, 1.0);

pub(super) const LIMIT_KB: ControlSpec = spec("export.limitKb", "Limit file size (KB, 0 = off)", 0.0, 20_000.0, 0.0, 10.0);

// whole pixels: a typed size is snapped to the step, and 1080 or 1350 must stay what was typed
const SIZE_PX: ControlSpec = spec("export.sizePx", "Pixels", 16.0, 20_000.0, 2048.0, 1.0);

const SIZE_W: ControlSpec = spec("export.sizeW", "Width (px)", 16.0, 20_000.0, 2048.0, 1.0);

const SIZE_H: ControlSpec = spec("export.sizeH", "Height (px)", 16.0, 20_000.0, 2048.0, 1.0);

const SIZE_MP: ControlSpec = ControlSpec { decimals: 1, ..spec("export.sizeMp", "Megapixels", 0.1, 100.0, 12.0, 0.1) };

const SIZE_PCT: ControlSpec = spec("export.sizePercent", "Percent", 1.0, 400.0, 50.0, 1.0);

pub(super) const START_NUMBER: ControlSpec = spec("export.startNumber", "Start number", 1.0, 9999.0, 1.0, 1.0);

const PPI: ControlSpec = spec("export.ppi", "Resolution (ppi)", 1.0, 1200.0, 240.0, 1.0);

/// Image Sizing: full size, or a resize mode and its value(s), don't enlarge, ppi.
pub(super) fn export_size(ui: &mut egui::Ui, full: &mut bool, r: &mut lightcraft_engine::export::Resize, ppi: &mut u16) {
    use lightcraft_engine::export::ResizeMode as R;
    const MODES: [(R, &str, &str); 8] = [
        (R::LongEdge, "Long Edge", "longEdge"),
        (R::ShortEdge, "Short Edge", "shortEdge"),
        (R::Width, "Width", "width"),
        (R::Height, "Height", "height"),
        (R::WidthHeight, "Width & Height", "widthHeight"),
        (R::Dimensions, "Dimensions", "dimensions"),
        (R::Megapixels, "Megapixels", "megapixels"),
        (R::Percent, "Percentage", "percent"),
    ];
    check(ui, "check:exportFullSize", "Full size", full);
    if !*full {
        let before = r.mode;
        choice_combo(ui, "Resize to", "exportResizeMode", &MODES, &mut r.mode);
        if r.mode != before {
            // A sensible value for the new unit.
            r.value = match r.mode {
                R::Megapixels => 12.0,
                R::Percent => 50.0,
                _ if matches!(before, R::Megapixels | R::Percent) => 2048.0,
                _ => r.value,
            };
            if matches!(r.mode, R::Dimensions | R::WidthHeight) && r.height == 0 {
                r.height = r.value as u32;
            }
        }
        let mut v = r.value as f64;
        let spec = match r.mode {
            R::Megapixels => &SIZE_MP,
            R::Percent => &SIZE_PCT,
            R::Dimensions | R::WidthHeight => &SIZE_W,
            _ => &SIZE_PX,
        };
        if num(ui, spec, &mut v) {
            r.value = v as f32;
        }
        if matches!(r.mode, R::Dimensions | R::WidthHeight) {
            let mut h = r.height as f64;
            if num(ui, &SIZE_H, &mut h) {
                r.height = h as u32;
            }
        }
        check(ui, "check:exportDontEnlarge", "Don't enlarge", &mut r.dont_enlarge);
    }
    let mut p = *ppi as f64;
    if num(ui, &PPI, &mut p) {
        *ppi = p as u16;
    }
}

/// All nine positions supported by both the text and graphic watermark renderer.
/// Keep them in grid order so bottom-centre and edge-centre anchors are available in Export.
pub(super) const WM_POSITIONS: [(lightcraft_engine::export::Anchor, &str); 9] = {
    use lightcraft_engine::export::Anchor::*;
    [(TopLeft, "↖"), (Top, "↑"), (TopRight, "↗"), (Left, "←"), (Center, "•"), (Right, "→"), (BottomLeft, "↙"), (Bottom, "↓"), (BottomRight, "↘")]
};

pub(super) const WM_IMAGE_WIDTH: ControlSpec = spec("export.watermarkImageWidth", "Width (% of photo)", 2.0, 100.0, 20.0, 1.0);

pub(super) const WM_SIZE: ControlSpec = spec("export.watermarkSize", "Size (% of short edge)", 1.0, 15.0, 3.5, 0.5);

pub(super) const WM_OPACITY: ControlSpec = spec("export.watermarkOpacity", "Opacity (%)", 5.0, 100.0, 70.0, 1.0);

pub(super) const WM_INSET_X: ControlSpec =
    ControlSpec { decimals: 1, ..spec("export.watermarkInsetX", "Horizontal inset (% of short edge)", 0.0, 40.0, 2.5, 0.5) };

pub(super) const WM_INSET_Y: ControlSpec =
    ControlSpec { decimals: 1, ..spec("export.watermarkInsetY", "Vertical inset (% of short edge)", 0.0, 40.0, 2.5, 0.5) };

#[cfg(test)]
mod watermark_position_tests {
    use super::WM_POSITIONS;
    use lightcraft_engine::export::Anchor;

    #[test]
    fn export_dialog_offers_every_rendered_anchor_exactly_once() {
        let anchors = [
            Anchor::TopLeft,
            Anchor::Top,
            Anchor::TopRight,
            Anchor::Left,
            Anchor::Center,
            Anchor::Right,
            Anchor::BottomLeft,
            Anchor::Bottom,
            Anchor::BottomRight,
        ];
        assert_eq!(WM_POSITIONS.len(), anchors.len());
        for anchor in anchors {
            assert_eq!(WM_POSITIONS.iter().filter(|(position, _)| *position == anchor).count(), 1);
        }
    }
}

#[cfg(test)]
mod tiff_lzw_note_tests {
    use std::time::Duration;

    use lightcraft_engine::export::{ExportFormat, ExportOptions, TiffCompression};
    use serde_json::json;

    use super::{TIFF_LZW_NOTE, TIFF_LZW_NOTE_16, export_dialog_params, preset_lzw_note, tiff_lzw_note};
    use crate::headless::Headless;
    use crate::state::Dialog;
    use crate::{LightcraftApp, Services};

    const T: Duration = Duration::from_secs(20);

    fn tiff(compression: TiffCompression, bit_depth: Option<u8>) -> ExportOptions {
        ExportOptions { format: ExportFormat::Tiff, tiff_compression: compression, bit_depth, ..Default::default() }
    }

    // Issue #2882: the note shows for LZW only, worded more strongly at 16 bit (TIFF's default depth)
    #[test]
    fn lzw_gets_a_note_stronger_at_16_bit() {
        assert_eq!(tiff_lzw_note(&tiff(TiffCompression::Lzw, None)), Some(TIFF_LZW_NOTE_16), "TIFF defaults to 16-bit");
        assert_eq!(tiff_lzw_note(&tiff(TiffCompression::Lzw, Some(16))), Some(TIFF_LZW_NOTE_16));
        assert_eq!(tiff_lzw_note(&tiff(TiffCompression::Lzw, Some(8))), Some(TIFF_LZW_NOTE));
        assert_eq!(tiff_lzw_note(&tiff(TiffCompression::Lzw, Some(32))), Some(TIFF_LZW_NOTE));
        for compression in [TiffCompression::None, TiffCompression::Deflate, TiffCompression::PackBits] {
            for depth in [None, Some(8), Some(16), Some(32)] {
                assert_eq!(tiff_lzw_note(&tiff(compression, depth)), None, "{compression:?} {depth:?}");
            }
        }
        // the setting only matters for TIFF: a JPEG preset that carries it gets no note
        let jpeg = ExportOptions { format: ExportFormat::Jpeg, tiff_compression: TiffCompression::Lzw, ..Default::default() };
        assert_eq!(tiff_lzw_note(&jpeg), None);
        assert!(TIFF_LZW_NOTE_16.contains("16 bit") && TIFF_LZW_NOTE.contains("other software needs LZW"));
    }

    // Presets that write LZW TIFFs carry the same hint; the built-in ones don't write LZW
    #[test]
    fn presets_with_lzw_get_the_same_hint() {
        assert_eq!(preset_lzw_note(&json!({"format": "tiff", "tiffCompression": "lzw"})), Some(TIFF_LZW_NOTE_16));
        assert_eq!(preset_lzw_note(&json!({"format": "tiff", "tiffCompression": "LZW", "bitDepth": 8})), Some(TIFF_LZW_NOTE));
        assert_eq!(preset_lzw_note(&json!({"format": "tiff", "tiffCompression": "zip"})), None);
        assert_eq!(preset_lzw_note(&json!({"format": "tiff"})), None, "ZIP is the default");
        for p in lightcraft_engine::export::builtin_presets() {
            assert_eq!(preset_lzw_note(&p.params), None, "{}", p.name);
        }
    }

    // The note never changes the choice: the dialog exports exactly the compression picked
    #[test]
    fn the_dialog_keeps_lzw_as_picked() {
        for depth in [None, Some(8), Some(16), Some(32)] {
            let o = tiff(TiffCompression::Lzw, depth);
            let params = export_dialog_params(&o, true, &Default::default(), 0);
            assert_eq!(ExportOptions::from_json(&params).tiff_compression, TiffCompression::Lzw, "{depth:?}: {params}");
        }
    }

    fn set(h: &mut Headless, compression: TiffCompression, bit_depth: Option<u8>) {
        if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
            opts.format = ExportFormat::Tiff;
            opts.tiff_compression = compression;
            opts.bit_depth = bit_depth;
        } else {
            panic!("no Export dialog");
        }
        h.settle(T);
    }

    fn note_rect(h: &Headless) -> Option<egui::Rect> {
        h.app.widgets.iter().find(|(w, _)| w == "note:exportTiffLzw").map(|(_, r)| *r)
    }

    fn widget(h: &Headless, id: &str) -> egui::Rect {
        h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
    }

    // Scenario: in the Export dialog, picking LZW for a TIFF shows the note under Compression; ZIP
    // and None show none, and the choice stays LZW
    #[test]
    fn export_dialog_shows_the_lzw_note_under_compression() {
        let services = Services { png: None, write_shared: Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
        let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
        h.settle(T);
        let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        for compression in [TiffCompression::Deflate, TiffCompression::None] {
            set(&mut h, compression, None);
            assert!(note_rect(&h).is_none(), "{compression:?} has no note");
        }
        for depth in [None, Some(8), Some(32)] {
            set(&mut h, TiffCompression::Lzw, depth);
            let note = note_rect(&h).unwrap_or_else(|| panic!("LZW at {depth:?} shows the note"));
            // under the Compression choice, inside the dialog
            assert!(note.top() >= widget(&h, "button:exportTiffCompression-1").bottom() - 1.0, "{note:?}");
            assert!(widget(&h, "dialog:window").contains_rect(note), "{note:?}");
            let Some(Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("dialog closed") };
            assert_eq!(opts.tiff_compression, TiffCompression::Lzw, "the note leaves the choice alone");
        }
        set(&mut h, TiffCompression::Deflate, None);
        assert!(note_rect(&h).is_none(), "back to ZIP: the note goes");
    }
}

#[cfg(test)]
#[path = "export/size_controls_flow_tests.rs"]
mod size_controls_flow_tests;

#[cfg(test)]
#[path = "settings_group_checklist_flow_tests.rs"]
mod settings_group_checklist_flow_tests;
