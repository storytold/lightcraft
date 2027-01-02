//! The Detail (loupe) view: the developed photo, before/after, zoom & pan, the filmstrip, and the
//! on-canvas tools (crop, brush/gradient masks, remove spots, white-balance picker).

use craft::theme::TypeRole;
use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, MaskShape};
use lightcraft_geom::{Affine, Point};
use lightcraft_pipeline::geometry::Frame;
use serde_json::json;

use crate::LightcraftApp;
use crate::render::Slot;
use crate::state::{BeforeAfter, ClippingEnd, RightPanel, ToolOverlay, Zoom};
use crate::theme::Tokens;
use crate::widgets::{register, register_geometry};

mod brush;
mod crop;
mod filmstrip;
mod geometry;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod hidden_preview_tests;
pub(crate) mod host;
mod info;
mod lens_blur;
mod look_ahead;
mod masks;
mod pins;
mod point_pick;
pub(crate) use masks::{forget_color_area_press, gradient_press, gradient_tool, gradient_wait_release};
mod retouch;
mod wb_loupe;
mod window;

pub(crate) use brush::settle_wheel_edit;
use brush::{brush_drag, brush_wheel};
pub(crate) use crop::CropOwner;
#[cfg(test)]
pub(crate) use crop::crop_angle_label;
use crop::crop_overlay;
pub(crate) use crop::crop_size_text;
pub(crate) use crop::end_crop_gesture_off_loupe;
#[cfg(test)]
pub(crate) use crop::readout_rect;
#[cfg(test)]
use crop::{crop_overlay_centre, dim_outside_box, flipped_corners, outside_crop_mesh, rotate_cursor_turn, shortest_arc};
#[cfg(test)]
use filmstrip::film_label;
#[cfg(test)]
pub(crate) use filmstrip::film_spoken;
pub(crate) use filmstrip::filmstrip;
use filmstrip::navigator;
pub use geometry::CanvasMap;
#[cfg(test)]
pub(crate) use geometry::focus_box;
use geometry::{animated_rect, middle_pan};
pub(crate) use geometry::{fit_rect, fit_texture_rect, focus_pan, navigate_gesture, output_px, pan_image, render_size, snap_fit_rect, texture_side};
use info::camera_preview_badge;
use info::{
    FILTER_PILL_HEIGHT, FILTER_PILL_INSET, brief_info, filter_pill, filter_pill_shown, info_overlay, info_overlay_extent, label_badge_rect,
    preview_only_pill, quick_name,
};
pub(crate) use info::{RENDERING_AFTER_SECS, SLOW_RENDERING_AFTER_SECS, draw_focus_point, failed_pill, loupe_pill, rendering_overdue_for};
use lens_blur::{lens_blur_brush_overlay, lens_blur_shape_overlay};
pub use look_ahead::LookAhead;
pub(crate) use look_ahead::{Prepare, thumbs_around};
#[cfg(test)]
pub(crate) use look_ahead::{look_ahead, update as update_look_ahead};
use masks::{RegionContext, RegionEdit, color_range_pick, mask_overlay, region_overlay};
pub(crate) use retouch::spot_brush;
use retouch::{eye_overlay, remove_overlay};
pub(crate) use wb_loupe::State as WbLoupeState;
use window::{WindowCtx, WindowRequest, WindowView, draw_window, frame_size, request_window};
pub(crate) use window::{WindowScope, overlay_supports_window};

/// An in-progress on-canvas gesture.
#[derive(Clone, Debug)]
pub enum Gesture {
    /// Lens Blur's fixed focus shape: moving it (`handle` 0) or stretching it sideways (1) or
    /// up and down (2), from `original` (where it was when the drag began).
    LensBlurArea {
        handle: u8,
        original: lightcraft_develop::FocusArea,
    },
    Brush {
        points: Vec<Point>,
        /// Pen pressure (0..1) at each point; empty when no pen pressure was reported (a mouse) or the
        /// brush's Pen Pressure switch is off.
        pressure: Vec<f32>,
        /// A stroke whose effect shows while painting: when (app time) it last went to the photo and
        /// how many points it had then; `None` until it first does (its undo step is open meanwhile).
        live: Option<(f64, usize)>,
        /// The interaction (its serial) a live stroke's undo step is.
        step: Option<u64>,
    },
    /// A primary press with a Remove brush, with its library, photo and brush mode.
    Spot {
        /// Empty when the press hit an existing spot, so a drag can move that spot.
        points: Vec<Point>,
        press: Pos2,
        owner: (u64, PhotoId, &'static str),
    },
    /// Remove tool: dragging spot `spot`'s target (or its source), from normalized pointer position `last`.
    SpotMove {
        spot: usize,
        source: bool,
        last: Point,
        /// `None` once something else (an undo, a script) ended the drag's undo step or changed its spot: the rest
        /// of the drag moves nothing.
        held: Option<retouch::HeldSpot>,
    },
    CropHandle {
        handle: u8,
        start: lightcraft_geom::Rect,
        angle: f64,
    },
    /// Lightroom-style crop: the frame stays put and the image pans under it (the applied rect
    /// moves opposite the pointer; the display translates by the applied delta).
    CropPan {
        /// The crop rect when the pan started (the display offset is measured from it).
        start_rect: lightcraft_geom::Rect,
        /// The normalized offset the pan started from (a pan resumes where the last one left).
        pan0: [f64; 2],
    },
    /// Lightroom-style crop: a new box drawn in the dimmed area, anchored at `a0`
    /// (normalized, straightened frame).
    CropNewBox {
        a0: Point,
        /// A `crop.box` has landed: until one does, the release rolls the interaction back.
        applied: bool,
    },
    /// Straighten tool: a line drawn along something that should be level (or plumb).
    StraightenLine {
        a: Pos2,
    },
    CropRotate {
        start_angle: f64,
        /// Pointer angle about `pivot` at the last frame (egui `Vec2::angle`, radians in (-π, π]).
        last: f32,
        /// Radians the pointer has turned about `pivot` since the press, summed frame by frame so a
        /// sweep past the opposite side of the box carries on instead of folding back.
        turn: f32,
        /// On-screen point the pointer's angle is measured about, fixed when the drag began: the
        /// centre of the crop overlay's corners in the Photoshop style (not
        /// `map.screen(rect.center())`, which treats the straightened-frame rect as oriented-image
        /// coords, so an off-centre box would still turn about the photo), the photo's centre in
        /// the Lightroom style, where the photo is what turns.
        pivot: Pos2,
        /// The crop as it stood when the drag began, so every step shrinks from the drawn crop
        /// rather than from the previous step's shrunken one (issue #1794).
        start_rect: lightcraft_geom::Rect,
    },
    Pan {
        start: (f32, f32),
        at: Pos2,
    },
    /// Dragging component `comp` of `mask`: its pin (`handle` 0), a linear gradient's start (1)
    /// or end (2), a radial one's edges (1..4) or rotation (5), or a radial (6) or linear (7) one
    /// being drawn.
    MaskHandle {
        mask: u32,
        comp: usize,
        handle: u8,
        original_shape: MaskShape,
    },
    /// Guided Upright: a guide being drawn from `a` (normalized transformed coordinates).
    Guide {
        a: Point,
    },
    /// Guided Upright: dragging the endpoint `end` (0 = `guide.0`, 1 = `guide.1`) of guide `i`,
    /// from where the pointer went down (`from` — egui forgets the press origin at the release).
    GuideEndpoint {
        i: usize,
        end: usize,
        from: Pos2,
    },
    /// Red Eye: an ellipse being dragged from corner `a` (normalized).
    Eye {
        a: Point,
    },
    /// Colour Range eyedropper: a rectangle being dragged from corner `a` (normalized) over `photo`,
    /// for the selected mask `mask`.
    ColorArea {
        photo: PhotoId,
        mask: Option<u32>,
        a: Point,
    },
    /// Targeted adjustment drag from `at` (normalized); `acc` = vertical travel not yet applied.
    Targeted {
        at: Point,
        acc: f32,
    },
    /// A drag of one of the histogram's tonal zones (see [`super::histogram`]): the control the
    /// press locked and the unrounded value its sideways travel has reached. It holds no canvas
    /// geometry: the zone stays locked wherever the pointer goes.
    HistogramDrag {
        control: &'static str,
        value: f64,
        /// Library generation and serial of the interaction the drag began.
        owner: (u64, u64),
    },
}

/// Draw the Develop loupe: the optional filmstrip, the fitted or zoomed photo (before/after and
/// full-screen aware), crop overlays and the render requests for the current view, or, when no
/// photo is active, the empty-library message if the library is empty and "No photo selected"
/// otherwise.
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let full = ui.max_rect();
    let fullscreen = app.ui.fullscreen;
    let show_film = app.ui.filmstrip && !fullscreen;
    let film_h = if show_film { crate::state::film_height(app.ui.film_height, full.height()) } else { 0.0 };
    let canvas = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - film_h));
    app.canvas_rect = Some(canvas);
    if show_film {
        filmstrip(app, ui, Rect::from_min_max(pos2(full.left(), canvas.bottom()), full.max), full.height());
    }
    let Some(id) = app.session.active() else {
        show_no_photo(app, ui, canvas);
        return;
    };
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return };
    brief_info(app, ui.ctx(), id);
    let d = (*photo.develop).clone();
    // Hide the mask handles along with their effects. Full-screen preview hides all tools.
    let right = if fullscreen || app.mask_effects_hidden() { RightPanel::None } else { app.ui.right };
    let crop_tool = right == RightPanel::Crop;
    let frame = Frame::with_lens(photo.width.max(1) as usize, photo.height.max(1) as usize, &d, !crop_tool, photo.embedded_lens.as_deref());
    let aspect = frame.aspect() as f32;
    let ppp = ui.ctx().pixels_per_point();
    let area = canvas.shrink(loupe_margin(fullscreen, crop_tool));
    let native = output_px(&frame);
    let texture_side = texture_side(ui.ctx());
    // two views (before, after): side by side or stacked
    let split = matches!(app.ui.before_after, BeforeAfter::SideBySide | BeforeAfter::TopBottom);
    let split_view = matches!(app.ui.before_after, BeforeAfter::Split | BeforeAfter::SplitTopBottom);
    let areas = view_areas(app.ui.before_after, area);
    let main_area = *areas.last().unwrap_or(&area);
    let visible_texture_aspect = visible_texture_aspect(app, id, &d, crop_tool);
    // Follow the texture only where it really differs (an unsupported raw's embedded JPEG with
    // another crop): a texture's whole-pixel size is a little off the exact aspect, and the crop
    // tool's overlays need the frame's own geometry.
    let display_aspect = visible_texture_aspect.filter(|a| !crop_tool && (a / aspect - 1.0).abs() > 0.02).unwrap_or(aspect);
    let mut resp = ui.interact(canvas, egui::Id::unique("loupe"), Sense::click_and_drag());
    announce_photo(app, &resp, &photo);
    leave_press_behind(app, ui, &mut resp, id);
    let open_before = app.session.interaction_serial();
    let mut target_rect = fit_rect(main_area, display_aspect, app.ui.zoom, native, ppp, app.ui.pan);
    let mut img_rect = animated_rect(ui.ctx(), &mut app.ui.zoom_anim, target_rect);
    let in_pane = |pane: Rect, image: Rect| image.translate(pane.center() - main_area.center());
    brush_wheel(app, ui, &resp, right);
    let navigating = areas.iter().any(|&view_area| {
        let view_img = in_pane(view_area, img_rect);
        navigate_gesture(app, ui, &resp, view_area, view_img, native) || middle_pan(app, ui, &resp, view_area, view_img)
    });
    if navigating {
        target_rect = fit_rect(main_area, display_aspect, app.ui.zoom, native, ppp, app.ui.pan);
        img_rect = target_rect;
    }
    let before_img = in_pane(areas[0], img_rect);
    let before_target = in_pane(areas[0], target_rect);
    app.image_rect = Some(img_rect);
    let after_pane = if split { main_area } else { canvas };
    app.after_pane = Some(after_pane);
    // request renders: the loupe at display resolution (drafts during drags)
    let interacting = app.session.interaction.is_some();
    let overlay = view_overlay(app, &d);
    // a drag drafts at full size where the GPU draws the view (by the GPU's own rule, `handles`;
    // `ready` first: `available` would wait for a device still being created)
    let mask_limit = lightcraft_pipeline::masks::cap_for(photo.width as usize, photo.height as usize);
    let gpu = interacting && gpu_draws_view(app, overlay, &d, mask_limit);
    let shown = app.renderer.textures.get(&Slot::Main).filter(|t| t.photo == id && t.quick.is_none()).map(|t| (t.key, t.ms));
    let drag = app.session.interaction.as_ref().map(|i| (i.photo, i.label.as_str()));
    let now = ui.input(|i| i.time);
    let draft = app.drag_scale.scale(drag, gpu, shown.map(|(key, _)| key), now);
    // render at the final size: a click-zoom animation only changes how the result is drawn
    let native_long = native[0].max(native[1]);
    let drawn_long = target_rect.width().max(target_rect.height()) * ppp;
    // the whole frame at about canvas size; the zoomed part of it is a window render (below)
    let window_scope = WindowScope { id, look: d.hash64(), pan: app.ui.pan, crop_tool, pane_size: after_pane.size() * ppp, drawn_long };
    // Diagnostic views that need whole-frame context, or reads too far for one window, still
    // render the whole frame at the size it is drawn. Mask overlays and soft proofing (both act
    // pixel by pixel) are window-safe.
    let map = CanvasMap::new(&frame, img_rect);
    let (crop_lr, crop_pan, crop_angle) = crop_display(app, &d, &map, crop_tool, id);
    let transformed = crop_lr && (crop_angle.abs() > f64::EPSILON || crop_pan != egui::Vec2::ZERO);
    // Window tiles use untransformed photo coordinates. While the crop moves the image,
    // request a whole-frame render at the zoomed size instead of a canvas-sized stand-in.
    let windows = !transformed && overlay_supports_window(overlay);
    let sizes =
        crate::region::ViewSizes { drawn_long, canvas_long: canvas.width().max(canvas.height()) * ppp, native_long, texture_side, draft, windows };
    let (plan, retry_edge) = loupe_plan(app, window_scope, sizes);
    // time the full-size drafts where they are what shows: under a window the whole-frame draft
    // is small anyway, and the frame's time is the window's upload
    if let Some((key, ms)) = shown.filter(|_| plan.window_edge.is_none()) {
        app.drag_scale.observe(key, ms, app.perf.host_frame_ms);
    }
    // a pinch changes the zoom every frame: keep the sizes of before it until it is quiet
    let plan = app.size_hold.apply(id, now, navigating, plan);
    // the drawn size in pixels, clamped first: a NaN or negative float must not become a size
    let drawn_px = |points: f32| (points * ppp).round().clamp(0.0, 65_536.0) as usize;
    let fit_px = app.size_hold.display_fit(now, navigating, [drawn_px(target_rect.width()), drawn_px(target_rect.height())]);
    if app.size_hold.holding(now) {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(crate::region::HOLD_SECS));
    }
    // At rest the whole frame renders at no less than the preview source level: the source is then
    // copied 1:1 (no resample in the pipeline, whose prefilter and bilinear pass soften detail near
    // the output's limit) and shrunk once, by the Lanczos display fit below.
    // (zoomed in under a window render, the whole frame is hidden: it stays canvas-sized)
    let want = whole_frame_edge(app, interacting, &plan, native_long, texture_side);
    // The short side is rounded, not truncated: a truncated box (2560 x 1706 for a 2560 x 1707
    // source) made the render a slightly anisotropic resample of its source, a 2-tap blur along
    // one axis only. A box that matches the source to rounding is rendered at exactly its size.
    let (rw, rh) = render_size(want, aspect);
    note_loupe_edge(app, sizes.canvas_long, !interacting && !split && !split_view);
    // hover and before renders are stand-ins: the preview size is plenty and keeps them cheap
    let se = app.ui.settings.stand_in_edge(want, texture_side);
    let (sw, sh) = render_size(se, aspect);
    let ask = LoupeAsk { id, with_crop: !crop_tool, interacting, fit_px, overlay };
    let settling = request_main_or_settle(app, ui, &ask, [rw, rh], plan.window_edge.is_none(), now);
    // hovering a preset or profile: the photo with that look, shown instead of the loupe render
    // once it is ready (nothing is committed)
    let hover_key = request_hover(app, &ask, [sw, sh]);
    // until the loupe has this photo: show its cached render / embedded preview / a thumbnail
    request_stand_in(app, id, want, !crop_tool);
    let show_before = app.ui.before_after == BeforeAfter::Original || ui.input(|i| i.key_down(egui::Key::Backslash));
    // (the Before render waits for a settled photo like the loupe's own)
    if !settling && (split || show_before || split_view) {
        request_before(app, &ask, [sw, sh]);
    }
    // zoomed past what the whole-frame render holds: also render the part on screen, at no more
    // than 100 % (the GPU magnifies beyond that), for each side that is shown. Mask overlays and
    // soft proofing use the same window; diagnostic overlays that need whole-frame context do not.
    let windowable_view = windows && hover_key.is_none() && crate::region::same_aspect(display_aspect, aspect);
    let holding = navigating || app.size_hold.holding(now);
    let window_edge = if holding { plan.window_edge } else { retry_edge };
    if windows && hover_key.is_some() && crate::region::same_aspect(display_aspect, aspect) {
        keep_window_source_while_hovering(app, id, window_edge.map(|edge| frame_size(edge, aspect)), !crop_tool);
    }
    let window_ctx = WindowCtx {
        scope: window_scope,
        overlay,
        frame_edge: window_edge.filter(|_| windowable_view),
        aspect,
        ppp,
        texture_side,
        interacting,
        holding,
    };
    // (stepping fast: no window is asked for until the photo stays, as for the frame above)
    let window_views = if window_ctx.frame_edge.is_some() && !settling {
        let mode = ViewMode { split, show_before, split_view };
        window_views(mode, &Views { img_rect, target_rect, before_img, before_target, areas: &areas, main_area, canvas })
    } else {
        Vec::new()
    };
    let windows = request_windows(app, ui.ctx(), &window_ctx, window_views);
    for slot in [Slot::Main, Slot::Before, Slot::Region, Slot::RegionBefore, Slot::Hover] {
        app.renderer.set_texture_zoom(slot, app.ui.zoom);
    }
    let single = hover_key.is_none() && !split && !show_before && !split_view && !interacting;
    let camera_full = request_camera_full(app, &photo, single && !windows.is_empty(), native_long.min(texture_side), !crop_tool, overlay);
    if let Some(ready) = plan_neighbours(app, ui.ctx(), &ask, &photo, want.max(8), settling) {
        prefetch_neighbours(app, main_area, ppp, texture_side, !crop_tool, ready);
    }
    let p = ui.painter_at(canvas);
    let turn = transformed.then_some((crop_pan, crop_angle));
    // where each texture was painted, for the right-click menu's hit test (issue #4102)
    let painted_at = std::cell::RefCell::new(Vec::new());
    let draw = |slot: Slot, r: Rect, clip: Rect| {
        let (what, rect, outline) = draw_slot(app, &p, id, ppp, &SlotDraw { slot, r, clip, turn });
        painted_at.borrow_mut().extend(outline);
        (what, rect)
    };
    // soft proofing: a paper-white surround and the proof's name, as Lightroom shows it
    if app.ui.soft_proof && !fullscreen {
        proof_surround(app, &p, canvas);
    }
    let (shown, painted);
    // the Before label's pill, painted once the window renders are down (they would cover it)
    let mut before_badge: Option<(Rect, std::sync::Arc<egui::Galley>)> = None;
    let mut none_up = false;
    // below what else lives in the canvas' top-left corner: the filter pill, the info overlay
    let pill_inset = if !fullscreen && filter_pill_shown(app) { FILTER_PILL_INSET + FILTER_PILL_HEIGHT } else { 0.0 };
    let badge_top_inset = pill_inset.max(info_overlay_extent(app, &p, &photo));
    let wipe = wipe_cut(app, id, turn, [img_rect, canvas]);
    if split {
        // each view stays in its pane: zoomed in, a photo reaches past it (and would cover the
        // other view's margins with its whole-frame render, magnified and blurred)
        let br = before_img;
        // an edited photo has no stand-in for Before (#2248): an empty Before pane says why (its own
        // render's failure, or that it is rendering), as the loupe does without Before
        let (before_shown, _) = draw(Slot::Before, br, areas[0]);
        none_message(app, ui, &p, areas[0], id, Slot::Before, before_shown);
        (shown, painted) = draw(Slot::Main, img_rect, main_area);
        split_labels(&p, &canvas_text(app, &t), [(br, areas[0]), (img_rect, main_area)]);
    } else if show_before {
        (shown, painted) = draw(Slot::Before, img_rect, canvas);
        // an edited photo has no stand-in for Before (#2248): say why the view is empty
        none_message(app, ui, &p, canvas, id, Slot::Before, shown);
        // on the photo itself, so it gets the hover label's dark pill to stay readable over light
        // pictures; painted after the window renders below, which would cover it zoomed in
        let g = p.layout_no_wrap(crate::i18n::tr("Before").to_string(), Tokens::role_ctx(p.ctx(), TypeRole::Label), t.photo_mark);
        before_badge = Some((label_badge_rect(img_rect, canvas, g.size(), badge_top_inset), g));
    } else if let Some((_key, label)) = &hover_key
        && let Some(tex) = app.renderer.textures.get(&Slot::Hover).filter(|t| t.photo == id)
    {
        // the hovered look is the edits with it, so a wipe keeps it on the After side too (#2248), with its label
        let after_side = wipe.after_clip(app.ui.before_after);
        (_, painted) = draw(Slot::Hover, img_rect, after_side);
        let g = p.layout_no_wrap(label.to_string(), Tokens::role_ctx(p.ctx(), TypeRole::Label), t.photo_mark);
        let bg = label_badge_rect(fit_texture_rect(img_rect, tex.size), after_side, g.size(), badge_top_inset);
        paint_badge(&p, bg, g);
        shown = "hover";
    } else {
        // a wipe draws the After view only on its side of the line: the Before side is the Before view's (#2248)
        let after_side = wipe.after_clip(app.ui.before_after);
        (shown, painted) = draw(Slot::Main, img_rect, after_side);
        none_up = none_message(app, ui, &p, after_side, id, Slot::Main, shown);
    }
    // (forgets the wait unless the canvas is still empty and waiting; a stand-in that lands now carries
    // the wait on to the pill, so it covers the whole render, not each display state on its own)
    let empty_wait = end_empty_wait(ui.ctx(), id, none_up, now);
    // a wipe shows the Before whole-frame render on its side of the line…
    let line = crate::region::wipe_line(wipe.cut, canvas);
    let mut painted_at = painted_at.into_inner();
    painted_at.extend(draw_wipe_before(app, ui, &p, id, ppp, &wipe, show_before));
    let camera_drawn = draw_camera_full(app, &p, id, img_rect, display_aspect, window_cover(&windows), &camera_full).map(|(matched, outline)| {
        painted_at.push(outline);
        matched
    });
    // …and the window renders go over the whole-frame ones, all of them, where they belong in the
    // frame (clipped to their pane, or their side of the line).
    let drawn = draw_windows(app, &p, &window_ctx, &windows, [canvas, img_rect], (show_before, split), &mut painted_at);
    let shown = shown_after_windows(shown, camera_drawn.is_some(), drawn);
    let grid = app.ui.composition_grid && !crop_tool && !split && !split_view && shown != "none";
    let grid_rect = grid.then(|| {
        // A whole-frame stand-in can have a different aspect. Window renders and the full-size
        // camera preview instead use the loupe's image coordinates.
        if drawn.any || camera_drawn.is_some() { img_rect } else { painted }
    });
    composition_grid(&p, &t, grid_rect);
    app.loupe_shown = Some((id, shown));
    app.loupe_timing.observe(id, shown, now);
    // the camera's own JPEG is on screen, not LightCraft's rendering of the raw: say so (once), so
    // colour and tone are not judged on it (PERF-CULL-4; Lightroom Classic badges its embedded
    // previews). Not over a window render, which is LightCraft's own, nor over the JPEG matched to
    // LightCraft's render (#5629).
    if camera_jpeg_shown(app, &photo, shown, drawn, camera_drawn == Some(true)) {
        camera_preview_badge(ui, canvas, img_rect.intersect(canvas));
    }
    if let Some((bg, g)) = before_badge {
        paint_badge(&p, bg, g);
        register(ui, "canvas:beforeLabel", bg);
    }
    // the line of a wipe over both
    draw_wipe_line(app.ui.before_after, &p, turned_corners(img_rect, wipe.main_turn), line);
    let over = OverPhoto { photo: &photo, d: &d, map: &map, canvas, img_rect, fullscreen, crop_tool, crop_transformed: transformed };
    photo_overlays(app, ui, &p, &over);
    let selecting_area = !navigating && super::scopes::area::select(app, ui, &resp, img_rect, canvas);
    // Cursor selection must also run on gesture frames, when tool input is suppressed.
    let own_cursor = matches!(right, RightPanel::Crop | RightPanel::Masking | RightPanel::Remove | RightPanel::RedEye);
    if !selecting_area && (!own_cursor || (right == RightPanel::Masking && app.ui.tool == "maskPointColor")) {
        general_cursor(app, ui, &resp, img_rect, main_area);
    }
    let busy = navigating || selecting_area || !app.ui.tool.is_empty() || app.space_hand.is_some();
    pins::show(app, ui, id, img_rect, busy);
    if !navigating && !selecting_area {
        let tv = ToolView { right, map: &map, frame: &frame, d: &d, id, split, native, aspect, painted_at: &painted_at };
        tool_interaction(app, ui, &resp, &tv, &Views { img_rect, target_rect, before_img, before_target, areas: &areas, main_area, canvas });
    } else {
        app.cancel_spot_stroke();
    }
    // Space held over a tool: the view's hand takes the pointer from it (#1895)
    crate::space_hand::interact(app, ui, canvas, (main_area, img_rect), split.then(|| (areas[0], before_img)));
    // drawn and hit-tested above the loupe and its tools: clicks on it pan
    let nav = navigator(app, ui, (canvas, main_area), img_rect, id);
    // what is on screen isn't the render on its way (a stand-in, the last render after an edit,
    // a magnified frame under its window): say so once that has lasted a moment
    let coming = render_coming(app, shown, &windows, ViewMode { split, show_before, split_view });
    let keys =
        [Slot::Main, Slot::Before, Slot::Region, Slot::RegionBefore].map(|s| app.renderer.textures.get(&s).filter(|t| t.photo == id).map(|t| t.key));
    let rendering = ui.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or(egui::Id::unique("loupe-rendering"), (id, None));
        pill_overdue(state, id, keys, coming, (now, rendering_wait(app)), empty_wait)
    });
    // the render failed while a stand-in is up: what is on screen is all there will be (also while
    // a library change retries it)
    let failed = failed_render(app, id, !rendering && (!show_before || split), shown);
    if rendering || failed.is_some() || crate::thumb::offline_original(app, &photo).is_some() {
        let over = if crop_tool { canvas } else { img_rect.intersect(if split { main_area } else { canvas }) };
        let over = if over.is_positive() { over } else { canvas };
        status_pill(ui, app, &photo, [canvas, over], nav, failed);
    }
    if !fullscreen {
        photo.preview_only.as_deref().inspect(|why| preview_only_pill(ui, canvas, why));
    }
    loupe_context_menu(app, ui, &resp, id, &painted_at);
    note_press_step(app, open_before);
}

