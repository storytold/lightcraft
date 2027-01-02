#[cfg(test)]
use super::info::label_badge_rect;
use super::{Affine, Frame, LightcraftApp, PhotoId, Point, Pos2, Rect, Zoom, json, pos2, vec2};

/// Screen ↔ normalized-image mapping for the displayed frame.
#[derive(Clone)]
pub struct CanvasMap {
    pub(super) rect: Rect,
    to_norm: Affine,
    from_norm: Affine,
    k: f32,
    /// The frame's lens / perspective warp (with the oriented size it works in), when it moves
    /// pixels: a mask on the photo (`Mask::on_photo`) has its coordinates before it.
    warp: Option<std::sync::Arc<(lightcraft_pipeline::optics::Warp, f64, f64)>>,
    /// Whether `norm` / `screen` speak a mask's coordinates on the photo ([`CanvasMap::for_mask`]).
    on_photo: bool,
}

impl CanvasMap {
    pub(crate) fn new(frame: &Frame, rect: Rect) -> CanvasMap {
        let k = 8.0f32;
        let (w, h) = ((rect.width() * k).round().max(1.0) as usize, (rect.height() * k).round().max(1.0) as usize);
        let to_norm = frame.out_to_norm(w, h);
        let warp = frame.warp.as_ref().filter(|w| w.moves_pixels()).map(|w| std::sync::Arc::new((w.clone(), frame.ow, frame.oh)));
        CanvasMap { rect, to_norm, from_norm: to_norm.inverse().unwrap_or(Affine::IDENTITY), k, warp, on_photo: false }
    }
    /// The mapping for a mask's coordinates: on the photo before lens corrections, Upright and
    /// Transform (`on_photo`, every mask made now), or an old mask's on the corrected frame.
    pub(crate) fn for_mask(&self, on_photo: bool) -> CanvasMap {
        CanvasMap { on_photo, ..self.clone() }
    }
    /// Whether `norm` / `screen` go through a lens or perspective warp (a mask's coordinates on a
    /// warped photo).
    pub(crate) fn warped(&self) -> bool {
        self.on_photo && self.warp.is_some()
    }
    /// [`Self::for_mask`] for the mask `id` of `d` (none, or a new mask: on the photo).
    pub(crate) fn for_mask_id(&self, d: &lightcraft_develop::DevelopSettings, id: Option<u32>) -> CanvasMap {
        self.for_mask(id.and_then(|id| d.masks.iter().find(|m| m.id == id)).is_none_or(|m| m.on_photo))
    }
    /// The point of the photo itself under `p`: on the oriented photo before lens and
    /// perspective correction, where a picker that samples the photo's own pixels looks.
    /// [`Self::norm`] gives the point of the corrected frame, which is another pixel of the photo
    /// wherever the warp moves pixels.
    pub(crate) fn photo_point(&self, p: Pos2) -> Point {
        self.for_mask(true).norm(p)
    }
    pub fn norm(&self, p: Pos2) -> Point {
        let n = self.to_norm.apply(Point::new(((p.x - self.rect.left()) * self.k) as f64, ((p.y - self.rect.top()) * self.k) as f64));
        match self.warp.as_deref().filter(|_| self.on_photo) {
            Some((w, ow, oh)) => {
                let s = w.to_source(Point::new(n.x * ow, n.y * oh), 1);
                Point::new(s.x / ow, s.y / oh)
            }
            None => n,
        }
    }
    pub fn screen(&self, n: Point) -> Pos2 {
        self.try_screen(n).unwrap_or_else(|| self.place(n))
    }
    /// [`Self::screen`], or `None` where the warp can't be undone at `n` (a point a strong
    /// warp folds away), for drawing that must not join such a point to its neighbours.
    pub(crate) fn try_screen(&self, n: Point) -> Option<Pos2> {
        let n = match self.warp.as_deref().filter(|_| self.on_photo) {
            Some((w, ow, oh)) => w.from_source(Point::new(n.x * ow, n.y * oh)).map(|t| Point::new(t.x / ow, t.y / oh))?,
            None => n,
        };
        Some(self.place(n))
    }
    /// Screen points per unit of the oriented photo's long edge: the unit of brush and spot
    /// sizes (`BrushStroke::size`, `Spot::size`). The render measures them on the uncropped
    /// photo ([`Frame::px_per_long`]), so a cursor sized from the cropped frame on screen would
    /// draw smaller than the stroke it paints.
    pub(crate) fn per_long(&self) -> f32 {
        let o = self.place(Point::new(0.0, 0.0));
        let (sx, sy) = (self.place(Point::new(1.0, 0.0)).distance(o), self.place(Point::new(0.0, 1.0)).distance(o));
        sx.max(sy)
    }
    /// A point on the displayed frame (normalized) on screen.
    fn place(&self, n: Point) -> Pos2 {
        let q = self.from_norm.apply(n);
        pos2(self.rect.left() + q.x as f32 / self.k, self.rect.top() + q.y as f32 / self.k)
    }
}

pub(crate) fn fit_rect(area: Rect, aspect: f32, zoom: Zoom, img_px: [usize; 2], ppp: f32, pan: (f32, f32)) -> Rect {
    let zoom = match zoom {
        Zoom::Percent(p) if !p.is_finite() || p <= 0.0 => Zoom::Fit,
        _ => zoom,
    };
    let (aw, ah) = (area.width(), area.height());
    let (w, h) = match zoom {
        Zoom::Fit => {
            if aw / ah > aspect {
                (ah * aspect, ah)
            } else {
                (aw, aw / aspect)
            }
        }
        Zoom::Fill => {
            if aw / ah > aspect {
                (aw, aw / aspect)
            } else {
                (ah * aspect, ah)
            }
        }
        Zoom::Percent(p) => {
            // the photo's own pixels at p% (its width as shown: cropped and rotated)
            let w = img_px[0] as f32 * p / 100.0 / ppp;
            (w, w / aspect)
        }
    };
    let pan = bounded_pan(area, vec2(w, h), pan);
    let c = pos2(area.center().x - (pan.0 - 0.5) * w, area.center().y - (pan.1 - 0.5) * h);
    let rect = Rect::from_center_size(c, vec2(w, h));
    // At 100 % the texture maps texel for texel to screen pixels, so its corner must sit on a whole
    // physical pixel: half a pixel off and the GPU's bilinear filter blurs the view (an odd-width
    // canvas on a 2x display does this). Other zooms resample anyway, and a pinch must not jump.
    let one_to_one = ppp.is_finite() && ppp > 0.0 && (w * ppp - img_px[0] as f32).abs() < 0.5;
    if matches!(zoom, Zoom::Percent(_)) && one_to_one {
        let snap = |v: f32| (v * ppp).round() / ppp;
        return Rect::from_min_size(pos2(snap(rect.min.x), snap(rect.min.y)), rect.size());
    }
    rect
}

/// Fit a decoded image inside the frame calculated from catalog metadata. Unsupported RAWs can
/// only show their embedded camera JPEG, whose crop and aspect ratio can differ from that metadata.
pub(crate) fn fit_texture_rect(area: Rect, size: [usize; 2]) -> Rect {
    let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
    let scale = (area.width() / w).min(area.height() / h);
    Rect::from_center_size(area.center(), vec2(w * scale, h * scale))
}

