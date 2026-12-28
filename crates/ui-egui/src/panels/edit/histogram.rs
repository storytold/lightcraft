mod lab;

use super::hdr_flow::{LayoutFlow, hdr_histogram_key, sdr_histogram_key};
#[cfg(test)]
use super::sliders::reset_tip;
use super::{
    Align2, Color32, Histogram, Icon, LightcraftApp, PhotoId, Rect, RichText, RightPanel, Sense, Slot, Stroke, Tokens, divider, json, paint, pos2,
    register, vec2,
};
use craft::theme::TypeRole;

use crate::panels::histogram::{PlotClick, forget_plot_click};
use crate::state::{ClippingEnd, ClippingWarnings};

// ------------------------------------------------------------------------------ histogram

/// The current photo's output histogram (separate from the Tone Curve's input).
pub(super) fn preview_histogram(app: &LightcraftApp, id: PhotoId) -> Option<lightcraft_raster::Histogram> {
    app.renderer
        .textures
        .get(&Slot::Main)
        .filter(|t| t.photo == id)
        .and_then(|t| t.histogram.clone())
        .or_else(|| app.renderer.textures.get(&Slot::Thumb(id)).and_then(|t| t.histogram.clone()))
}

/// An HDR edit's histogram stays an HDR histogram: some renders carry only their 8-bit image's
/// (a drag's drafts, a cached thumbnail or stand-in), and showing those would swap the panel to
/// the SDR layout and back while a slider moves. Every render with HDR bins replaces the one kept for the photo, so
/// the histogram still follows the edit live. An SDR edit likewise never shows an HDR histogram
/// (one rendered before HDR was turned off, or a stale thumbnail's): it keeps its last SDR one.
fn steady_hdr_histogram(ctx: &egui::Context, id: PhotoId, hdr_edit: bool, hist: Option<Histogram>, remember: bool) -> Option<Histogram> {
    let (hdr_key, sdr_key) = (hdr_histogram_key(id), sdr_histogram_key(id));
    match hist {
        Some(h) if h.hdr.is_some() => {
            // (`remember`: false for the Blending preview's saturated bins, which the photo's own colours must not fall back to)
            if remember {
                ctx.data_mut(|d| d.insert_temp(hdr_key, h.clone()));
            }
            if hdr_edit { Some(h) } else { ctx.data(|d| d.get_temp::<Histogram>(sdr_key)) }
        }
        Some(h) => {
            if remember {
                ctx.data_mut(|d| d.insert_temp(sdr_key, h.clone()));
            }
            if hdr_edit { ctx.data(|d| d.get_temp::<Histogram>(hdr_key)).or(Some(h)) } else { Some(h) }
        }
        None if hdr_edit => ctx.data(|d| d.get_temp::<Histogram>(hdr_key)),
        None => None,
    }
}

/// The histogram of the last drag's small HDR render, while an HDR edit of `id` is being dragged. It stays in
/// `Renderer` after the drag, so an edit with HDR switched off must not read it: its drags would show the old HDR
/// histogram (`dragging`: a drag of an HDR edit is on).
fn live_hdr_histogram(live: Option<&(PhotoId, u64, Histogram)>, id: PhotoId, dragging: bool) -> Option<Histogram> {
    live.filter(|l| dragging && l.0 == id).map(|l| l.2.clone())
}