/// An edit opened in this pass (before it, `open_before` was) is the press's own: the loupe's tools opened it, as other
/// clients' commands run between passes.
fn note_press_step(app: &mut LightcraftApp, open_before: Option<u64>) {
    let open = app.session.interaction_serial();
    if !app.drawing_offscreen
        && open.is_some()
        && open != open_before
        && let Some(press) = &mut app.press
    {
        press.step = open;
    }
}

/// A mouse press the loupe follows ([`leave_press_behind`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Press {
    /// The photo (library generation and id) it was made on.
    photo: (u64, u64),
    button: egui::PointerButton,
    /// The button was let go in an earlier pass: only the gesture it began can be left.
    over: bool,
    /// The interaction (its serial) its gesture opened last.
    step: Option<u64>,
}

/// A press belongs to the photo it went down on. Once another photo is active, the gesture it began is dropped
/// (what a drag already did to its own photo stays, as one undo step) and it starts no other: neither its click
/// nor its drag or release reaches the new photo. Crop and histogram drags know their own photo, and the hand
/// goes on panning.
fn leave_press_behind(app: &mut LightcraftApp, ui: &egui::Ui, resp: &mut egui::Response, id: PhotoId) {
    // a headless screenshot's frame has no pointer: it would take the held button for a release
    if app.drawing_offscreen {
        return;
    }
    let here = (app.session.library_generation(), id.0);
    let last = app.press;
    let (pressed, released, down, holding) = ui.input(|i| {
        use egui::PointerButton::{Middle, Primary, Secondary};
        let p = &i.pointer;
        let pressed = [Primary, Secondary, Middle].into_iter().find(|b| p.button_pressed(*b));
        let holding = last.is_some_and(|l| !l.over && p.button_down(l.button) && !p.button_pressed(l.button));
        (pressed, p.any_released(), p.any_down(), holding)
    });
    let held = down || released;
    // another button pressed while the first is held belongs to the first one's press. (the photo as the frame began: a
    // keyboard step in this same frame has run since the button went down)
    let fresh = pressed.filter(|_| !holding).map(|button| Press { photo: app.frame_photo.unwrap_or(here), button, over: false, step: None });
    // a stroke whose tool was put away before the release never saw it: once its press has ended, or another begins,
    // it is over. (a brush stroke that shows on the photo stays there: its undo step is closed)
    let ended = last.is_some_and(|l| l.over || !held);
    if ended || (fresh.is_some() && !released) {
        app.drop_stroke();
    }
    // so is a live brush stroke whose undo step was ended, or replaced by another client's edit
    if matches!(app.gesture, Some(Gesture::Brush { live: Some(_), step, .. }) if step != app.session.interaction_serial()) {
        app.cancel_brush_gesture();
    }
    // a release in the same frame as a new press ends the older one, which is judged first
    let judged_first = released && last.is_some_and(|l| !l.over);
    if fresh.is_some() && !judged_first {
        app.press = fresh;
    }
    if let Some(left) = app.press.filter(|p| p.photo != here) {
        use egui::response::Flags;
        resp.flags.remove(Flags::CLICKED | Flags::DRAG_STARTED | Flags::DRAG_STOPPED);
        // a picked gradient draws nothing with this press either
        ui.data_mut(|d| {
            d.remove::<Pos2>(gradient_press());
            if held {
                d.insert_temp(gradient_wait_release(), true);
            }
        });
        let drop = !matches!(
            app.gesture,
            None | Some(
                Gesture::CropHandle { .. }
                    | Gesture::CropPan { .. }
                    | Gesture::CropNewBox { .. }
                    | Gesture::CropRotate { .. }
                    | Gesture::HistogramDrag { .. }
            )
        );
        if drop {
            app.gesture = None;
            app.brush_live = None;
            // (picking a photo ends the drag itself; any other way of getting here must not leave it open. An edit
            // another client opened is that client's to end)
            if left.step.is_some() && left.step == app.session.interaction_serial() {
                app.end_drag();
            }
        }
    }
    if fresh.is_some() && judged_first {
        app.press = fresh;
    }
    if !held {
        app.press = None;
    } else if !down && let Some(press) = &mut app.press {
        // (its tool sees the release later in this pass)
        press.over = true;
    }
}

/// Names the loupe for screen readers as the grid names the same photo (file, rating, flag, label), not
/// just "Photo".
fn announce_photo(app: &LightcraftApp, resp: &egui::Response, photo: &lightcraft_catalog::Photo) {
    crate::widgets::announce(resp, crate::i18n::tr_format!("Photo: {name}", name = super::grid::photo_spoken(&app.session.catalog, photo)));
}

/// Where a texture was painted: its outline on screen (moved and turned as it was drawn) and the
/// clip it was painted under. A click is on the photo when it lands inside both.
type Outline = ([Pos2; 4], Rect);

/// Whether `p` lands on one of the textures painted this frame.
fn on_photo(photos: &[Outline], p: Pos2) -> bool {
    photos.iter().any(|(q, clip)| clip.contains(p) && in_quad(q, p))
}

/// Whether `p` lies inside (or on the edge of) the convex quadrilateral `q`, corners in order: on
/// the same side of all four edges.
fn in_quad(q: &[Pos2; 4], p: Pos2) -> bool {
    let side = |i: usize| (q[(i + 1) % 4] - q[i]).x * (p - q[i]).y - (q[(i + 1) % 4] - q[i]).y * (p - q[i]).x;
    let s = [side(0), side(1), side(2), side(3)];
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

/// The Lightroom-style crop's display transform, as `(on, pan, angle)`: the image turns with the
/// angle and slides with the pan under the fixed frame (the offset is the applied rect's own
/// movement, kept in photo coordinates so it follows zoom and flips; it survives the release — the
/// photo keeps sitting where the pan left it — until the tool closes or the rect changes by
/// anything but a crop gesture: undo, Reset, a command, the keyboard). `on` is false in the
/// Photoshop-style crop, where the image is drawn straight.
fn crop_display(app: &mut LightcraftApp, d: &DevelopSettings, map: &CanvasMap, crop_tool: bool, id: PhotoId) -> (bool, egui::Vec2, f64) {
    let lr = crop_tool && app.ui.settings.crop_lightroom() && app.ui.tool != "guidedUpright";
    let angle = crop::display_angle(d.crop.geometry.angle, d.crop.flip_h, d.crop.flip_v);
    // a pan survives the release but belongs to the photo it was made on: switching photos
    // (while the crop tool stays open, in either crop style) clears it, so the new photo is not
    // drawn with the previous one's offset
    let owner = (app.session.library_generation(), id.0);
    if app.ui.crop_pan_photo != Some(owner) {
        app.ui.crop_pan_norm = [0.0; 2];
        app.ui.crop_pan_rect = None;
        app.ui.crop_pan_photo = Some(owner);
    }
    // a crop gesture begun on the previous photo holds that photo's start rect; the switch already
    // ended its engine interaction, so only the gesture is dropped (whatever became of the pan's
    // own record, which a `ui.set` once rebuilt)
    crop::drop_foreign_crop_gesture(app, id);
    if !lr {
        app.ui.crop_pan = egui::Vec2::ZERO;
        app.ui.crop_pan_norm = [0.0; 2];
        app.ui.crop_pan_rect = None;
        return (false, egui::Vec2::ZERO, angle);
    }
    let rect = d.crop.geometry.rect;
    match &app.gesture {
        Some(Gesture::CropPan { start_rect, pan0 }) => {
            let (c0, c1) = (start_rect.center(), rect.center());
            app.ui.crop_pan_norm = [pan0[0] + (c0.x - c1.x), pan0[1] + (c0.y - c1.y)];
        }
        // another crop gesture is in progress: the offset stays as it was
        Some(Gesture::CropHandle { .. } | Gesture::CropRotate { .. } | Gesture::CropNewBox { .. } | Gesture::StraightenLine { .. }) => {}
        // the rect changed with no crop gesture behind it (undo, Reset, a command, the keyboard): the
        // offset no longer describes it
        _ if app.ui.crop_pan_rect != Some(rect) => app.ui.crop_pan_norm = [0.0; 2],
        _ => {}
    }
    app.ui.crop_pan_rect = Some(rect);
    // the offset on screen: linear in the photo's display, so it follows zoom and flips
    let [nx, ny] = app.ui.crop_pan_norm;
    let pan = map.screen(Point::new(0.5 + nx, 0.5 + ny)) - map.screen(Point::new(0.5, 0.5));
    app.ui.crop_pan = pan;
    (true, pan, angle)
}

/// The loupe's right-click menu: zoom commands and the grid's photo menu on the photo; around it,
/// the Loupe Background colours (issue #4102).
fn loupe_context_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, id: PhotoId, photos: &[Outline]) {
    use craft::ui::contract::Show as _;
    // where the right-click that opened the menu landed, kept while the menu stays open and
    // forgotten once it closes: Shift+F10, the Menu key and a screen reader open the photo menu
    let key = egui::Id::unique("loupe-menu-background");
    if resp.secondary_clicked() {
        let around = resp.interact_pointer_pos().is_some_and(|p| !on_photo(photos, p));
        // (the pointer is on the menu by the time a row runs)
        let place = super::scopes::hovered_point(app, &resp.ctx);
        resp.ctx.data_mut(|d| {
            d.insert_temp(key, around);
            d.insert_temp(key.with("place"), place);
        });
    }
    let around = resp.ctx.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    let mut open = false;
    host::context_menu(ui, resp, crate::i18n::tr("Photo"), |ui| {
        open = true;
        if around {
            background_menu(app, ui);
            return;
        }
        craft::ui::menu::Menu::submenu_row(ui, crate::i18n::tr("Zoom"), |ui, _| {
            for (label, cmd) in [("Fit", "view.zoomFit"), ("100%", "view.zoom100"), ("Zoom In", "view.zoomIn"), ("Zoom Out", "view.zoomOut")] {
                if craft::ui::menu::MenuItem::new(crate::i18n::tr(label)).show(ui).ran {
                    let _ = app.run(cmd, json!({}));
                }
            }
        });
        if let Some(place) = resp.ctx.data(|d| d.get_temp::<Option<[f32; 2]>>(key.with("place"))).flatten() {
            pin_here(app, ui, id, place);
        }
        craft::ui::display::Divider::horizontal().show(ui);
        super::grid::context_menu(app, ui, id);
    });
    if !open && !resp.secondary_clicked() {
        resp.ctx.data_mut(|d| {
            d.remove::<bool>(key);
            d.remove::<Option<[f32; 2]>>(key.with("place"));
        });
    }
}

/// The photo menu's row that pins the pixel values of the point right-clicked, while the values have a place to show.
fn pin_here(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, place: [f32; 2]) {
    use craft::ui::contract::{Props as _, Show as _};
    if !crate::pixel_pins::on_photo(app) {
        return;
    }
    let room = crate::pixel_pins::of(app, id).len() < crate::pixel_pins::MAX;
    let row = craft::ui::menu::MenuItem::new(crate::i18n::tr("Pin Pixel Values Here")).enabled(room).show(ui);
    if host::live(ui) {
        crate::widgets::register_response("loupeMenu:pinPixelValues", row.response.rect, &row.response);
    }
    if row.ran
        && let Err(e) = app.run("view.pixelPins", json!({"add": place}))
    {
        app.toast_error(ui.ctx(), e);
    }
}

/// Text painted straight on the canvas (render messages, Before / After labels) in colours that read
/// on the chosen Loupe Background. The theme colour keeps the theme's text, and so does soft
/// proofing's paper-white surround, except in full screen, which shows the chosen colour instead.
fn canvas_text(app: &LightcraftApp, t: &Tokens) -> Tokens {
    let surround = app.ui.soft_proof && !app.ui.fullscreen;
    let Some(bg) = app.ui.settings.loupe_background.color().filter(|_| !surround) else { return *t };
    let (text, text_dim) = canvas_palette(bg);
    Tokens { text, text_dim, ..*t }
}

/// Text and dim text for a fixed canvas colour, both at 4.5:1 or more (AGENTS.md rule 21): dark
/// grays (`#0c0c0c`, `#262626`) where black reads better than white, light ones (`#eeeeee`,
/// `#b4b4b4`) otherwise, each moved toward black or white only as far as 4.5:1 needs. Only Medium
/// Gray (`#777777`) needs it: there only near-black reaches 4.5:1 (black 4.69:1, white 4.48:1), so
/// text and dim text are almost the same.
pub(crate) fn canvas_palette(bg: Color32) -> (Color32, Color32) {
    use crate::widgets::button::contrast;
    let dark = contrast(Color32::BLACK, bg) >= contrast(Color32::WHITE, bg);
    let readable = |gray: u8| {
        let mut v = gray;
        while contrast(Color32::from_gray(v), bg) < 4.5 && v != 0 && v != 255 {
            v = if dark { v - 1 } else { v + 1 };
        }
        Color32::from_gray(v)
    };
    if dark { (readable(0x0c), readable(0x26)) } else { (readable(0xee), readable(0xb4)) }
}

/// The right-click menu around the photo: the Loupe Background colours, the current one checked.
fn background_menu(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use crate::state::LoupeBackground;
    use craft::ui::contract::Show as _;
    let current = app.ui.settings.loupe_background;
    for b in LoupeBackground::ALL {
        if craft::ui::menu::MenuItem::new(crate::i18n::tr(b.label())).check(current == b).show(ui).ran {
            let _ = app.run("view.loupeBackground", json!({"color": b.id()}));
        }
        if b == LoupeBackground::Theme {
            craft::ui::display::Divider::horizontal().show(ui);
        }
    }
}