/// `rect` moved onto whole physical pixels, at exactly the texture's size, when the texture is
/// already the size it is drawn at (within half a pixel), as a display-fitted render at Fit is: centred
/// on a fractional position, the GPU's bilinear filter would average every screen pixel with its
/// neighbour (the 100 % view does the same in [`fit_rect`]). Textures of other sizes are left to
/// the sampler.
pub(crate) fn snap_fit_rect(rect: Rect, size: [usize; 2], ppp: f32) -> Rect {
    let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let (w, h) = (size[0] as f32, size[1] as f32);
    if (rect.width() * ppp - w).abs() > 0.5 || (rect.height() * ppp - h).abs() > 0.5 {
        return rect;
    }
    let snap = |v: f32| (v * ppp).round() / ppp;
    Rect::from_min_size(pos2(snap(rect.min.x), snap(rect.min.y)), vec2(w / ppp, h / ppp))
}

/// Keep the viewport inside the photo; axes smaller than the viewport stay centred.
pub(crate) fn bounded_pan(area: Rect, size: egui::Vec2, pan: (f32, f32)) -> (f32, f32) {
    let bound = |visible: f32, image: f32, centre: f32| {
        let centre = if centre.is_finite() { centre } else { 0.5 };
        if image > visible.max(0.0) {
            let half = visible.max(0.0) / image / 2.0;
            centre.clamp(half, 1.0 - half)
        } else {
            0.5
        }
    };
    (bound(area.width(), size.x, pan.0), bound(area.height(), size.y, pan.1))
}

pub(crate) fn pan_image(app: &mut LightcraftApp, area: Rect, img: Rect, delta: egui::Vec2) {
    let centre = area.center() - img.min - delta;
    let pan = bounded_pan(area, img.size(), (centre.x / img.width().max(1.0), centre.y / img.height().max(1.0)));
    let _ = app.run("view.navigate", json!({"pan": pan}));
}

/// A drag with the middle button (the mouse wheel pressed) pans the zoomed photo whatever tool is
/// active, so the healing brush, mask brushes and crop never paint or move while you look around;
/// the hand cursor shows while it does.
pub(super) fn middle_pan(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, area: Rect, img: Rect) -> bool {
    if !resp.dragged_by(egui::PointerButton::Middle) {
        return false;
    }
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    if img.width() > area.width() + 1.0 || img.height() > area.height() + 1.0 {
        pan_image(app, area, img, resp.drag_delta());
    }
    true
}

/// Net vertical notches (up is positive) of unmodified line/page-unit wheel events: a real mouse wheel, not a trackpad.
fn wheel_notches(events: &[egui::Event]) -> f32 {
    events
        .iter()
        .filter_map(|e| match e {
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page, delta, modifiers, .. }
                if *modifiers == egui::Modifiers::NONE && delta.y.is_finite() =>
            {
                Some(delta.y)
            }
            _ => None,
        })
        .sum()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WheelMode {
    Outside,
    /// Index of the first brush event, after any hand glide in this pass.
    Brush(usize),
    Pan,
    /// A labelled swipe pans by its own events, without any remaining wheel glide.
    Swipe,
    WheelZoom {
        hand: bool,
    },
    HandPan,
    HandZoom,
}

#[derive(Clone, Copy)]
struct Scroll {
    target: egui::Id,
    mode: WheelMode,
    contact: Option<Contact>,
    // A trackpad can send momentum after finger lift and intervening wheel turns.
    trackpad: bool,
}

fn scroll_id() -> egui::Id {
    egui::Id::unique("photo-scroll")
}

#[derive(Clone, Default)]
struct StationarySwipe {
    modifiers: egui::Modifiers,
    last: f64,
    // Only postpone egui's Start when it would interrupt an ordinary wheel zoom.
    deferred: Option<egui::Event>,
}

pub(super) fn prepare_swipe(app: &LightcraftApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
    use egui::{Event::MouseWheel, MouseWheelSource::Trackpad, TouchPhase};
    let events = &mut raw.events;
    if !events.iter().any(|e| matches!(e, MouseWheel { source: Trackpad, .. })) {
        return;
    }
    let id = egui::Id::unique("pending-photo-swipe");
    let now = raw.time.unwrap_or_else(|| ctx.input(|i| i.time + f64::from(raw.predicted_dt)));
    // Match egui's resting-finger timeout if the backend omits End.
    let mut pending = ctx.data_mut(|d| d.remove_temp::<StationarySwipe>(id)).filter(|s| now - s.last <= 1.0);
    let at = events.iter().rev().find_map(super::brush::pointer_motion).unwrap_or_else(|| ctx.input(|i| i.pointer.hover_pos()));
    if !matches!(app.ui.view, crate::state::ViewMode::Detail | crate::state::ViewMode::Compare | crate::state::ViewMode::Reference)
        || !at.zip(app.canvas_rect).is_some_and(|(p, canvas)| canvas.contains(p))
        || at.is_some_and(|p| ctx.read_response(egui::Id::unique("navigator")).is_some_and(|nav| nav.rect.contains(p)))
        || app.ui.dialog.is_some()
    {
        return;
    }
    let smoothing = ctx.input(|i| i.is_scrolling())
        && ctx.data(|d| d.get_temp::<Scroll>(scroll_id())).is_some_and(|s| matches!(s.mode, WheelMode::WheelZoom { hand: false }));
    let defer = smoothing || wheel_notches(events) != 0.0;
    let mut i = 0;
    while i < events.len() {
        if let MouseWheel { source: Trackpad, phase, delta, modifiers, .. } = &mut events[i] {
            match phase {
                TouchPhase::Start if *delta == egui::Vec2::ZERO => {
                    pending = Some(StationarySwipe { modifiers: *modifiers, last: now, deferred: defer.then(|| events.remove(i)) });
                    if defer {
                        continue;
                    }
                }
                TouchPhase::Move => {
                    if let Some(s) = &mut pending {
                        // egui adds newly pressed modifiers to a contact and keeps released
                        // ones. Choose the hand's axis from that same first movement.
                        s.modifiers |= *modifiers;
                        if *delta == egui::Vec2::ZERO {
                            s.last = now;
                            if s.deferred.is_some() {
                                events.remove(i);
                                continue;
                            }
                        } else {
                            *modifiers = s.modifiers;
                            if let Some(start) = pending.take().and_then(|s| s.deferred) {
                                events.insert(i, start);
                                i += 1;
                            }
                        }
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    if pending.take().is_some_and(|s| s.deferred.is_some()) {
                        events.remove(i);
                        continue;
                    }
                }
                _ => pending = None,
            }
        }
        i += 1;
    }
    if let Some(pending) = pending {
        ctx.data_mut(|d| d.insert_temp(id, pending));
    }
}

// A real trackpad Start latches egui's modifiers for the whole contact, but
// does not clear a wheel's pending delta. End the old photo scroll first,
// before egui can turn part of it into a Command-swipe zoom.
pub(super) fn swipe_boundary(ctx: &egui::Context, events: &[egui::Event]) -> Option<usize> {
    use egui::{Event::MouseWheel, MouseWheelSource::Trackpad, TouchPhase::Start};
    let start = events.iter().rposition(|e| matches!(e, MouseWheel { source: Trackpad, phase: Start, .. }))?;
    // A native logic pass can replay the same events. An existing End or
    // Cancel already cleared the delta, including one we inserted ourselves.
    let pending = events[..start]
        .iter()
        .rev()
        .find_map(|e| match e {
            MouseWheel { phase, .. } => Some(matches!(phase, Start | egui::TouchPhase::Move)),
            _ => None,
        })
        .unwrap_or_else(|| ctx.input(|i| i.is_scrolling()));
    if !pending {
        return None;
    }
    let old = ctx.data(|d| d.get_temp::<Scroll>(scroll_id()))?;
    let target = ctx.read_response(old.target)?;
    let p = events.iter().rev().find_map(super::brush::pointer_motion).unwrap_or_else(|| ctx.input(|i| i.pointer.hover_pos()))?;
    (target.rect.contains(p) && !ctx.read_response(egui::Id::unique("navigator")).is_some_and(|nav| nav.rect.contains(p))).then_some(start)
}

pub(crate) fn forget_scroll(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Scroll>(scroll_id()));
}

