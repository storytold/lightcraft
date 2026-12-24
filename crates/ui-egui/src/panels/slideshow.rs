//! The slideshow (View ▸ Slideshow, ⌥⌘↩): the photos in view, full screen, played with the
//! library's Playback settings (`slideshow.playback`: slide and fade durations, fade colour,
//! random order, repeat, preparing previews in advance, manual slideshow, pan and zoom).
//!
//! The timeline is [`lightcraft_engine::slideshow::Playback`] (no egui, tested on its own); this
//! module renders the slides, draws the frame it asks for and the playback controls.
//!
//! Smooth transitions: every slide is rendered into its own texture ([`Slot::Slide`]) off the UI
//! thread. With "prepare previews" on, the next [`AHEAD`] slides are requested as soon as a slide
//! comes up, so they are ready long before they are due; a fade then only draws two textures
//! that already exist (no render, no upload inside the fade). The timeline does not start a
//! transition until the next slide's texture exists ([`ready`]): the current slide is held
//! instead of flashing a stand-in. With it off, a slide is rendered when it is due.
//!
//! Which picture a slide shows comes from one place, [`slide_job`]: the photo itself with the
//! plain layout, else the slide composed with the library's layout (`slideshow.layout`: margins,
//! zoom to fill, stroke, shadow, backdrop) by `lightcraft-slideshow` on the render worker. A
//! composed slide is a screen-sized texture; the playback (fades, controls) is the same.
//!
//! Title screens (`slideshow.titles`: the intro before the first photo, the ending after the last
//! one) are slides of the same timeline ([`Item::Title`]): composed at the screen's pixels on a
//! render worker ([`crate::render::Renderer::request_title`]), prepared ahead, waited for and
//! faded like photo slides. They never move the selection, and the controls show "Intro" / "End"
//! in place of "n / N" while one is up (titles aren't photos, so N stays the number of photos).
//!
//! Pan and zoom ([`Playback::pan_zoom`]) moves the photo's part of each slide's texture: the photo
//! inside its image cell for a composed slide, while the backdrop, margins, stroke and shadow stay
//! where they are. A photo drawn on its own, and a slide with overlays (drawn into its texture,
//! where they can cross the cell's edge), move as a whole. A title screen does not move.