/// Place the thirds on the full image before clipping to the viewport. The opposing theme
/// colours keep the single-pixel line visible across both bright and dark parts of the photo.
pub(super) fn composition_grid(p: &egui::Painter, t: &Tokens, img: Option<Rect>) {
    let Some(img) = img else { return };
    let p = p.with_clip_rect(img);
    if !p.clip_rect().is_positive() {
        return;
    }
    let pixel = 1.0 / p.pixels_per_point();
    let edge = Stroke::new(3.0 * pixel, t.ring_inner.gamma_multiply(0.55));
    let line = Stroke::new(pixel, t.ring_active);
    let at = |(u, v)| img.min + vec2(img.width() * u, img.height() * v);
    for path in super::crop_overlay::paths(crate::state::CropOverlay::Thirds, 0, img.width(), img.height()) {
        if let &[a, b] = path.as_slice() {
            let points = [at(a), at(b)];
            p.line_segment(points, edge);
            p.line_segment(points, line);
        }
    }
}

/// A fine grid while a transform (geometry) slider is dragged, to judge verticals.
fn transform_grid(app: &LightcraftApp, p: &egui::Painter, img_rect: Rect) {
    if app.ui.dragging_control.as_deref().is_some_and(|c| c.starts_with("geometry.")) {
        let n = 12;
        let stroke = Stroke::new(1.0, Tokens::get(p.ctx()).mark(70));
        for i in 1..n {
            let fx = img_rect.left() + img_rect.width() * i as f32 / n as f32;
            p.line_segment([pos2(fx, img_rect.top()), pos2(fx, img_rect.bottom())], stroke);
        }
        let rows = ((n as f32) * img_rect.height() / img_rect.width()).round().max(2.0) as usize;
        for i in 1..rows {
            let fy = img_rect.top() + img_rect.height() * i as f32 / rows as f32;
            p.line_segment([pos2(img_rect.left(), fy), pos2(img_rect.right(), fy)], stroke);
        }
    }
}

/// The photo's face boxes and the name box on them.
fn face_boxes(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    map: &CanvasMap,
    photo: &lightcraft_catalog::Photo,
    d: &DevelopSettings,
) {
    let id = photo.id;
    // a name box left open on another photo is dropped
    if app.ui.name_edit.as_ref().is_some_and(|e| e.photo != id.0) {
        app.ui.name_edit = None;
    }
    let hints = super::faces::hints_for(app, id.0);
    let people = if app.ui.name_edit.is_some() { app.caches.person_names(&app.session.catalog) } else { Default::default() };
    // while the name box is open and recognition is not set up, the box offers the next step
    let setup = if app.ui.name_edit.is_some() { super::faces::setup(app, ui.ctx()) } else { super::faces::Setup::Running };
    let movable = !matches!(app.ui.right, RightPanel::Crop | RightPanel::Masking | RightPanel::Remove | RightPanel::RedEye);
    let regions = RegionContext { photo, orient: d.orientation, hints: hints.as_deref(), people: &people, setup, movable };
    match region_overlay(ui, p, map, &regions, &mut app.ui.name_edit) {
        Some(RegionEdit::SetUp) => {
            app.ui.name_edit = None;
            super::faces::take_step(app, ui.ctx(), setup);
        }
        Some(RegionEdit::Remove(index)) => match app.run("photo.removeRegion", json!({"id": id.0, "index": index})) {
            Ok(_) => app.toast(ui.ctx(), crate::i18n::tr("Region removed. Undo to restore it.")),
            Err(e) => app.toast_error(ui.ctx(), e),
        },
        Some(RegionEdit::Name(index, name)) => {
            app.ui.name_edit = None;
            let _ = app.run("faces.setName", json!({"id": id.0, "index": index, "name": name}));
            if let Some(current) = app.session.catalog.photo(id) {
                masks::remember_face(ui.ctx(), current, index);
            }
        }
        Some(RegionEdit::Resize(index, r)) => {
            if let Err(e) = app.run("photo.setRegion", json!({"id": id.0, "index": index, "rect": r})) {
                app.toast_error(ui.ctx(), e);
            }
            if let Some(current) = app.session.catalog.photo(id) {
                masks::remember_face(ui.ctx(), current, index);
            }
        }
        None => {}
    }
}

/// How a wipe (Split, Top/Bottom) cuts the photo this frame.
struct Wipe {
    /// the fitted image rect and the canvas
    img: Rect,
    canvas: Rect,
    /// what the line divides: the photo as it is seen ([`wipe_rect`])
    cut: Rect,
    /// the turns the After view and the Before side are drawn with ([`drawn_turn`])
    main_turn: Option<(egui::Vec2, f64)>,
    before_turn: Option<(egui::Vec2, f64)>,
    /// The Before side's picture meets the After view at the line: both are drawn alike (both turned, or both
    /// straight). One drawn differently (one turned, the other a render that already holds the crop) would not, so
    /// the Before side then draws nothing and says it is rendering until its render agrees.
    agrees: bool,
}

impl Wipe {
    /// Where the After view is drawn: in a wipe, always only its side of the line, so the Before side is the Before
    /// view's (#2248); else the canvas.
    fn after_clip(&self, mode: BeforeAfter) -> Rect {
        crate::region::window_clip(mode, false, self.canvas, self.canvas, self.cut)
    }
}

/// How a wipe cuts the photo this frame (a turned or panned photo is cut where it is seen, not where it would sit
/// unturned; and only as far as it is drawn turned: renders that already hold the crop are drawn straight).
/// Outside a wipe, the Before side isn't looked at: its stand-in compares settings ([`before_stand_in`]).
fn wipe_cut(app: &LightcraftApp, id: PhotoId, turn: Option<(egui::Vec2, f64)>, [img, canvas]: [Rect; 2]) -> Wipe {
    let main_turn = drawn_turn(app, id, Slot::Main, turn);
    let wipe = matches!(app.ui.before_after, BeforeAfter::Split | BeforeAfter::SplitTopBottom);
    let before = if wipe { slot_texture(app, id, Slot::Before) } else { None };
    let before_turn = before.and_then(|(tex, what)| turn.filter(|_| turns_texture(what, tex.look)));
    Wipe { img, canvas, cut: wipe_rect(img, canvas, main_turn), main_turn, before_turn, agrees: before_turn == main_turn }
}

/// The Before side of a wipe, drawn as the Before view alone is: its own whole-frame render with the photo's
/// transform, else only a stand-in of its before settings, else why it is empty (its render's failure, or that it
/// is rendering), clipped at the on-screen divider. Never the edited After view, which stays on its side of the
/// line, so the edits don't show on the Before side while its render comes (#2248); nor does a hovered look, which is
/// the edits with that look. With `\` held, the Before view covers the canvas and there is no
/// side to draw. A Before picture drawn unlike the After view ([`Wipe::agrees`]) would not meet it at the line: the
/// side stays empty until its render agrees.
fn draw_wipe_before(app: &LightcraftApp, ui: &egui::Ui, p: &egui::Painter, id: PhotoId, ppp: f32, w: &Wipe, show_before: bool) -> Option<Outline> {
    if show_before || !matches!(app.ui.before_after, BeforeAfter::Split | BeforeAfter::SplitTopBottom) {
        return None;
    }
    let side = crate::region::window_clip(app.ui.before_after, true, w.canvas, w.canvas, w.cut);
    let (shown, outline) = if w.agrees {
        let (shown, _, outline) = draw_slot(app, p, id, ppp, &SlotDraw { slot: Slot::Before, r: w.img, clip: side, turn: w.before_turn });
        (shown, outline)
    } else {
        ("none", None)
    };
    none_message(app, ui, p, side, id, Slot::Before, shown);
    outline
}

/// Plan stand-ins after requesting the foreground views. Decodes wait for those views. Returns
/// whether the foreground is ready for the neighbours' decodes, or `None` while the user is
/// interacting or previews are deferred: nothing is planned or dropped then, so the stand-ins and
/// prefetches already made survive a slider drag (a screenshot can also paint a hidden desktop
/// viewport without needing its neighbours).
fn plan_neighbours(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    ask: &LoupeAsk,
    photo: &lightcraft_catalog::Photo,
    edge: usize,
    settling: bool,
) -> Option<bool> {
    if ask.interacting || app.defer_previews(ctx) {
        return None;
    }
    let mode = prep_mode(app);
    let prep = app.session.prep_settings();
    let prepare = Prepare::of(prep.ahead(mode), prep.scope(mode));
    let ready = !settling && foreground_ready(app, ask.id);
    let room = if prepare == Prepare::Nothing {
        0
    } else {
        let foreground = if ready { 0 } else { lightcraft_engine::prep::NeighbourCost::of(photo, false, None).decode() };
        look_ahead::room(app, ctx, foreground)
    };
    look_ahead::update(app, ask.id, edge, ask.with_crop, prepare, room);
    Some(ready)
}

/// Once a photo is on screen, prepare its neighbours in filmstrip order (source decoded and kept,
/// view render cached) so stepping to them is instant.
fn prefetch_neighbours(app: &mut LightcraftApp, main_area: Rect, ppp: f32, texture_side: usize, with_crop: bool, ready: bool) {
    if !ready {
        app.renderer.retain_prefetches(&[]);
        return;
    }
    let targets: Vec<_> = app.look_ahead.decode_targets().map(|(at, id, cost)| (prefetch_slot(at), id, cost)).collect();
    let wanted: Vec<_> = targets.iter().map(|&(slot, id, _)| (slot, id)).collect();
    if !app.renderer.retain_prefetches(&wanted) {
        return;
    }
    // a few at a time, nearest first (the pool keeps workers free for the photo the user goes to)
    let mut room = PREFETCH_AT_ONCE.saturating_sub(app.renderer.prefetches_pending());
    for (slot, nid, cost) in targets {
        if room == 0 {
            break;
        }
        if app.renderer.is_pending(slot) {
            continue;
        }
        let Some(job) = neighbour_job(app, nid, main_area, ppp, texture_side, with_crop) else { continue };
        // (asked for already, in this slot: queued, running or made)
        if app.renderer.prefetch_asked(slot, job.key) {
            continue;
        }
        app.renderer.prefetch(slot, job, PREFETCH_PRIORITY);
        // (nothing runs for one whose view is kept already)
        if app.renderer.is_pending(slot) {
            room -= 1;
            app.renderer.note_ahead_cost(slot, cost);
        }
    }
}

fn foreground_ready(app: &LightcraftApp, id: PhotoId) -> bool {
    app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id)
        && [Slot::Main, Slot::Region, Slot::RegionBefore, Slot::Before, Slot::Hover, Slot::QuickFull].into_iter().all(|s| !app.renderer.is_pending(s))
}

/// The render a neighbour is prepared with: its loupe render at the size it will be drawn at.
fn neighbour_job(
    app: &mut LightcraftApp,
    nid: PhotoId,
    main_area: Rect,
    ppp: f32,
    texture_side: usize,
    with_crop: bool,
) -> Option<lightcraft_engine::media::RenderJob> {
    let np = app.session.catalog.photo(nid)?;
    let nf = Frame::with_lens(np.width.max(1) as usize, np.height.max(1) as usize, &np.develop, with_crop, np.embedded_lens.as_deref());
    let na = nf.aspect() as f32;
    let nr = fit_rect(main_area, na, app.ui.zoom, output_px(&nf), ppp, app.ui.pan);
    let nw = app.ui.settings.prefetch_edge(nr.width().max(nr.height()) * ppp, output_px(&nf).into_iter().max().unwrap_or(1), texture_side);
    let (w, h) = if na >= 1.0 { (nw, (nw as f32 / na) as usize) } else { ((nw as f32 * na) as usize, nw) };
    let develop = prep_mode(app) == lightcraft_engine::prep::Mode::Develop;
    app.session.neighbour_job(nid, w.max(8), h.max(8), with_crop, develop)
}

/// The most the loupe shows a whole photo at (the canvas's long side; a photo of another shape than
/// this one may fill it), noted while it shows one view fitted (`single`): standard previews are
/// built at least this big.
fn note_loupe_edge(app: &mut LightcraftApp, canvas_long: f32, single: bool) {
    if single && matches!(app.ui.zoom, Zoom::Fit) && canvas_long.is_finite() && canvas_long >= 1.0 {
        app.session.note_loupe_edge(canvas_long.ceil() as usize);
    }
}

/// The rects of the two views of a before/after (side by side or stacked), else the one area.
fn view_areas(mode: BeforeAfter, area: Rect) -> Vec<Rect> {
    match mode {
        BeforeAfter::SideBySide => {
            let half = area.width() / 2.0 - 6.0;
            vec![
                Rect::from_min_size(area.min, vec2(half, area.height())),
                Rect::from_min_size(pos2(area.center().x + 6.0, area.top()), vec2(half, area.height())),
            ]
        }
        BeforeAfter::TopBottom => {
            let half = area.height() / 2.0 - 14.0;
            vec![
                Rect::from_min_size(area.min, vec2(area.width(), half)),
                Rect::from_min_size(pos2(area.left(), area.center().y + 14.0), vec2(area.width(), half)),
            ]
        }
        _ => vec![area],
    }
}

/// Which before/after layout is up.
#[derive(Clone, Copy)]
struct ViewMode {
    split: bool,
    show_before: bool,
    split_view: bool,
}

/// The rects the loupe's views are drawn in.
struct Views<'a> {
    img_rect: Rect,
    target_rect: Rect,
    before_img: Rect,
    before_target: Rect,
    areas: &'a [Rect],
    main_area: Rect,
    canvas: Rect,
}

/// The window renders wanted for the layout: (slot, before side?, rect to draw in, rect it is
/// requested for, area whose pixels show).
fn window_views(mode: ViewMode, v: &Views) -> Vec<WindowView> {
    let mut out: Vec<WindowView> = Vec::new();
    let after = WindowView { slot: Slot::Region, before: false, img: v.img_rect, target: v.target_rect, visible: v.main_area };
    if mode.split {
        out.push(WindowView {
            slot: Slot::RegionBefore,
            before: true,
            img: v.before_img,
            target: v.before_target,
            visible: v.areas.first().copied().unwrap_or(v.canvas),
        });
        out.push(after);
    } else if mode.show_before {
        out.push(WindowView { slot: Slot::RegionBefore, before: true, img: v.img_rect, target: v.target_rect, visible: v.canvas });
    } else if mode.split_view {
        out.push(WindowView { slot: Slot::RegionBefore, before: true, img: v.img_rect, target: v.target_rect, visible: v.canvas });
        out.push(WindowView { visible: v.canvas, ..after });
    } else {
        out.push(WindowView { visible: v.canvas, ..after });
    }
    out
}

/// What the canvas says when `slot` drew nothing (`shown` is "none"): why its render failed, or
/// that it is rendering. A failed Before render shows only its error: the photo itself may open
/// fine (the After pane beside it can show it), so the "can't be opened" heading is for Main; under
/// the error, where to go from there, and both for screen readers.
/// With View Options' Show message when loading or rendering photos off, the "Rendering…" of Main
/// and of Before waits until the canvas has been empty for [`SLOW_RENDERING_AFTER_SECS`], so a slow
/// render isn't a blank canvas.
/// It returns whether Main's canvas is waiting for a render (no failure to show).
fn none_message(app: &LightcraftApp, ui: &egui::Ui, p: &egui::Painter, canvas: Rect, id: PhotoId, slot: Slot, shown: &str) -> bool {
    if shown != "none" {
        if slot != Slot::Main {
            // Main's wait is ended by `end_empty_wait`; this slot's next empty canvas starts its own
            empty_rendering_overdue(ui.ctx(), slot, id, false, ui.input(|i| i.time));
        }
        return false;
    }
    // in colours that read on the chosen Loupe Background
    let t = canvas_text(app, &Tokens::get(ui.ctx()));
    let failure = app.renderer.failure_of(slot, id);
    let overdue = empty_rendering_overdue(ui.ctx(), slot, id, failure.is_none(), ui.input(|i| i.time));
    match failure {
        Some(e) if slot == Slot::Before => before_failed(app, ui, p, canvas, id, e),
        Some(e) => {
            // wrapped and clipped to `canvas`, which is the After side of a wipe: a long error stays off the Before side
            let heading = crate::i18n::tr("This photo can't be opened");
            centred_lines(p, canvas, &[(heading, Tokens::role(ui, TypeRole::Title), t.text), (e, Tokens::role(ui, TypeRole::Body), t.text_dim)], 4.0);
        }
        None if app.ui.settings.loupe_messages || overdue => {
            p.text(canvas.center(), Align2::CENTER_CENTER, crate::i18n::tr("Rendering…"), Tokens::role(ui, TypeRole::Body), t.text_dim);
        }
        None => {}
    }
    slot == Slot::Main && failure.is_none()
}

/// Whether the empty canvas has waited [`SLOW_RENDERING_AFTER_SECS`] for a render (`coming`; false
/// forgets the wait, so the next empty canvas starts its own).
fn empty_rendering_overdue(ctx: &egui::Context, slot: Slot, id: PhotoId, coming: bool, now: f64) -> bool {
    ctx.data_mut(|d| {
        rendering_overdue_for(
            d.get_temp_mut_or(egui::Id::unique(("loupe-empty-rendering", slot)), (id, None)),
            id,
            [None; 4],
            coming,
            now,
            SLOW_RENDERING_AFTER_SECS,
        )
    })
}

/// Ends the empty canvas' wait when the canvas is no longer empty (`still_empty` false) and returns
/// when it began and whether it was up, for the pill's wait to go on from; while the canvas is still
/// empty it runs the wait and returns nothing.
fn end_empty_wait(ctx: &egui::Context, id: PhotoId, still_empty: bool, now: f64) -> Option<(f64, bool)> {
    if still_empty {
        empty_rendering_overdue(ctx, Slot::Main, id, true, now);
        return None;
    }
    let ended: (PhotoId, info::RenderingWait) =
        ctx.data_mut(|d| *d.get_temp_mut_or(egui::Id::unique(("loupe-empty-rendering", Slot::Main)), (id, None)));
    empty_rendering_overdue(ctx, Slot::Main, id, false, now);
    (ended.0 == id).then_some(ended.1).flatten().map(|(_, since, up)| (since, up))
}

/// [`rendering_overdue_for`] for the pill over the photo, started from the wait of the empty canvas
/// that just ended (`empty_wait`, see [`end_empty_wait`]) when the pill has none of its own yet.
/// `at` is the time now and the wait.
fn pill_overdue(
    state: &mut (PhotoId, info::RenderingWait),
    id: PhotoId,
    keys: [Option<u64>; 4],
    coming: bool,
    (now, after): (f64, f64),
    empty_wait: Option<(f64, bool)>,
) -> bool {
    if state.0 != id {
        *state = (id, None);
    }
    if coming && state.1.is_none() {
        state.1 = empty_wait.map(|(since, up)| (keys, since, up));
    }
    rendering_overdue_for(state, id, keys, coming, now, after)
}

/// A failed Before render's message in its empty view, pane or wipe side: the error and where to go from there
/// ([`crate::thumb::failure_hint`]), wrapped and clipped to `canvas` (a narrow wipe side), one label for screen
/// readers that is read out when it appears.
fn before_failed(app: &LightcraftApp, ui: &egui::Ui, p: &egui::Painter, canvas: Rect, id: PhotoId, error: &str) {
    let t = canvas_text(app, &Tokens::get(ui.ctx()));
    let offline = app.session.catalog.photo(id).is_some_and(|ph| crate::thumb::offline_original(app, ph).is_some());
    let hint = crate::thumb::failure_hint(offline);
    let r =
        centred_lines(p, canvas, &[(error, Tokens::role(ui, TypeRole::Body), t.text_dim), (hint, Tokens::role(ui, TypeRole::Body), t.text_dim)], 6.0);
    let said = format!("{error}\n{hint}");
    let resp = ui.interact(r.intersect(canvas), egui::Id::unique(("loupe-before-failed", id.0)), egui::Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, said.clone()));
    crate::widgets::announce_live(&resp);
}

/// Paints `lines` one under the other, `gap` apart, centred in `canvas`, each wrapped to its width and clipped to it
/// (a narrow pane or wipe side). Returns where they were painted.
fn centred_lines(p: &egui::Painter, canvas: Rect, lines: &[(&str, egui::FontId, Color32)], gap: f32) -> Rect {
    let wrap = (canvas.width() - 24.0).max(1.0);
    let galleys: Vec<_> = lines
        .iter()
        .map(|(s, font, color)| {
            let mut job = egui::text::LayoutJob::simple(s.to_string(), font.clone(), *color, wrap);
            job.halign = Align2::CENTER_CENTER.x();
            (p.layout_job(job), *color)
        })
        .collect();
    let height = galleys.iter().map(|(g, _)| g.size().y).sum::<f32>() + gap * galleys.len().saturating_sub(1) as f32;
    let p = p.with_clip_rect(canvas.intersect(p.clip_rect()));
    let mut y = canvas.center().y - height / 2.0;
    let mut r = Rect::NOTHING;
    for (g, color) in galleys {
        let at = pos2(canvas.center().x, y);
        r = r.union(Rect::from_min_size(pos2(at.x - g.size().x / 2.0, y), g.size()));
        y += g.size().y + gap;
        p.galley(at, g, color);
    }
    r
}