// A tap dismisses the glide, but its remaining moves must still stay out of the brush.
pub(crate) fn dismiss_scroll(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        if let Some(mut scroll) = d.get_temp::<Scroll>(scroll_id()) {
            scroll.mode = WheelMode::Outside;
            d.insert_temp(scroll_id(), scroll);
        }
    });
}

/// Last movement owned by the hand. Windows and the browser can send only
/// Unknown/Move, including for inertia in lines or pages.
#[derive(Clone, Copy)]
pub(super) struct Contact {
    source: egui::MouseWheelSource,
    unit: egui::MouseWheelUnit,
    delta: egui::Vec2,
    time: f64,
    single_line: bool,
}

pub(super) fn hand_contact(ctx: &egui::Context) -> Option<Contact> {
    ctx.data(|d| d.get_temp::<Scroll>(scroll_id())).filter(|s| s.target == egui::Id::unique("loupe")).and_then(|s| s.contact)
}

pub(super) fn hand_glide(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<Scroll>(scroll_id())).is_some_and(|s| s.target == egui::Id::unique("loupe") && s.trackpad)
}

impl Contact {
    // Update in event order, even when release, inertia and a fresh notch share a frame.
    pub(super) fn advance(last: &mut Option<Self>, event: &egui::Event, now: f64) -> bool {
        use egui::{MouseWheelSource as Source, MouseWheelUnit as Unit, TouchPhase};
        // An identical step in the release batch is ambiguous. Only consider
        // a separate one-line notch after a quiet release.
        if crate::space_hand::space_up(event)
            && let Some(prev) = last
        {
            prev.single_line = false;
        }
        let egui::Event::MouseWheel { unit, source, phase, delta, .. } = *event else { return false };
        // An idle Move neither changes the direction nor extends the glide.
        if phase == TouchPhase::Move && delta == egui::Vec2::ZERO {
            return true;
        }
        let old = last.take();
        if phase != TouchPhase::Move || !matches!(source, Source::Unknown | Source::Trackpad) {
            return false;
        }
        let line = source == Source::Unknown && unit == Unit::Line && delta.x == 0.0 && delta.y.abs() == 1.0;
        let same = old.is_some_and(|prev| {
            source == prev.source && unit == prev.unit && (source == Source::Trackpad || (now - prev.time <= 0.150 && delta.dot(prev.delta) >= 0.0))
        });
        // Do not mistake a run of whole-line inertia for isolated wheel clicks.
        let notch = line && old.is_some_and(|prev| prev.single_line && now > prev.time);
        *last = Some(Self { source, unit, delta, time: now, single_line: line && !same });
        same && !notch
    }
}

// Return the first input after the old glide, plus contact at the end of the frame.
// A trailing End/Cancel clears contact without giving the last Move to the brush.
fn hand_motion<'a>(mut contact: Option<Contact>, events: impl IntoIterator<Item = &'a egui::Event>, now: f64) -> (Option<usize>, Option<Contact>) {
    let mut first = None;
    for (index, event) in events.into_iter().enumerate() {
        if !Contact::advance(&mut contact, event, now) && crate::space_hand::fresh_scroll(event) {
            first.get_or_insert(index);
        }
    }
    (first, contact)
}

// Shortcuts have already run by the time the photo handles this batch.
// A release before a fresh press means the hand was already down.
fn hand_start(app: &LightcraftApp, events: &[egui::Event]) -> usize {
    events.iter().take_while(|e| !crate::space_hand::space_up(e)).position(|e| crate::shortcuts::hand_press(app, e)).map_or(0, |p| p + 1)
}

fn scroll_moved(e: &egui::Event) -> bool {
    crate::space_hand::fresh_scroll(e) && matches!(e, egui::Event::MouseWheel { delta, .. } if delta.is_finite() && *delta != egui::Vec2::ZERO)
}

pub(crate) fn hand_navigation(app: &LightcraftApp, ctx: &egui::Context, before_release: bool) -> bool {
    let contact = hand_contact(ctx);
    ctx.input(|i| {
        let events = if before_release {
            let Some(up) = i.events.iter().position(crate::space_hand::space_up) else { return false };
            &i.events[..up]
        } else {
            &i.events[..]
        };
        let first = hand_motion(contact, events, i.time).0.unwrap_or(events.len());
        events.iter().enumerate().skip(hand_start(app, events)).any(|(index, e)| match e {
            egui::Event::MouseWheel { .. } => index >= first && scroll_moved(e),
            egui::Event::Zoom(factor) => factor.is_finite() && *factor > 0.0 && *factor != 1.0,
            _ => false,
        })
    })
}

// Finger lift can be followed by momentum. Only its end or cancellation
// finishes the trackpad tail, even when it happens over a side panel.
fn trackpad_motion(events: &[egui::Event]) -> Option<bool> {
    use egui::{Event::MouseWheel, MouseWheelSource, TouchPhase};
    events.iter().rev().find_map(|e| match e {
        MouseWheel { source: MouseWheelSource::Momentum, phase: TouchPhase::End | TouchPhase::Cancel, .. } => Some(false),
        MouseWheel { source: MouseWheelSource::Trackpad, .. } if crate::space_hand::fresh_scroll(e) => Some(true),
        _ => None,
    })
}