use craft::theme::TypeRole;
use egui::{Align2, Color32, Pos2, Rect, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_engine::slideshow::{Item, Playback, Tick, Title};
use lightcraft_pipeline::geometry::Frame;
use lightcraft_slideshow::View;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::Icon;
use crate::render::Slot;
use crate::widgets::{icon_button_over_photo, register};

/// Slides prepared ahead of the one up.
pub const AHEAD: usize = 2;
/// Seconds the playback controls stay after the pointer last moved.
pub const CONTROLS_SECS: f64 = 2.5;

/// Enter photo-only Full Screen Preview (`F`), requesting native window full screen when the
/// window is not already full screen so the OS title bar is hidden (#3564).
pub(crate) fn begin_full_screen_preview(app: &mut LightcraftApp) {
    if let Some(exit) = app.preview_exit.take() {
        // Stage 1 cancellation: native fullscreen is still active, so cancel the deferred Stage 2
        // exit and return straight to photo-only preview without emitting native window commands.
        app.fullscreen_preview_entered_window = true;
        app.fullscreen_preview_confirmed_window = exit.confirmed_window;
        app.fullscreen_preview_check_host = false;
    } else {
        let was_fullscreen = app.effective_window_fullscreen();
        app.fullscreen_preview_entered_window = !was_fullscreen;
        app.fullscreen_preview_confirmed_window = false;
        app.fullscreen_preview_check_host = was_fullscreen;
        if !was_fullscreen {
            app.ui.window_fullscreen = Some(true);
        }
    }
    app.ui.fullscreen = true;
    app.ui.zoom = crate::state::Zoom::Fit;
    app.ui.tool.clear();
    app.end_drag();
}

/// A running slideshow.
#[derive(Clone, Debug)]
pub struct Run {
    pub play: Playback,
    /// The playback controls show until this time (egui time).
    pub controls_until: f64,
    /// Where the pointer was last frame (the controls appear when it moves).
    pub pointer: Option<Pos2>,
    /// Slides no render can be made for (gone from the catalog, nothing to read): shown with
    /// whatever stand-in there is, never waited for.
    pub unrenderable: Vec<Item>,
}

/// `view.slideshow {interval?, seed?, slideDuration?, fadeDuration?, fadeColor?, randomOrder?,
/// repeat?, preparePreviews?, manual?, panAndZoom?, panAndZoomAmount?}`: play the photos in view
/// from the selected one with the library's playback settings; the keys given change them for
/// this run only (`interval` = slideDuration, `seed` fixes the random order and the pan and zoom
/// paths). The intro and ending screens that are on (`slideshow.titles`)
/// play before the first photo and after the last one. With no photos in view there is nothing
/// to show (titles alone don't make a slideshow).
pub fn start(app: &mut LightcraftApp, p: &Value, now: f64) -> Result<Value, String> {
    let mut overrides = p.as_object().cloned().unwrap_or_default();
    if let Some(i) = overrides.remove("interval") {
        overrides.insert("slideDuration".into(), i);
    }
    let seed = match overrides.remove("seed") {
        None | Some(Value::Null) => (now.abs() * 1000.0) as u64 ^ 0x5eed_5eed,
        Some(v) => v.as_u64().ok_or_else(|| format!("view.slideshow: `seed` must be a whole number, not {v}"))?,
    };
    let settings = app.session.slideshow.merged(&Value::Object(overrides)).map_err(|e| format!("view.slideshow: {e}"))?;
    let photos = app.session.visible_cloned();
    let (intro, ending) = app.session.slide_titles.durations(settings.slide_duration);
    let Some(play) = Playback::new(photos, app.session.active(), settings, seed, now) else {
        return Err("no photos to show".into());
    };
    let play = play.with_titles(intro, ending);
    let first = play.current_photo().or_else(|| play.upcoming(1).first().and_then(|i| i.photo()));
    if let Some(first) = first.filter(|f| app.session.active() != Some(*f)) {
        let _ = app.run("library.select", json!({"ids": [first.0]}));
    }
    let (_, slides) = play.position();
    let out = json!({"slides": slides, "seed": seed, "settings": play.settings().to_json()});
    if let Some(exit) = app.preview_exit.take() {
        app.fullscreen_preview_entered_window = true;
        app.fullscreen_preview_confirmed_window = exit.confirmed_window;
    }
    app.ui.slideshow = Some(Box::new(Run { play, controls_until: 0.0, pointer: None, unrenderable: Vec::new() }));
    app.ui.fullscreen = true;
    app.ui.zoom = crate::state::Zoom::Fit;
    app.ui.tool.clear();
    app.end_drag();
    Ok(out)
}

/// End the photo presentation (slideshow or preview), release its slides, and stage restoring any
/// native window full-screen state that Full Screen Preview acquired.
pub fn end(app: &mut LightcraftApp) {
    app.ui.slideshow = None;
    app.ui.fullscreen = false;
    app.renderer.release_slides(&[]);
    app.fullscreen_preview_check_host = false;
    if let Some(transition) = &mut app.window_fullscreen_transition {
        // Stage 1 restores the workspace layout immediately; never hold photo-only preview on exit.
        transition.hold_preview = false;
    }
    let confirmed = std::mem::take(&mut app.fullscreen_preview_confirmed_window);
    if std::mem::take(&mut app.fullscreen_preview_entered_window) {
        if app.ui.window_fullscreen == Some(true)
            && !app.window_is_fullscreen
            && !app.window_fullscreen_request_outstanding.is_some_and(|(target, _)| target)
        {
            app.ui.window_fullscreen = None;
            app.preview_exit = None;
        } else {
            if app.ui.window_fullscreen == Some(true) {
                app.ui.window_fullscreen = None;
            }
            app.preview_exit = Some(crate::PreviewExit { workspace_presented: false, confirmed_window: confirmed });
        }
    }
}

/// The slideshow's own commands (the playback controls and their keys).
pub fn command(app: &mut LightcraftApp, id: &str, now: f64) -> Result<Value, String> {
    let Some(run) = app.ui.slideshow.as_mut() else { return Err("no slideshow is playing".into()) };
    let t = match id {
        "slideshow.togglePause" => {
            run.play.toggle_pause(now);
            return Ok(state(&run.play, now));
        }
        "slideshow.next" => run.play.step(1, now),
        "slideshow.previous" => run.play.step(-1, now),
        _ => {
            end(app);
            return Ok(Value::Null);
        }
    };
    after(app, t);
    Ok(app.ui.slideshow.as_ref().map(|r| state(&r.play, now)).unwrap_or(json!({"ended": true})))
}

/// What the slideshow is doing (for `slideshow.*` replies and tests).
pub fn state(play: &Playback, now: f64) -> Value {
    let (n, of) = play.position();
    let f = play.frame(now);
    json!({
        "current": play.current_photo().map(|p| p.0),
        "title": play.title().map(Title::id),
        "slide": n,
        "of": of,
        "paused": play.is_paused(),
        "fading": f.from.is_some(),
        "progress": f.progress,
        "waitingFor": play.waiting_for().map(|i| i.photo().map_or_else(|| json!(i.title().map(Title::id)), |p| json!(p.0))),
        // (null in a manual slideshow: no slide is ever due)
        "remaining": play.remaining(now),
        "manual": play.settings().manual,
        "panAndZoom": play.settings().pan_and_zoom,
        // (the current photo's window, 0–1 across and down; null when it shows whole)
        "view": play.pan_zoom(now).current.map(|v| {
            let (x0, y0, x1, y1) = v.window();
            json!([x0, y0, x1, y1])
        }),
    })
}

/// Act on what the timeline did: follow the slide with the selection, or end.
fn after(app: &mut LightcraftApp, t: Tick) {
    match t {
        Tick::Advanced(Item::Photo(id)) if app.session.active() != Some(id) => {
            let _ = app.run("library.select", json!({"ids": [id.0]}));
        }
        Tick::Ended => end(app),
        _ => {}
    }
}

/// Can `item` be shown as a slide now: its texture exists (or it can't be rendered at all, and
/// its stand-in is all there will be: playback goes on rather than waiting forever).
pub fn ready(app: &LightcraftApp, item: Item) -> bool {
    let slot = Slot::Slide(item);
    let rendered = match item {
        Item::Photo(id) => app.renderer.textures.get(&slot).is_some_and(|t| t.photo == id) || app.session.catalog.photo(id).is_none(),
        Item::Title(_) => app.renderer.textures.contains_key(&slot),
    };
    rendered || app.renderer.failure(slot).is_some() || app.ui.slideshow.as_ref().is_some_and(|r| r.unrenderable.contains(&item))
}

/// Advance a running slideshow (every frame, before drawing).
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context, now: f64) {
    let Some(run) = app.ui.slideshow.as_ref() else {
        app.renderer.release_slides(&[]);
        return;
    };
    if !app.ui.fullscreen {
        end(app);
        return;
    }
    let mut play = run.play.clone();
    let t = play.tick(now, |id| ready(app, id));
    if let Some(run) = app.ui.slideshow.as_mut() {
        run.play = play;
    }
    after(app, t);
    let Some(run) = app.ui.slideshow.as_ref() else { return };
    let f = run.play.frame(now);
    // A slide's time, and so its pan and zoom, starts only once it is ready: until then the
    // next frame comes soon, for the render queue to take the slide and show it.
    let shown = ready(app, run.play.current());
    let moving = run.play.pan_zoom_moving(now) && shown;
    if f.from.is_some() || moving {
        ctx.request_repaint(); // a fade, and pan and zoom, draw every frame
    } else if !shown {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    } else if !run.play.is_paused() && !run.play.settings().manual {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(run.play.remaining(now).clamp(0.016, 120.0)));
    }
    if run.controls_until > now {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((run.controls_until - now).clamp(0.016, CONTROLS_SECS)));
    }
}

