//! The background decode of the Detail photo's original, for a zoom: once the loupe has been idle on a photo for
//! [`ORIGINAL_DWELL_SECS`], its original is decoded ahead, so 1:1 only renders its window.

use super::{LightcraftApp, PREFETCH_PRIORITY, PREFETCH_SLOTS, PhotoId, Slot};

/// The [`Slot::Prefetch`] that decodes the Detail photo's original in the background (the one after the
/// neighbours': `prefetch_slot` uses those below it).
pub(crate) const ORIGINAL_SLOT: u8 = PREFETCH_SLOTS as u8;
// (more neighbour slots than a `u8` holds would wrap it onto one of theirs)
const _: () = assert!(PREFETCH_SLOTS <= u8::MAX as usize);

/// How long the loupe must have been idle on a photo before its original is decoded in the background (s): stepping
/// through photos never starts one (a 64 MP raw costs 2-5 s of CPU), and someone who stops to look at a photo and
/// then zooms in usually finds it done.
pub(crate) const ORIGINAL_DWELL_SECS: f64 = 1.0;

/// The activity-stack kind of the background decode's row.
const ORIGINAL_KIND: &str = "original";

/// The background decode of the Detail photo's original ([`decode_original_when_idle`]).
#[derive(Default)]
pub struct OriginalPrefetch {
    /// The photo the loupe is idle on, and since when (egui time, s).
    idle_since: Option<(PhotoId, f64)>,
    /// The photo whose original was asked for while it is shown (once per visit).
    asked: Option<PhotoId>,
    /// The photo being decoded and its row in the activity stack, until the job ends ([`Self::frame`]).
    running: Option<(PhotoId, lightcraft_engine::activity::TaskGuard)>,
    /// Never start one: the headless host (`Headless::new`), whose clock runs on while a test settles, would start it
    /// in the middle of any test that steps a second of idle frames.
    pub(crate) off: bool,
}

impl OriginalPrefetch {
    /// Every frame, in any view (`compare::prepare`, or the full-screen preview's frame): the row goes once the decode
    /// ended (`decoding` false), and leaving Detail (`shown` none) ends the visit.
    pub(crate) fn frame(&mut self, shown: Option<PhotoId>, decoding: bool) {
        if !decoding {
            self.running = None;
        }
        if shown.is_none() {
            self.idle_since = None;
            self.asked = None;
        }
    }
}

/// Is photo `id`'s original being decoded in the background?
pub(super) fn decoding_original(app: &LightcraftApp, id: PhotoId) -> bool {
    app.original_prefetch.running.as_ref().is_some_and(|(p, _)| *p == id) && app.renderer.is_pending(Slot::Prefetch(ORIGINAL_SLOT))
}

/// Whether the loupe on photo `id` wants its original decoded ahead: its own render is on screen and nothing renders
/// for it (`interacting` false), a zoom would need the original (the photo is bigger than the whole-frame render, as
/// `plan` decides), and the view is not zoomed yet (zoomed, the window job decodes it).
pub(super) fn original_wanted(app: &LightcraftApp, id: PhotoId, native_long: usize, plan: &crate::region::LoupePlan, interacting: bool) -> bool {
    let settled = !interacting && !app.renderer.is_pending(Slot::Main) && app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id);
    let zoom_needs_original = native_long as f32 > plan.main_edge as f32 * crate::region::WINDOW_RATIO;
    settled && zoom_needs_original && plan.window_edge.is_none()
}

/// Once the loupe has been idle on photo `id` for [`ORIGINAL_DWELL_SECS`] (nothing renders, and no export, merge,
/// import or other task is in the activity stack), decode its original in the background (kept while the photo is on
/// screen, `MediaCache::set_on_screen`): a zoom to 1:1 then only renders its window (~0.2 s) instead of decoding the
/// original first (64 MP raw: 2-3 s). `wanted`: [`original_wanted`]. Only when the cache share alone could hold the
/// original, and once per visit of the photo. The decode can't stop once it runs (no ✕).
pub(super) fn decode_original_when_idle(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    id: PhotoId,
    native: [usize; 2],
    wanted: bool,
    crop_tool: bool,
) {
    // (the browser runs these jobs on the UI thread: a decode of seconds would freeze it)
    if cfg!(target_arch = "wasm32") {
        return;
    }
    let o = &mut app.original_prefetch;
    if o.asked.is_some_and(|p| p != id) {
        o.asked = None;
    }
    let bytes = app.session.catalog.photo(id).map_or(usize::MAX, |p| (p.width as usize).saturating_mul(p.height as usize).saturating_mul(12));
    // idle: nothing renders and no other task runs (an export, merge or import keeps the processor busy too)
    let idle = app.renderer.queued() == 0 && app.renderer.in_flight() == 0 && app.session.activity.list().iter().all(|t| t.kind == ORIGINAL_KIND);
    if !wanted
        || o.off
        || !idle
        || o.asked.is_some()
        || bytes > app.session.media.budget()
        || app.session.media.has_source(id, lightcraft_engine::SourceLevel::Full)
    {
        o.idle_since = None;
        return;
    }
    let now = ctx.input(|i| i.time);
    let since = match o.idle_since {
        Some((p, t)) if p == id => t,
        _ => o.idle_since.insert((id, now)).1,
    };
    let left = ORIGINAL_DWELL_SECS - (now - since);
    if left > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left.min(ORIGINAL_DWELL_SECS)));
        return;
    }
    o.idle_since = None;
    o.asked = Some(id);
    // a small window from the middle of the frame: the job decodes the whole original for it
    let [fw, fh] = native;
    let (w, h) = (fw.min(256), fh.min(256));
    let win = lightcraft_pipeline::PixelWindow { x: (fw - w) / 2, y: (fh - h) / 2, w, h };
    let Some(job) = app.session.region_job(id, fw, fh, win, !crop_tool) else { return };
    // (a photo whose zoom renders from the preview has no original to prepare)
    if job.level != lightcraft_engine::SourceLevel::Full {
        return;
    }
    let slot = Slot::Prefetch(ORIGINAL_SLOT);
    // (a visit before decoded it with the same key; it has been let go since)
    app.renderer.forget_prefetch(slot);
    app.renderer.prefetch(slot, job, PREFETCH_PRIORITY);
    let row = app.session.activity.start(ORIGINAL_KIND, "Preparing full resolution", lightcraft_engine::activity::Cancel::No);
    app.original_prefetch.running = Some((id, row));
}