/// Choose the recipient once, before the brush consumes any events. The hand
/// and split panes share one photo. Each Compare or Reference tile is its own target.
pub(crate) fn wheel_mode(app: &LightcraftApp, ui: &egui::Ui, resp: &egui::Response, brush: bool) -> Option<WheelMode> {
    use WheelMode::*;
    use egui::{Event::MouseWheel, MouseWheelUnit as Unit, TouchPhase};
    let target = if app.ui.view == crate::state::ViewMode::Detail { egui::Id::unique("loupe") } else { resp.id };
    let old = ui.data(|d| d.get_temp::<Scroll>(scroll_id())).filter(|s| s.target == target);
    // The hand response can still be hovered when the pointer has left the canvas.
    if crate::space_hand::wheel(ui.ctx()).is_none() && !crate::panels::wheel_hover_pos(ui.ctx(), resp).is_some_and(|p| resp.rect.contains(p)) {
        if let Some(scroll) = old
            && ui.input(|i| i.raw.events.iter().any(|e| matches!(e, MouseWheel { .. })))
        {
            // A glide can cross a panel and return. Keep its clock running without
            // carrying panel movement back into the photo or the brush.
            // An independent wheel turn belongs to the panel. It cannot end
            // the hand's trackpad contact or its pending momentum.
            let (fresh, contact) = ui.input(|i| {
                let events =
                    i.raw.events.iter().filter(|e| !scroll.trackpad || !matches!(e, MouseWheel { source: egui::MouseWheelSource::Wheel, .. }));
                hand_motion(scroll.contact, events, i.time)
            });
            if fresh.is_some() {
                forget_scroll(ui.ctx());
            } else if scroll.contact.is_some() || scroll.trackpad {
                let trackpad = scroll.trackpad && ui.input(|i| trackpad_motion(&i.raw.events)) != Some(false);
                ui.data_mut(|d| d.insert_temp(scroll_id(), Scroll { target, mode: Outside, contact, trackpad }));
            }
        }
        return None;
    }
    let previous = old.map_or(Outside, |s| s.mode);
    let prior = old.and_then(|s| s.contact);
    let options = ui.ctx().options(|o| o.input_options);
    let next = ui.input(|i| {
        i.raw.events.iter().find(|e| matches!(e, MouseWheel { .. }))?;
        let (first, contact) = hand_motion(prior, &i.raw.events, i.time);
        let trackpad = trackpad_motion(&i.raw.events);
        let Some(first) = first else {
            return Some(Scroll { target, mode: previous, contact, trackpad: old.is_some_and(|s| s.trackpad) && trackpad != Some(false) });
        };
        // A single frame can end one swipe and start the next. Only the
        // new gesture's first movement may choose its axis.
        let start = i
            .raw
            .events
            .iter()
            .rposition(|e| matches!(e, MouseWheel { phase: TouchPhase::Start, .. }) && crate::space_hand::fresh_scroll(e))
            .unwrap_or(first);
        let mut fresh = i.raw.events[start..].iter().filter(|e| crate::space_hand::fresh_scroll(e));
        // A resting finger can precede Space. The first movement of this
        // swipe decides whether the hand owns it, not the initial contact.
        let hand = app.space_hand.is_some() && !i.raw.events[..hand_start(app, &i.raw.events)].iter().skip(start).any(scroll_moved);
        let mode = if !hand && fresh.clone().any(|e| matches!(e, MouseWheel { source: egui::MouseWheelSource::Trackpad, unit: Unit::Point, .. })) {
            // With a Start, egui owns the whole contact, including modifier
            // changes. A Move without a Start may still share a wheel glide.
            // End clears egui's delta even if the whole swipe arrived in one pass.
            if !i.is_scrolling()
                || (!matches!(i.raw.events[start], MouseWheel { phase: TouchPhase::Start, .. })
                    && (matches!(previous, WheelZoom { .. } | Brush(_) | Swipe)
                        || i.raw.events[..start].iter().any(|e| matches!(e, MouseWheel { .. }))))
            {
                Swipe
            } else {
                Pan
            }
        } else if brush && !hand {
            // A new swipe takes over once it moves. A zero-delta Start alone
            // must not hide an earlier brush notch in this frame.
            let moved = fresh.clone().any(|e| matches!(e, MouseWheel { delta, .. } if *delta != egui::Vec2::ZERO));
            let from = if moved { start } else { first };
            if i.raw.events[from..].iter().any(|e| crate::space_hand::fresh_scroll(e) && super::brush::brush_delta(e, 1.0).is_some()) {
                // Shortcuts can consume events before the brush sees them.
                Brush(hand_motion(prior, &i.events, i.time).0.unwrap_or(i.events.len()))
            } else {
                Pan
            }
        } else if fresh.clone().all(|e| matches!(e, MouseWheel { unit: Unit::Line | Unit::Page, .. })) {
            // A tilt or two cancelling notches can arrive during an ordinary
            // wheel zoom. Its smoothed vertical remainder still belongs to it.
            if wheel_notches(&i.events) != 0.0 {
                WheelZoom { hand }
            } else if matches!(previous, WheelZoom { .. }) && i.smooth_scroll_delta.y != 0.0 {
                previous
            } else {
                Pan
            }
        } else if hand
            && let Some(vertical) = fresh.find_map(|e| match e {
                MouseWheel { delta, modifiers, .. } if delta.is_finite() && *delta != egui::Vec2::ZERO => {
                    let horizontal = modifiers.matches_any(options.horizontal_scroll_modifier);
                    let vertical = modifiers.matches_any(options.vertical_scroll_modifier);
                    Some(if horizontal != vertical { vertical } else { delta.y.abs() > delta.x.abs() })
                }
                _ => None,
            })
        {
            if vertical { HandZoom } else { HandPan }
        } else {
            Pan
        };
        Some(Scroll { target, mode, contact: if hand { contact } else { None }, trackpad: hand && trackpad == Some(true) })
    });
    if let Some(next) = next {
        let stored = match next.mode {
            Brush(_) => Scroll { mode: Brush(0), ..next },
            // End and Cancel also clear egui's remaining wheel delta.
            Swipe if ui.input(|i| !i.is_scrolling()) => Scroll { mode: Pan, ..next },
            _ => next,
        };
        ui.data_mut(|d| d.insert_temp(scroll_id(), stored));
        Some(next.mode)
    } else {
        Some(previous)
    }
}

/// The points a two-finger swipe, or its glide, moved by in this frame's events, mapped as egui maps a scroll (Shift:
/// all sideways, ⌥: all up and down; ⌘-swipe zooms instead). `None` without a swipe. Only macOS says a scroll is one.
fn swiped(ui: &egui::Ui) -> Option<egui::Vec2> {
    let (sideways, upright) = ui.ctx().options(|o| (o.input_options.horizontal_scroll_modifier, o.input_options.vertical_scroll_modifier));
    ui.input(|i| {
        // The last hand movement can precede a new swipe in the same frame.
        let start = i
            .events
            .iter()
            .rposition(|e| matches!(e, egui::Event::MouseWheel { source: egui::MouseWheelSource::Trackpad, phase: egui::TouchPhase::Start, .. }))
            .or_else(|| i.events.iter().position(crate::space_hand::fresh_scroll))
            .unwrap_or(0);
        i.events[start..]
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta,
                    modifiers,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum,
                } if delta.is_finite() && !modifiers.command => Some(match (modifiers.matches_any(sideways), modifiers.matches_any(upright)) {
                    (true, false) => vec2(delta.x + delta.y, 0.0),
                    (false, true) => vec2(0.0, delta.x + delta.y),
                    _ => *delta,
                }),
                _ => None,
            })
            .reduce(|a, b| a + b)
    })
}