/// The render that shows slide `id` in `area` (logical points at `ppp`). The one place that
/// decides what a slide's picture is:
/// - with the plain layout (no margins, border, shadow or backdrop: [`SlideSettings::is_plain`])
///   the photo as developed, fitted to the screen (drawn over black);
/// - otherwise the slide composed with the library's layout (`slideshow.layout`) at the screen's
///   pixels: the photo rendered at its image cell's size, then composed on the render worker, so
///   a slide is ready (and fades) like any other texture.
///
/// [`SlideSettings::is_plain`]: lightcraft_engine::slide::SlideSettings::is_plain
fn slide_job(app: &mut LightcraftApp, id: PhotoId, area: Rect, ppp: f32, texture_side: usize) -> Option<lightcraft_engine::RenderJob> {
    let photo = app.session.catalog.photo(id)?.clone();
    let frame = Frame::with_lens(photo.width.max(1) as usize, photo.height.max(1) as usize, &photo.develop, true, photo.embedded_lens.as_deref());
    let native = super::detail::output_px(&frame);
    if !app.session.slides_plain() {
        let (w, h) = slide_px(area, ppp, texture_side);
        let edge = app.ui.settings.loupe_edge(w.max(h) as f32, native[0].max(native[1]), texture_side);
        return app.session.slide_job(id, w, h, Some(edge));
    }
    let aspect = frame.aspect() as f32;
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.5 };
    let fit = (area.width() / aspect).min(area.height());
    let drawn_long = fit.max(fit * aspect) * ppp;
    let edge = app.ui.settings.loupe_edge(drawn_long, native[0].max(native[1]), texture_side);
    let (w, h) = if aspect >= 1.0 { (edge, (edge as f32 / aspect) as usize) } else { ((edge as f32 * aspect) as usize, edge) };
    app.session.loupe_job(id, w.max(8), h.max(8), true)
}