/// The render failed while a stand-in is up: what is on screen is all there will be (also while a
/// library change retries it).
fn failed_render<'a>(app: &'a LightcraftApp, id: PhotoId, settled: bool, shown: &str) -> Option<&'a str> {
    (settled && !matches!(shown, "render" | "none" | "hover") && (!app.renderer.is_pending(Slot::Main) || app.renderer.retrying(Slot::Main)))
        .then(|| app.renderer.failure_of(Slot::Main, id))
        .flatten()
}

/// How long a render may be on its way before the loupe says "Rendering…": View Options' Show message when loading or
/// rendering photos on, half a second; off, only a render that stays slow says so.
fn rendering_wait(app: &LightcraftApp) -> f64 {
    if app.ui.settings.loupe_messages { RENDERING_AFTER_SECS } else { SLOW_RENDERING_AFTER_SECS }
}

/// The pill over the photo (the After in two views; in the crop tool's wide margin, under it): the
/// failure, or "Rendering…" (the caller shows it once [`rendering_overdue_for`] says it is due).
fn status_pill(
    ui: &mut egui::Ui,
    app: &LightcraftApp,
    photo: &lightcraft_catalog::Photo,
    [canvas, over]: [Rect; 2],
    nav: Option<Rect>,
    failed: Option<&str>,
) {
    // shown from the cache or a smart preview: say that the original is not there (edits may not reach it)
    let offline = if failed.is_none() { crate::thumb::offline_original(app, photo) } else { None };
    match failed {
        Some(e) => failed_pill(ui, app, photo, canvas, over, nav, "loupe:renderFailed", e),
        None if offline.is_some() => {
            let text = crate::thumb::offline_headline(offline == Some(true));
            let r = loupe_pill(ui, canvas, over, nav, "loupe:offline", text, true);
            ui.interact(r, egui::Id::unique(("loupe-offline", photo.id.0)), egui::Sense::hover())
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
        }
        None => {
            loupe_pill(ui, canvas, over, nav, "loupe:rendering", crate::i18n::tr("Rendering…"), false);
        }
    }
}

/// Soft proofing: a paper-white surround and the proof's name, as Lightroom shows it.
fn proof_surround(app: &LightcraftApp, p: &egui::Painter, canvas: Rect) {
    let t = Tokens::get(p.ctx());
    p.rect_filled(canvas, 0.0, t.proof_surround);
    let label = crate::i18n::tr_format!("Proof Preview · {}", app.ui.proof.space.label());
    p.text(pos2(canvas.right() - 16.0, canvas.top() + 14.0), Align2::RIGHT_CENTER, label, Tokens::role_ctx(p.ctx(), TypeRole::Body), t.proof_text);
}

/// A hovered look suppresses the windows, but they come back when the hover ends: keep the
/// original they read, so that does not decode the photo again once the grace period is over.
/// `frame` is the size of the frame the windows are cut from. The level is the one the window's
/// job asks for, which a crop raises (a tight crop can need the original although its frame fits
/// the preview).
fn keep_window_source_while_hovering(app: &mut LightcraftApp, id: PhotoId, frame: Option<(usize, usize)>, with_crop: bool) {
    let Some((fw, fh)) = frame else { return };
    if app.session.render_job(id, fw, fh, false, with_crop).is_some_and(|job| job.needs_full_source()) {
        app.need_full_source(id);
    }
}

/// Request the window renders, remember which sides have one, and release the slot of a side without.
fn request_windows(
    app: &mut LightcraftApp,
    ui_ctx: &egui::Context,
    ctx: &WindowCtx,
    views: Vec<WindowView>,
) -> Vec<(WindowView, crate::region::RegionView)> {
    let mut windows: Vec<(WindowView, crate::region::RegionView)> = Vec::new();
    let mut refused = false;
    let mut all_admitted = !views.is_empty();
    for v in views {
        let request = request_window(app, ctx, &v);
        refused |= matches!(request, WindowRequest::Refused);
        all_admitted &= matches!(request, WindowRequest::Admitted(_));
        if let WindowRequest::Admitted(view) | WindowRequest::Deferred(Some(view)) = request {
            if view.needs_full_source {
                app.need_full_source(view.photo);
            }
            windows.push((v, view));
        }
    }
    let previous_refusal = app.window_refused;
    if refused {
        app.window_refused = ctx.frame_edge.map(|edge| (ctx.scope, edge));
    } else if all_admitted && previous_refusal.is_some_and(|(scope, _)| scope.id == ctx.scope.id) {
        // In a two-sided view, each side must be admitted before the frame shrinks again.
        app.window_refused = None;
    }
    if app.window_refused != previous_refusal {
        ui_ctx.request_repaint();
    }
    for (slot, before) in [(Slot::Region, false), (Slot::RegionBefore, true)] {
        let shown = windows.iter().find(|(v, _)| v.before == before).map(|(_, view)| *view);
        if before {
            app.region_before_view = shown;
        } else {
            app.region_view = shown;
        }
        if shown.is_none() {
            app.region_tiles.retain(|(b, _), _| *b != before);
            app.renderer.release(slot);
        }
    }
    windows
}

/// The aspect of the texture on screen for this photo and geometry, if one is.
fn visible_texture_aspect(app: &LightcraftApp, id: PhotoId, d: &DevelopSettings, crop_tool: bool) -> Option<f32> {
    // A previous crop/rotation can stay visible while its replacement renders. Its pixels
    // must not override the current frame geometry, even when it is the same photo.
    let current_texture = |t: &&crate::render::Tex| t.photo == id && t.look == Some((crate::render::geometry_look(d), !crop_tool));
    app.renderer
        .textures
        .get(&Slot::Main)
        .filter(current_texture)
        .or_else(|| app.renderer.textures.get(&Slot::Preview).filter(current_texture))
        .or_else(|| app.renderer.thumb(id).filter(current_texture))
        .map(|tex| tex.size[0].max(1) as f32 / tex.size[1].max(1) as f32)
}

/// Whether the GPU draws the view (by the GPU's own rules, `handles` and `draws` of the photo's settings and the
/// `mask_limit` its size gives; `ready` first: `available` would wait for a device still being created).
fn gpu_draws_view(app: &LightcraftApp, overlay: lightcraft_pipeline::Overlay, d: &DevelopSettings, mask_limit: usize) -> bool {
    lightcraft_engine::gpu::draws(d, mask_limit)
        && lightcraft_engine::gpu::handles(
            lightcraft_pipeline::OutputDepth::U8,
            app.ui.soft_proof && lightcraft_pipeline::proof_profile(app.ui.proof.profile).is_some(),
            overlay,
        )
        && lightcraft_engine::gpu::ready()
        && lightcraft_engine::gpu::available()
}

/// The line of a wipe, over the photo as it is seen: `photo` is its (possibly turned) outline.
fn draw_wipe_line(mode: BeforeAfter, p: &egui::Painter, photo: [Pos2; 4], line: Pos2) {
    if let Some(segment) = wipe_segment(mode, &photo, line) {
        p.line_segment(segment, Stroke::new(1.5, Tokens::get(p.ctx()).photo_mark));
    }
}

/// Where the wipe's divider through `line` crosses the convex `photo` outline: the whole way
/// across it, and no further (a turned photo is narrower along the divider than the box that
/// holds it). `None` for other views, or a divider that misses the photo.
fn wipe_segment(mode: BeforeAfter, photo: &[Pos2; 4], line: Pos2) -> Option<[Pos2; 2]> {
    // the divider is the vertical `x = line.x` (Split) or the horizontal `y = line.y` (top/bottom)
    let vertical = match mode {
        BeforeAfter::Split => true,
        BeforeAfter::SplitTopBottom => false,
        _ => return None,
    };
    // a point as (its distance across the divider, its place along it)
    let split = |q: Pos2| if vertical { (q.x - line.x, q.y) } else { (q.y - line.y, q.x) };
    let mut span: Option<(f32, f32)> = None;
    let mut take = |v: f32| span = Some(span.map_or((v, v), |(lo, hi)| (lo.min(v), hi.max(v))));
    for (i, &a) in photo.iter().enumerate() {
        let b = photo[(i + 1) % 4];
        let ((da, pa), (db, pb)) = (split(a), split(b));
        if da == 0.0 {
            take(pa);
        }
        if (da < 0.0) != (db < 0.0) && da != 0.0 && db != 0.0 {
            take(pa + (pb - pa) * (da / (da - db)));
        }
    }
    let (lo, hi) = span?;
    Some(if vertical { [pos2(line.x, lo), pos2(line.x, hi)] } else { [pos2(lo, line.y), pos2(hi, line.y)] })
}

/// Whether the render on its way is not what is on screen (a stand-in, the last render after an
/// edit, a magnified frame under its window).
fn render_coming(app: &LightcraftApp, shown: &str, windows: &[(WindowView, crate::region::RegionView)], mode: ViewMode) -> bool {
    let whole: &[Slot] = if mode.show_before && !mode.split {
        &[Slot::Before]
    } else if mode.split || mode.split_view {
        &[Slot::Main, Slot::Before]
    } else {
        &[Slot::Main]
    };
    !matches!(shown, "none" | "hover")
        && whole.iter().chain(windows.iter().map(|(v, _)| &v.slot)).any(|s| app.renderer.is_pending(*s) && !app.renderer.retrying(*s))
}

/// What the active tool needs to know about the loupe.
struct ToolView<'a> {
    right: RightPanel,
    map: &'a CanvasMap,
    frame: &'a Frame,
    d: &'a DevelopSettings,
    id: PhotoId,
    split: bool,
    native: [usize; 2],
    aspect: f32,
    /// where the photo is seen
    painted_at: &'a [Outline],
}

/// Whether `tool_interaction` hands the photo to `general_interaction` (and so to the point pickers)
/// for this panel and tool. The Masking panel keeps the photo to itself, except for its Point Color eyedropper.
fn general_route(right: RightPanel, tool: &str) -> bool {
    match right {
        RightPanel::Masking => tool == "maskPointColor",
        RightPanel::Crop | RightPanel::Remove | RightPanel::RedEye => false,
        RightPanel::Edit => !tool.starts_with("lensBlur"),
        _ => true,
    }
}

/// Route the pointer to the right panel's tool on the photo, or to the general interactions.
fn tool_interaction(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, tv: &ToolView, v: &Views) {
    let (map, d) = (tv.map, tv.d);
    // An undo or a script may have ended a drag's undo step: then the drag is over, though the button is still down
    // (issue #7153).
    if matches!(app.gesture, Some(Gesture::MaskHandle { .. } | Gesture::LensBlurArea { .. } | Gesture::Targeted { .. }))
        && app.session.interaction_serial().is_none()
    {
        app.gesture = None;
    }
    if app.ui.cancel_stale_grading_pick(&app.session) {
        point_pick::forget_focus(ui);
        return;
    }
    if !general_route(tv.right, &app.ui.tool) {
        // the Masking panel's eyedropper has ended: its button gets the focus back
        if tv.right == RightPanel::Masking {
            point_pick::restore_focus(app, ui);
        } else {
            point_pick::forget_focus(ui);
        }
    }
    if brush_drag(app, ui, resp, tv.right, map) {
        app.cancel_spot_stroke();
        return;
    }
    match tv.right {
        RightPanel::Crop => crop_overlay(app, ui, resp, map, tv.frame, d, tv.id),
        RightPanel::Masking if !general_route(tv.right, &app.ui.tool) => {
            mask_overlay(app, ui, resp, map, d, if tv.split { v.main_area } else { v.canvas })
        }
        RightPanel::Remove => remove_overlay(app, ui, resp, map, d),
        RightPanel::RedEye => eye_overlay(app, ui, resp, map, d),
        RightPanel::Edit if app.ui.tool == "lensBlurShape" => lens_blur_shape_overlay(app, ui, resp, map, d),
        RightPanel::Edit if app.ui.tool.starts_with("lensBlur") => lens_blur_brush_overlay(app, ui, resp, map, d),
        _ => {
            // side by side / stacked: Before shows the same frame, so a click in its view (white
            // balance, colour samples, targeted adjustment) means the same point of the photo.
            // Zoomed in, a view's image reaches past its pane: what counts is the pane clicked.
            // A click-zoom there centres both views on the point clicked (#1742).
            // A targeted drag stays with the view it was pressed in.
            let pressed = if app.ui.tool.starts_with("tat:") { ui.input(|i| i.pointer.press_origin()) } else { None };
            let pointer = pressed.or(resp.interact_pointer_pos()).or(resp.hover_pos());
            let (map, img, pane) = match (tv.split, v.areas.first(), pointer) {
                (true, Some(before), Some(q)) if before.contains(q) => (CanvasMap::new(tv.frame, v.before_img), v.before_img, *before),
                _ => (CanvasMap::new(tv.frame, v.img_rect), v.img_rect, v.main_area),
            };
            let keys_view = (CanvasMap::new(tv.frame, v.img_rect), v.img_rect.intersect(v.main_area), v.main_area);
            general_interaction(
                app,
                ui,
                resp,
                &map,
                &PhotoPlacement { img, canvas: pane, native: tv.native, aspect: tv.aspect, painted_at: tv.painted_at },
                &keys_view,
            )
        }
    }
}

/// Plan Main separately from the tile request. After a refusal, keep the drawn-size frame
/// while probing a changed view. Only an admitted window lets Main shrink again.
fn loupe_plan(app: &LightcraftApp, scope: WindowScope, sizes: crate::region::ViewSizes) -> (crate::region::LoupePlan, Option<usize>) {
    let plan = crate::region::plan(&app.ui.settings, sizes);
    if let Some(edge) = plan.window_edge
        && let Some((refused, previous_edge)) = app.window_refused
        && refused.id == scope.id
    {
        let fallback = crate::region::plan(&app.ui.settings, crate::region::ViewSizes { windows: false, ..sizes });
        let changed = scope != refused || edge != previous_edge;
        return (fallback, changed.then_some(edge));
    }
    (plan, plan.window_edge)
}

fn whole_frame_edge(app: &LightcraftApp, interacting: bool, plan: &crate::region::LoupePlan, native_long: usize, texture_side: usize) -> usize {
    if interacting || plan.window_edge.is_some() {
        plan.main_edge
    } else {
        // The floor is the preview source level, or the user's explicit Preview size when one is
        // set: a size below the preview level lowers it, a size above it raises it. (The plan's
        // own edge is already within the Preview size.)
        let explicit = app.ui.settings.preview_limit;
        let preview_edge = if explicit == 0 { lightcraft_engine::SourceLevel::Preview.max_edge() } else { explicit as usize };
        let floor = preview_edge.min(native_long);
        plan.main_edge.max(floor).min(texture_side.max(crate::state::MIN_TEXTURE_SIDE))
    }
}

/// What a loupe render request is for.
struct LoupeAsk {
    id: PhotoId,
    with_crop: bool,
    interacting: bool,
    fit_px: [usize; 2],
    overlay: lightcraft_pipeline::Overlay,
}

/// Stepping fast (an arrow held down): the render waits until the photo stays, the camera JPEG or
/// thumbnail shows meanwhile, and a render queued for a photo already left is dropped. Otherwise
/// the loupe's own render is requested. Whether the photo is still settling.
fn request_main_or_settle(app: &mut LightcraftApp, ui: &egui::Ui, a: &LoupeAsk, size: [usize; 2], whole_draft: bool, now: f64) -> bool {
    let settling = !a.interacting && app.loupe_timing.settling(a.id, now);
    if !settling {
        request_main(app, ui, a, size, whole_draft);
        return false;
    }
    drop_unsettled(&mut app.renderer, a.id);
    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(crate::loupe_timing::SETTLE_SECS / 2.0));
    true
}

/// While the photo settles: drop the raw renders still queued for a photo the user is stepping
/// past (one already running finishes). Its whole-frame render unless that is on screen already,
/// the zoomed-in windows (a region render decodes the raw as much as the frame) and the Before
/// view, which is a raw render too.
pub(crate) fn drop_unsettled(renderer: &mut crate::render::Renderer, photo: PhotoId) {
    if renderer.textures.get(&Slot::Main).is_none_or(|t| t.photo != photo) {
        renderer.drop_queued(Slot::Main);
    }
    for slot in [Slot::Region, Slot::RegionBefore, Slot::Before] {
        renderer.drop_queued(slot);
    }
}

/// What [`request_camera_full`] asked for.
struct CameraFull {
    /// The camera JPEG at full size goes under the window render.
    wanted: bool,
    /// The key of the JPEG matched to LightCraft's render, when that is the one asked for: drawn,
    /// it is not the camera's own look, so it gets no "Camera preview" badge.
    matched: Option<u64>,
}

/// Zoomed in on an unedited raw (`zoomed`: one view, window renders up): its camera JPEG at full
/// size under the window render, so a focus check doesn't wait for the raw (PERF-CULL-5; Capture
/// One's Cull view shows the embedded JPEG at 100 % too). Released when the view is not zoomed any
/// more (180 MB). Until LightCraft's own whole-frame render is the loupe's main picture the JPEG is
/// as the camera made it, which the "Camera preview" badge says. From then on, in any panel, it
/// is matched to the tone and colour of the photo's kept view render (`apply_crop`: which one,
/// issue #5629), so the swap to the camera JPEG and on to the window render does not change the
/// exposure. With no view render kept (the photo was rendered with the Edit panel open, soft
/// proofed or with a mask overlay, or it was evicted) the magnified render stands in, and the
/// JPEG is asked for once one is kept. Nor does it go over LightCraft's render while that is soft
/// proofed or carries a diagnostic `overlay`, which the kept view render never has.
fn request_camera_full(
    app: &mut LightcraftApp,
    photo: &lightcraft_catalog::Photo,
    zoomed: bool,
    edge: usize,
    apply_crop: bool,
    overlay: lightcraft_pipeline::Overlay,
) -> CameraFull {
    let main_up = app
        .renderer
        .textures
        .get(&Slot::Main)
        .is_some_and(|t| t.photo == photo.id && t.quick.is_none_or(|q| q == lightcraft_engine::media::QuickSource::Cached));
    let altered = main_up && (app.ui.soft_proof || overlay != lightcraft_pipeline::Overlay::None);
    let job = if zoomed && !altered && app.session.embedded_thumb_is_final(photo) {
        app.session.embedded_full_job(photo.id, edge, main_up.then_some(apply_crop))
    } else {
        None
    };
    // (the cache is looked in only while the matched JPEG is neither shown nor on its way)
    let job = job.filter(|q| !main_up || app.renderer.wanted(Slot::QuickFull) == Some(q.key) || app.session.view_render_kept(photo.id, apply_crop));
    let Some(q) = job else {
        // (also after a failed job, so that it is asked for again when it can succeed)
        if app.renderer.textures.contains_key(&Slot::QuickFull) || app.renderer.quick_asked(Slot::QuickFull) {
            app.renderer.forget(Slot::QuickFull);
        }
        return CameraFull { wanted: false, matched: None };
    };
    let key = q.key;
    // the camera's own look, or a match to older settings, goes as soon as a new match is asked for
    if main_up && app.renderer.textures.get(&Slot::QuickFull).is_some_and(|t| t.key != key) {
        app.renderer.release(Slot::QuickFull);
    }
    app.renderer.request_quick(Slot::QuickFull, q, 98);
    CameraFull { wanted: true, matched: main_up.then_some(key) }
}