/// Native pinch (also modifier-wheel zoom) and two-finger scroll, scoped to this image view.
pub(crate) fn navigate_gesture(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    mode: Option<WheelMode>,
    pane: Rect,
    area: Rect,
    img: Rect,
    native: [usize; 2],
) -> bool {
    let Some(mode) = mode else { return false };
    // A modifier-wheel glide comes through zoom_delta, not scroll_delta.
    // Once dismissed it must not override a tap, but a real pinch still works.
    if mode == WheelMode::Outside && ui.input(|i| i.multi_touch().is_none() && !i.events.iter().any(|e| matches!(e, egui::Event::Zoom(_)))) {
        return false;
    }
    let wheel = crate::space_hand::wheel(ui.ctx());
    let scroll = wheel.map_or_else(|| ui.input(|i| i.smooth_scroll_delta), |(_, delta)| delta);
    let (mut factor, mut delta, anchor) =
        ui.input(|i| (i.zoom_delta(), i.translation_delta(), i.multi_touch().map(|t| t.center_pos).or(i.pointer.hover_pos())));
    match mode {
        WheelMode::Swipe if ui.input(|i| i.multi_touch().is_none()) => delta = swiped(ui).unwrap_or_default(),
        WheelMode::HandPan if wheel.is_some() && ui.input(|i| i.multi_touch().is_none()) => delta = scroll,
        _ if scroll == egui::Vec2::ZERO => {}
        WheelMode::Pan | WheelMode::HandPan | WheelMode::Swipe => {}
        WheelMode::WheelZoom { .. } if scroll.y == 0.0 => {}
        WheelMode::WheelZoom { .. } | WheelMode::HandZoom => {
            let speed = ui.ctx().options(|o| o.input_options.scroll_zoom_speed);
            factor *= (speed * scroll.y).exp();
            delta = egui::Vec2::ZERO;
        }
        WheelMode::Outside | WheelMode::Brush(_) => delta = egui::Vec2::ZERO,
    }
    if !factor.is_finite() || factor <= 0.0 || !delta.is_finite() || (factor == 1.0 && delta == egui::Vec2::ZERO) {
        return false;
    }
    let Some(anchor) = wheel.map(|(at, _)| at).or(anchor).filter(|p| pane.contains(*p)) else { return false };
    let ppp = ui.ctx().pixels_per_point();
    let aspect = img.width() / img.height().max(1.0);
    let fit = fit_rect(area, aspect, Zoom::Fit, native, ppp, (0.5, 0.5));
    let fit_pct = fit.width() * ppp * 100.0 / native[0].max(1) as f32;
    let mut params = json!({});
    let size = if factor != 1.0 {
        // Start at the displayed scale (including Fit/Fill and an interrupted click animation).
        let pct = (img.width() * ppp * 100.0 / native[0].max(1) as f32 * factor).clamp(fit_pct.min(crate::state::MAX_ZOOM), crate::state::MAX_ZOOM);
        let zoom = if pct <= fit_pct { Zoom::Fit } else { Zoom::Percent(pct) };
        params["zoom"] = json!(zoom);
        fit_rect(area, aspect, zoom, native, ppp, (0.5, 0.5)).size()
    } else {
        img.size()
    };
    // The image point under the pointer remains there as its size changes, then follows the pan.
    let point = (anchor - img.min) / img.size();
    let offset = area.center() - anchor - delta;
    let pan = bounded_pan(area, size, (point.x + offset.x / size.x.max(1.0), point.y + offset.y / size.y.max(1.0)));
    params["pan"] = json!(pan);
    app.navigate_image(ui.ctx(), factor, params);
    ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    ui.ctx().request_repaint();
    true
}

/// The largest texture the GPU behind `ctx` takes (egui reports it; 2048 until it does, the
/// smallest limit WebGL devices have).
///
/// The value egui keeps, not the frame's raw input: a native host (egui-winit) reports the limit
/// in the first frame's input only, so the raw value is `None` from the second frame on
/// (issue #652: every window render was cut to 2048 px, with blurry strips beside it).
pub(crate) fn texture_side(ctx: &egui::Context) -> usize {
    ctx.input(|i| i.max_texture_side)
}

/// The photo's own pixels as it is shown: its size after the crop and the user's rotation (what
/// 100 % zoom and the render size limit are measured against), at least 1 × 1.
pub(crate) fn output_px(frame: &Frame) -> [usize; 2] {
    let (w, h) = frame.native_size();
    let px = |v: f64| if v.is_finite() { v.round().clamp(1.0, 1e9) as usize } else { 1 };
    [px(w), px(h)]
}

/// Render dimensions at a rounded long edge, preserving the frame's aspect to rounding.
pub(crate) fn render_size(edge: usize, aspect: f32) -> (usize, usize) {
    let short = |a: f32| ((edge as f32 / a).round() as usize).max(1);
    if aspect >= 1.0 { (edge, short(aspect)) } else { (short(1.0 / aspect), edge) }
}

/// The camera's focus point of `photo` in the displayed frame (its crop, rotation and flips), as the
/// normalized box over the drawn image: `None` when the photo has none or it is cropped away.
pub(crate) fn focus_box(photo: &lightcraft_catalog::Photo) -> Option<lightcraft_geom::Rect> {
    let f = photo.meta.focus.as_ref()?;
    let d = &photo.develop;
    let frame = Frame::with_lens(photo.width.max(1) as usize, photo.height.max(1) as usize, d, true, photo.embedded_lens.as_deref());
    let [w, h] = output_px(&frame);
    let to_out = frame.out_to_norm(w, h).inverse()?;
    // stored on the upright photo: the user's Rotate / Flip on top, then the crop
    let r = d.orientation.map_norm_rect(f.rect);
    let corners = [Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x0, r.y1), Point::new(r.x1, r.y1)].map(|c| {
        let q = to_out.apply(c);
        (q.x / w as f64, q.y / h as f64)
    });
    let xs = corners.map(|c| c.0);
    let ys = corners.map(|c| c.1);
    let out = lightcraft_geom::Rect {
        x0: xs.iter().copied().fold(f64::INFINITY, f64::min),
        y0: ys.iter().copied().fold(f64::INFINITY, f64::min),
        x1: xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        y1: ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    };
    if ![out.x0, out.y0, out.x1, out.y1].iter().all(|v| v.is_finite()) {
        return None;
    }
    // its centre must be in the frame; the box may reach past the edge (it is clipped when drawn)
    let (cx, cy) = ((out.x0 + out.x1) / 2.0, (out.y0 + out.y1) / 2.0);
    ((0.0..=1.0).contains(&cx) && (0.0..=1.0).contains(&cy)).then_some(out)
}

/// Where Toggle Zoom centres the view on the photo's focus point (`app.ui.pan`), if it has one in frame.
pub(crate) fn focus_pan(app: &LightcraftApp, id: PhotoId) -> Option<(f32, f32)> {
    let r = focus_box(app.session.catalog.photo(id)?)?;
    Some((((r.x0 + r.x1) / 2.0) as f32, ((r.y0 + r.y1) / 2.0) as f32))
}

