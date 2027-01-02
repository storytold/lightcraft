use super::{Color32, LightcraftApp, PhotoId, Rect, Slot, pos2, vec2};

/// Whether an overlay can be rendered on a region tile without changing what the tile means. Mask (one or all)
/// overlays are evaluated from the same mask alpha as the full render; Point Color range and Visualize
/// HDR act pixel by pixel (the HDR rendition is rendered for the same window); Visualize Spots' high
/// pass reads about 3σ = 1.8 % of the long edge, inside the window's margin
/// ([`crate::region::margin_for`]: 4.5 %). Each is tested equal to the whole-frame render's pixels.
pub(crate) fn overlay_supports_window(overlay: lightcraft_pipeline::Overlay) -> bool {
    use lightcraft_pipeline::Overlay as O;
    match overlay {
        O::None | O::Mask { .. } | O::AllMasks { .. } | O::PointColorRange(_) | O::HdrRange | O::Spots(_) => true,
        // clipping and greyscale previews act pixel by pixel on the finished image
        o if o.per_pixel() => true,
        _ => false,
    }
}

/// Keep the drag's tiles eligible through its first settled request only.
pub(crate) struct WindowDrag {
    presentation: u64,
    settled: Option<u64>,
}

/// The view a refused window belongs to. A pan, zoom, pane resize or crop mode change can
/// bring a different part of the photo into the window at the same render frame edge.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct WindowScope {
    pub(crate) id: PhotoId,
    /// Hash of the photo's develop settings.
    pub(crate) look: u64,
    pub(crate) pan: (f32, f32),
    pub(crate) crop_tool: bool,
    pub(crate) pane_size: egui::Vec2,
    pub(crate) drawn_long: f32,
}

/// What a window render of the loupe needs to know about the view it belongs to.
pub(super) struct WindowCtx {
    pub(super) scope: WindowScope,
    pub(super) overlay: lightcraft_pipeline::Overlay,
    /// Long edge of the frame the windows are cut from (`None`: no windows).
    pub(super) frame_edge: Option<usize>,
    pub(super) aspect: f32,
    pub(super) ppp: f32,
    pub(super) texture_side: usize,
    pub(super) interacting: bool,
    /// A navigation gesture is running or settling: keep the windows there are.
    pub(super) holding: bool,
}

/// One side of the loupe that gets a window render.
#[derive(Clone, Copy)]
pub(super) struct WindowView {
    pub(super) slot: Slot,
    /// The Before side (the photo without its edits).
    pub(super) before: bool,
    /// The rect the photo is drawn in.
    pub(super) img: Rect,
    /// The rect it is requested for (the drawn rect without a click-zoom animation).
    pub(super) target: Rect,
    /// The area whose pixels are on screen.
    pub(super) visible: Rect,
}

pub(super) enum WindowRequest {
    Admitted(crate::region::RegionView),
    Deferred(Option<crate::region::RegionView>),
    Refused,
    Unavailable,
}

/// The size of the frame a window is cut from: `frame_edge` on its long side, at `aspect`.
pub(super) fn frame_size(frame_edge: usize, aspect: f32) -> (usize, usize) {
    let (fw, fh) = if aspect >= 1.0 { (frame_edge as f32, frame_edge as f32 / aspect) } else { (frame_edge as f32 * aspect, frame_edge as f32) };
    (fw.round().max(1.0) as usize, fh.round().max(1.0) as usize)
}