/// The camera JPEG at full size, magnified like the whole-frame render, until the window is
/// there: only where the window will go (`cover`, see [`window_cover`]). A window capped smaller
/// than the view leaves strips around it, and those keep the developed whole-frame render rather
/// than an unlabelled camera JPEG (CodeRabbit on #3544). Whether it was drawn (`Some`), and then
/// whether it is the one matched to LightCraft's render and where it was painted.
fn draw_camera_full(
    app: &LightcraftApp,
    p: &egui::Painter,
    id: PhotoId,
    img_rect: Rect,
    display_aspect: f32,
    cover: Option<Rect>,
    asked: &CameraFull,
) -> Option<(bool, Outline)> {
    let cover = cover.filter(|_| asked.wanted)?;
    let tex = app.renderer.textures.get(&Slot::QuickFull).filter(|t| t.photo == id)?;
    if !crate::region::same_aspect(tex.size[0].max(1) as f32 / tex.size[1].max(1) as f32, display_aspect) {
        return None;
    }
    let clip = p.clip_rect().intersect(cover);
    p.with_clip_rect(clip).image(tex.id(), img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    Some((asked.matched == Some(tex.key), (turned_corners(img_rect, None), clip)))
}

/// Where on screen the requested window renders go (each its window's share of its view's drawn
/// rect), joined: `None` without any.
fn window_cover(windows: &[(WindowView, crate::region::RegionView)]) -> Option<Rect> {
    windows
        .iter()
        .map(|(v, w)| {
            let (fw, fh) = (w.full.0.max(1) as f32, w.full.1.max(1) as f32);
            let at = v.img.min + vec2(w.window.x as f32 / fw * v.img.width(), w.window.y as f32 / fh * v.img.height());
            Rect::from_min_size(at, vec2(w.window.w as f32 / fw * v.img.width(), w.window.h as f32 / fh * v.img.height()))
        })
        .reduce(|a, b| a.union(b))
}

/// Which window renders [`draw_windows`] drew.
#[derive(Clone, Copy)]
struct WindowsDrawn {
    /// Any of them.
    any: bool,
    /// The window of the view shown whole: the After side's in a split view, the Before's when
    /// the Before is shown alone; what the timing and the source shown are about. Holding `\`
    /// side by side or top/bottom keeps both panes, and the After pane is still the one shown.
    shown: bool,
}

/// Draw the window renders over the whole-frame ones, each where it belongs in the frame
/// (clipped to its pane, or its side of the line).
fn draw_windows(
    app: &LightcraftApp,
    p: &egui::Painter,
    ctx: &WindowCtx,
    windows: &[(WindowView, crate::region::RegionView)],
    [canvas, img_rect]: [Rect; 2],
    (show_before, split): (bool, bool),
    painted_at: &mut Vec<Outline>,
) -> WindowsDrawn {
    let mut out = WindowsDrawn { any: false, shown: false };
    // (holding `\` in a wipe shows the Before everywhere: it is the Before view alone then; side by
    // side or top/bottom, both panes stay, and each window stays in its own)
    let before_alone = show_before && !split;
    for (v, view) in windows {
        let mode = if before_alone { BeforeAfter::Original } else { app.ui.before_after };
        let clip = crate::region::window_clip(mode, v.before, v.visible, canvas, img_rect);
        let clipped = p.with_clip_rect(clip);
        let at = draw_window(&clipped, app, ctx, v, view);
        painted_at.extend(at.map(|r| (turned_corners(r, None), clipped.clip_rect())));
        let drawn = at.is_some();
        out.any |= drawn;
        out.shown |= drawn && (!v.before || before_alone);
    }
    out
}

/// What is on screen once the window renders are drawn: the camera JPEG at full size stands in
/// for the whole-frame render until a window covers it, and a window rendered over a stand-in
/// (thumbnail or camera JPEG) before the whole frame is the raw's own render.
fn shown_after_windows(shown: &'static str, camera_full_drawn: bool, drawn: WindowsDrawn) -> &'static str {
    if camera_full_drawn && !drawn.any {
        "embedded"
    } else if drawn.shown && !matches!(shown, "render" | "cached") {
        "render"
    } else {
        shown
    }
}

/// Whether the camera's own JPEG is what is on screen: not under a window render, and not the
/// full-size JPEG matched to LightCraft's render (`matched`).
fn camera_jpeg_shown(app: &LightcraftApp, photo: &lightcraft_catalog::Photo, shown: &str, drawn: WindowsDrawn, matched: bool) -> bool {
    !drawn.any && !matched && (shown == "embedded" || (shown == "thumb" && app.session.embedded_thumb_is_final(photo)))
}

/// The loupe's render job for a request at `fit_px` (the size it is drawn at), with the cached view
/// rules applied: a draft during a drag, or the render at rest.
fn loupe_request_job(
    app: &LightcraftApp,
    mut job: lightcraft_engine::media::RenderJob,
    interacting: bool,
    fit_px: [usize; 2],
) -> lightcraft_engine::media::RenderJob {
    // editing: the photo is rendered from its source, which stays decoded for the first slider
    // draft (a cached view render would show at once but leave the source unread until then)
    // an explicit Preview size keeps the view cache at rest: above the preview level, a warmed
    // view that reaches the requested edge is reused, and after an undersized one the render is
    // kept in its place
    if prep_mode(app) == lightcraft_engine::prep::Mode::Develop {
        job.view_cache = None;
    }
    let job = if interacting { job.draft() } else { job };
    // at rest the render is shrunk to exactly the size it is drawn at with a Lanczos filter on
    // the worker, so the window draws it texel for texel instead of shrinking it with 2-tap
    // sampling (the render is up to a 64 px step larger, or the preview level)
    let mut job = if interacting { job } else { job.with_display_fit(fit_px[0], fit_px[1]) };
    // Only for an explicit Preview size that takes the request above the preview level. In
    // Automatic mode (preview_limit == 0), and up to the preview level, a smaller cached view
    // that covers the drawn size still serves the request, unchanged, through the display-fit
    // fallback in `RenderJob::cached_view` (`fit_cached` never enlarges a view): that is what
    // neighbours are prepared at and background previews built at. Above it, such a view is only
    // the stand-in (`request_stand_in`) until the larger render arrives.
    let edge = job.request.max_w.max(job.request.max_h);
    if !interacting && app.ui.settings.preview_limit != 0 && edge > lightcraft_engine::SourceLevel::Preview.max_edge() {
        // A cached view must reach the request's long edge, not only cover the drawn size. The
        // engine checks each kept view on the worker (the original's, then the job's own), so
        // nothing is read here: this runs every loupe frame.
        job = job.with_source_edge(edge);
    }
    job
}

fn preview_blending(app: &LightcraftApp, alt: bool) -> bool {
    !app.ui.fullscreen
        && app.ui.right == RightPanel::Edit
        && alt
        && app
            .ui
            .dragging_interaction
            .as_ref()
            .is_some_and(|drag| drag.control == "grading.blending" && super::edit::captured_slider_is_live(app, drag))
}

/// Whether renders of photo `id` ([`view_edits`]) show the Blending preview's saturated grading now.
pub(crate) fn previews_saturated_grading(app: &LightcraftApp, id: PhotoId) -> bool {
    Some(id) == app.session.active() && preview_blending(app, app.ui.alt_held)
}

/// Whether the active photo's renders show the Blending preview's saturated grading when Alt is `alt` (the frame's
/// own reading of the modifier, before `alt_held` is refreshed).
pub(crate) fn active_previews_saturated_grading(app: &LightcraftApp, alt: bool) -> bool {
    app.session.active().is_some() && preview_blending(app, alt)
}

/// Apply temporary develop previews to the after image, its zoomed windows and the scopes.
pub(super) fn view_edits(app: &LightcraftApp, job: lightcraft_engine::media::RenderJob) -> lightcraft_engine::media::RenderJob {
    let id = job.photo;
    let active = Some(id) == app.session.active();
    let job = job.with_hidden_grading(app.ui.grading_hidden_for(id));
    let job = if previews_saturated_grading(app, id) { job.with_saturated_grading() } else { job };
    if active && app.mask_effects_hidden() { job.without_masks() } else { job }
}

/// Request the loupe's own render at `[rw, rh]` (drafts during drags).
fn request_main(app: &mut LightcraftApp, ui: &egui::Ui, a: &LoupeAsk, [rw, rh]: [usize; 2], whole_draft: bool) {
    let (id, interacting, fit_px, overlay) = (a.id, a.interacting, a.fit_px, a.overlay);
    if let Some(job) = app.session.loupe_job(id, rw.max(8), rh.max(8), a.with_crop) {
        let job = loupe_request_job(app, job, interacting, fit_px);
        let job = job.with_overlay(overlay).with_proof(app.ui.soft_proof.then_some(app.ui.proof));
        let job = view_edits(app, job);
        // a draft still running from before Alt changed is not shown over the render asked for now
        // (keyed as the renderer keys the texture: a display profile changes the key)
        let job = app.renderer.job_for(Slot::Main, job);
        app.renderer.want_preview_state(Slot::Main, Some(job.key), previews_saturated_grading(app, id));
        app.request_view_render(Slot::Main, job, 100);
        // the photo on screen comes first: background preparation waits while it is being made
        // (only then: this runs every loupe frame, and a render already shown asks for nothing)
        if app.renderer.is_pending(Slot::Main) {
            signal_foreground();
        }
        // a drag's draft that renders in a few ms (GPU) is drawn in this frame, not the next (zoomed
        // in, what changes on screen is the window's draft)
        #[cfg(not(target_arch = "wasm32"))]
        if interacting && whole_draft {
            let frame = ui.input(|i| i.predicted_dt).clamp(1.0 / 240.0, 1.0 / 30.0);
            // (a frame time that is not a number waits for nothing)
            let budget = std::time::Duration::try_from_secs_f32(frame * 0.4).unwrap_or_default();
            app.renderer.wait_for_draft(ui.ctx(), &mut app.session, budget);
        }
    }
}

/// Tell background preparation the loupe is waiting for its render ([`lightcraft_engine::prep::foreground`]).
fn signal_foreground() {
    #[cfg(test)]
    FOREGROUND_SIGNALS.with(|n| n.set(n.get() + 1));
    lightcraft_engine::prep::foreground();
}

#[cfg(test)]
thread_local! {
    /// Tests: how often this thread's loupe told background preparation to wait.
    pub(crate) static FOREGROUND_SIGNALS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Hovering a preset or profile: the photo with that look, shown instead of the loupe render once
/// it is ready (nothing is committed). The key of its render and the label to show.
fn request_hover(app: &mut LightcraftApp, a: &LoupeAsk, [sw, sh]: [usize; 2]) -> Option<(u64, String)> {
    match app.hover_preview.clone() {
        Some(h) if !a.interacting && !app.mask_effects_hidden() => {
            app.session.preview_job(a.id, sw.max(8), sh.max(8), a.with_crop, &h.settings).map(|job| {
                // (the same display fit as the After view, drawn texel for texel like it)
                let job = job.with_display_fit(a.fit_px[0], a.fit_px[1]);
                let key = job.key;
                app.request_view_render(Slot::Hover, job, 105);
                (key, h.label)
            })
        }
        _ => None,
    }
}

/// The Before render, at the stand-in size.
fn request_before(app: &mut LightcraftApp, a: &LoupeAsk, [sw, sh]: [usize; 2]) {
    if let Some(job) = app.session.render_job(a.id, sw.max(8), sh.max(8), true, a.with_crop) {
        // (the same display fit as the After view, so both panes are the same texture size)
        let job = if a.interacting { job } else { job.with_display_fit(a.fit_px[0], a.fit_px[1]) };
        app.request_view_render(Slot::Before, job, 90);
    }
}

/// What a slot shows and what to call it: its own render of this photo, else the stand-ins (no
/// blank frame between photos, and the full render replaces them in place). Before takes only a
/// stand-in shown to be a render of its settings ([`before_stand_in`]), else shows nothing.
fn slot_texture(app: &LightcraftApp, id: PhotoId, slot: Slot) -> Option<(&crate::render::Tex, &'static str)> {
    let mine = |s: Slot| app.renderer.textures.get(&s).filter(|t| t.photo == id);
    if let Some(t) = mine(slot) {
        Some((t, "render"))
    } else if slot == Slot::Before {
        // (only once there is no Before render: the loaded path compares no settings)
        before_stand_in(app, id).map(|t| (t, "thumb"))
    } else if let Some(t) = mine(Slot::Preview) {
        Some((t, t.quick.map(quick_name).unwrap_or("preview")))
    } else {
        app.renderer.thumb(id).map(|t| (t, "thumb"))
    }
}

/// Where a view slot is drawn: the slot, the fitted image rect, what the draw is clipped to, and the
/// Lightroom-style crop's display transform — (pan, angle) — which turns the image under the fixed
/// frame instead of drawing it straight.
struct SlotDraw {
    slot: Slot,
    r: Rect,
    clip: Rect,
    turn: Option<(egui::Vec2, f64)>,
}

/// What a view slot shows, else the stand-ins. Returns what it drew, the rect it fitted it in, and
/// where it painted it (the fitted rect as turned, under the clip).
fn draw_slot(app: &LightcraftApp, p: &egui::Painter, id: PhotoId, ppp: f32, v: &SlotDraw) -> (&'static str, Rect, Option<Outline>) {
    let Some((tex, what)) = slot_texture(app, id, v.slot) else { return ("none", v.r, None) };
    let image_rect = snap_fit_rect(fit_texture_rect(v.r, tex.size), tex.size, ppp);
    let painter = p.with_clip_rect(v.clip);
    let turn = v.turn.filter(|_| turns_texture(what, tex.look));
    let outline = (turned_corners(image_rect, turn), painter.clip_rect());
    match turn {
        // the image turns with the crop angle; the frame around it stays put
        Some((pan, angle)) => crop::draw_rotated_image(&painter, tex.id(), image_rect.translate(pan), angle),
        None => {
            painter.image(tex.id(), image_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }
    (what, image_rect, Some(outline))
}

/// What may stand in for the Before view of `id` until its own render arrives: only a thumbnail whose pixels are a
/// render of the photo's current settings ([`crate::render::Renderer::thumb_of_current`]), and only while those are its
/// before settings. The loupe preview and quick or embedded stand-ins can't be traced to the settings they show, and an
/// edited photo would flash its edits before the Before render replaces them (#2248), so the view stays empty instead.
fn before_stand_in(app: &LightcraftApp, id: PhotoId) -> Option<&crate::render::Tex> {
    let ph = app.session.catalog.photo(id)?;
    // (the settings comparison clones a custom Before state: only once a candidate exists)
    app.renderer.thumb_of_current(ph).filter(|_| *ph.develop == app.session.before_settings(ph))
}

/// The outline of the photo as it is seen: `r` moved by the pan and turned by the angle (degrees)
/// about its own centre, as `crop::draw_rotated_image` draws it. `r`'s own corners when it is not
/// turned.
fn turned_corners(r: Rect, turn: Option<(egui::Vec2, f64)>) -> [Pos2; 4] {
    let Some((pan, angle)) = turn else { return [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()] };
    let r = r.translate(pan);
    let c = r.center();
    let xf = Affine::rotate_about(angle.to_radians(), Point::new(f64::from(c.x), f64::from(c.y)));
    [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].map(|q| {
        let m = xf.apply(Point::new(f64::from(q.x), f64::from(q.y)));
        pos2(m.x as f32, m.y as f32)
    })
}

/// Whether the crop display's turn is drawn on this texture: only on pixels that are the uncropped
/// photo. The last settled render (cropped, its angle already in its pixels) stays on screen while
/// the uncropped one is on its way, and so does the thumbnail; turning those again would apply the
/// angle twice, so they are drawn straight until the uncropped render arrives.
fn turns_texture(what: &str, look: Option<(u64, bool)>) -> bool {
    what != "thumb" && !look.is_some_and(|(_, with_crop)| with_crop)
}

/// The turn a slot's texture is drawn with: `turn` where [`draw_slot`] applies it to what the slot
/// shows now, `None` where that is drawn straight (or the slot shows nothing).
fn drawn_turn(app: &LightcraftApp, id: PhotoId, slot: Slot, turn: Option<(egui::Vec2, f64)>) -> Option<(egui::Vec2, f64)> {
    let (tex, what) = slot_texture(app, id, slot)?;
    turn.filter(|_| turns_texture(what, tex.look))
}

/// What a wipe cuts: the photo as it is seen, as far as the canvas shows it. A turned photo's
/// outline is clipped to the canvas first, so the split sits in the visible part of it, not in the
/// box around a turned corner that reaches off screen. `img` itself when it is not turned.
fn wipe_rect(img: Rect, canvas: Rect, turn: Option<(egui::Vec2, f64)>) -> Rect {
    if turn.is_none() {
        return img;
    }
    let shown = clip_to_rect(&turned_corners(img, turn), canvas);
    if shown.is_empty() { turned_bounds(img, turn) } else { Rect::from_points(&shown) }
}

/// The convex polygon `poly` cut to `r` (Sutherland-Hodgman, one side of `r` at a time); empty when
/// they do not overlap.
fn clip_to_rect(poly: &[Pos2], r: Rect) -> Vec<Pos2> {
    let mut out = poly.to_vec();
    for side in 0..4 {
        let inside = |q: Pos2| match side {
            0 => q.x >= r.min.x,
            1 => q.x <= r.max.x,
            2 => q.y >= r.min.y,
            _ => q.y <= r.max.y,
        };
        // where the edge `a`-`b`, which has one end inside, crosses this side
        let cross = |a: Pos2, b: Pos2| match side {
            0 | 1 => {
                let x = if side == 0 { r.min.x } else { r.max.x };
                pos2(x, a.y + (b.y - a.y) * ((x - a.x) / (b.x - a.x)))
            }
            _ => {
                let y = if side == 2 { r.min.y } else { r.max.y };
                pos2(a.x + (b.x - a.x) * ((y - a.y) / (b.y - a.y)), y)
            }
        };
        let input = std::mem::take(&mut out);
        for (i, &b) in input.iter().enumerate() {
            let a = input[(i + input.len() - 1) % input.len()];
            match (inside(a), inside(b)) {
                (true, true) => out.push(b),
                (true, false) => out.push(cross(a, b)),
                (false, true) => {
                    out.push(cross(a, b));
                    out.push(b);
                }
                (false, false) => {}
            }
        }
    }
    out
}

/// The box around the photo as it is seen ([`turned_corners`]). `r` itself when it is not turned.
fn turned_bounds(r: Rect, turn: Option<(egui::Vec2, f64)>) -> Rect {
    if turn.is_none() { r } else { Rect::from_points(&turned_corners(r, turn)) }
}

/// A label on a dark pill.
fn paint_badge(p: &egui::Painter, bg: Rect, g: std::sync::Arc<egui::Galley>) {
    let t = Tokens::get(p.ctx());
    p.rect_filled(bg, 4.0, t.shade(160));
    p.galley(bg.min + vec2(8.0, 4.0), g, t.photo_mark);
}

/// No photo is active: the empty-library message if the library is empty, else "No photo selected".
fn show_no_photo(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect) {
    if app.ui.cancel_stale_grading_pick(&app.session) {
        point_pick::forget_focus(ui);
    }
    look_ahead::clear(app);
    // on the chosen Loupe Background, in text that reads on it
    let t = background_text(app, &Tokens::get(ui.ctx()));
    if super::empty_library::shown(&app.session) {
        super::empty_library::show_in(app, ui, &t, canvas);
    } else {
        super::empty_message_in(ui, &t, canvas, "No photo selected", "Choose a photo in the grid or filmstrip");
    }
}

/// Text for what is painted straight on the chosen Loupe Background with no photo in front of it
/// (no soft-proofing surround either): the theme's on Theme Color, else `canvas_palette`'s.
fn background_text(app: &LightcraftApp, t: &Tokens) -> Tokens {
    let Some(bg) = app.ui.settings.loupe_background.color() else { return *t };
    let (text, text_dim) = canvas_palette(bg);
    Tokens { text, text_label: text, text_dim, ..*t }
}

/// The margin round the photo: none full screen, wide in the crop tool.
fn loupe_margin(fullscreen: bool, crop_tool: bool) -> f32 {
    if fullscreen {
        0.0
    } else if crop_tool {
        48.0
    } else {
        24.0
    }
}

/// The labels under each photo, or under its pane when the photo reaches past it.
fn split_labels(p: &egui::Painter, t: &Tokens, [before, after]: [(Rect, Rect); 2]) {
    let label_at = |r: Rect, pane: Rect| pos2(r.left().max(pane.left()), r.bottom().min(pane.bottom()) + 14.0);
    p.text(label_at(before.0, before.1), Align2::LEFT_CENTER, crate::i18n::tr("Before"), Tokens::role_ctx(p.ctx(), TypeRole::Label), t.text_dim);
    p.text(label_at(after.0, after.1), Align2::LEFT_CENTER, crate::i18n::tr("After"), Tokens::role_ctx(p.ctx(), TypeRole::Label), t.text_dim);
}

/// What is drawn over the photo.
struct OverPhoto<'a> {
    photo: &'a lightcraft_catalog::Photo,
    d: &'a DevelopSettings,
    map: &'a CanvasMap,
    canvas: Rect,
    img_rect: Rect,
    fullscreen: bool,
    crop_tool: bool,
    crop_transformed: bool,
}

/// The overlays over the photo: layout image, info, filter pill, faces, focus point and
/// the transform grid.
fn photo_overlays(app: &mut LightcraftApp, ui: &mut egui::Ui, p: &egui::Painter, o: &OverPhoto) {
    let (canvas, img_rect) = (o.canvas, o.img_rect);
    // View ▸ Loupe Overlay ▸ Layout Image, over the photo (the After view in a before/after)
    super::layout_overlay::draw(app, p, img_rect);
    register(ui, "canvas:image", img_rect);
    info_overlay(app, p, canvas, o.photo);
    if !o.fullscreen {
        filter_pill(app, ui, canvas);
    }
    if app.ui.face_boxes && !o.crop_transformed {
        face_boxes(app, ui, p, o.map, o.photo, o.d);
    }
    if app.ui.settings.focus_point && !o.crop_tool {
        draw_focus_point(&p.with_clip_rect(img_rect.intersect(canvas)), img_rect, o.photo, "canvas:focusPoint");
    }
    transform_grid(app, p, img_rect);
}

fn request_stand_in(app: &mut LightcraftApp, id: PhotoId, edge: usize, with_crop: bool) {
    if app.renderer.textures.get(&Slot::Main).is_none_or(|t| t.photo != id)
        && let Some(q) = app.session.quick_view_job(id, edge.max(8), with_crop)
    {
        app.renderer.request_quick(Slot::Preview, q, 110);
    }
}

/// Neighbour prefetch: below on-screen thumbnails, above background thumbnail refreshes.
const PREFETCH_PRIORITY: u32 = 4;
/// Photos prepared ahead at once (each render spreads over the cores already): the others wait,
/// so the photo the user steps to next finds a worker free.
const PREFETCH_AT_ONCE: usize = lightcraft_engine::prep::DECODES_AT_ONCE;
/// Prepared-ahead slots, by the photo's place in the view: a step keeps the photos still ahead in
/// the slots they have (nothing is asked for twice), and the jump to another part of the shoot
/// replaces what was waiting.
const PREFETCH_SLOTS: usize = 32;

fn prefetch_slot(at: usize) -> Slot {
    Slot::Prefetch((at % PREFETCH_SLOTS) as u8)
}

/// What the user is doing, for the background preparation: editing (a tool panel open), else
/// culling a folder or browsing the library.
pub fn prep_mode(app: &LightcraftApp) -> lightcraft_engine::prep::Mode {
    match app.ui.right {
        RightPanel::Edit | RightPanel::Crop | RightPanel::Remove | RightPanel::Masking | RightPanel::RedEye | RightPanel::Negative => {
            lightcraft_engine::prep::Mode::Develop
        }
        _ => lightcraft_engine::prep::Mode::of(&app.session),
    }
}

/// Targeted adjustment tool: dragging up/down on the photo raises/lowers the tone-curve region or
/// the colour-mixer bands under the press point (`develop.targeted`, one call per whole step, all
/// in one interaction = one undo step).
fn targeted_drag(app: &mut LightcraftApp, resp: &egui::Response, map: &CanvasMap, placement: &PhotoPlacement, target: &str) {
    // A drag whose tool was put away under it (Back, Esc) never saw its release: it is finished before another begins,
    // so a press beside the photo doesn't go on with it.
    if resp.drag_started() && matches!(app.gesture, Some(Gesture::Targeted { .. })) {
        app.gesture = None;
        app.end_drag();
    }
    // (where the button went down: the pointer can have crossed the photo's edge by the time a drag is recognized)
    if resp.drag_started()
        && let Some(q) = resp.ctx.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos())
        && placement.holds(q)
    {
        let _ = app.run("develop.beginInteraction", json!({"label": "Targeted Adjustment"}));
        app.gesture = Some(Gesture::Targeted { at: map.norm(q), acc: 0.0 });
    }
    if resp.dragged()
        && let Some(Gesture::Targeted { at, acc }) = &mut app.gesture
    {
        *acc -= resp.drag_delta().y * 0.5;
        let step = acc.trunc();
        if step != 0.0 {
            *acc -= step;
            let at = *at;
            let mut p = json!({"target": target, "x": at.x, "y": at.y, "delta": step});
            if target == "curve" && app.ui.curve_channel != "parametric" {
                p["channel"] = json!(app.ui.curve_channel);
            }
            let _ = app.run("develop.targeted", p);
        }
    }
    if resp.drag_stopped() && matches!(app.gesture, Some(Gesture::Targeted { .. })) {
        app.gesture = None;
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// Whether a slider (or a point of a mask's Curve, [`MASK_CURVE_DRAG`]) is adjusting the photo right
/// now. Then the mask overlay, its lines, handles and pins hide so the effect itself can be judged,
/// even an overlay switched on with O; they come back as they were when the slider is let go. Sliders
/// that shape the mask itself (Refine, Smoothness, Feather, a range's edges) keep them.
pub(crate) fn adjusting(app: &LightcraftApp) -> bool {
    app.ui.dragging_control.as_deref().is_some_and(|c| !shapes_graphics(c))
}

/// [`crate::state::UiState::dragging_control`] while a point of a mask's Curve is dragged.
pub(crate) const MASK_CURVE_DRAG: &str = "maskCurve";

/// Slider ids that change what the mask graphics show rather than the photo's look.
fn shapes_graphics(id: &str) -> bool {
    // The local scalar row uses a namespaced marker to own its edit; the overlay only needs the control id.
    let id = id.strip_prefix("mask-local:").unwrap_or(id);
    matches!(id, "refine" | "smoothness" | "edge" | "feather")
}

/// The mask the overlay shows, if any. One rule:
/// overlay = O / Always, OR (the pointer on the mask's pin or on one of its component rows AND not
/// adjusting), OR (Auto AND the mask has no settings). The pointer on the mask's own row (name, eye,
/// menu) shows nothing: that is where its effect is judged, the eye switching it on and off. "Adjusting" is a slider at work ([`adjusting`], which hides every
/// overlay in [`view_overlay`]) or a mask gesture (a handle or the gradient dragged, a brush
/// stroke): hovering never shows the overlay while one runs, even with the pointer over the pin
/// being dragged. A mask with settings (its own, or a preset's) never shows by itself, so its effect
/// can be judged while it is placed or picked; a mask without settings shows what it selects, also
/// while it is drawn (there is no effect to see yet). This replaces showing the overlay again on
/// every new, picked or duplicated mask (#1800): that covered the photo exactly when the user
/// judges a mask's effect; hovering one of its component rows or its pin, or O, shows it on request.
pub(crate) fn overlay_mask<'a>(app: &LightcraftApp, d: &'a DevelopSettings) -> Option<&'a lightcraft_develop::Mask> {
    if !mask_gesture(app)
        && let Some(photo) = app.session.active()
        && let Some(m) =
            app.ui.mask_hover.or(app.ui.mask_hover_prev).filter(|(p, _)| *p == photo).and_then(|(_, id)| d.masks.iter().find(|m| m.id == id))
    {
        return Some(m);
    }
    let m = app.session.active_mask.and_then(|id| d.masks.iter().find(|m| m.id == id))?;
    overlay_shown(app, m).then_some(m)
}

/// Whether the selected mask `m`'s overlay shows (without hovering): O / Always, or Auto and `m`
/// has no settings ([`overlay_mask`] has the whole rule).
pub(crate) fn overlay_shown(app: &LightcraftApp, m: &lightcraft_develop::Mask) -> bool {
    // (a mask O hid stays hidden though O showed another since)
    if app.session.active().is_some_and(|photo| app.ui.mask_overlay_hidden.contains(&(photo, m.id))) {
        return false;
    }
    let bw = app.session.active().and_then(|photo| app.session.develop_of(photo)).is_some_and(|d| crate::is_bw(&d));
    app.ui.mask_overlay || !mask_has_settings(m, bw)
}

/// Whether mask `m` changes the photo by itself: any adjustment off its default, a local Curve that isn't linear, a Color Mixer edit, a
/// Point Color sample, or a color grade of its own. (Its shape, Refine Edges included, is not a setting: it is what the overlay is for.)
fn mask_has_settings(m: &lightcraft_develop::Mask, bw: bool) -> bool {
    m.adjust != lightcraft_develop::LocalAdjustments::default()
        || !m.curve.is_identity()
        || (!bw && !m.mixer.is_neutral())
        || !m.point_colors.is_empty()
        || !m.grading.is_default()
}

/// Whether a mask is being shaped on the photo right now: a handle or the gradient dragged, a brush
/// stroke.
pub(crate) fn mask_gesture(app: &LightcraftApp) -> bool {
    matches!(app.gesture, Some(Gesture::MaskHandle { .. } | Gesture::Brush { .. }))
}

/// Whether the selected mask `m` has an AI selection (an Object click or a description) still
/// being computed. Meanwhile no overlay shows for it: a stand-in would look like the result.
pub(crate) fn ai_computing(app: &LightcraftApp, m: &lightcraft_develop::Mask) -> bool {
    app.session.segmenter.busy() && ai_unfinished(m)
}

/// Whether mask `m` has an AI selection without its result yet.
fn ai_unfinished(m: &lightcraft_develop::Mask) -> bool {
    m.components.iter().any(|c| matches!(&c.shape, MaskShape::Prompt { seg: None, .. } | MaskShape::Object { seg: None, .. }))
}

/// Whether the all-masks overlay can show: some visible mask has a shape, and none has an AI
/// selection still being computed (`busy`), whose stand-in would look like the result.
pub(crate) fn all_masks_showable(d: &DevelopSettings, busy: bool) -> bool {
    d.masks.iter().any(|m| m.visible && !m.components.is_empty()) && !(busy && d.masks.iter().any(|m| m.visible && ai_unfinished(m)))
}

/// A temporary range preview belongs only to the original sample and slider interaction.
fn preview_point_color(app: &LightcraftApp) -> bool {
    let Some((index, drag)) = &app.ui.point_color_drag else { return false };
    app.ui.alt_held
        && *index == app.ui.point_color
        && super::edit::captured_slider_is_live(app, drag)
        && app.session.interaction.as_ref().is_some_and(|edit| Some(edit.photo) == app.session.active())
}

/// The diagnostic overlay the loupe shows (an Alt-drag preview, the selected mask, Point Color's
/// visualized range, Visualize Spots, the clipping warnings).
pub(crate) fn view_overlay(app: &LightcraftApp, d: &DevelopSettings) -> lightcraft_pipeline::Overlay {
    use lightcraft_pipeline::{MaskView, Overlay};
    // Blending previews change the render itself. Like other Alt previews, they take priority
    // over diagnostics such as Visualize HDR, which would grey out the colours being previewed.
    if app.ui.fullscreen || preview_blending(app, app.ui.alt_held) {
        return Overlay::None;
    }
    // Lightroom's temporary previews: clipping, greyscale, sharpening detail / mask
    if app.ui.right == RightPanel::Edit
        && app.ui.alt_held
        && let Some(o) = app.ui.dragging_control.as_deref().and_then(Overlay::for_control)
    {
        return o;
    }
    // a slider at work: the effect shows, not the overlay (it returns afterwards)
    let shown = !adjusting(app) && !app.mask_effects_hidden();
    // Show every visible mask's region at once (Ctrl+Shift+O / Cmd+Shift+O), ahead of the selected-mask overlay
    // so the shortcut is not shadowed by the single-mask overlay.
    if shown && app.ui.right == RightPanel::Masking && app.ui.mask_overlay_all && all_masks_showable(d, app.session.segmenter.busy()) {
        return Overlay::AllMasks {
            view: MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default(),
            color: app.ui.mask_overlay_color,
            opacity: app.ui.mask_overlay_opacity.clamp(0.0, 100.0).round() as u8,
        };
    }
    if shown
        && app.ui.right == RightPanel::Masking
        && let Some(m) = overlay_mask(app, d)
        && !m.components.is_empty()
        && !ai_computing(app, m)
    {
        return Overlay::Mask {
            id: m.id.min(u16::MAX as u32) as u16,
            view: MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default(),
            color: app.ui.mask_overlay_color,
            opacity: app.ui.mask_overlay_opacity.clamp(0.0, 100.0).round() as u8,
        };
    }
    if app.ui.right == RightPanel::Remove && app.ui.visualize_spots {
        return Overlay::Spots(app.ui.spots_threshold.clamp(0.0, 100.0).round() as u8);
    }
    let edit = app.ui.right == RightPanel::Edit;
    // (a B&W photo's mixer shows its B&W mix, not Point Color)
    if edit
        && app.ui.flyout_open("mixer")
        && app.ui.mixer_tab == "point"
        && !crate::is_bw(d)
        && app.ui.point_color < d.point_colors.len()
        && (app.ui.point_color_visualize || preview_point_color(app))
    {
        return Overlay::PointColorRange(app.ui.point_color as u8);
    }
    if edit && app.ui.hdr_visualize && d.hdr.enabled {
        return Overlay::HdrRange;
    }
    // Clipping warnings (J): clipped highlights red, clipped shadows blue, on the photo itself
    let warnings = app.ui.show_clipping;
    if warnings.any() {
        return Overlay::ClipWarnings { shadows: warnings.shows(ClippingEnd::Shadows), highlights: warnings.shows(ClippingEnd::Highlights) };
    }
    Overlay::None
}

fn general_cursor(app: &LightcraftApp, ui: &egui::Ui, resp: &egui::Response, img: Rect, canvas: Rect) {
    // A panel or overlay under the pointer keeps its own cursor.
    if !resp.dragged() && !resp.hovered() {
        return;
    }
    let cursor = match app.ui.tool.as_str() {
        tool if point_pick::is_picker(tool) || tool == "colorRange" => egui::CursorIcon::Crosshair,
        tool if tool.starts_with("tat:") => egui::CursorIcon::ResizeVertical,
        _ if img.width() > canvas.width() + 1.0 || img.height() > canvas.height() + 1.0 => {
            if resp.dragged() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            }
        }
        _ => return,
    };
    ui.ctx().set_cursor_icon(cursor);
}

/// Where the photo is on the canvas.
struct PhotoPlacement<'a> {
    /// the photo's rectangle
    img: Rect,
    /// the canvas it is shown on
    canvas: Rect,
    /// the photo's size in pixels
    native: [usize; 2],
    aspect: f32,
    /// where it is seen: what is drawn can be a little off `img`, or an earlier render of another shape inside it
    painted_at: &'a [Outline],
}

impl PhotoPlacement<'_> {
    /// Whether `p` is on the photo as it is drawn, or where it will be while nothing of it is drawn yet.
    fn holds(&self, p: Pos2) -> bool {
        if self.painted_at.is_empty() { self.img.contains(p) && self.canvas.contains(p) } else { on_photo(self.painted_at, p) }
    }
}