/// Ease the loupe rect toward `target` while a click-zoom animation runs; otherwise follow it exactly.
pub(super) fn animated_rect(ctx: &egui::Context, anim: &mut bool, target: Rect) -> Rect {
    let t = if *anim { crate::motion::zoom_tween_seconds(ctx) } else { 0.0 };
    let id = egui::Id::unique("loupe_anim");
    let v = |k: &str, x: f32| ctx.animate_value_with_time(id.with(k), x, t);
    let (c, s) = (target.center(), target.size());
    let r = Rect::from_center_size(pos2(v("cx", c.x), v("cy", c.y)), vec2(v("w", s.x), v("h", s.y)));
    if *anim && (r.center() - c).abs().max_elem() < 0.5 && (r.size() - s).abs().max_elem() < 0.5 {
        *anim = false;
    }
    r
}

#[cfg(test)]
mod preview_geometry_tests {
    use super::{fit_rect, fit_texture_rect, label_badge_rect};
    use crate::state::Zoom;
    use egui::{Rect, pos2, vec2};

    /// The "Before" label sits on a dark pill that wraps the text with padding on every side.
    #[test]
    fn before_label_badge_wraps_the_text() {
        let text = vec2(40.0, 14.0);
        let pane = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let photo = Rect::from_min_size(pos2(20.0, 30.0), vec2(400.0, 300.0));
        let bg = label_badge_rect(photo, pane, text, 0.0);
        assert_eq!(bg.min, pos2(28.0, 38.0));
        assert_eq!(bg.size(), vec2(56.0, 22.0));
        assert!(photo.contains_rect(bg));
    }

    /// Zoomed in, the photo's corner is off the canvas: the pill moves to the canvas' corner
    /// instead of leaving with it (issue #2267), on whichever axes the photo reaches past.
    #[test]
    fn before_label_badge_stays_in_the_pane_when_the_photo_reaches_past_it() {
        let text = vec2(40.0, 14.0);
        let pane = Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 600.0));
        let both = label_badge_rect(Rect::from_min_size(pos2(-900.0, -700.0), vec2(3000.0, 2000.0)), pane, text, 0.0);
        assert_eq!(both.min, pos2(108.0, 58.0));
        assert!(pane.contains_rect(both));
        let left_only = label_badge_rect(Rect::from_min_size(pos2(-900.0, 120.0), vec2(3000.0, 400.0)), pane, text, 0.0);
        assert_eq!(left_only.min, pos2(108.0, 128.0));
        assert!(pane.contains_rect(left_only));
    }

    /// With a filter active, the pill in the canvas' corner has that corner: the label sits below
    /// it, whether the photo is past the pane or just under the pill. A photo lower down is left
    /// alone. A wide label near the pane's right edge stays inside the pane.
    #[test]
    fn before_label_badge_keeps_clear_of_the_filter_pill_and_the_right_edge() {
        let text = vec2(40.0, 14.0);
        let pane = Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 600.0));
        let inset = crate::panels::detail::FILTER_PILL_INSET + crate::panels::detail::FILTER_PILL_HEIGHT;
        let past = label_badge_rect(Rect::from_min_size(pos2(-900.0, -700.0), vec2(3000.0, 2000.0)), pane, text, inset);
        assert_eq!(past.min, pos2(108.0, 50.0 + inset + 8.0));
        let under = label_badge_rect(Rect::from_min_size(pos2(200.0, 60.0), vec2(400.0, 300.0)), pane, text, inset);
        assert_eq!(under.min.y, 50.0 + inset + 8.0, "a photo whose corner is under the pill moves down too");
        let lower = label_badge_rect(Rect::from_min_size(pos2(200.0, 200.0), vec2(400.0, 300.0)), pane, text, inset);
        assert_eq!(lower.min, pos2(208.0, 208.0));
        let wide = label_badge_rect(Rect::from_min_size(pos2(860.0, 200.0), vec2(400.0, 300.0)), pane, text, 0.0);
        assert!(pane.contains_rect(wide), "{wide:?}");
        assert_eq!(wide.max.x, pane.right() - 8.0, "8 points from the pane's right edge, like the left inset");
    }

    #[test]
    fn portrait_preview_keeps_its_ratio_inside_a_landscape_frame() {
        let frame = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
        let image = fit_texture_rect(frame, [100, 200]);

        assert!((image.width() / image.height() - 0.5).abs() < 1e-6);
        assert_eq!(image.center(), frame.center());
        assert!(frame.contains_rect(image));
    }

    /// A 100 % view must put the photo's corner on a whole physical pixel, or the GPU's bilinear
    /// filter softens it (a 1279.5 pt canvas on a 2x display centred the photo half a pixel off).
    #[test]
    fn percent_zoom_lands_on_whole_physical_pixels() {
        let area = Rect::from_min_size(pos2(0.0, 42.0), vec2(1279.5, 726.0));
        for ppp in [1.0, 1.25, 2.0, 3.0] {
            for pan in [(0.5, 0.5), (0.3, 0.7), (0.4999, 0.5001)] {
                let image = fit_rect(area, 5152.0 / 7728.0, Zoom::Percent(100.0), [5152, 7728], ppp, pan);
                for v in [image.min.x, image.min.y] {
                    assert!((v * ppp - (v * ppp).round()).abs() < 1e-3, "{v} pt is not a whole pixel at {ppp}x, pan {pan:?}");
                }
                assert!((image.width() * ppp - 5152.0).abs() < 1e-3, "size stays the photo's own pixels");
            }
        }
    }

    #[test]
    fn portrait_preview_aspect_fits_detail_area_without_stretching() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
        let image = fit_rect(area, 0.5, Zoom::Fit, [4000, 6000], 1.0, (0.5, 0.5));

        assert!((image.width() / image.height() - 0.5).abs() < 1e-6);
        assert_eq!(image.size(), vec2(100.0, 200.0));
        assert_eq!(image.center(), area.center());
    }
}

#[cfg(test)]
mod wheel_zoom_tests {
    use super::*;

    fn wheel(unit: egui::MouseWheelUnit, y: f32, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::MouseWheel { unit, delta: egui::vec2(0.0, y), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers }
    }

    #[test]
    fn only_notched_unmodified_wheels_count() {
        let m = egui::Modifiers::NONE;
        assert_eq!(wheel_notches(&[wheel(egui::MouseWheelUnit::Line, 1.0, m), wheel(egui::MouseWheelUnit::Line, 2.0, m)]), 3.0);
        assert_eq!(wheel_notches(&[wheel(egui::MouseWheelUnit::Point, 40.0, m)]), 0.0);
        assert_eq!(wheel_notches(&[wheel(egui::MouseWheelUnit::Line, 1.0, egui::Modifiers::CTRL)]), 0.0);
        assert_eq!(wheel_notches(&[wheel(egui::MouseWheelUnit::Line, f32::NAN, m)]), 0.0);
    }
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    /// A texture drawn at its own size lands on whole physical pixels at exactly that size (no
    /// bilinear blur); a texture of another size (zoomed, a stand-in) keeps the rect it was given.
    #[test]
    fn a_fitted_texture_is_drawn_on_whole_pixels_at_its_own_size() {
        let r = Rect::from_min_size(pos2(394.3, 130.5), vec2(1088.4, 720.2));
        let s = snap_fit_rect(r, [1088, 720], 1.0);
        assert_eq!((s.min.x, s.min.y, s.width(), s.height()), (394.0, 131.0, 1088.0, 720.0));
        // at 1.5 points per pixel the snap is to physical pixels and the size stays in points
        let hi = snap_fit_rect(Rect::from_min_size(pos2(100.3, 50.2), vec2(725.4, 480.1)), [1088, 720], 1.5);
        assert!(((hi.min.x * 1.5).fract()).abs() < 1e-3 && (hi.width() - 1088.0 / 1.5).abs() < 1e-3, "{hi:?}");
        let other = snap_fit_rect(r, [2560, 1694], 1.0);
        assert_eq!(other, r);
        let bad = snap_fit_rect(r, [1088, 720], f32::NAN);
        assert_eq!((bad.width(), bad.height()), (1088.0, 720.0));
    }
}