/// Right-click menu of the histogram: one checkable row per scope, shown or hidden under the histogram. Each choice
/// goes through the scope's toggling command and says what it did, as the menu closes away from the keyboard focus.
fn scope_menu(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::menu::MenuItem;

    for row in &crate::panels::scopes::SCOPES {
        let on = crate::panels::scopes::shown(&app.ui, row.scope);
        let shown = MenuItem::new(crate::i18n::tr(row.label).to_owned()).id_salt(("histogram-scope-menu", row.widget)).entry_checked(on).show(ui);
        // SDK measurement renders these rows too: it may neither publish invisible automation targets nor
        // dispatch a command.
        if !crate::panels::detail::host::live(ui) {
            continue;
        }
        crate::widgets::register_response(row.widget, shown.response.rect, &shown.response);
        if shown.ran {
            match app.run(row.command, json!({})) {
                Ok(_) => {
                    let now = crate::panels::scopes::shown(&app.ui, row.scope);
                    app.toast(ui.ctx(), crate::i18n::tr(if now { row.shown_message } else { row.hidden_message }));
                }
                // a locked workspace keeps the scope's dock panel
                Err(error) => app.toast(ui.ctx(), error),
            }
        }
    }
    use crate::state::HistogramMode;
    for (mode, widget, label) in [(HistogramMode::Rgb, "histogram:rgb", "RGB Histogram"), (HistogramMode::Lab, "histogram:lab", "Lab Histogram")] {
        let item = MenuItem::new(crate::i18n::tr(label).to_owned()).id_salt(widget).radio_mark(app.ui.histogram_mode == mode).show(ui);
        if crate::panels::detail::host::live(ui) {
            crate::widgets::register_response(widget, item.response.rect, &item.response);
            if item.ran {
                let _ = app.run("view.setHistogram", json!({"mode":mode}));
                app.toast(ui.ctx(), crate::i18n::tr(label));
            }
        }
    }
}