fn general_interaction(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    placement: &PhotoPlacement,
    keys_view: &(CanvasMap, Rect, Rect),
) {
    let PhotoPlacement { img, canvas, native, aspect, .. } = *placement;
    if app.ui.tool != "wbPicker" {
        app.wb_loupe = Default::default();
    }
    // (the Film Base and Gray Point selectors belong to the Convert Negative panel's Advanced rows:
    // anywhere else a click would switch the shown photo's conversion on)
    if matches!(app.ui.tool.as_str(), "negBase" | "negGray") && (app.ui.right != RightPanel::Negative || !super::negative::selectors_available(app)) {
        app.ui.tool.clear();
        return;
    }
    // (the mask's Point Color eyedropper samples into the Masking panel's selected mask: with that panel closed or
    // another one shown, a click would add a sample to a mask the user cannot see)
    if app.ui.tool == "maskPointColor" && app.ui.right != RightPanel::Masking {
        app.ui.tool.clear();
        return;
    }
    if !point_pick::is_picker(&app.ui.tool) {
        point_pick::restore_focus(app, ui);
    }
    if point_pick::is_picker(&app.ui.tool) {
        // the keyboard cursor is on the After view, whatever view the pointer hovers; a click picks
        // in the view clicked
        let (keys_map, keys_visible, _) = keys_view;
        point_pick::cursor(app, ui, keys_map, *keys_visible);
        // (on the photo only: the pixel read for a point beside it would be one at the edge)
        if resp.clicked()
            && let Some(q) = resp.interact_pointer_pos().filter(|q| placement.holds(*q))
        {
            point_pick::pick_at(app, ui, map, q);
        }
        if app.ui.tool == "wbPicker" {
            wb_loupe::show(app, ui, resp, map, placement, keys_view);
        }
        return;
    }
    if let Some(target) = app.ui.tool.strip_prefix("tat:").map(str::to_string) {
        targeted_drag(app, resp, map, placement, &target);
        return;
    }
    if app.ui.tool == "colorRange" {
        color_range_pick(app, ui, resp, map, canvas);
        return;
    }
    click_zoom_and_pan(app, resp, img, canvas);
    let _ = (native, aspect);
}

/// The photo `img` reaches past its pane `canvas`: a drag pans it.
pub(crate) fn zoomed(img: Rect, canvas: Rect) -> bool {
    img.width() > canvas.width() + 1.0 || img.height() > canvas.height() + 1.0
}