#[cfg(test)]
mod mask_map_tests {
    use super::*;
    use lightcraft_develop::DevelopSettings;

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4
    }

    /// Brush and spot sizes are measured on the uncropped photo's long edge: on a photo cropped
    /// to half its width, the cursor is as large as the stroke the render paints, not three
    /// quarters of it (the cropped frame's long edge).
    #[test]
    fn a_brush_cursor_on_a_cropped_photo_is_the_size_the_render_paints() {
        let size = 0.05f32;
        // the frame shown at 2 screen points per output pixel
        let painted = |frame: &Frame, out_w: usize| size * frame.px_per_long(out_w) as f32 * 2.0;
        let mut d = DevelopSettings::default();
        d.crop.geometry.rect = lightcraft_geom::Rect::new(0.25, 0.0, 0.75, 1.0);
        let cropped = Frame::new(400, 300, &d, true);
        let m = CanvasMap::new(&cropped, Rect::from_min_size(pos2(10.0, 20.0), vec2(400.0, 600.0)));
        let want = painted(&cropped, 200);
        assert!((want - 40.0).abs() < 1e-3, "the render's radius: {want}");
        assert!((size * m.per_long() - want).abs() < 1e-3, "cursor {} vs painted {want}", size * m.per_long());
        // uncropped, the long edge on screen is the photo's
        let full = Frame::new(400, 300, &DevelopSettings::default(), true);
        let m = CanvasMap::new(&full, Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 600.0)));
        assert!((size * m.per_long() - painted(&full, 400)).abs() < 1e-3);
    }

    /// Under a perspective warp, a mask's on-screen place goes into its coordinates on the photo
    /// (`Mask::on_photo`) and back: the point clicked is the point the render puts the mask on, and
    /// its handle draws where it was clicked.
    #[test]
    fn a_mask_drawn_on_a_warped_photo_lands_on_the_content_under_the_pointer() {
        let mut d = DevelopSettings::default();
        d.geometry.vertical = 30.0;
        d.geometry.rotate = 5.0;
        let frame = Frame::new(400, 300, &d, true);
        let m = CanvasMap::new(&frame, Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0)));
        let q = pos2(220.0, 140.0);
        let on = m.for_mask(true).norm(q);
        let plain = m.for_mask(false).norm(q);
        assert!(!close(on, plain), "the warp moves the photo under the frame: {on:?} {plain:?}");
        // the render maps the mask's coordinates through the warp to the same frame point
        assert!(close(frame.for_mask(true).mask_to_norm(on), plain));
        assert!((m.for_mask(true).screen(on) - q).length() < 0.01, "and its handle draws there");
        // a new mask (no id) and a mask of today are on the photo; an old one isn't
        let mut d = d.clone();
        d.masks.push(lightcraft_develop::Mask { id: 7, on_photo: false, ..Default::default() });
        assert!(close(m.for_mask_id(&d, None).norm(q), on));
        assert!(close(m.for_mask_id(&d, Some(7)).norm(q), plain));
    }

    /// A linear gradient's guides on a warped photo follow its bands through the warp: every
    /// point drawn is on the band through the gradient's start or end (review of #3550).
    #[test]
    fn a_linear_gradients_guides_follow_the_warp() {
        let mut d = DevelopSettings::default();
        d.geometry.vertical = 35.0;
        d.optics.distortion = 50.0;
        let frame = Frame::new(400, 300, &d, true);
        let m = CanvasMap::new(&frame, Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0))).for_mask(true);
        assert!(m.warped());
        let (start, end) = (Point::new(0.3, 0.3), Point::new(0.5, 0.6));
        // (long-edge units: the frame is 400 × 300)
        let (sx, sy) = (1.0, 0.75);
        let dd = ((end.x - start.x) * sx, (end.y - start.y) * sy);
        let t = |q: Point| ((q.x - start.x) * sx * dd.0 + (q.y - start.y) * sy * dd.1) / (dd.0 * dd.0 + dd.1 * dd.1);
        for (at, want) in [(start, 0.0), (end, 1.0)] {
            let guide: Vec<Pos2> = super::super::masks::linear_guide(&m, start, end, at).concat();
            assert!(guide.len() > 2, "drawn in steps");
            let inside: Vec<&Pos2> = guide.iter().filter(|g| m.rect.expand(-2.0).contains(**g)).collect();
            assert!(inside.len() > 2, "the guide crosses the canvas: {}", inside.len());
            for g in inside {
                let got = t(m.norm(*g));
                assert!((got - want).abs() < 1e-3, "{g:?}: band {got}, want {want}");
            }
        }
    }

    /// A guide is cut where a sample can't go through the warp, so no line joins a warped point
    /// to an unwarped one (review of #3550).
    #[test]
    fn a_guide_breaks_where_the_warp_cant_be_undone() {
        let (a, b, c) = (pos2(1.0, 1.0), pos2(2.0, 2.0), pos2(3.0, 3.0));
        let runs = super::super::masks::runs([Some(a), Some(b), None, Some(c), None, None, Some(a), Some(b)]);
        assert_eq!(runs, vec![vec![a, b], vec![a, b]], "single points are dropped, the rest split");
        assert!(super::super::masks::runs([None, Some(a), None]).is_empty());
        // a chord far longer than the usual step (across a fold) cuts the run too
        let line: Vec<Pos2> = (0..10).map(|i| pos2(i as f32, 0.0)).chain((0..10).map(|i| pos2(200.0 + i as f32, 0.0))).collect();
        let cut = super::super::masks::split_jumps(vec![line]);
        assert_eq!(cut.len(), 2, "{cut:?}");
        assert!(cut.iter().all(|r| r.len() == 10));
    }

    /// A guide through an end far off the photo still crosses the canvas (review of #3550).
    #[test]
    fn a_guide_through_an_end_off_the_photo_still_crosses_it() {
        let mut d = DevelopSettings::default();
        d.geometry.vertical = 35.0;
        d.optics.distortion = 50.0;
        let frame = Frame::new(400, 300, &d, true);
        let m = CanvasMap::new(&frame, Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0))).for_mask(true);
        // a gradient drawn off the photo's right side (start and end both there): its guides are
        // horizontal and cross the photo from 2.5 photo widths away
        let (start, end) = (Point::new(3.5, 0.4), Point::new(3.5, 0.6));
        for at in [start, end] {
            let guide: Vec<Pos2> = super::super::masks::linear_guide(&m, start, end, at).concat();
            assert!(guide.iter().filter(|g| m.rect.expand(-2.0).contains(**g)).count() > 2, "{at:?}: the guide crosses the canvas");
        }
    }

    /// A radial gradient that reaches past a strongly warped photo draws no stray lines over it:
    /// `screen` falls back to the unwarped point where the warp can't be undone, and an outline
    /// joined through those points crossed the canvas with long straight lines (#5144). Every point
    /// drawn is on the ellipse, and a radial on the photo is still drawn whole.
    #[test]
    fn a_radial_gradients_outline_on_a_warped_photo_has_no_stray_lines() {
        let mut d = DevelopSettings::default();
        d.geometry.vertical = 35.0;
        d.optics.distortion = 50.0;
        let frame = Frame::new(400, 300, &d, true);
        let m = CanvasMap::new(&frame, Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0))).for_mask(true);
        assert!(m.warped());
        let l = super::super::masks::frame_long_norm(&m);
        let diag = m.rect.size().length();
        // a step of the outline that is drawn over the canvas and is long: a stray line there (far
        // off the photo the warp stretches the ellipse, so its steps out there are long anyway)
        let stray = |a: Pos2, b: Pos2| a.distance(b) >= diag / 4.0 && (0..=16).any(|i| m.rect.contains(a.lerp(b, i as f32 / 16.0)));
        // (center, rx, ry, angle in degrees): one on the photo, then large ones and one off to a
        // side, whose samples fall far off the photo where the warp can't be undone
        let radials = [
            (Point::new(0.5, 0.5), 0.3, 0.25, 30.0),
            (Point::new(0.5, 0.5), 1.2, 1.2, 0.0),
            (Point::new(0.5, 0.5), 2.0, 1.5, 20.0),
            (Point::new(1.2, 0.5), 1.5, 1.0, 0.0),
        ];
        for (k, (center, rx, ry, angle)) in radials.into_iter().enumerate() {
            let (s, co) = f64::to_radians(angle).sin_cos();
            let at = |i: usize| {
                let a = i as f64 / 64.0 * std::f64::consts::TAU;
                let (x, y) = (rx * a.cos(), ry * a.sin());
                Point::new(center.x + (x * co - y * s) * l.0, center.y + (x * s + y * co) * l.1)
            };
            // the old drawing: every sample through `screen`, joined in a closed line
            let old_strays = (0..64).filter(|i| stray(m.screen(at(*i)), m.screen(at(i + 1)))).count();
            assert_eq!(old_strays > 0, k > 0, "{center:?}: the old drawing crosses the canvas with stray lines ({old_strays})");

            let runs = super::super::masks::radial_outline(&m, center, rx, ry, angle);
            for run in &runs {
                assert!(!run.windows(2).any(|w| stray(w[0], w[1])), "{center:?}: a stray line over the canvas");
            }
            let inside: Vec<Pos2> = runs.concat().into_iter().filter(|q| m.rect.expand(-2.0).contains(*q)).collect();
            if k == 0 {
                assert!(runs.len() == 1 && inside.len() > 64, "a radial on the photo is drawn whole: {} runs", runs.len());
            }
            for q in inside {
                let n = m.norm(q);
                let (dx, dy) = ((n.x - center.x) / l.0, (n.y - center.y) / l.1);
                let (x, y) = (dx * co + dy * s, -dx * s + dy * co);
                let r = (x / rx).powi(2) + (y / ry).powi(2);
                assert!((r - 1.0).abs() < 1e-2, "{center:?} {q:?}: {r} on the ellipse, want 1");
            }
        }
    }

    /// A short run of the outline (two or three samples where the warp can be undone) is still cut
    /// where the curve jumps between them, as a strong warp's inverse does when it lands on another
    /// branch, while steps that only bend or speed up stay drawn. On a made-up warp: a circle placed
    /// only around some samples, shifted far to the side past a chosen point.
    #[test]
    fn a_short_run_of_the_outline_is_cut_where_the_warp_jumps() {
        use super::super::masks::{loop_runs, runs, split_jumps};
        const STEPS: usize = 96;
        let step = std::f64::consts::TAU / STEPS as f64;
        let circle = |a: f64| pos2(300.0 + 100.0 * a.cos() as f32, 200.0 + 60.0 * a.sin() as f32);
        // placed for samples `lo..=hi` only; past sample `jump` (between it and the next) shifted away
        let warp = |lo: usize, hi: usize, jump: Option<usize>| {
            move |a: f64| {
                let i = a / step;
                if i < lo as f64 - 0.5 || i > hi as f64 + 0.5 {
                    return None;
                }
                Some(if jump.is_some_and(|j| i > j as f64 + 0.5) { circle(a) + vec2(1200.0, 300.0) } else { circle(a) })
            }
        };
        let longest = |runs: &[Vec<Pos2>]| runs.iter().flat_map(|r| r.windows(2).map(|w| w[0].distance(w[1]))).fold(0.0_f32, f32::max);
        let at = |i: usize| circle(i as f64 * step);
        let same = |a: &[Vec<Pos2>], b: &[Vec<Pos2>]| {
            a.len() == b.len() && a.iter().zip(b).all(|(r, s)| r.len() == s.len() && r.iter().zip(s).all(|(p, q)| p.distance(*q) < 1e-3))
        };
        for (lo, hi, jump) in [(10, 11, 10), (20, 22, 21), (30, 32, 30)] {
            let f = warp(lo, hi, Some(jump));
            // (joined sample to sample, as before, the run keeps the jump)
            let old = split_jumps(runs((0..=STEPS).map(|i| f(i as f64 * step))));
            assert!(longest(&old) > 500.0, "{lo}..={hi}: the old outline bridges the jump");
            let new = loop_runs(STEPS, f);
            assert!(longest(&new) < 50.0, "{lo}..={hi}: a stray line across the jump: {new:?}");
            // the samples on either side that still form an edge are drawn: before the jump in
            // place, after it shifted
            let before = (lo..=jump).map(at).collect::<Vec<_>>();
            let after = (jump + 1..=hi).map(|i| at(i) + vec2(1200.0, 300.0)).collect::<Vec<_>>();
            let edges: Vec<Vec<Pos2>> = [before, after].into_iter().filter(|e| e.len() >= 2).collect();
            assert!(same(&new, &edges), "{lo}..={hi}: the edges beside the jump stay: {new:?}");
        }
        // a two-sample edge without a jump stays whole
        assert!(same(&loop_runs(STEPS, warp(40, 41, None)), &[vec![at(40), at(41)]]));
        // a warp that bends the loop and speeds it up unevenly keeps it one closed run
        let uneven = |a: f64| {
            let (s, c) = a.sin_cos();
            Some(pos2(300.0 + (120.0 * c * (1.0 + 0.6 * s)) as f32, 200.0 + (50.0 * s + 30.0 * (2.0 * a).sin()) as f32))
        };
        let whole = loop_runs(STEPS, uneven);
        assert_eq!(whole.len(), 1, "one run: {}", whole.len());
        assert_eq!(whole[0].len(), STEPS + 1);
        assert!(whole[0].first().zip(whole[0].last()).is_some_and(|(a, b)| a.distance(*b) < 1e-3), "closed");
    }
}