/// The histogram, drawn above the Edit panel's scrolling sliders ([`crate::panels::right::show`]). In RGB mode
/// with its clipping buttons, tonal-zone drags and the EXIF strip; Lab mode ([`lab::show`]) has none of them.
pub(crate) fn histogram(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    if app.ui.histogram_mode == crate::state::HistogramMode::Lab {
        lab::show(app, ui, id);
        return;
    }
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let hdr_edit = app.session.develop_of(id).is_some_and(|d| d.hdr.enabled);
    // a drag of an HDR edit: its drafts have no HDR histogram, so a small render beside them
    // gives one (at its own pace: the drafts don't wait for it)
    let interacting = app.session.interaction.is_some();
    if interacting && hdr_edit {
        let edge = lightcraft_pipeline::HDR_HISTOGRAM_DRAG_EDGE;
        if let Some(job) = app.session.render_job(id, edge, edge, false, app.ui.right != RightPanel::Crop) {
            // Include the preview in the job key so pressing or releasing Alt refreshes the histogram.
            let overlay = crate::panels::detail::view_overlay(app, &job.settings).for_hdr_histogram();
            let job = crate::panels::detail::view_edits(app, job.with_overlay(overlay));
            // a draft still running from before Alt changed is not shown over the render asked for now
            let saturated = crate::panels::detail::previews_saturated_grading(app, id);
            app.renderer.want_preview_state(Slot::HdrHistogram, Some(job.key), saturated);
            if app.renderer.live_hdr_histogram.as_ref().is_none_or(|l| l.1 != job.key) {
                app.renderer.request(Slot::HdrHistogram, job, 95);
            }
        }
    } else {
        // no drag: nothing saturated is wanted, so a draft of the drag that just ended is not kept
        app.renderer.want_preview_state(Slot::HdrHistogram, None, false);
    }
    let live = live_hdr_histogram(app.renderer.live_hdr_histogram.as_ref(), id, interacting && hdr_edit);
    // (a histogram of the saturated preview is shown while Alt is held, but never kept as the photo's last HDR one)
    // (so is the one of a loupe render made with it: the histogram follows what the loupe shows)
    let from_loupe = live.is_none() && app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id && t.histogram.is_some());
    let remember =
        if live.is_some() { !app.renderer.live_hdr_histogram_saturated() } else { !(from_loupe && app.renderer.texture_saturated(Slot::Main)) };
    // else the loupe render of this photo, else its thumbnail (grid view before the loupe has
    // rendered it)
    let hist = live.or_else(|| preview_histogram(app, id));
    let hist = steady_hdr_histogram(ui.ctx(), id, hdr_edit, hist, remember);
    // the SDR ⇄ HDR layout change flows instead of cutting
    let flow = LayoutFlow::of(ui.ctx(), id, hist.as_ref());
    // an HDR edit's histogram (`pipeline::hdr_histogram`) gets a colour bar and an SDR / HDR label
    // row under the plot
    let hdr = flow.hdr_bins();
    let legend = 26.0 * flow.morph;
    let (r, _) = ui.allocate_exact_size(vec2(w, 118.0 + legend), Sense::hover());
    // The panel paints the plot; the framework senses it (a click, the zones' drags and double-clicks, its node). A
    // measuring run senses nothing.
    let live = crate::panels::detail::host::live(ui);
    let target = live.then(|| {
        crate::panels::detail::host::target(
            ui,
            ("edit-histogram", id),
            r,
            crate::panels::detail::host::Target::new(crate::i18n::tr("Histogram")).drag(),
        )
    });
    let resp = target.as_ref().map_or_else(|| ui.response(), |target| target.response.clone());
    if let Some(target) = &target {
        crate::widgets::register_response("histogram", r, &target.response);
        // the framework's context menu (secondary click, Menu key, Shift+F10) names the scopes; it adds no popup
        // marker to its opener, so the node says how to reach it
        ui.ctx().accesskit_node_builder(target.response.id, |node| {
            node.set_description(crate::i18n::tr("Shift+F10 or the context-menu key opens the scope menu").to_string());
        });
        crate::panels::detail::host::context_menu(ui, &target.response, crate::i18n::tr("Histogram"), |ui| scope_menu(app, ui));
    }
    // an owned painter: the clipping buttons below borrow the Ui mutably
    let p = &ui.painter().clone();
    let body = Tokens::role(ui, TypeRole::Body);
    p.rect_filled(r, 0.0, t.field);
    let plot = Rect::from_min_max(r.min + vec2(0.0, 6.0), pos2(r.right(), r.bottom() - 26.0 - legend));
    // Lightroom Classic's tonal zones (Blacks / Shadows / Exposure / Highlights / Whites across the
    // plot): a drag over one moves its control (the band and the readout show which and how far), a
    // double-click puts it back to its default, and Shift drags a tenth as far. Only the pass that draws
    // for real takes the pointer: a measuring run draws nothing, and the release it saw must not commit the
    // drag the live pass still holds (`panels::histogram::interact`).
    let click = live.then(|| left_click(app, ui.ctx(), &resp)).flatten();
    let double = matches!(click, Some(PlotClick::Second { .. }));
    let zone = if live { crate::panels::histogram::interact(app, ui, &resp, plot, id, double) } else { None };
    if let Some(a) = &zone {
        crate::panels::histogram::paint_zone(p, plot, a, &t);
    }
    let x0 = flow.sdr_white_x(plot);
    if let Some(b) = hdr {
        // neutral for SDR, then one band per stop above SDR white: neutral too, or (Visualize HDR
        // range on) in its colours; the row is revealed as it opens
        let p = &p.with_clip_rect(Rect::from_min_max(pos2(r.left(), plot.bottom()), pos2(r.right(), plot.bottom() + legend)));
        let bar = |a: f32, z: f32, c: Color32| p.rect_filled(Rect::from_min_max(pos2(a, plot.bottom() + 2.0), pos2(z, plot.bottom() + 7.0)), 0.0, c);
        let neutral = t.plot_line;
        bar(plot.left(), x0 - 1.0, neutral);
        let stops = b.stops.round().max(1.0) as usize;
        let bands = lightcraft_pipeline::visualize::HDR_BANDS;
        let colours = app.ui.hdr_visualize;
        for k in 0..stops {
            let c = if colours {
                // the colours Visualize HDR range paints into the photo
                let [r, g, b] = bands.get(k).or(bands.last()).copied().unwrap_or([255, 255, 255]);
                Color32::from_rgb(r, g, b)
            } else {
                neutral
            };
            let (a, z) = (x0 + (plot.right() - x0) * k as f32 / stops as f32, x0 + (plot.right() - x0) * (k + 1) as f32 / stops as f32);
            bar(a + 1.0, z - 1.0, c);
        }
        let y = plot.bottom() + 18.0;
        // SDR/HDR range labels drawn inside the plot: an exact size, not a type role
        p.text(pos2((plot.left() + x0) / 2.0, y), Align2::CENTER_CENTER, crate::i18n::tr("SDR"), t.font(12.5), t.text_label);
        p.text(pos2((x0 + plot.right()) / 2.0, y), Align2::CENTER_CENTER, crate::i18n::tr("HDR"), t.font(12.5), t.text_label);
        let info = Rect::from_center_size(pos2(plot.right() - 16.0, y), vec2(14.0, 14.0));
        paint(p, info, Icon::Info, t.text_label);
        // what the two ranges are: a framework target that carries the explanation as its tooltip (on hover or focus)
        if live {
            let _ = crate::panels::detail::host::target(
                ui,
                "hdrHistogramInfo",
                info,
                crate::panels::detail::host::Target::new(crate::i18n::tr("About the HDR histogram")).tooltip(crate::i18n::tr(
                    "Left: the standard (SDR) range up to SDR white. Right: the HDR range, one band per stop above SDR white (the marked line: the HDR headroom). With Visualize HDR range on, the bands take its colours.",
                )),
            );
        }
    }
    let clipping = hist.as_ref().map(|h| h.clipping());
    // mid-way with no histogram of the new kind yet, the one being left is drawn alone
    if let Some(h) = hist.or_else(|| flow.leaving()) {
        // HDR: SDR on the left, a solid line at SDR white and dashed ones between the stops
        if let Some(b) = hdr {
            let stops = b.stops.round().max(1.0) as usize;
            for k in 1..stops {
                let x = x0 + (plot.right() - x0) * k as f32 / stops as f32;
                let mut y = plot.top();
                while y < plot.bottom() {
                    p.line_segment([pos2(x, y), pos2(x, (y + 5.0).min(plot.bottom()))], Stroke::new(1.0, t.plot_mark));
                    y += 9.0;
                }
            }
            p.line_segment([pos2(x0, plot.top()), pos2(x0, plot.bottom())], Stroke::new(1.5, t.plot_mark));
            // the photo's headroom limit on the fixed scale: marked, the range past it dimmed
            let limit = app.session.develop_of(id).map_or(b.stops, |d| d.hdr.max_ev as f32);
            if limit.is_finite() && limit >= 0.0 && limit < b.stops - 0.05 {
                let x = x0 + (plot.right() - x0) * (limit / b.stops).clamp(0.0, 1.0);
                p.rect_filled(Rect::from_min_max(pos2(x, plot.top()), plot.max), 0.0, t.shade(70));
                p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, t.caution));
            }
        }
        flow.paint_curve(p, &t, plot, &h);
    }
    let mut end_clicked = None;
    // both buttons keep clear of the panel's right edge, where its floating scroll bar widens when
    // hovered beside the sliders, the left one too so they stay symmetric (#1640)
    let [shadow_rect, highlight_rect] = crate::panels::histogram::clipping_rects(ui, plot);
    for (end, name, rect, label, clipped) in [
        (ClippingEnd::Shadows, "shadows", shadow_rect, "Shadow clipping", clipping.map(|(lo, _)| lo > 0.003)),
        (ClippingEnd::Highlights, "highlights", highlight_rect, "Highlight clipping", clipping.map(|(_, hi)| hi > 0.003)),
    ] {
        let active = app.ui.show_clipping.shows(end);
        let status = match clipped {
            Some(true) => "Clipping detected in this preview.",
            Some(false) => "No clipping detected in this preview.",
            None => "Histogram not yet available.",
        };
        // (literals in the call: the translation gaps report reads them there)
        let click = crate::i18n::tr(match (end, active) {
            (ClippingEnd::Shadows, false) => "Click to show clipping warnings for shadows.",
            (ClippingEnd::Shadows, true) => "Click to hide clipping warnings for shadows.",
            (ClippingEnd::Highlights, false) => "Click to show clipping warnings for highlights.",
            (ClippingEnd::Highlights, true) => "Click to hide clipping warnings for highlights.",
        });
        let tip = format!("{}\n{click}\n{}", crate::i18n::tr(label), crate::i18n::tr(status));
        let key = ui.scope_id().with(("histogram-clipping", name));
        let response = crate::panels::detail::host::target(
            ui,
            key,
            rect,
            crate::panels::detail::host::Target::new(crate::i18n::tr(label)).selected(active).tooltip(tip),
        );
        if crate::panels::detail::host::live(ui) {
            crate::widgets::register_response(format!("histogram:{name}"), rect, &response);
        }
        if response.clicked() {
            end_clicked = Some(name);
        }
        // Keep the hit target comfortable, with a smaller box and clear space to the plot edges.
        let box_rect = rect.shrink2(vec2(2.0, 2.0));
        let (tile, mark) = clip_button_colors(&t, active, response.hovered(), clipped == Some(true));
        p.rect_filled(box_rect, 3.0, tile);
        if active {
            p.rect_stroke(box_rect, 3.0, Stroke::new(1.0, t.text), egui::StrokeKind::Inside);
        }
        paint(p, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), Icon::ChevronDown, mark);
    }
    switch_warnings(app, ui.ctx(), end_clicked, click);
    // the tonal zone the pointer is on replaces the EXIF strip while it is there
    if let Some(text) = zone.as_ref().and_then(|a| a.readout()) {
        register(ui, "histogramReadout", r);
        p.text(pos2(r.left() + r.width() / 2.0, r.bottom() - 13.0), Align2::CENTER_CENTER, text, body.clone(), t.text_label);
    } else if let Some(ph) = app.session.catalog.photo(id) {
        let m = &ph.meta;
        let parts: Vec<String> = [
            m.iso.map(|i| format!("ISO {i}")),
            m.focal_mm.map(|f| format!("{f:.0}mm")),
            m.aperture.map(|a| format!("f/{a:.1}")),
            if m.shutter.is_empty() { None } else { Some(m.shutter.clone()) },
        ]
        .into_iter()
        .flatten()
        .collect();

        if !parts.is_empty() {
            let text = parts.join(" · ");
            let y = r.bottom() - 13.0;
            let x = r.left() + r.width() / 2.0;
            p.text(pos2(x, y), Align2::CENTER_CENTER, text, body.clone(), t.text_label);
        }
    }
}