/// The loupe's own click and drag (also Space's hand over a tool, `space_hand`): a click toggles
/// Fit ↔ the chosen click-zoom ratio at the clicked point, a drag pans when zoomed.
pub(crate) fn click_zoom_and_pan(app: &mut LightcraftApp, resp: &egui::Response, img: Rect, canvas: Rect) {
    let zoomed = zoomed(img, canvas);
    if resp.clicked() || resp.double_clicked() {
        if (app.ui.zoom == Zoom::Fit || resp.double_clicked() || !zoomed)
            && let Some(q) = resp.interact_pointer_pos()
        {
            let u = ((q.x - img.left()) / img.width()).clamp(0.0, 1.0);
            let v = ((q.y - img.top()) / img.height()).clamp(0.0, 1.0);
            app.ui.pan = (u, v);
        }
        app.toggle_zoom();
    }
    if zoomed && resp.dragged() {
        let pan = app.ui.pan;
        let delta = resp.drag_delta();
        pan_image(app, canvas, img, delta);
        if delta != egui::Vec2::ZERO && app.ui.pan != pan {
            // The render requests for this frame used the old pan. Hold them when the new pan is drawn.
            app.size_hold.extend(resp.ctx.input(|i| i.time));
            resp.ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    /// The right-click hit test follows the photo as it is drawn: turned by the crop angle, a
    /// corner that reaches past the upright rect is the photo, and the canvas it uncovers inside
    /// that rect is not; a clip cuts what reaches past it (issue #4102).
    #[test]
    fn a_turned_photo_is_hit_where_it_is_drawn() {
        use egui::{Rect, pos2, vec2};
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 800.0));
        let img = Rect::from_min_max(pos2(300.0, 300.0), pos2(700.0, 500.0));
        let turn = Some((vec2(0.0, 0.0), 30.0));
        let turned = [(super::turned_corners(img, turn), canvas)];
        let upright = [(super::turned_corners(img, None), canvas)];
        let corner = super::turned_corners(img, turn)[0];
        let beyond = corner + (corner - img.center()).normalized() * -4.0;
        assert!(!img.contains(beyond), "the point lies outside the upright rect: {beyond:?}");
        assert!(super::on_photo(&turned, beyond), "the turned corner is the photo");
        let uncovered = img.left_top() + vec2(4.0, 4.0);
        assert!(super::on_photo(&upright, uncovered), "upright, that corner is the photo");
        assert!(!super::on_photo(&turned, uncovered), "turned, it is exposed canvas");
        assert!(super::on_photo(&turned, img.center()), "the middle stays the photo");
        let pane = Rect::from_min_max(pos2(0.0, 0.0), pos2(500.0, 800.0));
        assert!(!super::on_photo(&[(super::turned_corners(img, None), pane)], pos2(600.0, 400.0)), "past the clip is not the photo");
    }

    /// `draw_slot` reports where it painted, not the view's rect: a texture of another aspect (the
    /// previous crop's render while the uncropped one loads) is fitted inside the rect, and the
    /// gap beside it is canvas; a render that already has the angle in its pixels is reported
    /// upright, as it is drawn (issue #4102).
    #[test]
    fn a_slot_reports_the_fitted_texture_it_painted() {
        use crate::render::{Slot, Tex};
        use egui::{Rect, pos2, vec2};
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        let id = app.session.catalog.photos().next().map(|p| p.id).expect("a demo photo");
        let ctx = egui::Context::default();
        let square = |look: Option<(u64, bool)>| Tex {
            look,
            key: 1,
            photo: id,
            tex: ctx.load_texture("square", egui::ColorImage::new([32, 32], vec![egui::Color32::GRAY; 32 * 32]), Default::default()),
            native: None,
            size: [32, 32],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: None,
            pixels: None,
            slide_photo: None,
        };
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 800.0));
        let r = Rect::from_min_max(pos2(200.0, 200.0), pos2(800.0, 600.0));
        let p = egui::Painter::new(ctx.clone(), egui::LayerId::background(), canvas);
        let draw =
            |app: &crate::LightcraftApp, turn| super::draw_slot(app, &p, id, 1.0, &super::SlotDraw { slot: Slot::Main, r, clip: canvas, turn }).2;
        app.renderer.textures.insert(Slot::Main, square(None));
        let outline = [draw(&app, None).expect("a texture is painted")];
        assert!(super::on_photo(&outline, r.center()), "the middle is the photo");
        let gap = pos2(r.left() + 20.0, r.center().y);
        assert!(r.contains(gap) && !super::on_photo(&outline, gap), "the gap beside the fitted square is canvas");
        // the last settled render has the crop and its angle in its pixels: drawn, and hit, upright
        app.renderer.textures.insert(Slot::Main, square(Some((0, true))));
        let settled = [draw(&app, Some((vec2(0.0, 0.0), 30.0))).expect("a texture is painted")];
        let corner = pos2(r.center().x - 195.0, r.top() + 5.0);
        assert!(super::on_photo(&settled, corner), "the upright square's corner is the photo");
    }

    /// Names on overlapping face boxes don't cover each other: the second label moves clear of the first, and a
    /// box on its own keeps its label against it.
    #[test]
    fn labels_on_overlapping_face_boxes_stay_apart() {
        use super::masks::place_label;
        use egui::{Rect, pos2, vec2};
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 800.0));
        let size = vec2(90.0, 28.0);
        let a = Rect::from_min_max(pos2(400.0, 300.0), pos2(500.0, 420.0));
        let b = a.translate(vec2(30.0, 10.0));
        let (first, caret) = place_label(a, size, clip, &[], 5.0);
        assert!(first.bottom() <= a.top() && caret.is_some(), "alone, a label sits above its box");
        let (second, _) = place_label(b, size, clip, &[first], 5.0);
        assert!(!second.intersects(first), "{second:?} covers {first:?}");
        // a third, with both places by its box taken, still finds room
        let (third, _) = place_label(b, size, clip, &[first, second], 5.0);
        assert!(!third.intersects(first) && !third.intersects(second));
        // at the bottom of the view, the third goes over the others rather than out of view
        let low = Rect::from_min_max(pos2(400.0, 755.0), pos2(500.0, 767.0));
        let (one, _) = place_label(low, size, clip, &[], 5.0);
        let (two, _) = place_label(low, size, clip, &[one], 5.0);
        let (three, _) = place_label(low, size, clip, &[one, two], 5.0);
        assert!(clip.contains_rect(three) && !three.intersects(one) && !three.intersects(two), "{three:?}");
        // a box as tall as the view has no room above or below it: its label still goes in view
        let tall = Rect::from_min_max(pos2(400.0, 0.0), pos2(500.0, 800.0));
        let (label, _) = place_label(tall, size, clip, &[], 5.0);
        assert!(clip.contains_rect(label), "{label:?}");
        // ... and clear of a name already at the bottom of the view, when there is room above it
        let (bottom, _) = place_label(Rect::from_min_max(pos2(400.0, 0.0), pos2(500.0, 767.0)), size, clip, &[], 5.0);
        let (next, _) = place_label(tall, size, clip, &[bottom], 5.0);
        assert!(clip.contains_rect(next) && !next.intersects(bottom), "{next:?} covers {bottom:?}");
    }

    /// Issue #5629 review: zoomed in on an unedited raw once LightCraft's render is the main
    /// picture, the camera JPEG is matched to the view render. With none kept (rendered with the
    /// Edit panel open, soft proofed, evicted) nothing shows over the render; once one is kept the
    /// matched JPEG comes (a failed match used to stay remembered for as long as the zoom lasted),
    /// and it stays with the Edit panel open, matched to the view render kept from browsing, until
    /// soft proofing comes on.
    #[test]
    fn the_matched_camera_jpeg_comes_once_a_view_render_is_kept() {
        use crate::render::{Renderer, Slot, Tex};
        use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
        use std::sync::Arc;
        const CAMERA: [u8; 4] = [230, 200, 160, 255];
        let mut s = lightcraft_engine::Session::new();
        s.media.preview_loader = Some(Arc::new(|_: &str, edge: usize| {
            let (w, h) = (edge.min(48), edge.min(48) * 2 / 3);
            Some(lightcraft_raster::Rgba8 { width: w, height: h, data: vec![CAMERA; w * h] })
        }));
        s.media.file_loader = Some(Arc::new(|_, _, _| {
            let mut image = lightcraft_raster::Rgb32f::new(12, 8);
            image.data.fill([0.05, 0.04, 0.03]);
            Ok((image, Default::default()))
        }));
        s.media.reduced_loader = None;
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.develop = Arc::new(raw.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        let mut app = crate::LightcraftApp::new(s, crate::Services::default());
        app.renderer = Renderer::with_worker_threads(1);
        app.renderer.keep_pixels = true;
        let ctx = egui::Context::default();
        // LightCraft's render is the loupe's main picture (made without keeping a view render)
        let main = ctx.load_texture("main", egui::ColorImage::new([48, 32], vec![egui::Color32::GRAY; 48 * 32]), Default::default());
        let tex = Tex {
            look: None,
            key: 1,
            photo: PhotoId(1),
            tex: main,
            native: None,
            size: [48, 32],
            histogram: None,
            ms: 0.0,
            quick: None,
            full_res: false,
            first_pixel: None,
            pixels: None,
            slide_photo: None,
        };
        app.renderer.textures.insert(Slot::Main, tex);
        let photo = app.session.catalog.photo(PhotoId(1)).cloned().unwrap();
        let frame = |app: &mut crate::LightcraftApp| {
            super::request_camera_full(app, &photo, true, 48, true, lightcraft_pipeline::Overlay::None);
            while app.renderer.wait_for_worker(std::time::Duration::from_secs(10)) {
                app.renderer.poll(&ctx, &mut app.session);
            }
        };
        for _ in 0..3 {
            frame(&mut app);
        }
        assert!(!app.renderer.textures.contains_key(&Slot::QuickFull), "no camera's own look over LightCraft's render");
        // the photo is rendered with its view render kept (the Edit panel closed, proofing off)
        assert!(app.session.loupe_job(PhotoId(1), 48, 32, true).unwrap().run().rendered.is_ok());
        frame(&mut app);
        let first = app.renderer.textures.get(&Slot::QuickFull).filter(|t| t.photo == PhotoId(1)).and_then(Tex::cpu_image).map(|p| p.pixels[0]);
        assert!(first.is_some_and(|c| c.to_array() != CAMERA), "the camera JPEG, matched to LightCraft's render: {first:?}");
        // with the Edit panel open the loupe keeps no view render of its own, but the kept one still matches
        app.ui.right = crate::state::RightPanel::Edit;
        frame(&mut app);
        assert!(app.renderer.textures.contains_key(&Slot::QuickFull), "the matched camera JPEG stays while editing");
        // the kept view render is unproofed: its match must not go over a soft proof
        app.ui.soft_proof = true;
        frame(&mut app);
        assert!(!app.renderer.textures.contains_key(&Slot::QuickFull), "no unproofed camera JPEG over a soft proof");
    }

    /// A pan that moves the photo right moves the wipe line with it, and an untransformed view
    /// keeps its line.
    #[test]
    fn the_wipe_line_follows_a_panned_photo() {
        use super::turned_bounds;
        use egui::{Rect, pos2, vec2};
        let img = Rect::from_min_max(pos2(100.0, 50.0), pos2(700.0, 450.0));
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 500.0));
        let still = crate::region::wipe_line(img, canvas);
        assert_eq!(crate::region::wipe_line(turned_bounds(img, None), canvas), still);
        let panned = crate::region::wipe_line(turned_bounds(img, Some((vec2(50.0, 0.0), 0.0))), canvas);
        assert!(panned.x > still.x, "{panned:?} vs {still:?}");
        // turned, the box grows to hold the corners
        assert!(turned_bounds(img, Some((vec2(0.0, 0.0), 10.0))).contains_rect(img));
    }

    /// A big photo turned 45° with a corner hanging over the canvas: the wipe sits in the part of it
    /// the canvas shows, not at the middle of the box around the whole turned outline.
    #[test]
    fn the_wipe_of_a_turned_photo_sits_on_the_part_that_is_shown() {
        use super::{turned_bounds, wipe_rect};
        use egui::{Rect, pos2, vec2};
        // a diamond |x| + |y| <= 260 about the origin, with the canvas over its lower-right corner area
        let half = 260.0 / std::f32::consts::SQRT_2;
        let img = Rect::from_min_max(pos2(-half, -half), pos2(half, half));
        let canvas = Rect::from_min_max(pos2(100.0, 100.0), pos2(400.0, 400.0));
        let turn = Some((vec2(0.0, 0.0), 45.0));
        let at = crate::region::wipe_line(wipe_rect(img, canvas, turn), canvas);
        assert!(at.x.abs() + at.y.abs() <= 260.0 + 0.01, "{at:?} is on the photo");
        assert!(canvas.contains(at), "and on the canvas");
        let boxed = crate::region::wipe_line(turned_bounds(img, turn), canvas);
        assert!(boxed.x.abs() + boxed.y.abs() > 260.0 + 1.0, "the box's own middle is off the photo: {boxed:?}");
        assert_eq!(wipe_rect(img, canvas, None), img, "an unturned photo keeps its rect");
    }

    /// The crop display's turn goes on the uncropped render only: the settled cropped render that
    /// stays up while the uncropped one is on its way already has the angle in its pixels.
    #[test]
    fn the_turn_is_not_applied_to_pixels_that_already_have_the_crop() {
        use super::turns_texture;
        assert!(turns_texture("render", Some((1, false))), "the uncropped render is turned");
        assert!(!turns_texture("render", Some((1, true))), "the previous cropped render is not turned again");
        assert!(!turns_texture("thumb", None), "a thumbnail shows the cropped photo");
        assert!(turns_texture("preview", None), "a stand-in asked for with the tool's crop mode is turned");
    }

    /// A wipe's divider stops at the edges of the turned photo, not at the box that holds it; an
    /// unturned photo keeps its full-height line.
    #[test]
    fn the_wipe_line_stops_at_the_turned_photo() {
        use super::{turned_bounds, turned_corners, wipe_segment};
        use crate::state::BeforeAfter;
        use egui::{Rect, pos2, vec2};
        let img = Rect::from_min_max(pos2(100.0, 100.0), pos2(300.0, 300.0));
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let length = |s: [egui::Pos2; 2]| (s[1] - s[0]).length();
        for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
            let still = wipe_segment(mode, &turned_corners(img, None), crate::region::wipe_line(img, canvas)).expect("crosses the photo");
            assert!((length(still) - 200.0).abs() < 1e-3, "an unturned photo keeps its full line: {still:?}");
            let turn = Some((vec2(0.0, 0.0), 30.0));
            let line = crate::region::wipe_line(turned_bounds(img, turn), canvas);
            let turned = wipe_segment(mode, &turned_corners(img, turn), line).expect("crosses the photo");
            let bounds = turned_bounds(img, turn);
            let extent = if mode == BeforeAfter::Split { bounds.height() } else { bounds.width() };
            assert!(length(turned) < extent - 1.0, "the line is shorter than the box that holds the photo: {turned:?} in {bounds:?}");
            assert!(turned.iter().all(|q| bounds.expand(1e-3).contains(*q)), "and it lies within it");
        }
        assert_eq!(wipe_segment(BeforeAfter::Off, &turned_corners(img, None), img.center()), None, "no wipe, no line");
    }

    /// The camera JPEG goes only where the window render will: a window of the left half of the
    /// frame covers the left half of the drawn photo, not the strips beside it.
    #[test]
    fn the_camera_jpeg_covers_only_where_the_window_goes() {
        use super::{WindowView, window_cover};
        use crate::region::RegionView;
        use egui::{Rect, pos2};
        use lightcraft_pipeline::PixelWindow;
        assert_eq!(window_cover(&[]), None, "no window: no camera JPEG");
        let img = Rect::from_min_max(pos2(100.0, 50.0), pos2(700.0, 450.0));
        let v = WindowView { slot: crate::render::Slot::Region, before: false, img, target: img, visible: img };
        let w = RegionView {
            photo: lightcraft_catalog::PhotoId(1),
            before: false,
            key: 1,
            full: (6000, 4000),
            window: PixelWindow { x: 0, y: 1000, w: 3000, h: 2000 },
            settings: 0,
            needs_full_source: true,
        };
        let r = window_cover(&[(v, w)]).unwrap();
        assert_eq!(r, Rect::from_min_max(pos2(100.0, 150.0), pos2(400.0, 350.0)), "the window's share of the drawn rect");
    }

    /// Crossing the left (atan2 branch cut) must not jump by a full turn.
    #[test]
    fn shortest_arc_crosses_the_left_without_a_full_spin() {
        use std::f32::consts::PI;
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        // top-left (~-3π/4) down to just past the left axis (~π): a short counter-clockwise step, not +7π/4
        assert!(near(super::shortest_arc(-PI + 0.05 - -3.0 * PI / 4.0), -PI / 4.0 + 0.05));
        assert!(near(super::shortest_arc(PI - 0.05 - -3.0 * PI / 4.0), -PI / 4.0 - 0.05));
        // bottom-left (~+3π/4) up past the left axis: a short clockwise step
        assert!(near(super::shortest_arc(PI - 0.05 - 3.0 * PI / 4.0), PI / 4.0 - 0.05));
        assert!(near(super::shortest_arc(-PI + 0.05 - 3.0 * PI / 4.0), PI / 4.0 + 0.05));
        assert!(near(super::shortest_arc(0.3 - 0.2), 0.1));
    }

    #[test]
    fn crop_overlay_centre_is_the_mean_of_the_corners() {
        use egui::pos2;
        let c = super::crop_overlay_centre(&[pos2(0.0, 0.0), pos2(4.0, 0.0), pos2(4.0, 2.0), pos2(0.0, 2.0)]);
        assert!((c.x - 2.0).abs() < 1e-6 && (c.y - 1.0).abs() < 1e-6);
    }

    /// The rotation pointer's arc bulges away from the side of the crop box it is on, and follows
    /// a box that is itself rotated.
    #[test]
    fn rotate_cursor_faces_away_from_the_crop_box() {
        use egui::{Pos2, pos2};
        use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
        let near = |a: f32, b: f32| ((a - b + PI).rem_euclid(2.0 * PI) - PI).abs() < 1e-3;
        let pts = [pos2(100.0, 100.0), pos2(300.0, 100.0), pos2(300.0, 200.0), pos2(100.0, 200.0)];
        let turn = |x: f32, y: f32| super::rotate_cursor_turn(&pts, pos2(x, y), false);
        assert!(near(turn(200.0, 80.0), 0.0), "above: as drawn");
        assert!(near(turn(320.0, 150.0), FRAC_PI_2), "right");
        assert!(near(turn(200.0, 230.0), PI), "below");
        assert!(near(turn(70.0, 150.0), -FRAC_PI_2), "left");
        assert!(near(turn(290.0, 60.0), 0.0), "above the top edge near its end: still up");
        // off each corner: diagonally out from it
        assert!(near(turn(80.0, 80.0), -FRAC_PI_4), "top-left corner");
        assert!(near(turn(320.0, 80.0), FRAC_PI_4), "top-right corner");
        assert!(near(turn(320.0, 220.0), 3.0 * FRAC_PI_4), "bottom-right corner");
        assert!(near(turn(80.0, 220.0), -3.0 * FRAC_PI_4), "bottom-left corner");
        assert!(near(super::rotate_cursor_turn(&pts, pos2(200.0, 110.0), true), 0.0), "dragged back over the top edge: still up");
        // a box turned 90°: its top edge is now on the right
        let turned = [pts[3], pts[0], pts[1], pts[2]].map(|p| pos2(400.0 - p.y, p.x));
        assert!(near(super::rotate_cursor_turn(&turned, pos2(420.0, 200.0), false), FRAC_PI_2));
        // a box turned 30°: straight out from its top edge is 30° clockwise of up
        let c = pos2(200.0, 150.0);
        let rot = |p: Pos2| {
            let (s, co) = (30f32.to_radians().sin(), 30f32.to_radians().cos());
            let d = p - c;
            pos2(c.x + d.x * co - d.y * s, c.y + d.x * s + d.y * co)
        };
        let tilted = pts.map(rot);
        assert!(near(super::rotate_cursor_turn(&tilted, rot(pos2(200.0, 60.0)), false), 30f32.to_radians()));
    }

    use super::{dim_outside_box, film_label, flipped_corners, outside_crop_mesh, texture_side};
    use egui::{Color32, Pos2, Rect, pos2};

    /// A rotated `w` × `h` box centred on `centre`.
    fn box_at(centre: Pos2, w: f32, h: f32, angle: f32) -> [Pos2; 4] {
        let (s, c) = angle.to_radians().sin_cos();
        [(-w, -h), (w, -h), (w, h), (-w, h)].map(|(x, y)| pos2(centre.x + (x * c - y * s) / 2.0, centre.y + (x * s + y * c) / 2.0))
    }

    /// Signed distances from a convex polygon's edges, positive inwards (its winding either way).
    fn sides(poly: &[Pos2], p: Pos2) -> Vec<f32> {
        let n = poly.len() as f32;
        let centre = pos2(poly.iter().map(|q| q.x).sum::<f32>() / n, poly.iter().map(|q| q.y).sum::<f32>() / n);
        (0..poly.len())
            .map(|i| {
                let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                let nrm = egui::vec2(a.y - b.y, b.x - a.x).normalized();
                nrm.dot(p - a) * nrm.dot(centre - a).signum()
            })
            .collect()
    }

    /// Issue #731: the dimming is the photo minus the crop box at any angle. Every point of the
    /// photo outside the box lies in exactly one of the mesh's triangles; no point inside the box
    /// or outside the photo lies in any. (Four quads joining photo and box corners crossed and
    /// overlapped once the box was rotated.)
    #[test]
    fn the_dimming_outside_a_rotated_crop_is_exactly_the_photo_minus_the_box() {
        let img = Rect::from_min_max(pos2(100.0, 50.0), pos2(500.0, 650.0));
        // boxes inside the photo, poking out of it, and bigger than it
        for (w, h) in [(240.0, 360.0), (420.0, 300.0), (700.0, 900.0)] {
            for angle in [0.0f32, 5.0, 15.0, 30.0, -45.0, 90.0, 137.0, 200.0] {
                let quad = box_at(img.center() + egui::vec2(30.0, -20.0), w, h, angle);
                let mesh = outside_crop_mesh(img, &quad, Color32::BLACK);
                let tris: Vec<[Pos2; 3]> = mesh
                    .indices
                    .chunks(3)
                    .map(|t| [mesh.vertices[t[0] as usize].pos, mesh.vertices[t[1] as usize].pos, mesh.vertices[t[2] as usize].pos])
                    .collect();
                let (mut inside, mut outside) = (0, 0);
                let mut y = img.top() - 20.0;
                while y < img.bottom() + 20.0 {
                    let mut x = img.left() - 20.0;
                    while x < img.right() + 20.0 {
                        let p = pos2(x, y);
                        let in_box = sides(&quad, p);
                        let in_img = sides(&[img.left_top(), img.right_top(), img.right_bottom(), img.left_bottom()], p);
                        // a pixel on an edge may fall either way: skip the boundaries themselves
                        if in_box.iter().chain(&in_img).any(|d| d.abs() < 1.0) {
                            x += 7.0;
                            continue;
                        }
                        let expected = if in_img.iter().all(|d| *d > 0.0) && !in_box.iter().all(|d| *d > 0.0) { 1 } else { 0 };
                        // a sample on the seam between two of a strip's fan triangles is in both
                        // or in neither, depending on rounding: count it both ways
                        let covered = |eps: f32| tris.iter().filter(|t| sides(*t, p).iter().all(|d| *d > eps)).count();
                        let (at_least, at_most) = (covered(0.01), covered(-0.01));
                        assert!(
                            at_least <= expected && expected <= at_most,
                            "{w}×{h} box at {angle}°: ({x}, {y}) lies in {at_least}..={at_most} triangle(s), not {expected}"
                        );
                        if expected == 1 {
                            outside += 1
                        } else if in_img.iter().all(|d| *d > 0.0) {
                            inside += 1
                        }
                        x += 7.0;
                    }
                    y += 7.0;
                }
                // (a box bigger than the photo swallows it whole at some angles)
                assert!(inside > 50 && (outside > 50 || w > img.width()), "{w}×{h} at {angle}°: {outside} dimmed, {inside} clear samples");
            }
        }
    }

    /// The Lightroom-style dimming covers the turned photo minus the box: the canvas wedges between
    /// the photo's edges and its bounding box stay clear.
    #[test]
    fn the_lightroom_dimming_covers_the_turned_photo_minus_the_box() {
        let photo = box_at(pos2(300.0, 200.0), 400.0, 300.0, 20.0);
        let bx = Rect::from_center_size(pos2(300.0, 200.0), egui::vec2(120.0, 80.0));
        let mesh = dim_outside_box(photo, bx, Color32::BLACK);
        let tris: Vec<[Pos2; 3]> = mesh
            .indices
            .chunks(3)
            .map(|t| [mesh.vertices[t[0] as usize].pos, mesh.vertices[t[1] as usize].pos, mesh.vertices[t[2] as usize].pos])
            .collect();
        let covered = |p: Pos2| tris.iter().filter(|t| sides(&t[..], p).iter().all(|d| *d > 0.0)).count();
        // the bounding box's corner lies outside the turned photo: nothing is dimmed there
        let bbox = Rect::from_points(&photo);
        let wedge = pos2(bbox.min.x + 2.0, bbox.min.y + 2.0);
        assert!(sides(&photo, wedge).iter().any(|d| *d < 0.0), "the wedge is off the photo");
        assert_eq!(covered(wedge), 0, "the empty canvas is not dimmed");
        // on the photo but outside the box: dimmed once
        let on_photo = pos2(300.0 + 150.0, 200.0);
        assert!(sides(&photo, on_photo).iter().all(|d| *d > 0.0) && !bx.contains(on_photo));
        assert_eq!(covered(on_photo), 1, "the photo outside the box is dimmed once");
        assert_eq!(covered(bx.center()), 0, "the box is clear");
    }

    /// A flat or broken box dims nothing rather than something arbitrary (or panicking).
    #[test]
    fn a_degenerate_crop_box_dims_nothing() {
        let img = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 300.0));
        let point = [pos2(10.0, 10.0); 4];
        let line = [pos2(10.0, 10.0), pos2(90.0, 10.0), pos2(90.0, 10.0), pos2(10.0, 10.0)];
        let nan = [pos2(f32::NAN, 10.0), pos2(90.0, 10.0), pos2(90.0, 50.0), pos2(10.0, 50.0)];
        for quad in [point, line, nan] {
            assert!(outside_crop_mesh(img, &quad, Color32::BLACK).indices.is_empty(), "{quad:?}");
        }
        assert!(outside_crop_mesh(Rect::NAN, &box_at(pos2(50.0, 50.0), 20.0, 20.0, 10.0), Color32::BLACK).indices.is_empty());
    }

    /// A raw's embedded JPEG shown while the raw decodes, or the last render while an edit renders,
    /// looked like the finished photo: the loupe says "Rendering…" once a render has been coming for
    /// a moment with nothing new on screen, and doesn't blink while slow drafts arrive.
    #[test]
    fn the_loupe_says_rendering_when_the_screen_falls_behind() {
        use super::{RENDERING_AFTER_SECS as WAIT, SLOW_RENDERING_AFTER_SECS as SLOW, info::rendering_overdue};
        let key = |k| [Some(k), None, None, None];
        let mut wait = None;
        assert!(!rendering_overdue(&mut wait, key(1), false, 0.0, WAIT), "nothing coming");
        // an edit after an idle spell: the wait starts now, not at the last frame drawn
        assert!(!rendering_overdue(&mut wait, key(1), true, 30.0, WAIT), "a render just asked for");
        assert!(!rendering_overdue(&mut wait, key(1), true, 30.0 + WAIT * 0.8, WAIT), "a quick render never shows it");
        assert!(rendering_overdue(&mut wait, key(1), true, 30.0 + WAIT * 1.2, WAIT), "nothing new for the wait");
        assert!(rendering_overdue(&mut wait, key(2), true, 31.0 + WAIT, WAIT), "once up, a slow draft doesn't blink it");
        assert!(!rendering_overdue(&mut wait, key(3), false, 32.0, WAIT), "done");
        // a drag whose drafts keep up: always something coming, a new draft every 0.1 s
        for i in 1..30u32 {
            assert!(!rendering_overdue(&mut wait, key(u64::from(i)), true, 40.0 + f64::from(i) * 0.1, WAIT), "draft {i}");
        }
        // with the message off the same logic waits for the longer time
        let mut wait = None;
        assert!(!rendering_overdue(&mut wait, key(1), true, 50.0, SLOW));
        assert!(!rendering_overdue(&mut wait, key(1), true, 50.0 + SLOW * 0.8, SLOW), "a render that is only a little slow stays quiet");
        assert!(rendering_overdue(&mut wait, key(1), true, 50.0 + SLOW * 1.2, SLOW), "one that stays slow says so");
        // the pill came up after the short wait, then the message was turned off: a render not yet past
        // the long wait loses it, one that is keeps it
        let mut wait = None;
        assert!(!rendering_overdue(&mut wait, key(1), true, 60.0, WAIT));
        assert!(rendering_overdue(&mut wait, key(1), true, 60.0 + WAIT * 1.2, WAIT));
        assert!(!rendering_overdue(&mut wait, key(1), true, 60.0 + WAIT * 1.4, SLOW), "a longer wait takes it down");
        assert!(rendering_overdue(&mut wait, key(1), true, 60.0 + SLOW * 1.2, SLOW), "a render past the long wait keeps it");
    }

    /// A stand-in that lands partway through the empty canvas' wait does not start the pill's wait
    /// again: it goes on from the empty canvas' start, so the pill is up when the whole render has
    /// been slow, and one that was already up stays up.
    #[test]
    fn a_stand_in_landing_partway_goes_on_with_the_wait_of_the_empty_canvas() {
        use super::{PhotoId, SLOW_RENDERING_AFTER_SECS as SLOW, end_empty_wait, pill_overdue};
        let id = PhotoId(1);
        let key = [Some(7), None, None, None];
        for (lands, up_at_once) in [(2.5, false), (4.0, true)] {
            let ctx = egui::Context::default();
            let mut pill = (id, None);
            // the canvas is empty from 10 s on
            for i in 0..=((lands * 10.0) as u32) {
                assert_eq!(end_empty_wait(&ctx, id, true, 10.0 + f64::from(i) / 10.0), None);
            }
            let handed = end_empty_wait(&ctx, id, false, 10.0 + lands);
            assert_eq!(handed.map(|h| h.1), Some(up_at_once), "the empty canvas' wait is handed on");
            let mut at = |now: f64, handed| pill_overdue(&mut pill, id, key, true, (now, SLOW), handed);
            assert_eq!(at(10.0 + lands, handed), up_at_once, "the frame the stand-in lands");
            if !up_at_once {
                assert!(!at(10.0 + SLOW * 0.95, None), "not before the whole render has waited");
                assert!(at(10.0 + SLOW * 1.05, None), "up once the whole render has waited, not the stand-in's own wait");
            }
        }
        // without an empty canvas before it, the pill's wait starts at the stand-in
        let mut pill = (id, None);
        assert!(!pill_overdue(&mut pill, id, key, true, (20.0 + SLOW * 1.1, SLOW), None));
    }

    /// The wait belongs to the photo on screen: a slow render's pill doesn't stay up for the next
    /// photo, whose render may well come in under the wait.
    #[test]
    fn the_rendering_wait_starts_afresh_for_the_next_photo() {
        use super::{PhotoId, RENDERING_AFTER_SECS as WAIT, info::rendering_overdue_for};
        let key = |k| [Some(k), None, None, None];
        let mut state = (PhotoId(1), None);
        assert!(!rendering_overdue_for(&mut state, PhotoId(1), key(1), true, 10.0, WAIT));
        assert!(rendering_overdue_for(&mut state, PhotoId(1), key(1), true, 10.0 + WAIT * 1.2, WAIT), "a slow render of the first photo");
        // the next photo's render is pending at once: its own wait just began
        assert!(
            !rendering_overdue_for(&mut state, PhotoId(2), key(1), true, 10.0 + WAIT * 1.3, WAIT),
            "the pill of the last photo does not carry over"
        );
        assert!(rendering_overdue_for(&mut state, PhotoId(2), key(1), true, 10.0 + WAIT * 2.6, WAIT), "its own wait can still run out");
    }

    /// Issue #652: a native host reports the GPU's texture limit in the first frame's input only.
    /// The loupe must still know it in every later frame (it read the raw input, found nothing and
    /// cut every window render to 2048 px).
    #[test]
    fn the_texture_limit_outlives_the_frame_it_was_reported_in() {
        let ctx = egui::Context::default();
        assert_eq!(texture_side(&ctx), 2048, "until the host says: the smallest limit there is");
        let mut seen = Vec::new();
        for reported in [Some(8192), None, None] {
            let raw = egui::RawInput { max_texture_side: reported, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| seen.push(texture_side(ui.ctx())));
            out.textures_delta.clear();
        }
        assert_eq!(seen, [8192, 8192, 8192]);
    }

    #[test]
    fn film_labels_cut_on_characters_not_bytes() {
        // the name from #266: byte 13 falls inside '限'
        assert_eq!(film_label("202407層三限定訂閱圖(4)"), "202407層三限定訂閱圖…");
        assert_eq!(film_label("写真"), "写真");
        // exactly 14 characters (42 bytes) is shown whole
        assert_eq!(film_label("一二三四五六七八九十一二三四"), "一二三四五六七八九十一二三四");
        assert_eq!(film_label("IMG_20240712_153012"), "IMG_20240712_…");
        assert_eq!(film_label("DSC_0001"), "DSC_0001");
        assert_eq!(film_label(""), "");
    }

    /// With the photo flipped, the crop box's corners reach the screen mirrored; the dimming
    /// outside the box pairs each photo corner with the box corner on the same side of the screen
    /// (it used to pair them in data order, so a flipped photo was dimmed inside the box).
    #[test]
    fn flipped_crop_box_corners_come_in_screen_order() {
        let screen = [pos2(10.0, 10.0), pos2(90.0, 10.0), pos2(90.0, 50.0), pos2(10.0, 50.0)];
        // data order (top-left, top-right, bottom-right, bottom-left) as each flip shows it
        let h = [screen[1], screen[0], screen[3], screen[2]];
        let v = [screen[3], screen[2], screen[1], screen[0]];
        let hv = [screen[2], screen[3], screen[0], screen[1]];
        assert_eq!(flipped_corners(&screen, false, false), screen);
        assert_eq!(flipped_corners(&h, true, false), screen);
        assert_eq!(flipped_corners(&v, false, true), screen);
        assert_eq!(flipped_corners(&hv, true, true), screen);
    }

    /// Given a preview size above the preview source level, the whole-frame render at rest is
    /// raised to that size rather than staying at the preview level.
    #[test]
    fn preview_limit_raises_whole_frame_render_edge() {
        use super::whole_frame_edge;
        use crate::region::LoupePlan;
        use lightcraft_engine::SourceLevel;
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.ui.settings.preview_limit = 3840;
        let plan = LoupePlan { main_edge: SourceLevel::Preview.max_edge(), window_edge: None };
        let edge = whole_frame_edge(&app, false, &plan, 6000, 16384);
        assert_eq!(edge, 3840, "raising the preview size raises the whole-frame render edge");
    }

    /// An explicit Preview size caps the whole-frame render of a fit view on a canvas bigger than
    /// the Preview size: the plan's edge is within it, and the floor doesn't raise it past it.
    #[test]
    fn explicit_preview_limit_caps_whole_frame_render_edge() {
        use super::whole_frame_edge;
        use crate::region::{ViewSizes, plan};
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.ui.settings.preview_limit = 3840;
        let sizes = ViewSizes { drawn_long: 6000.0, canvas_long: 6000.0, native_long: 6000, texture_side: 16384, draft: None, windows: true };
        let plan = plan(&app.ui.settings, sizes);
        assert!(plan.window_edge.is_none(), "a fit view with a Preview size is a whole-frame render");
        let edge = whole_frame_edge(&app, false, &plan, 6000, 16384);
        assert_eq!(edge, 3840, "the Preview size caps the render on a larger canvas");
    }

    /// An explicit preview limit of 3840 must not be satisfied by a cached view built at 2560
    /// just because it covers the drawn Fit size: the higher-resolution render is still owed.
    #[test]
    fn explicit_preview_limit_rejects_undersized_cached_view() {
        use super::loupe_request_job;
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        // not the Develop panels, where the view cache is dropped anyway
        app.ui.right = crate::state::RightPanel::None;
        app.ui.settings.preview_limit = 3840;
        let id = app.session.active().unwrap();
        app.session.execute("library.buildPreviews", &serde_json::json!({"ids": [id.0], "edge": 2560, "wait": true})).unwrap();
        let job = app.session.loupe_job(id, 3840, 3840, true).unwrap();
        assert!(job.clone().with_display_fit(256, 256).cached_view().is_some(), "the 2560 cached view is present before the check");
        let job = loupe_request_job(&app, job, false, [256, 256]);
        assert!(job.cached_view().is_none(), "a 2560 cached view must not satisfy a 3840 preview_limit request via the display fit alone");
    }

    /// The loupe at rest with an explicit Preview size, on a warmed view cache built at that size:
    /// the cache is reused for the request, so the render is not made again from the source.
    #[test]
    fn explicit_preview_limit_reuses_warmed_view_cache() {
        use super::loupe_request_job;
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        // not the Develop panels, where the view cache is dropped anyway
        app.ui.right = crate::state::RightPanel::None;
        app.ui.settings.preview_limit = 3840;
        let id = app.session.active().unwrap();
        app.session.execute("library.buildPreviews", &serde_json::json!({"ids": [id.0], "edge": 3840, "wait": true})).unwrap();
        let job = app.session.loupe_job(id, 3840, 3840, true).unwrap();
        assert!(job.cached_view().is_some(), "the warmed 3840 view cache is present before the request");
        let job = loupe_request_job(&app, job, false, [1920, 1920]);
        assert!(job.cached_view().is_some(), "a warmed view cache at the explicit Preview size is reused at rest");
    }

    /// The loupe at rest with an explicit 3840 px Preview size, drawn at 1920 px, on a view cache
    /// warmed at 2560 px: the warmed view covers the drawn size, but it is not reused for the
    /// request; the higher-resolution input is rendered instead.
    #[test]
    fn explicit_preview_limit_renders_past_a_smaller_warmed_view() {
        use super::loupe_request_job;
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        // not the Develop panels, where the view cache is dropped anyway
        app.ui.right = crate::state::RightPanel::None;
        app.ui.settings.preview_limit = 3840;
        let id = app.session.active().unwrap();
        app.session.execute("library.buildPreviews", &serde_json::json!({"ids": [id.0], "edge": 2560, "wait": true})).unwrap();
        let job = app.session.loupe_job(id, 3840, 3840, true).unwrap();
        let warmed = job.clone().with_display_fit(1920, 1920).cached_view().expect("the warmed view covers the drawn size");
        assert_eq!(warmed.width.max(warmed.height), 2560, "the view cache was warmed at 2560 px");
        let job = loupe_request_job(&app, job, false, [1920, 1920]);
        assert_eq!(job.source_edge, Some(3840), "the explicit Preview size is the requested source edge");
        assert!(job.cached_view().is_none(), "the 2560 px warmed view is not reused for a 3840 px request");
        assert_eq!(job.level, lightcraft_engine::SourceLevel::Full, "the input above the preview level is read");
        let r = job.run();
        assert!(r.quick.is_none(), "rendered, not taken from the warmed view");
        let image = r.rendered.unwrap().image;
        assert_eq!(image.width.max(image.height), 1920, "the render is shrunk to the drawn size");
    }

    /// Stepping to a neighbour prepared ahead, with an explicit Preview size set: up to the preview
    /// level the prepared view is the loupe's render; above it the larger render is still made,
    /// and the prepared view is shown until it arrives.
    #[test]
    fn explicit_preview_limit_uses_a_prepared_neighbour() {
        use super::{loupe_request_job, neighbour_job, render_size, whole_frame_edge};
        use lightcraft_engine::media::QuickSource;
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        // not the Develop panels, where the view cache is dropped anyway
        app.ui.right = crate::state::RightPanel::None;
        let active = app.session.active().unwrap();
        let (_, ids) = app.session.visible_shared();
        let id = ids.iter().copied().find(|id| *id != active).unwrap();
        let photo = app.session.catalog.photo(id).cloned().unwrap();
        let frame = super::Frame::with_lens(photo.width as usize, photo.height as usize, &photo.develop, true, photo.embedded_lens.as_deref());
        let native = super::output_px(&frame);
        let native_long = native[0].max(native[1]);
        let aspect = frame.aspect() as f32;
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
        let drawn = super::fit_rect(area, aspect, app.ui.zoom, native, 1.0, app.ui.pan);
        let fit_px = [drawn.width().round() as usize, drawn.height().round() as usize];
        let texture_side = 16384;
        let prepared = neighbour_job(&mut app, id, area, 1.0, texture_side, true).unwrap().run().rendered.unwrap().image;
        let prepared_long = prepared.width.max(prepared.height);
        for limit in [1600, 2560, 3840] {
            app.ui.settings.preview_limit = limit;
            let sizes = crate::region::ViewSizes {
                drawn_long: drawn.width().max(drawn.height()),
                canvas_long: 640.0,
                native_long,
                texture_side,
                draft: None,
                windows: true,
            };
            let plan = crate::region::plan(&app.ui.settings, sizes);
            let want = whole_frame_edge(&app, false, &plan, native_long, texture_side);
            assert!(prepared_long < want, "{limit}: the neighbour was prepared below the edge the loupe asks for");
            let (w, h) = render_size(want, aspect);
            let job = app.session.loupe_job(id, w, h, true).unwrap();
            let job = loupe_request_job(&app, job, false, fit_px);
            if limit as usize <= lightcraft_engine::SourceLevel::Preview.max_edge() {
                assert_eq!(job.run().quick, Some(QuickSource::Cached), "{limit}: the prepared view is the render");
            } else {
                assert!(want > lightcraft_engine::SourceLevel::Preview.max_edge(), "the photo is large enough for the request to be raised");
                assert!(job.cached_view().is_none(), "{limit}: the larger render is still owed");
                let stand_in = app.session.quick_view_job(id, want, true).unwrap().run();
                assert_eq!(stand_in.quick, Some(QuickSource::Cached), "{limit}: the prepared view shows meanwhile");
                let image = stand_in.rendered.unwrap().image;
                assert_eq!(image.width.max(image.height), prepared_long);
            }
        }
    }

    /// An undersized view under the job's own key is rejected, with the display fit and the
    /// write-back kept for the replacement render; a view that is large enough under the
    /// original's key (an offline Smart Preview) still serves the request.
    #[test]
    fn rejecting_undersized_cached_view_keeps_display_fit() {
        use super::loupe_request_job;
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        // not the Develop panels, where the view cache is dropped anyway
        app.ui.right = crate::state::RightPanel::None;
        app.ui.settings.preview_limit = 3840;
        let id = app.session.active().unwrap();
        let mut job = app.session.loupe_job(id, 3840, 3840, true).unwrap();
        let (cache, own) = job.view_cache.clone().unwrap();
        // any other key stands in for the original's
        let (_, original) = app.session.loupe_job(id, 3840, 3840, false).unwrap().view_cache.unwrap();
        assert_ne!(own, original);
        job.original_keys.view = Some(original);
        let view = |w, h| std::sync::Arc::new(lightcraft_raster::Rgba8::from_fn(w, h, |_, _| [128, 128, 128, 255]));
        assert!(cache.put_at(job.cache_generation, own, view(2560, 1707)));
        assert!(job.clone().with_display_fit(1920, 1920).cached_view().is_some(), "the small view covers the drawn size");
        let rejected = loupe_request_job(&app, job.clone(), false, [1920, 1920]);
        assert!(rejected.cached_view().is_none(), "the small view does not serve the request");
        assert!(rejected.display_fit.is_some(), "the replacement render is still shrunk to the drawn size");
        assert!(rejected.view_cache.as_ref().is_some_and(|(_, k)| *k == own), "the replacement render is kept under the job's own key");
        assert!(cache.put_at(job.cache_generation, original, view(3840, 2560)));
        let served = loupe_request_job(&app, job, false, [1920, 1920]).cached_view().expect("the original's view serves the request");
        assert!(served.width.max(served.height) > 2560, "served from the original's view, not the small one");
    }
}