/// A composed slide's size in pixels: `area` at `ppp`, its long side at most the texture side
/// (and the composer's limit), at least 16 × 16.
pub fn slide_px(area: Rect, ppp: f32, texture_side: usize) -> (usize, usize) {
    let px = |v: f32| if v.is_finite() { (v * ppp).round().max(16.0) as usize } else { 16 };
    let (w, h) = (px(area.width()), px(area.height()));
    let cap = texture_side.clamp(16, lightcraft_slideshow::MAX_SIDE);
    let long = w.max(h);
    if long <= cap {
        return (w, h);
    }
    let k = cap as f64 / long as f64;
    (((w as f64 * k).round() as usize).max(16), ((h as f64 * k).round() as usize).max(16))
}

/// The slides to keep rendered now, most wanted first, with their render priority.
fn wanted(play: &Playback, now: f64) -> Vec<(Item, u32)> {
    let f = play.frame(now);
    let mut v = vec![(f.current, 100)];
    if let Some(from) = f.from {
        v.push((from, 99));
    }
    if let Some(next) = play.waiting_for() {
        v.push((next, 98));
    }
    if play.settings().prepare_previews {
        for (k, id) in play.upcoming(AHEAD).into_iter().enumerate() {
            v.push((id, 97u32.saturating_sub(k as u32)));
        }
    }
    let mut seen = Vec::new();
    v.retain(|(id, _)| {
        let fresh = !seen.contains(id);
        seen.push(*id);
        fresh
    });
    v
}