/// This frame's left click on the plot (`resp`): a right click opens the scope menu and leaves the clipping warnings
/// alone. A press anywhere else comes between two clicks: they are no double-click.
fn left_click(app: &LightcraftApp, ctx: &egui::Context, resp: &egui::Response) -> Option<PlotClick> {
    if crate::panels::histogram::pressed_elsewhere(ctx, resp) {
        forget_plot_click(ctx);
    }
    (resp.clicked() && !resp.secondary_clicked()).then(|| crate::panels::histogram::plot_click(ctx, resp, app.ui.show_clipping))
}

/// A click on a corner button (`end`, its name) switches its own warnings, one elsewhere on the plot both.
fn switch_warnings(app: &mut LightcraftApp, ctx: &egui::Context, end: Option<&str>, click: Option<PlotClick>) {
    if let Some(which) = end {
        // (two clicks on the plot with this one between them are no double-click)
        forget_plot_click(ctx);
        let _ = app.run("view.clipping", json!({"which": which}));
    } else if let Some(click) = click {
        toggle_both(app, click);
    }
}

/// A click on the plot switches the clipping warnings of both ends. A double-click resets the zone's control and leaves
/// the warnings as they were: its second click puts back what its first one switched, those of one end alone too.
fn toggle_both(app: &mut LightcraftApp, click: PlotClick) {
    let params = match click {
        PlotClick::Second { before } if before == app.ui.show_clipping => return,
        PlotClick::Second { before: ClippingWarnings::One(end) } if !app.ui.show_clipping.any() => json!({"which": end}),
        _ => json!({}),
    };
    let _ = app.run("view.clipping", params);
}