/// Ask for the window of `v` that holds what is on screen; remember it so its texture can be
/// drawn where it belongs. A deferred request can still draw its previous window.
pub(super) fn request_window(app: &mut LightcraftApp, c: &WindowCtx, v: &WindowView) -> WindowRequest {
    let Some(frame_edge) = c.frame_edge else { return WindowRequest::Unavailable };
    let WindowScope { id, crop_tool, drawn_long, .. } = c.scope;
    let previous = if v.before { app.region_before_view } else { app.region_view }.filter(|w| w.photo == id);
    // Draw the previous windows at their positions on the photo while navigation settles.
    if c.holding {
        return WindowRequest::Deferred(previous);
    }
    let (fw, fh) = frame_size(frame_edge, c.aspect);
    // what is on screen, in pixels of the window's frame (the drawn frame, scaled)
    let to_px = c.ppp * frame_edge as f32 / drawn_long.max(1.0);
    let visible = (
        to_px * (v.visible.left() - v.target.left()),
        to_px * (v.visible.top() - v.target.top()),
        to_px * (v.visible.right() - v.target.left()),
        to_px * (v.visible.bottom() - v.target.top()),
    );
    let Some(win) = crate::region::window_for(fw, fh, visible, crate::region::max_span(c.texture_side)) else { return WindowRequest::Unavailable };
    let job = if v.before { app.session.region_job_before(id, fw, fh, win, !crop_tool) } else { app.session.region_job(id, fw, fh, win, !crop_tool) };
    // refused: what the window reads (a spot's source, an Auto Mask stroke) is too far for one
    // render, so the whole frame is rendered at the drawn size instead (see `region::plan`)
    let Some(job) = job else { return WindowRequest::Refused };
    // A window waits for the source another window job is decoding. A tight crop can need a
    // full-size source even when its output fits within the preview's dimensions.
    let source_held = app.session.media.has_source(id, job.level);
    let window_pending = app.renderer.is_pending(Slot::Region) || app.renderer.is_pending(Slot::RegionBefore);
    if crate::region::defer_window(window_pending, source_held) {
        return WindowRequest::Deferred(previous);
    }
    // a drag renders drafts of the window, as it does of the whole frame. The Before tile stays
    // plain; the After tile carries the same mask overlay as the whole-frame render.
    let job = if c.interacting { job.draft() } else { job };
    let overlay = if v.before { lightcraft_pipeline::Overlay::None } else { c.overlay };
    let job = if v.before { job } else { super::view_edits(app, job) };
    // the After window is proofed like the whole-frame render under it; the Before side is
    // never proofed (its whole-frame render isn't either)
    let proof = app.ui.soft_proof.then_some(app.ui.proof);
    let job = job.with_overlay(overlay).with_proof(if v.before { None } else { proof });
    // keyed as the renderer keys the texture (a display profile changes the key)
    let job = app.renderer.job_for(v.slot, job);
    // a tile draft still running from before Alt changed is not drawn over the one asked for now (the Before side never
    // carries the preview)
    if !v.before {
        app.renderer.want_preview_state(v.slot, Some(job.key), super::previews_saturated_grading(app, id));
    }
    // The overlay and the proof are part of the tile's identity too, so changing mask view/colour
    // or the proof never leaves a stale region tile on screen while its replacement renders.
    let proof_key = if v.before { 0 } else { proof.map_or(0, |p| p.key()) };
    let presentation = overlay.key().rotate_left(17) ^ proof_key.rotate_left(41);
    let look = job.settings.hash64() ^ presentation;
    let view = crate::region::RegionView {
        photo: id,
        before: v.before,
        key: job.key,
        full: (fw, fh),
        window: win,
        settings: look,
        needs_full_source: job.needs_full_source(),
    };
    app.renderer.request(v.slot, job, 99);
    // The last visible draft can lag the slider by several ticks. Keep its placement
    // (and that of drafts still in flight) until the committed window replaces it.
    if !v.before {
        if c.interacting {
            app.region_drag = Some(WindowDrag { presentation, settled: None });
        } else if let Some(drag) = &mut app.region_drag
            && previous.is_some_and(|p| p.full == view.full && p.window == win)
            && drag.presentation == presentation
            && drag.settled.is_none_or(|key| key == view.key)
            && app.renderer.is_pending(v.slot)
        {
            drag.settled = Some(view.key);
        } else {
            app.region_drag = None;
        }
    }
    let drafting = c.interacting || (!v.before && app.region_drag.is_some());
    app.region_tiles.retain(|(before, _), t| *before != v.before || t.is_current(id, (fw, fh), look, drafting));
    app.region_tiles.insert((v.before, view.key), view);
    WindowRequest::Admitted(view)
}

/// Draw `v`'s window texture over the whole-frame render, if it is the one asked for (or, in a
/// drag or while its final render is pending, an earlier draft of it). Returns where it was drawn.
pub(super) fn draw_window(p: &egui::Painter, app: &LightcraftApp, c: &WindowCtx, v: &WindowView, wanted: &crate::region::RegionView) -> Option<Rect> {
    let id = c.scope.id;
    let tex = app.renderer.textures.get(&v.slot).filter(|t| t.photo == id)?;
    let settling = !v.before && app.region_drag.is_some() && tex.full_res && app.renderer.is_pending(v.slot);
    let tile = app.region_tiles.get(&(v.before, tex.key)).filter(|t| t.is_current(id, wanted.full, wanted.settings, c.interacting || settling))?;
    let (fw, fh) = (tile.full.0 as f32, tile.full.1 as f32);
    let at = v.img.min + vec2(tile.window.x as f32 / fw * v.img.width(), tile.window.y as f32 / fh * v.img.height());
    let dst = Rect::from_min_size(at, vec2(tile.window.w as f32 / fw * v.img.width(), tile.window.h as f32 / fh * v.img.height()));
    p.image(tex.id(), dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    Some(dst)
}