/// The texture to draw for slide `item`: its own render, else (a photo) the loupe's or a
/// thumbnail (a slide stepped to with ←/→ shows at once, sharp when its render lands). A title
/// screen has nothing to stand in for it: the black canvas shows until it lands.
fn texture(app: &LightcraftApp, item: Item, physical_bounds: [f32; 2]) -> Option<&crate::render::Tex> {
    let Item::Photo(id) = item else { return app.renderer.textures.get(&Slot::Slide(item)) };
    slide_texture(app, id).or_else(|| app.renderer.main_for_fit(id, physical_bounds)).or_else(|| app.renderer.thumb(id))
}

/// Photo `id`'s own slide render.
fn slide_texture(app: &LightcraftApp, id: PhotoId) -> Option<&crate::render::Tex> {
    app.renderer.textures.get(&Slot::Slide(Item::Photo(id))).filter(|t| t.photo == id)
}

/// The part of `item`'s texture `t` that pan and zoom moves, in texture coordinates (0–1): the
/// photo's visible part of a composed slide without overlays (its image cell), else all of it (a
/// photo drawn on its own, a plain slide or a stand-in, and a slide with overlays, which are
/// drawn into its texture and can cross the cell's edge: they move with the slide). The cell
/// comes from the current settings and the size of the photo's render the slide was composed
/// from, so a texture rendered with older settings (its new render still on the way) also moves
/// whole.
pub(crate) fn moving_part(app: &LightcraftApp, item: Item, t: &crate::render::Tex) -> Rect {
    let Item::Photo(id) = item else { return full_uv() };
    let composed = !app.session.slides_plain()
        && !app.session.slide_overlays.any()
        && slide_texture(app, id).is_some_and(|s| std::ptr::eq(s, t))
        && app.renderer.is_current(Slot::Slide(item), t.key);
    let [w, h] = t.size;
    let photo = t.slide_photo.filter(|[pw, ph]| composed && w > 0 && h > 0 && *pw > 0 && *ph > 0);
    let Some([pw, ph]) = photo else { return full_uv() };
    let aspect = pw as f64 / ph as f64;
    let v = lightcraft_slideshow::layout(&app.session.slide_layout, aspect, w, h).visible;
    let (w, h) = (w as f64, h as f64);
    let uv = Rect::from_min_max(pos2((v.x0 / w) as f32, (v.y0 / h) as f32), pos2((v.x1 / w) as f32, (v.y1 / h) as f32));
    if uv.is_positive() { uv.intersect(full_uv()) } else { full_uv() }
}

/// Draw texture `t` into `r` with `tint`. With a pan and zoom `view`, the `part` of it (texture
/// coordinates) shows that view's window of itself in the same place; the rest is drawn as is.
fn paint(p: &egui::Painter, t: &crate::render::Tex, r: Rect, part: Rect, view: Option<View>, tint: Color32) {
    let Some(v) = view else {
        p.image(t.id(), r, full_uv(), tint);
        return;
    };
    let at = |u: Pos2| pos2(r.min.x + u.x * r.width(), r.min.y + u.y * r.height());
    let place = Rect::from_min_max(at(part.min), at(part.max));
    for band in outside(r, place) {
        p.with_clip_rect(band).image(t.id(), r, full_uv(), tint);
    }
    let (x0, y0, x1, y1) = v.window();
    let sub = |x: f64, y: f64| pos2(part.min.x + x as f32 * part.width(), part.min.y + y as f32 * part.height());
    p.image(t.id(), place, Rect::from_min_max(sub(x0, y0), sub(x1, y1)), tint);
}

fn full_uv() -> Rect {
    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
}

/// The parts of `outer` outside `inner` (up to four bands).
fn outside(outer: Rect, inner: Rect) -> Vec<Rect> {
    let i = inner.intersect(outer);
    if !i.is_positive() {
        return vec![outer];
    }
    let mut v = Vec::new();
    if i.top() > outer.top() {
        v.push(Rect::from_min_max(outer.min, pos2(outer.right(), i.top())));
    }
    if i.bottom() < outer.bottom() {
        v.push(Rect::from_min_max(pos2(outer.left(), i.bottom()), outer.max));
    }
    if i.left() > outer.left() {
        v.push(Rect::from_min_max(pos2(outer.left(), i.top()), pos2(i.left(), i.bottom())));
    }
    if i.right() < outer.right() {
        v.push(Rect::from_min_max(pos2(i.right(), i.top()), pos2(outer.right(), i.bottom())));
    }
    v
}