// ------------------------------------------------------------------------------ soft proofing

/// The Soft Proofing strip under the histogram: proof profile, gamut warnings, Create Proof Copy.
pub(super) fn soft_proofing(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _, ShowContainer as _, Trigger};
    use craft::ui::controls::disclosure::DisclosureGlyph;
    use craft::ui::menu::{Menu, MenuItem};
    use lightcraft_engine::pipeline::OutputSpace;
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(gap.section, gap.section)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Soft Proofing")).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                use craft::ui::choice::Swatch;
                let mut dest = app.ui.proof.dest_warning;
                let mut disp = app.ui.proof.display_warning;
                let real = !proof_measuring(ui);
                for (name, label, rgb, on) in [
                    ("button:proofDestWarning", "Show destination gamut warning", [255u8, 40, 40], &mut dest),
                    ("button:proofDisplayWarning", "Show display gamut warning", [40, 90, 255], &mut disp),
                ] {
                    let (id, rect) = ui.allocate_space(vec2(18.0, 18.0));
                    // The warning's own colour, as encoded sRGB, is the face: the swatch stays pressed while the warning is on.
                    let color = craft::theme::Srgba::rgb(f32::from(rgb[0]) / 255.0, f32::from(rgb[1]) / 255.0, f32::from(rgb[2]) / 255.0);
                    let out = Swatch::new(crate::i18n::tr(label).to_owned(), color)
                        .id(id)
                        .selected(*on)
                        .tooltip(crate::i18n::tr(label).to_owned())
                        .show_at(ui, rect);
                    if real {
                        crate::widgets::register_response(name, rect, &out.response);
                        if out.clicked {
                            *on = !*on;
                        }
                    }
                }
                if dest != app.ui.proof.dest_warning || disp != app.ui.proof.display_warning {
                    let _ = app.run("view.softProof", json!({"destWarning": dest, "displayWarning": disp}));
                }
            });
        });
        ui.add_space(gap.row);
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::i18n::tr("Profile:")).font(Tokens::role(ui, TypeRole::Body)).color(t.text_label));
            let cur = app.ui.proof.space;
            let device = app.ui.proof_profile.as_ref().map(|(_, n)| n.clone());
            let shown = device.clone().unwrap_or_else(|| cur.label().to_string());
            let mut pick = false;
            let (_, face_rect) = ui.allocate_space(vec2(170.0, 24.0));
            let face = Button::new(crate::i18n::tr("Profile"))
                .painted(shown)
                .trailing_icon(DisclosureGlyph::dropdown())
                .id_salt("proof-space")
                .show_at(ui, face_rect);
            let real = !proof_measuring(ui);
            if real {
                crate::widgets::register_response("dropdown:proofProfile", face_rect, &face.response);
            }
            Menu::new(crate::i18n::tr("Profile").to_owned()).id_salt("proof-space-menu").values().opened_by(&face.response, Trigger::Click).show(
                ui,
                |ui, _| {
                    let real = !proof_measuring(ui);
                    for s in OutputSpace::ALL {
                        let row = MenuItem::new(s.label().to_owned())
                            .id_salt(("proof-space-item", s.label()))
                            .entry_checked(device.is_none() && cur == s)
                            .show(ui);
                        if real && row.ran {
                            let _ = app.run("view.softProof", json!({"space": s}));
                        }
                    }
                    if let Some(n) = &device {
                        let _ = MenuItem::new(n.clone()).id_salt("proof-space-device").entry_checked(true).show(ui);
                    }
                    if app.services.pick_display_profile.is_some() {
                        let row = MenuItem::new(crate::i18n::tr("Other…").to_owned()).id_salt("proof-space-other").show(ui);
                        if real && row.ran {
                            pick = true;
                        }
                    }
                },
            );
            if pick
                && let Some(path) = app.services.pick_display_profile.as_mut().and_then(|pick| pick().into_iter().next())
                && let Err(e) = app.run("view.softProof", json!({"profile": path}))
            {
                app.toast(ui.ctx(), e);
            }
        });
        if app.ui.proof_profile.is_some() {
            ui.add_space(gap.row);
            let mut intent = app.ui.proof_intent;
            let mut paper = app.ui.proof_paper_ink;
            proof_options(ui, &mut intent, &mut paper);
            if intent != app.ui.proof_intent {
                let _ = app.run("view.softProof", json!({"intent": intent.name()}));
            }
            if paper != app.ui.proof_paper_ink {
                let _ = app.run("view.softProof", json!({"paperInk": paper}));
            }
        }
        ui.add_space(gap.row);
        if proof_button(ui, "button:createProofCopy", "Create Proof Copy", false) {
            let target = app.ui.proof_profile.as_ref().map_or_else(|| app.ui.proof.space.label().to_string(), |(_, n)| n.clone());
            let name = crate::i18n::tr_format!("Proof Copy ({})", target);
            if app.run("photo.virtualCopy", json!({"ids": [id.0], "name": name})).is_ok() {
                app.toast(ui.ctx(), crate::i18n::tr("Proof copy created"));
            }
        }
    });
    divider(ui);
}

// These controls publish their real SDK response, never a second hover-only hit owner.
fn proof_measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

fn proof_register(ui: &egui::Ui, id: &str, response: &egui::Response) {
    if !proof_measuring(ui) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

fn proof_button(ui: &mut egui::Ui, id: &str, label: &str, selected: bool) -> bool {
    use craft::ui::buttons::Button;
    use craft::ui::contract::{Props as _, Show as _};
    let shown = Button::new(crate::i18n::tr(label).to_owned()).id_salt(id).selected(selected).show(ui);
    proof_register(ui, id, &shown.response);
    !proof_measuring(ui) && shown.clicked()
}

/// Edit local proposals only; the caller retains the device-profile gate and command dispatch.
fn proof_options(ui: &mut egui::Ui, intent: &mut lightcraft_engine::proof::ProofIntent, paper: &mut bool) {
    use craft::ui::choice::Checkbox;
    use craft::ui::contract::{Bind, Props as _, Show as _};
    use lightcraft_engine::proof::ProofIntent;
    let mut proposed = *intent;
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::i18n::tr("Intent:")).font(Tokens::role(ui, TypeRole::Body)).color(Tokens::get(ui.ctx()).text_label));
        for (i, label) in [(ProofIntent::Perceptual, "Perceptual"), (ProofIntent::Relative, "Relative")] {
            if proof_button(ui, &format!("button:proofIntent-{}", i.name()), label, *intent == i) {
                proposed = i;
            }
        }
    });
    ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.row);
    let mut value = *paper;
    let shown = Checkbox::new(Bind::bound(&mut value)).id_salt("proofPaperInk").label(crate::i18n::tr("Simulate Paper & Ink").to_owned()).show(ui);
    proof_register(ui, "button:proofPaperInk", &shown.response);
    // Native egui sizing and SDK speculative measurement must not commit a draft.
    if !proof_measuring(ui) {
        *intent = proposed;
        *paper = value;
    }
}