/// Draw the slideshow (full screen) and its controls.
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let canvas = ui.max_rect();
    app.canvas_rect = Some(canvas);
    // (`ui.pointer` positions are relative to it)
    app.image_rect = Some(canvas);
    let Some(run) = app.ui.slideshow.as_ref() else { return };
    let now = app.tick_now();
    let ppp = ui.ctx().pixels_per_point();
    let side = super::detail::texture_side(ui.ctx());
    let want = wanted(&run.play, now);
    let frame = run.play.frame(now);
    let pz = run.play.pan_zoom(now);
    let mut unrenderable = Vec::new();
    for (item, priority) in &want {
        match *item {
            Item::Title(t) => {
                let (w, h) = slide_px(canvas, ppp, side);
                let compose = app.session.title_compose(t, w, h);
                app.renderer.request_title(Slot::Slide(*item), compose, *priority);
            }
            Item::Photo(id) => match slide_job(app, id, canvas, ppp, side) {
                Some(job) => app.renderer.request(Slot::Slide(*item), job, *priority),
                None => unrenderable.push(*item),
            },
        }
    }
    if let Some(run) = app.ui.slideshow.as_mut() {
        for id in unrenderable {
            if !run.unrenderable.contains(&id) {
                run.unrenderable.push(id);
            }
        }
    }
    let keep: Vec<Item> = want.iter().map(|(id, _)| *id).collect();
    app.renderer.release_slides(&keep);
    let p = ui.painter_at(canvas);
    p.rect_filled(canvas, 0.0, crate::theme::Tokens::get(ui.ctx()).photo_shade);
    let physical_bounds = [canvas.width() * ui.ctx().pixels_per_point(), canvas.height() * ui.ctx().pixels_per_point()];
    let rect_of = |t: &crate::render::Tex| super::detail::fit_texture_rect(canvas, t.size);
    let view_of = |id: Item| {
        if id == frame.current {
            pz.current
        } else if Some(id) == frame.from {
            pz.from
        } else {
            None
        }
    };
    let draw_on = |p: &egui::Painter, id: Item, alpha: f32| -> Option<Rect> {
        let t = texture(app, id, physical_bounds)?;
        let r = rect_of(t);
        paint(p, t, r, moving_part(app, id, t), view_of(id), Color32::WHITE.gamma_multiply(alpha.clamp(0.0, 1.0)));
        Some(r)
    };
    let draw = |id: Item, alpha: f32| draw_on(&p, id, alpha);
    let k = frame.progress.clamp(0.0, 1.0);
    match (frame.from, frame.fade_color) {
        // fade through a colour: out to it, then in from it
        (Some(from), Some(c)) => {
            let veil = if k < 0.5 {
                draw(from, 1.0);
                k * 2.0
            } else {
                draw(frame.current, 1.0);
                2.0 - k * 2.0
            };
            p.rect_filled(canvas, 0.0, Color32::from_rgb(c[0], c[1], c[2]).gamma_multiply(veil.clamp(0.0, 1.0)));
        }
        // crossfade: where the slides overlap the new one goes over the old at `k`; where only
        // the old one is, it fades to the backdrop
        (Some(from), None) => {
            let new_rect = texture(app, frame.current, physical_bounds).map(rect_of);
            if let Some(r) = texture(app, from, physical_bounds).map(rect_of) {
                match new_rect {
                    Some(n) => {
                        draw_on(&p.with_clip_rect(n.intersect(canvas)), from, 1.0);
                        for band in outside(r, n) {
                            draw_on(&p.with_clip_rect(band), from, 1.0 - k);
                        }
                    }
                    None => {
                        draw(from, 1.0 - k);
                    }
                }
            }
            draw(frame.current, k);
        }
        _ => {
            draw(frame.current, 1.0);
        }
    }
    register(ui, "slideshow:canvas", canvas);
    controls(app, ui, canvas, now);
}

/// The playback controls: previous, play / pause, next, slide n of N, end. They appear when the
/// pointer moves and fade out [`CONTROLS_SECS`] after it stops (or stay while it is over them).
fn controls(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect, now: f64) {
    let pos = ui.input(|i| i.pointer.latest_pos());
    let pressed = ui.input(|i| i.pointer.any_pressed());
    let bar = Rect::from_center_size(pos2(canvas.center().x, canvas.bottom() - 56.0), vec2(300.0, 44.0));
    let Some(run) = app.ui.slideshow.as_mut() else { return };
    let moved = pos.is_some() && run.pointer.is_some() && pos != run.pointer;
    let over = pos.is_some_and(|p| bar.expand(8.0).contains(p));
    if moved || pressed || (over && run.controls_until > now) {
        run.controls_until = now + CONTROLS_SECS;
    }
    run.pointer = pos.or(run.pointer);
    let left = run.controls_until - now;
    if left <= 0.0 {
        return;
    }
    let paused = run.play.is_paused();
    let (n, of) = run.play.position();
    let title = run.play.title();
    // fade out over the last half second
    let alpha = (left / 0.5).clamp(0.0, 1.0) as f32;
    let p = ui.painter_at(canvas);
    let t = crate::theme::Tokens::get(ui.ctx());
    p.rect_filled(bar, 10.0, t.shade((200.0 * alpha) as u8));
    let mut child =
        ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    child.set_opacity(alpha);
    child.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(&child).tokens.space.gap.inline;
    let size = vec2(36.0, 36.0);
    let mut fire = None;
    if icon_button_over_photo(&mut child, "slideshowPrevious", Icon::ChevronLeft, size, false, true, "Previous slide (←)").clicked() {
        fire = Some("slideshow.previous");
    }
    let (icon, tip) = if paused { (Icon::Play, "Play (Space)") } else { (Icon::Pause, "Pause (Space)") };
    if icon_button_over_photo(&mut child, "slideshowPlayPause", icon, size, false, true, tip).clicked() {
        fire = Some("slideshow.togglePause");
    }
    if icon_button_over_photo(&mut child, "slideshowNext", Icon::ChevronRight, size, false, true, "Next slide (→)").clicked() {
        fire = Some("slideshow.next");
    }
    let (r, _) = child.allocate_exact_size(vec2(118.0, 36.0), egui::Sense::hover());
    let label = match title {
        Some(Title::Intro) => crate::i18n::tr("Intro").to_string(),
        Some(Title::Ending) => crate::i18n::tr("End").to_string(),
        None => format!("{n} / {of}"),
    };
    child.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        crate::theme::Tokens::role(&child, TypeRole::Body),
        t.photo_text.gamma_multiply(alpha),
    );
    if icon_button_over_photo(&mut child, "slideshowEnd", Icon::Close, size, false, true, "End slideshow (Esc)").clicked() {
        fire = Some("slideshow.end");
    }
    if let Some(id) = fire {
        let _ = app.run(id, json!({}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossfade_bands_cover_the_old_slide_outside_the_new_one() {
        let outer = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 60.0));
        let inner = Rect::from_min_max(pos2(30.0, 0.0), pos2(70.0, 60.0));
        let bands = outside(outer, inner);
        let area: f32 = bands.iter().map(|b| b.area()).sum();
        assert_eq!(area, 100.0 * 60.0 - 40.0 * 60.0);
        assert_eq!(outside(outer, Rect::from_min_max(pos2(200.0, 0.0), pos2(300.0, 10.0))), vec![outer], "no overlap: all of it");
        assert!(outside(outer, outer.expand(5.0)).is_empty(), "covered");
    }
}