#[cfg(test)]
#[path = "soft_proof_wave155_tests.rs"]
mod soft_proof_wave155_tests;

/// The tile and chevron colours of a clipping button, from the theme's own raised fills: the tile
/// sits one step above the plot's backdrop (`field`, the sunken surface) and the chevron (bright when clipping shows, dim otherwise) stands 3:1 on it in every
/// state and theme.
fn clip_button_colors(t: &Tokens, active: bool, hovered: bool, clipped: bool) -> (Color32, Color32) {
    let tile = if active || hovered { t.pressed } else { t.hover };
    (tile, if clipped || active { t.text } else { t.text_dim })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two clipping chevrons were a fixed dark-grey tile (`from_gray(60)`) with a dimmed mark: on
    /// a light theme they were near-black tiles on a light panel, and the mark barely read.
    #[test]
    fn the_clipping_chevron_stands_3_to_1_against_its_tile_in_every_theme() {
        use crate::theme::ThemeKind;
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            for (active, hovered, clipped) in
                [(false, false, false), (false, false, true), (false, true, false), (true, false, false), (true, true, true)]
            {
                let (tile, mark) = clip_button_colors(&t, active, hovered, clipped);
                let c = crate::widgets::button::contrast(mark, tile);
                assert!(c >= 3.0, "{kind:?} active={active} hovered={hovered} clipped={clipped}: chevron {c:.2}:1 on its tile");
            }
            // the idle tile is the theme's own raised fill, not a fixed gray, and a quiet one next to the plot's backdrop
            let (idle, _) = clip_button_colors(&t, false, false, false);
            assert_ne!(idle, t.field, "{kind:?}: the tile vanishes into the histogram's backdrop");
            assert!(crate::widgets::button::contrast(idle, t.field) < 3.0, "{kind:?}: the tile is a heavy block, not a quiet raised fill");
        }
    }

    #[test]
    fn an_hdr_edit_keeps_its_hdr_histogram_through_8_bit_renders() {
        let ctx = egui::Context::default();
        let id = PhotoId(7);
        let sdr = Histogram::of_hdr(&[], 5.0);
        let sdr = Histogram { hdr: None, ..sdr };
        let hdr = |v: f32| Histogram::of_hdr(&[[v, v, v]], 5.0);
        // nothing kept yet: what arrives
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(sdr.clone()), true), Some(sdr.clone()));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(hdr(2.0)), true), Some(hdr(2.0)));
        // a cached thumbnail's 8-bit histogram (or none) doesn't swap the panel to SDR
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(sdr.clone()), true), Some(hdr(2.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, None, true), Some(hdr(2.0)));
        // the next HDR render replaces it: the histogram follows the slider
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(hdr(4.0)), true), Some(hdr(4.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(sdr.clone()), true), Some(hdr(4.0)));
        // HDR turned off: the SDR histogram at once; other photos keep their own
        assert_eq!(steady_hdr_histogram(&ctx, id, false, Some(sdr.clone()), true), Some(sdr.clone()));
        // an SDR edit never shows an HDR histogram (a stale thumbnail's): its last SDR one instead,
        // or none yet
        assert_eq!(steady_hdr_histogram(&ctx, id, false, Some(hdr(4.0)), true), Some(sdr.clone()));
        assert_eq!(steady_hdr_histogram(&ctx, PhotoId(9), false, Some(hdr(4.0)), true), None);
        assert_eq!(steady_hdr_histogram(&ctx, PhotoId(8), true, Some(sdr.clone()), true), Some(sdr.clone()));
        // the Blending preview's saturated bins show, but are not what the photo falls back to
        assert_eq!(steady_hdr_histogram(&ctx, id, true, Some(hdr(9.0)), false), Some(hdr(9.0)));
        assert_eq!(steady_hdr_histogram(&ctx, id, true, None, true), Some(hdr(4.0)));
    }

    /// Issue #2819: the last HDR drag's histogram is kept in `Renderer`; with HDR switched off, a drag must not read it.
    #[test]
    fn a_drag_with_hdr_off_does_not_read_the_last_hdr_drags_histogram() {
        let id = PhotoId(7);
        let kept = (id, 3, Histogram::of_hdr(&[[2.0, 2.0, 2.0]], 5.0));
        assert!(kept.2.hdr.is_some());
        // a drag of an HDR edit: the small HDR render's histogram
        assert_eq!(live_hdr_histogram(Some(&kept), id, true), Some(kept.2.clone()));
        // HDR switched off, a drag of the SDR edit: the panel's own (SDR) histogram
        assert_eq!(live_hdr_histogram(Some(&kept), id, false), None);
        // another photo, or nothing rendered yet
        assert_eq!(live_hdr_histogram(Some(&kept), PhotoId(8), true), None);
        assert_eq!(live_hdr_histogram(None, id, true), None);
    }

    /// Issue #1751: Windows and Linux read Ctrl where macOS reads Cmd, and a rebound shortcut shows.
    #[test]
    fn reset_tooltip_names_the_shortcut_of_this_platform() {
        let keymap = crate::shortcuts::Keymap::new();
        assert_eq!(reset_tip(&keymap, false), "Reset all edits (Ctrl+Shift+R)");
        assert_eq!(reset_tip(&keymap, true), "Reset all edits (⇧⌘R)");
        let rebound: crate::shortcuts::Keymap = [("develop.reset".to_string(), "Cmd+Alt+R".to_string())].into();
        assert_eq!(reset_tip(&rebound, false), "Reset all edits (Ctrl+Alt+R)");
        let unbound: crate::shortcuts::Keymap = [("develop.reset".to_string(), String::new())].into();
        assert_eq!(reset_tip(&unbound, false), "Reset all edits");
    }
}
