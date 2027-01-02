//! Programmatic control of the running app (agents, tests, MCP).
//!
//! Methods (JSON-lines over the host's transport):
//! - `engine.execute {command, params}` / `ui.menu.invoke`: run any engine or UI command
//! - `engine.executeWithFileTypes {command, params}`: `engine.execute` for a catalog import with
//!   `fileTypes` or an inspection with `typesOnly` (an older app refuses it instead of ignoring them)
//! - `engine.executeWithColorArea {command, params}`: `engine.execute` for `mask.sampleColor` with an
//!   opposite corner `x2` / `y2` (an older app refuses it instead of sampling the first corner alone)
//! - `engine.executeWithClippingEnd {command, params}`: `engine.execute` for `view.clipping` with `which`
//!   (an older app refuses it instead of switching the warnings of both ends)
//! - `engine.executeWithTrash {command, params}`: Empty Recently Deleted with explicit file options
//! - `engine.commands`: engine + UI commands with enablement
//! - `ui.inspect`: UI state, panels, view, canvas/image rects, perf
//! - `ui.widgets {filter?}`: every registered widget id → rect (sliders, buttons, thumbnails…)
//! - `ui.clickWidget {id, count?}`: click a widget by automation id (real egui input)
//! - `ui.dragWidget {id, toX?, toY?, dx?, dy?}`: drag from a widget's centre
//! - `ui.move/click/drag {x, y, …}`: raw pointer input in screen points
//! - `ui.pointer {events: [{kind: down|drag|up, x, y}], space: "image"}`: gestures in normalized
//!   image coordinates (brush strokes, crop handles…) — mapped to screen and injected as real input
//! - `ui.key {key, shift?, alt?, cmd?}` / `ui.text {text}` / `ui.scroll {dx, dy, source?, unit?, phase?}`
//! - `ui.set {view?, panel?, filmstrip?, leftPanel?, zoom?, …}` / `ui.dialog.confirm|cancel`
//! - `ui.screenshot {path?, headless?}` (headless: CPU-rendered, no compositor needed), `ui.resize {width, height}`, `ui.render {id?, size?, path?}`, `app.quit`

use std::sync::mpsc::Sender;

use serde_json::{Value, json};

use crate::LightcraftApp;

pub type ControlResponse = Value;

/// Read and decode status-query files on a tracked worker, then reply on completion. The
/// response belongs to the snapshotted library, never a different library opened meanwhile.
fn smart_preview_status(app: &mut LightcraftApp, params: &Value, reply: Sender<Value>) -> Outcome {
    const LABEL: &str = "Smart Preview Status";
    let job = match lightcraft_engine::cmd::previews::smart_status_job(&app.session, params) {
        Ok(job) => job,
        Err(e) => return err(e.to_string()),
    };
    let library = app.session.library_generation();
    let id = match app.session.targets(params) {
        Ok(ids) => ids.first().copied(),
        Err(e) => return err(e.to_string()),
    };
    let Some(id) = id else {
        return err("photo.smartPreview: no photo");
    };
    // A disconnected client may retry while its previous probe of the same photo is still blocked;
    // other photos start their own probes.
    let key = (library, id);
    let in_flight = app.tasks.smart_status.clone();
    if !in_flight.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
        return err("photo.smartPreview is already checking availability");
    }
    struct Release(
        std::sync::Arc<std::sync::Mutex<std::collections::HashSet<(u64, lightcraft_catalog::PhotoId)>>>,
        (u64, lightcraft_catalog::PhotoId),
    );
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.1);
        }
    }
    let release = Release(in_flight, key);
    let started = crate::tasks::spawn(
        app,
        LABEL,
        Some("smartPreviewStatus"),
        move || lightcraft_engine::guard::catch(LABEL, job),
        move |app, _, result| {
            drop(release);
            let response = if app.session.library_generation() != library {
                failure("Smart Preview Status: another library was opened before the check ended")
            } else {
                match result {
                    Ok(value) => success(value),
                    Err(e) => failure(e),
                }
            };
            let _ = reply.send(response);
        },
    );
    match started {
        Ok(()) => Outcome::Later,
        Err(e) => err(e),
    }
}

pub struct ControlRequest {
    pub method: String,
    pub params: Value,
    pub reply: Sender<ControlResponse>,
    /// Who has the request: [`PENDING`], [`TAKEN`] (the app runs it) or [`ABANDONED`] (the
    /// sender gave up on it, so the app must not run it late: issue #718).
    pub state: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

/// Queued, not yet run.
pub const PENDING: u8 = 0;
/// The app has started it: it will answer.
pub const TAKEN: u8 = 1;
/// Its sender gave up waiting (the window drew no frames): it is dropped unrun.
pub const ABANDONED: u8 = 2;

impl ControlRequest {
    pub fn new(method: impl Into<String>, params: Value) -> (Self, std::sync::mpsc::Receiver<ControlResponse>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self { method: method.into(), params, reply: tx, state: Default::default() }, rx)
    }

    /// Claim the request for running; false when its sender already gave up on it.
    pub fn take(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.state.compare_exchange(PENDING, TAKEN, Ordering::SeqCst, Ordering::SeqCst).is_ok() || self.state.load(Ordering::SeqCst) == TAKEN
    }

    /// Give up on the request; false when the app has already started it (it will answer).
    pub fn abandon(state: &std::sync::atomic::AtomicU8) -> bool {
        use std::sync::atomic::Ordering;
        state.compare_exchange(PENDING, ABANDONED, Ordering::SeqCst, Ordering::SeqCst).is_ok() || state.load(Ordering::SeqCst) == ABANDONED
    }
}

/// Answer an unread request while the host is closing on device loss. Record Quit before
/// acknowledging it, so a reply cannot race the host's recovery decision.
pub fn answer_while_closing(req: ControlRequest, on_quit: impl FnOnce()) {
    if !req.take() {
        return;
    }
    let reply = if asks_to_quit(&req) {
        on_quit();
        success(Value::Null)
    } else {
        failure(format!("{}: not run: the window's GPU device was lost and LightCraft's window is closing", req.method))
    };
    let _ = req.reply.send(reply);
}

pub enum Outcome {
    Done(Value),
    /// Answered later, by whoever holds the request's `reply` (a task that is still running).
    Later,
    /// A capture was admitted: `target` pins the destination identity until the write.
    Screenshot {
        target: Option<lightcraft_engine::originals::WriteTarget>,
        headless: bool,
    },
    /// A synthetic-input request that must wait for a fresh layout and for its last event to be
    /// consumed before it is answered (see `LightcraftApp::admit_gesture`).
    Gesture {
        method: String,
        params: Value,
    },
}

/// A reply that says it worked: `result`.
pub(crate) fn success(v: Value) -> Value {
    json!({"ok": true, "result": v})
}
/// A reply that says it failed: `error`.
pub(crate) fn failure(e: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": e.to_string()})
}
fn ok(v: Value) -> Outcome {
    Outcome::Done(success(v))
}
fn err(e: impl std::fmt::Display) -> Outcome {
    Outcome::Done(failure(e))
}
fn wrap(r: Result<Value, String>) -> Outcome {
    match r {
        Ok(v) => ok(v),
        Err(e) => err(e),
    }
}

pub fn all_commands(app: &LightcraftApp) -> Value {
    let keymap = &app.ui.settings.keymap;
    let mut v: Vec<Value> = app
        .session
        .commands()
        .into_iter()
        .map(|c| {
            let mut v = serde_json::to_value(&c).unwrap_or_default();
            if let Some(o) = v.as_object_mut() {
                o.insert("shortcut".into(), json!(crate::shortcuts::shortcut_of(keymap, c.id)));
            }
            v
        })
        .collect();
    for (id, label, sc, menu) in crate::menus::ui_commands() {
        let sc = crate::shortcuts::binding(keymap, id, *sc);
        v.push(json!({"id": id, "label": label, "shortcut": sc, "menu": [menu], "enabled": crate::menus::ui_enabled(app, id), "ui": true}));
    }
    Value::Array(v)
}

fn rect_json(r: egui::Rect) -> Value {
    json!([r.left(), r.top(), r.width(), r.height()])
}

pub fn inspect(app: &LightcraftApp, ctx: &egui::Context) -> Value {
    let r = ctx.content_rect();
    // `perf.gpu` and `perf.gpuReason` from one look at a late render, so they agree (`ready` first: `in_use`
    // would wait for a device still being created)
    let gpu_in_use = lightcraft_engine::gpu::ready() && lightcraft_engine::gpu::in_use();
    let gpu_reason = lightcraft_engine::gpu::unavailable_reason();
    json!({
        "ui": serde_json::to_value(&app.ui).unwrap_or_default(),
        "window": [r.width(), r.height()],
        "pixelsPerPoint": ctx.pixels_per_point(),
        "canvasRect": app.canvas_rect.map(rect_json),
        "imageRect": app.image_rect.map(rect_json),
        "scroll": {"grid": app.grid_scroll, "filmstrip": app.film_scroll},
        "secondWindow": crate::panels::second::inspect(app),
        "active": app.session.active().map(|p| p.0),
        "selection": app.session.selection.ids.iter().map(|p| p.0).collect::<Vec<_>>(),
        "activeMask": app.session.active_mask,
        "widgetCount": app.widgets.len(),
        "localExpansion": crate::panels::left::local_expansion_status(app, ctx),
        "perf": {"viewFollowed": app.session.view_followed, "viewWorkedOut": app.session.view_worked_out, "viewKept": app.session.view_kept, "frameMs": app.perf.frame_ms, "logicMs": app.perf.logic_ms, "updateMs": app.perf.update_ms, "maxUpdateMs": app.perf.max_update_ms, "fps": app.perf.fps, "lastRenderMs": app.renderer.last_main_ms, "renderQueue": app.renderer.queued(), "rendersInFlight": app.renderer.in_flight(), "pendingSlots": app.renderer.pending_slots(), "mergeRunning": app.merge.busy(), "lastMerge": app.merge.last_result, "rendersDone": app.renderer.completed, "thumbTextures": app.renderer.thumb_textures(), "thumbsMade": app.renderer.thumbs_made, "variantTextures": app.renderer.variant_textures(), "gpu": (gpu_reason.is_none() && gpu_in_use).then(lightcraft_engine::gpu::adapter_name).flatten(), "gpuReason": gpu_reason, "gpuFallback": lightcraft_engine::gpu::last_fallback(), "gpuWindowDevice": lightcraft_engine::gpu::on_window_device(), "screenTextures": app.renderer.has_screen_textures(), "mainOnGpu": app.renderer.textures.get(&crate::render::Slot::Main).is_some_and(|t| t.native.is_some()), "loupeSteps": app.loupe_timing.to_json(), "previewCache": preview_cache_json(app)},
        "loupe": app.loupe_shown.map(|(p, src)| json!({
            "photo": p.0,
            "source": src,
            "pending": app.renderer.is_pending(crate::render::Slot::Main),
            // why its render failed (the loupe then shows a stand-in, or nothing, for good)
            "failed": app.renderer.failure_of(crate::render::Slot::Main, p),
            // zoomed past the whole-frame render: the window rendered at no more than 100 % (pixels of its frame)
            "region": app.region_view.map(|r| json!({"full": [r.full.0, r.full.1], "window": [r.window.x, r.window.y, r.window.w, r.window.h], "pending": app.renderer.is_pending(crate::render::Slot::Region)})),
            // …and the same for the Before side of a Before/After view
            "regionBefore": app.region_before_view.map(|r| json!({"full": [r.full.0, r.full.1], "window": [r.window.x, r.window.y, r.window.w, r.window.h], "pending": app.renderer.is_pending(crate::render::Slot::RegionBefore)})),
        })),
        "hoverPreview": app.hover_preview.as_ref().map(|h| h.label.clone()),
        "status": app.ui.status,
        "copied": app.copied,
        "clipboardPhoto": app.clipboard_photo,
        "notices": app.notices.iter().map(|n| &n.text).collect::<Vec<_>>(),
        // the heading (English key) of the notice on screen, the first in the queue unless a quit prompt
        // or the previous library's low-disk notice keeps it off screen
        "noticeHeading": crate::panels::notices::shown_notice(app).map(|n| n.heading),
        "quitPrompt": app.quit_prompt.as_ref().map(crate::QuitPrompt::text),
        // how hard the background face scan may work right now, and why it is judged so (see `panels::faces::scan_pace`)
        "faceScan": {"pace": app.caches.faces_pace, "focused": app.caches.faces_in_front, "pending": app.caches.faces_pending, "indexed": app.caches.faces_indexed},
        "unsaved": app.session.unsaved().map(|(n, e)| json!({"ops": n, "error": e})),
        "libraryProblem": app.library_problem.as_ref().map(crate::panels::library_problem::LibraryProblem::to_json),
        "scan": app.scan.as_ref().map(crate::import::ScanTask::status),
        "camera": app.camera.as_ref().map(crate::camera_import::CameraTask::inspect),
        "export": {"running": app.export.as_ref().map(crate::export_task::ExportTask::status), "queued": crate::export_task::waiting(app), "last": app.last_export_result},
        "import": app.import.as_ref().map(crate::import::ImportTask::status),
        "immich": immich_status(app),
        "immichImport": immich_import_status(app),
        "tasks": app.tasks.labels(),
        // every long-running task in flight and every task waiting in line (`activity.list`); the stack draws the running ones
        "activity": app.session.activity.list(),
        // commands waiting on a native file dialog shown off the UI thread (`pick`)
        "fileDialogs": app.pending_picks.iter().map(|p| p.command.clone()).collect::<Vec<_>>(),
        "memory": memory(app),
        // the agent link: its port or problem, the suite flag and the launcher's switch (Settings › AI Agents)
        "agents": agents_json(app),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn agents_json(app: &LightcraftApp) -> Value {
    app.agents.inspect()
}

#[cfg(target_arch = "wasm32")]
fn agents_json(_: &LightcraftApp) -> Value {
    Value::Null
}

/// Bytes held by the engine's and renderer's caches, including the thumbnail eviction threshold.
pub fn memory(app: &LightcraftApp) -> Value {
    let mut v = serde_json::to_value(app.session.memory_report()).unwrap_or_default();
    if let (Some(o), Value::Object(r)) = (v.as_object_mut(), app.renderer.memory()) {
        o.extend(r);
        o.insert("thumbnails".into(), app.renderer.thumbnail_memory());
    }
    v
}

/// The Immich dialog's workers (`ui.inspect` → `immich`); the browser build talks to no server.
#[cfg(not(target_arch = "wasm32"))]
fn immich_status(app: &LightcraftApp) -> Option<Value> {
    app.immich_task.as_ref().map(|t| t.status_for(&app.session))
}

#[cfg(target_arch = "wasm32")]
fn immich_status(_app: &LightcraftApp) -> Option<Value> {
    None
}

/// The engine's background `immich.import` job, whoever started it (`ui.inspect` →
/// `immichImport`), keyed by the `jobId` the command returned.
#[cfg(not(target_arch = "wasm32"))]
fn immich_import_status(app: &LightcraftApp) -> Option<Value> {
    app.session.immich_import.as_ref().map(|j| {
        json!({
            "id": j.id,
            "total": j.total,
            "done": j.done,
            "failed": j.failed,
            "cancelled": j.cancelled,
            "finished": j.finished,
        })
    })
}

#[cfg(target_arch = "wasm32")]
fn immich_import_status(_app: &LightcraftApp) -> Option<Value> {
    None
}

fn modifiers(p: &Value) -> egui::Modifiers {
    let b = |n: &str| p.get(n).and_then(Value::as_bool).unwrap_or(false);
    egui::Modifiers { alt: b("alt"), ctrl: b("ctrl"), shift: b("shift"), mac_cmd: b("cmd") && cfg!(target_os = "macos"), command: b("cmd") }
}

/// Parse a control-protocol key name into an egui key. `egui::Key::from_name` is tried first;
/// then lowercase aliases cover `return`/`enter`, `esc`/`escape`, `delete`/`backspace` (both
/// Backspace), arrow names, space/tab, and backslash, slash and square brackets.
fn key_from(name: &str) -> Option<egui::Key> {
    egui::Key::from_name(name).or(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => Some(egui::Key::Enter),
        "esc" | "escape" => Some(egui::Key::Escape),
        "delete" | "backspace" => Some(egui::Key::Backspace),
        "left" => Some(egui::Key::ArrowLeft),
        "right" => Some(egui::Key::ArrowRight),
        "up" => Some(egui::Key::ArrowUp),
        "down" => Some(egui::Key::ArrowDown),
        "space" => Some(egui::Key::Space),
        "tab" => Some(egui::Key::Tab),
        "\\" | "backslash" => Some(egui::Key::Backslash),
        "/" | "slash" => Some(egui::Key::Slash),
        "[" => Some(egui::Key::OpenBracket),
        "]" => Some(egui::Key::CloseBracket),
        _ => None,
    })
}

/// Most clicks one `ui.click`/`ui.clickWidget` request may inject. The control server is a
/// local automation surface, but a request must not be able to fill memory with synthetic events.
pub(crate) const MAX_CLICKS: u64 = 16;
/// Most pointer-move steps one `ui.drag`/`ui.dragWidget` request may inject.
pub(crate) const MAX_DRAG_STEPS: u64 = 1000;

/// What a widget gesture's synthetic events were aimed at when they were resolved. Delivery
/// rechecks this against the latest completed layout before the first event and again before every
/// press: a moved widget cancels the request instead of being retargeted.
#[derive(Clone, Debug)]
pub(crate) struct GestureTarget {
    pub id: String,
    /// The rect the request resolved against. An explicit `fx`/`fy` may place `at` outside it;
    /// delivery accepts that only while egui's actual clipped interaction rectangle still
    /// contains the point.
    pub rect: egui::Rect,
    /// The point the pointer events aim at.
    pub at: egui::Pos2,
    /// Whether the release must still find this widget. egui attributes a click on release while a
    /// drag may legitimately end outside the widget it started on, so only `ui.clickWidget` sets
    /// this.
    pub check_release: bool,
    /// Whether the first event must find the widget visible and topmost. A hover is not harmless
    /// when its point is clipped out of the widget or covered by a non-modal overlay: the
    /// documented contract refuses it rather than moving the pointer at a stale place.
    pub check_visible: bool,
}

/// The events queued for a resolved gesture, plus the widget target whose geometry must still hold
/// when the first event and each press are injected.
#[derive(Debug)]
pub(crate) struct GestureOutcome {
    pub result: Value,
    pub target: Option<GestureTarget>,
}

impl GestureOutcome {
    /// A gesture outcome that injected no widget-targeted events, so delivery has no geometry to
    /// re-check.
    fn done(result: Value) -> Self {
        Self { result, target: None }
    }
}

fn push_drag(app: &mut LightcraftApp, a: egui::Pos2, b: egui::Pos2, steps: u64, m: egui::Modifiers) {
    app.synthetic.push(egui::Event::PointerMoved(a));
    app.synthetic.push(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: m });
    for i in 1..=steps.max(1) {
        let t = i as f32 / steps.max(1) as f32;
        app.synthetic.push(egui::Event::PointerMoved(a + (b - a) * t));
    }
    app.synthetic.push(egui::Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: m });
}

/// The rectangle registered for automation id `id` in the latest completed pass. The last
/// registration wins, so a redrawn widget's current geometry is returned.
pub(crate) fn widget_rect(app: &LightcraftApp, id: &str) -> Option<egui::Rect> {
    app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The real egui widget that owns automation id `id` in the latest completed pass (the last
/// registration wins, as [`widget_rect`] does).
pub(crate) fn widget_hit(app: &LightcraftApp, id: &str) -> Option<crate::widgets::WidgetHit> {
    app.widget_hits.iter().rev().find(|(w, _)| w == id).map(|(_, hit)| *hit)
}

/// The part of the registered rect `rect` that egui's clipped interaction area of its widget still shows, in
/// screen coordinates: `None` when nothing of it shows (or there is no widget to ask).
fn visible_part(ctx: &egui::Context, hit: Option<crate::widgets::WidgetHit>, rect: egui::Rect) -> Option<egui::Rect> {
    let hit = hit?;
    let interact = ctx.layer_transform_to_global(hit.layer_id).map_or(hit.interact_rect, |to_global| to_global * hit.interact_rect);
    let seen = rect.intersect(interact);
    (seen.is_finite() && seen.is_positive()).then_some(seen)
}

/// Whether the registered automation rectangle still owns egui's pointer hit at `at`.
///
/// A registration records the egui id and layer of a hover probe (or of the widget's own
/// response), plus that response's clipped `interact_rect` in the same completed pass. This asks
/// egui for the current areas at the point and checks:
///
/// - the recorded clipped rectangle still contains the point (a widget scrolled out of its panel
///   has an empty interact rect even though its unclipped rect still contains the old point);
/// - the top-most interactable area at the point is the recorded layer; or
/// - the top-most area is the current modal layer and the recorded layer is below it. egui routes
///   every point below a modal to that modal, even outside the dialog window, so leaving the press
///   to egui is safe: the dialog consumes it or `clicked_backdrop` closes the dialog, and a
///   background widget cannot receive it. A non-modal overlay is not the modal layer, so it must
///   still match the target and is refused otherwise. The one exception is the explicitly
///   blocking library-problem/launch-list window: its dim also owns the modal layer, but a
///   background target is refused here rather than reported `ok:true` after the dim swallows the
///   press; only controls drawn in that window's own layer pass. Same-layer overlaps are invisible
///   to this area check; egui still delivers the press to whichever widget is top-most in that
///   layer.
///
/// `interact_rect` comes from the latest completed registry, not `Context::read_response`:
/// `raw_input_hook` runs before `begin_pass`, where `read_response` checks `this_pass` before
/// `prev_pass` and can therefore return the pass before the one that just published the registry.
/// This matters when clipping, scrolling or a viewport change alters the target without changing
/// its layer.
///
/// In pinned egui `6d518fc`, `Response::hovered` is deliberately false while any button is down
/// unless this is the clicked widget (`context.rs:1884-1886`, `interaction.rs:257-300`). A
/// hover-only probe cannot use it for a click release. `Response::contains_pointer` would survive
/// the press, but its hit-test snapshot is one frame behind the pointer move that precedes the
/// press (`context.rs:517-548` reads `prev_pass.widgets` at `begin_pass`). The recorded clipped rect
/// plus the current layer has no such lag.
///
/// This also avoids the old centre-of-an-interactive-rect heuristic: a registration may be a
/// sub-rect of its widget's interactive response (rating stars, date cells, a checkbox's box, a
/// profile card's star), so the interactive rect's centre need not lie in the registered rect.
/// Disabled controls keep working as a no-op: their own probe is enabled and the injected click
/// is ignored by egui, which is the documented `ui.clickWidget` semantics.
pub(crate) fn widget_target_visible(ctx: &egui::Context, hit: Option<crate::widgets::WidgetHit>, at: egui::Pos2) -> bool {
    let Some(hit) = hit else {
        // A hand-built registry entry (tests) or painted geometry has no egui widget to own a
        // press. Production widget registrations always record a probe or a real response.
        return false;
    };
    let interact_rect = ctx.layer_transform_to_global(hit.layer_id).map_or(hit.interact_rect, |to_global| to_global * hit.interact_rect);
    if !interact_rect.is_finite() || !interact_rect.contains(at) {
        return false;
    }
    let (top_modal, allows_interaction, above_modal) =
        ctx.memory(|memory| (memory.top_modal_layer(), memory.allows_interaction(hit.layer_id), memory.is_above_modal_layer(hit.layer_id)));
    if crate::panels::library_problem::refuses_control_target(top_modal, hit.layer_id) {
        return false;
    }
    let at_layer = ctx.layer_id_at(at);
    if at_layer == Some(hit.layer_id) {
        return allows_interaction;
    }
    top_modal == at_layer && !above_modal
}

/// Older hosts reject the option-specific methods before dispatch so they cannot silently ignore
/// file options, sample one point for a colour area or switch both clipping ends for one.
fn command_request(req: &ControlRequest) -> Result<(&str, Value), &'static str> {
    let p = &req.params;
    let id = p["command"].as_str().or_else(|| p["id"].as_str()).ok_or("missing `command`")?;
    let params = p.get("params").cloned().filter(|v| !v.is_null()).unwrap_or(json!({}));
    if req.method == "engine.executeWithTrash" && (id != "library.emptyRecentlyDeleted" || params["files"] != "trash") {
        return Err("expected library.emptyRecentlyDeleted with files set to trash");
    }
    if req.method == "engine.executeWithFileTypes" {
        match id {
            "library.importLightroom" | "file.importLightroom" if params.get("fileTypes").is_some() => {}
            "library.inspectLightroom" if params.get("typesOnly").is_some() => {}
            _ => return Err("expected a catalog import with fileTypes or an inspection with typesOnly"),
        }
    }
    if req.method == "engine.executeWithColorArea" {
        let corner = ["x2", "y2"].iter().any(|k| params.get(k).is_some_and(|v| !v.is_null()));
        if id != "mask.sampleColor" || !corner {
            return Err("expected mask.sampleColor with x2 or y2");
        }
    }
    if req.method == "engine.executeWithClippingEnd" && (id != "view.clipping" || params.get("which").is_none_or(Value::is_null)) {
        return Err("expected view.clipping with which");
    }
    Ok((id, params))
}

/// Whether a dialog confirmed over the control channel stays open: the import review, the rule editor and the
/// one-line prompts stay open on an error, as with their buttons.
fn dialog_stays_open<T>(app: &LightcraftApp, d: &crate::state::Dialog, r: &Result<T, String>) -> bool {
    (r.is_err()
        // (an album dialog or a prompt asked in another library closes: nothing makes it go through)
        && !crate::dialogs::asked_in_another_library(app, d)
        && !crate::dialogs::prompted_in_another_library(app, d)
        && (d.waits_for_path_copy()
            || matches!(
                d,
                crate::state::Dialog::Import { .. }
                    | crate::state::Dialog::SamModel { .. }
                    | crate::state::Dialog::SmartRules { .. }
                    | crate::state::Dialog::SaveEffect { .. }
                    | crate::state::Dialog::CaptureTime { .. }
                    | crate::state::Dialog::LensDatabase { .. }
                    // a report that can't be written or opened keeps what was typed (#1128 review)
                    | crate::state::Dialog::ReportBug { .. }
                    | crate::state::Dialog::TextPrompt { .. }
                    | crate::state::Dialog::PasteSettings { .. }
            )
            || keeps_photo_server_open(d)
            || crate::dialogs::shared_label_name(app, d).is_some()))
        || (r.is_ok() && crate::panels::dialogs::keeps_open(app, d))
        || (r.is_err() && crate::lightroom_destination::keeps_open_on_error(app, d))
}

/// Whether `d` is the Immich import, which stays open on an error; the browser build has none.
#[cfg(not(target_arch = "wasm32"))]
fn keeps_photo_server_open(d: &crate::state::Dialog) -> bool {
    matches!(d, crate::state::Dialog::Immich { .. })
}

#[cfg(target_arch = "wasm32")]
fn keeps_photo_server_open(_d: &crate::state::Dialog) -> bool {
    false
}

/// Legacy logo keys in `ui.set` (`showAppLogo` / `title_bar_logo_mode`) override the serialized
/// current `titleBarLogoMode` unless the patch also sets canonical `titleBarLogoMode`.
fn strip_stale_logo_mode_for_legacy_patch(merged: &mut Value, patch: &Value) {
    if let Some(patch_settings) = patch.get("settings").and_then(Value::as_object)
        && !patch_settings.contains_key("titleBarLogoMode")
        && (patch_settings.contains_key("title_bar_logo_mode") || patch_settings.contains_key("showAppLogo"))
        && let Some(merged_settings) = merged.get_mut("settings").and_then(Value::as_object_mut)
    {
        merged_settings.remove("titleBarLogoMode");
    }
}

/// Why `ui.set` refuses the UI state `u` it was asked for, if it does.
fn ui_set_refusal(app: &LightcraftApp, u: &crate::UiState, asked_for: &Value) -> Option<String> {
    if asked_for.get("clickZoom").is_some() && !crate::state::CLICK_ZOOMS.contains(&u.click_zoom) {
        return Some(format!("ui.set: clickZoom must be one of {:?}", crate::state::CLICK_ZOOMS));
    }
    if !u.lab_channels.contains(&true) {
        return Some("ui.set: keep at least one Lab channel visible".to_string());
    }
    // while the overlay colour in use is not a preset it is the custom colour, so another one asked for here would be lost
    // at the next preset pick (null and a preset-valued one are not refused: null clears it, and a preset-valued one is
    // left out of the custom entry)
    if asked_for.get("maskOverlayCustomColor").is_some_and(|c| !c.is_null())
        && let Some(custom) = u.mask_overlay_custom_color
        && !crate::panels::masking::OVERLAY_COLORS.contains(&custom)
        && !crate::panels::masking::OVERLAY_COLORS.contains(&u.mask_overlay_color)
        && custom != u.mask_overlay_color
    {
        return Some(
            "ui.set: maskOverlayCustomColor cannot differ from maskOverlayColor while that is not one of the five preset colours: it is the custom colour then"
                .to_string(),
        );
    }
    // the programs Edit In starts are the user's to choose, never a client's (#2551)
    let (now, asked) = (&app.ui.settings, &u.settings);
    if asked.external_editor != now.external_editor || asked.photocraft_path != now.photocraft_path {
        return Some(
            "ui.set: the programs Edit In starts (settings.externalEditor, settings.photocraftPath) are chosen in Settings → External Editing, not by a client"
                .to_string(),
        );
    }
    None
}

/// Engine commands that look at every photo's file or the other drives, wait for the GPU device (`app.gpu`) or for a
/// Photo Server, run on a worker thread and are answered when done, not by holding this thread: `None` when `id` is not one of them (or is asked in a way that runs inline).
fn on_worker(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, params: &Value, req: &ControlRequest) -> Option<Outcome> {
    if id == "library.missing" {
        // looks at every photo's file: on a worker thread, answered when it is done
        let started = crate::missing_sweep::ask(app, req.reply.clone());
        ctx.request_repaint();
        return Some(started);
    }
    if id == "library.findMissing"
        && !params.get("found").is_some_and(Value::is_array)
        && let Some(folder) = params.get("folder").and_then(Value::as_str)
    {
        // checks every photo's file and walks `folder`: on a worker thread, answered when it is done
        let started = crate::menus::find_missing_for_control(app, folder.to_string(), params, req.reply.clone());
        ctx.request_repaint();
        return Some(started);
    }
    if id == "library.findMissingOnOtherDrives" {
        // probes every drive and reads the files it finds: on a worker thread, answered when it is done
        let started = crate::menus::find_missing_on_other_drives_for_control(app, params, req.reply.clone());
        ctx.request_repaint();
        return Some(started);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(id, "library.inspectLightroom" | "library.importLightroom") && params.get("wait").and_then(Value::as_bool) == Some(true) {
        // the task runs on a worker: answered when it is done, not by holding this thread
        let started = crate::lightroom_import::ask(app, id, params, req.reply.clone());
        ctx.request_repaint();
        return Some(started);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id == "app.gpu" && params.get("wait").and_then(Value::as_bool) != Some(false) {
        // a device that is not there yet is waited for (up to 15 s) off this thread: the request is
        // answered when the wait ends, not by holding the window
        if let Some(on) = params.get("enabled").and_then(Value::as_bool) {
            lightcraft_engine::cmd::set_gpu_rendering(&app.session, on);
        }
        if lightcraft_engine::gpu::enabled() && !lightcraft_engine::gpu::ready() {
            lightcraft_engine::gpu::warm_up();
            let reply = req.reply.clone();
            let spawned = std::thread::Builder::new().name("lc-gpu-status".into()).spawn(move || {
                // (a caller that gave up has no one to send to)
                let _ = reply.send(success(lightcraft_engine::cmd::gpu_status(true)));
            });
            if spawned.is_ok() {
                return Some(Outcome::Later);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id.starts_with("immich.")
        && let Some(started) = crate::immich::ask(app, ctx, id, params, req.reply.clone())
    {
        // the server is waited for off this thread, and an import is answered when its run ends
        ctx.request_repaint();
        return Some(started);
    }
    if id == "library.findSimilar" {
        // reads every photo: on a worker thread, answered when it is done
        let started = crate::find_similar::ask(app, params, req.reply.clone());
        ctx.request_repaint();
        return Some(started);
    }
    if let Some(id) = ["folder.scanChanges", "folder.synchronize"].into_iter().find(|c| *c == id) {
        // walks the folder and reads the files the library doesn't know: on a worker thread, answered when it is done
        let started = crate::sync::ask(app, id, params, req.reply.clone());
        ctx.request_repaint();
        return Some(started);
    }
    None
}

/// Run the engine or UI command a request names, answering it at once or, for work that finishes on a worker
/// thread, when that work ends.
fn execute(app: &mut LightcraftApp, ctx: &egui::Context, req: &ControlRequest) -> Outcome {
    let (id, params) = match command_request(req) {
        Ok(command) => command,
        Err(why) => return err(why),
    };
    if let Err(why) = app.check_interaction(id, &params) {
        return wrap(Err(why.into()));
    }
    // these add files as they are asked, where the window's imports are refused where they start: an import and a
    // synchronize at once could add the same file
    if matches!(id, "library.import" | "library.autoImportScan")
        && let Err(why) = crate::import::busy_importing(app)
    {
        return err(why);
    }
    // a Photo Server import's batch is committed from whatever frame its worker finishes, and a window import closes
    // its undo step by length: started in the middle of one, its photos would be folded into that import's step
    if id == "immich.import" {
        if crate::import::running(app) {
            return err(crate::i18n::tr("An import is running"));
        }
        if let Err(why) = crate::import::busy_synchronizing(app) {
            return err(why);
        }
    }
    if let Some(started) = on_worker(app, ctx, id, &params, req) {
        return started;
    }
    if id == "photo.smartPreview" {
        let started = smart_preview_status(app, &params, req.reply.clone());
        ctx.request_repaint();
        return started;
    }
    // a Redo of Convert to DNG that must read the DNG again first is answered when the redo is done or refused,
    // not with `pending` before the catalog has changed (the task that checks the DNG takes the reply). So is an Undo
    // or Redo of Move Files to Trash, once its files have moved. Export with Previous to a saved folder is answered
    // when the folder has been checked, with what the export then gave or the error, and Open Original in Other Editor
    // once its files have been checked and the editor was started
    let later = matches!(id, "edit.undo" | "edit.redo" | "app.exportPrevious" | "photo.openOriginalInExternal");
    if later {
        app.tasks.reply_later = Some(req.reply.clone());
    }
    let r = app.run(id, params);
    ctx.request_repaint();
    if app.tasks.reply_later.take().is_none() && later && r.is_ok() {
        return Outcome::Later;
    }
    wrap(r)
}

/// `ui.dialog.confirm`: the open dialog's OK button.
fn confirm_dialog(app: &mut LightcraftApp, ctx: &egui::Context) -> Outcome {
    if crate::panels::trash_files::checking(app) {
        return err(crate::i18n::tr(crate::panels::trash_files::CHECKING));
    }
    match app.ui.dialog.take() {
        Some(mut d) => {
            let r = crate::dialogs::confirm_open_dialog(app, &mut d);
            // a refused one-line prompt says why on screen, as with its button, and so does an album dialog asked
            // in another library (it closes); a folder made says where
            match (&r, &d) {
                (Err(e), crate::state::Dialog::TextPrompt { .. }) => app.toast_error(ctx, e.clone()),
                (Err(e), _) if crate::dialogs::shared_label_name(app, &d).is_some() => app.toast_error(ctx, e.clone()),
                (Err(e), _) if crate::dialogs::asked_in_another_library(app, &d) => app.toast_error(ctx, e.clone()),
                (Ok(made), crate::state::Dialog::TextPrompt { .. }) => crate::dialogs::toast_created_folder(app, ctx, &d, made),
                _ => {}
            }
            if dialog_stays_open(app, &d, &r)
                // a refused paste that opened the model download offer leaves that offer in place
                && !(matches!(d, crate::state::Dialog::PasteSettings { .. }) && app.ui.dialog.is_some())
            {
                // `start_import` leaves the error line to its caller, and this handler holds the
                // dialog it is confirming: a successful retry clears it here, a refusal shows why.
                #[cfg(not(target_arch = "wasm32"))]
                if let crate::state::Dialog::Immich { opts } = &mut d {
                    opts.error = r.as_ref().err().cloned();
                }
                app.ui.dialog = Some(d);
            }
            wrap(r)
        }
        None => err("no dialog open"),
    }
}

/// `ui.dialog.cancel`: the open dialog's Cancel button.
fn cancel_dialog(app: &mut LightcraftApp, ctx: &egui::Context) -> Outcome {
    // closing the Immich dialog stops a running import first; an active one instead
    // takes the same cancellation path as its Cancel button, keeping completed downloads
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(app.ui.dialog, Some(crate::state::Dialog::Immich { .. })) {
        if crate::dialogs::cancel_immich_import(app) {
            ctx.request_repaint();
            return ok(Value::Null);
        }
        crate::immich::close(app);
    }
    if matches!(app.ui.dialog, Some(crate::state::Dialog::Import { .. })) {
        app.renderer.forget_imports();
        app.review_listed = None;
    }
    app.ui.dialog = None;
    ctx.request_repaint();
    ok(Value::Null)
}

/// The methods that run a command named in their params ([`execute`]).
fn runs_a_command(method: &str) -> bool {
    matches!(
        method,
        "engine.execute"
            | "ui.menu.invoke"
            | "command"
            | "engine.executeWithFileTypes"
            | "engine.executeWithTrash"
            | "engine.executeWithColorArea"
            | "engine.executeWithClippingEnd"
    )
}

/// Whether `req` asks LightCraft to quit, as [`handle`] would run it: the `app.quit` method, or the Quit
/// LightCraft command (`app.quit`) run like any other command.
pub(crate) fn asks_to_quit(req: &ControlRequest) -> bool {
    req.method == "app.quit" || (runs_a_command(&req.method) && command_request(req).is_ok_and(|(id, _)| id == "app.quit"))
}

/// Dispatch one control request: run engine commands, list menus/widgets, inspect state, queue
/// file drops and synthetic input, capture screenshots, or return an error for an unknown or
/// invalid request. Requests that need fresh widget geometry are queued as `Outcome` values.
pub fn handle(app: &mut LightcraftApp, ctx: &egui::Context, req: &ControlRequest) -> Outcome {
    let p = &req.params;
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    let f = |k: &str| p.get(k).and_then(Value::as_f64);
    match req.method.as_str() {
        method if runs_a_command(method) => execute(app, ctx, req),
        "engine.commands" => ok(all_commands(app)),
        "ui.menu.list" => ok(serde_json::to_value(crate::menus::menu_entries(app)).unwrap_or_default()),
        "ui.menu.tree" => {
            ok(Value::Array(crate::menubar::menu_bar(app).into_iter().map(|(title, items)| json!({"label": title, "children": items})).collect()))
        }
        "ui.inspect" => ok(inspect(app, ctx)),
        "ui.widgets" => {
            let filter = s("filter").unwrap_or("");
            ok(Value::Array(
                app.widgets.iter().filter(|(id, _)| id.contains(filter)).map(|(id, r)| json!({"id": id, "rect": rect_json(*r)})).collect(),
            ))
        }
        "ui.revealWidget" => {
            let Some(id) = s("id") else { return err("missing `id`") };
            match crate::panels::keyword_list::reveal(app, ctx, id) {
                Ok(()) => {
                    ctx.request_repaint();
                    ok(Value::Null)
                }
                Err(e) => err(e),
            }
        }
        "ui.dropFiles" => {
            // every entry must be a string: a script is not told `ok` for a part of what it sent
            let Some(paths) =
                p.get("paths").and_then(Value::as_array).and_then(|a| a.iter().map(|v| v.as_str().map(str::to_string)).collect::<Option<Vec<_>>>())
            else {
                return err("ui.dropFiles: paths must be an array of strings");
            };
            if p.get("hover").and_then(Value::as_bool).unwrap_or(false) {
                app.drop_hover = paths;
            } else {
                // the drag ends with the drop, as it does for the OS
                app.drop_hover.clear();
                app.drop_pending = paths;
            }
            ctx.request_repaint();
            ok(Value::Null)
        }
        "ui.clickWidget" | "ui.dragWidget" | "ui.hoverWidget" | "ui.move" | "ui.click" | "ui.drag" | "ui.pointer" | "ui.key" | "ui.text"
        | "ui.clipboard" | "ui.scroll" => {
            // Geometry and input events are resolved only after a fresh completed layout; the
            // reply waits until the UI has consumed the last event (plan §4.5).
            Outcome::Gesture { method: req.method.clone(), params: req.params.clone() }
        }
        "ui.zoom" => Outcome::Gesture { method: req.method.clone(), params: req.params.clone() },
        "ui.set" => {
            // an arrangement of the sidebar is checked, not made whole as a settings file's is
            let sidebar = match p.get("sidebar").map(crate::sidebar::SidebarLayout::parse).transpose() {
                Ok(s) => s,
                Err(e) => return err(e),
            };
            let mut v = serde_json::to_value(&app.ui).unwrap_or_default();
            lightcraft_develop::presets::deep_merge(&mut v, p);
            // a language named here is a choice: it ends the sync with the system's, unless the same request turns it on
            if p.get("language").is_some()
                && p.get("followSystemLanguage").is_none()
                && let Some(fields) = v.as_object_mut()
            {
                fields.remove("followSystemLanguage");
            }
            strip_stale_logo_mode_for_legacy_patch(&mut v, p);
            match serde_json::from_value::<crate::UiState>(v) {
                Ok(mut u) => {
                    u.settle_click_zoom(p);
                    u.resolve_language();
                    if let Some(refused) = ui_set_refusal(app, &u, p) {
                        return err(refused);
                    }
                    // a colour asked for alone keeps or replaces the custom one as the overlay command does
                    u.settle_overlay_custom_color(&app.ui, p.get("maskOverlayCustomColor").is_some());
                    if let Err(error) = u.fold_legacy_scope_key(p) {
                        return err(error);
                    }
                    if let Err(error) = crate::docking::set_widths(&mut u, p) {
                        return err(error);
                    }
                    if let Some(sidebar) = sidebar {
                        u.sidebar = sidebar;
                    }
                    // `collapsedSidebar`, as scripts from before `sidebar` set it: the folded sections
                    if let Some(ids) = p.get("collapsedSidebar").and_then(Value::as_array) {
                        use crate::sidebar::SidebarSection;
                        if p.get("sidebar").is_some() {
                            return err("ui.set: give `sidebar` or the older `collapsedSidebar`, not both".to_string());
                        }
                        if let Some(unknown) = ids.iter().find(|id| id.as_str().and_then(SidebarSection::from_id).is_none()) {
                            return err(format!("ui.set: `collapsedSidebar`: unknown section {unknown} ({})", SidebarSection::ids()));
                        }
                        for section in SidebarSection::ALL {
                            u.sidebar.set_collapsed(section, ids.iter().any(|id| id.as_str() == Some(section.id())));
                        }
                    }
                    u.collapsed_sidebar.clear();
                    if let Err(e) = crate::panels::histogram::prepare_change(app, u.histogram, u.histogram_mode) {
                        ctx.request_repaint();
                        return err(e);
                    }
                    if app.ui.crop_manual_open
                        && !u.crop_manual_open
                        && let Err(e) = app.finish_crop_manual_drag()
                    {
                        ctx.request_repaint();
                        return err(e);
                    }
                    u.toast = app.ui.toast.clone();
                    u.toast_over_dialogs = app.ui.toast_over_dialogs.clone();
                    // a failing save and the toast that tells of it with something else carry on across a ui.set
                    u.unsaved_seen = app.ui.unsaved_seen;
                    u.toast_once_saved = app.ui.toast_once_saved.clone();
                    u.kept_wb_toast = app.ui.kept_wb_toast.clone();
                    u.keep_second_compare(&app.ui);
                    u.metadata_failed_toast = app.ui.metadata_failed_toast.clone();
                    u.second_follow = app.ui.second_follow;
                    u.masks_hidden = app.ui.masks_hidden.clone();
                    u.mask_create_open = app.ui.mask_create_open;
                    // (an eyedropper armed by this request samples the mask's first Color Range, not an earlier pick's; one
                    // that another panel has put away keeps its target through a request that doesn't arm it)
                    u.color_range_target = app.ui.color_range_target.clone().filter(|_| app.ui.tool == "colorRange" || u.tool != "colorRange");
                    if app.ui.tool == "gradingPicker" {
                        u.grading_pick_target = app.ui.grading_pick_target;
                    }
                    u.cancel_stale_grading_pick(&app.session);
                    // the panel a tool panel took the place of, to put back when it closes, survives a ui.set
                    u.tool_return = app.ui.tool_return;
                    u.right_seen = app.ui.right_seen;
                    // (and what a panel toggle replaced, so pressing its key again still puts that back)
                    u.toggle_return = app.ui.toggle_return.clone();
                    u.right_shown_by_f8 = app.ui.right_shown_by_f8;
                    u.dialog = app.ui.dialog.clone();
                    u.status = app.ui.status.clone();
                    // (session state: "said once per session" must survive a ui.set)
                    u.legacy_sky_noticed = app.ui.legacy_sky_noticed;
                    u.legacy_subject_noticed = app.ui.legacy_subject_noticed;
                    // Lens lookups and the startup download check live only in the running session.
                    u.lens_download_checked = app.ui.lens_download_checked;
                    u.lens_refreshed = app.ui.lens_refreshed;
                    u.lens_lookup_ids = std::mem::take(&mut app.ui.lens_lookup_ids);
                    u.lens_lookup_committed_local = std::mem::take(&mut app.ui.lens_lookup_committed_local);
                    u.lens_replacement_ids = std::mem::take(&mut app.ui.lens_replacement_ids);
                    u.lens_lookup_library = app.ui.lens_lookup_library;
                    // the crop pan in progress or kept (runtime only, so a rebuild would drop it and
                    // the photo and frame would jump back)
                    u.crop_pan = app.ui.crop_pan;
                    u.crop_pan_norm = app.ui.crop_pan_norm;
                    u.crop_pan_rect = app.ui.crop_pan_rect;
                    u.crop_pan_photo = app.ui.crop_pan_photo;
                    // the crop a Straighten drag began with: the drag's next step does not begin it again
                    u.crop_angle_from = app.ui.crop_angle_from;
                    // a mask component's name being typed
                    u.renaming_component = app.ui.renaming_component.take();
                    u.dragging_control = app.ui.dragging_control.take();
                    u.dragging_interaction = app.ui.dragging_interaction.take();
                    u.mask_curve_drag = app.ui.mask_curve_drag.take();
                    if !u.keep_crop_aspect_state(&app.ui) {
                        // a Reset being previewed goes with the ratio it was made under
                        app.pending_crop_reset = None;
                    }
                    u.scope_region = app.ui.scope_region;
                    u.pixel_pins = std::mem::take(&mut app.ui.pixel_pins);
                    // the Map view's state that isn't saved (a copied position, Show Map approvals)
                    u.map.keep_unsaved(&app.ui.map);
                    let right_changed = u.right != app.ui.right;
                    crate::docking::cancel_replaced_gesture(app, u.docking.as_ref());
                    app.ui = u;
                    app.cancel_stale_spot_stroke();
                    // it may change what the views show; a hidden window needs a pass to tell
                    app.full_demand_stale = true;
                    app.end_stale_mask_preview();
                    // now, as after a command: the next request can act on the selection before a frame is drawn
                    let selected = crate::panels::compare::deselect_hidden(app);
                    if right_changed {
                        // noted now, as a command does: the next request may open a tool before a frame is drawn
                        app.ui.note_right();
                    }
                    crate::i18n::set_language(app.ui.language);
                    ctx.request_repaint();
                    match selected {
                        Ok(()) => ok(serde_json::to_value(&app.ui).unwrap_or_default()),
                        Err(e) => err(e),
                    }
                }
                Err(e) => err(e),
            }
        }
        "ui.dialog.confirm" => confirm_dialog(app, ctx),
        "ui.dialog.cancel" => cancel_dialog(app, ctx),
        "ui.resize" => {
            for name in ["width", "height"] {
                if p.get(name).is_some() && f(name).is_none() {
                    return err(format!("ui.resize: {name} must be a number"));
                }
            }
            let w = f("width").unwrap_or(1600.0) as f32;
            let h = f("height").unwrap_or(1000.0) as f32;
            let zoom = ctx.zoom_factor();
            let native_scale = ctx.input(|i| i.viewport().native_pixels_per_point).unwrap_or_else(|| ctx.pixels_per_point() / zoom);
            if let Err(e) = crate::headless::resized_viewport([w, h], native_scale, zoom) {
                return err(e);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
            ok(Value::Null)
        }
        "ui.zoomFactor" => match f("factor") {
            // egui's interface scale (its keyboard shortcuts are off: Cmd+= / Cmd+- zoom the photo)
            Some(factor) if factor.is_finite() && (0.5..=3.0).contains(&factor) => {
                ctx.set_zoom_factor(factor as f32);
                ok(Value::Null)
            }
            _ => err("ui.zoomFactor: factor must be a number from 0.5 to 3"),
        },
        "ui.screenshot" => {
            // Never over a photo's original, and pin the destination identity now: the write
            // revalidates it after the (possibly lengthy) capture and never replaces a path that
            // was absent at admission but appeared meanwhile.
            let target = match s("path") {
                Some(path) => match app.session.pin_write_target(path) {
                    Ok(t) => Some(t),
                    Err(e) => return err(e),
                },
                None => None,
            };
            ctx.request_repaint();
            Outcome::Screenshot { target, headless: p.get("headless").and_then(Value::as_bool).unwrap_or(false) }
        }
        "ui.render" => {
            let id = match p.get("id").filter(|v| !v.is_null()) {
                Some(v) => match v.as_u64() {
                    Some(n) => Some(lightcraft_catalog::PhotoId(n)),
                    None => return err("`id` must be a photo id (a whole number)"),
                },
                None => app.session.active(),
            };
            let Some(id) = id else { return err("no photo") };
            if let Some(Err(e)) = s("path").map(|path| app.session.check_write_target(path)) {
                return err(e);
            }
            let size = p.get("size").and_then(Value::as_u64).unwrap_or(1600) as usize;
            match app.session.render_now(id, size, size) {
                Ok(r) => match (s("path"), app.services.png.as_ref()) {
                    (Some(path), Some(png)) => {
                        let bytes = png(&r.image);
                        match app.services.write.as_mut() {
                            Some(w) => wrap(w(path, &bytes).map(|_| json!({"path": path, "width": r.image.width, "height": r.image.height}))),
                            None => err("no writer"),
                        }
                    }
                    _ => ok(json!({"width": r.image.width, "height": r.image.height, "histogram": r.histogram})),
                },
                Err(e) => err(e),
            }
        }
        "app.quit" => {
            app.close_to_quit(ctx);
            ok(Value::Null)
        }
        other => err(format!("unknown method `{other}`")),
    }
}

/// Shown when an export has nowhere to go (no folder typed or chosen, and no home folder to default to).
pub const NO_EXPORT_FOLDER: &str = "Choose an export folder first.";

/// Default export folder: `LightCraft Exports` in the user's Pictures folder, the one the desktop
/// names (`lightcraft_engine::library::pictures_folder`; issue #6044), found from `HOME` on Windows
/// when `USERPROFILE` isn't set. Empty only when there is neither a Pictures folder nor a home
/// folder: the export then asks for a folder ([`NO_EXPORT_FOLDER`]) instead of writing anywhere.
pub fn default_export_dir() -> String {
    lightcraft_engine::library::pictures_folder().map(|p| p.join("LightCraft Exports").to_string_lossy().into_owned()).unwrap_or_default()
}

/// The selection in export order, used for both immediate and deferred exports.
pub(crate) fn export_selection(app: &mut LightcraftApp) -> Vec<lightcraft_catalog::PhotoId> {
    if app.session.selection.ids.is_empty() {
        return app.session.active().into_iter().collect();
    }
    // Batch order (and `{seq}`) follows the grid order.
    let sel: std::collections::HashSet<_> = app.session.selection.ids.iter().copied().collect();
    let mut ids: Vec<_> = app.session.visible().iter().copied().filter(|id| sel.contains(id)).collect();
    let shown: std::collections::HashSet<_> = ids.iter().copied().collect();
    ids.extend(app.session.selection.ids.iter().filter(|id| !shown.contains(id)));
    ids
}

/// Export `ids` here and now, on this thread. As in the background and in a headless export, a photo of a batch that fails
/// is an error in the results and the rest is still exported; a single photo's error, or that of a batch where every photo
/// failed, is the export's (issue #6736).
fn export_here(
    app: &mut LightcraftApp,
    ids: &[lightcraft_catalog::PhotoId],
    opts: &lightcraft_engine::export::ExportOptions,
    to: &lightcraft_engine::export::Destination,
) -> Result<(Vec<Value>, Option<String>), String> {
    use lightcraft_engine::export::{Disk, PublishedBatch, all_failed, prepare_batch, run_batch_with_history};
    let write = app.services.write.as_mut().ok_or("no writer")?;
    let disk = Disk { publish_new: app.services.publish_new, ..Disk::native() };
    let items = prepare_batch(&mut app.session, ids, opts)?;
    let single = items.len() == 1;
    let PublishedBatch { files, history, .. } =
        run_batch_with_history(items, opts, to, &mut |path, bytes| write(path, bytes), disk, single, &mut |_, _| true);
    let not_saved = app.session.record_history_exports(history).err().map(|e| e.to_string());
    if let Some(error) = &not_saved {
        log::warn!("export: the History boundaries of the written files were not saved: {error}");
    }
    let files = files?;
    all_failed(&files).map_or(Ok((files, not_saved)), Err)
}

/// Export the selected photos (UI command `app.export`). Params: see
/// [`lightcraft_engine::export::ExportOptions::from_json`], plus `dir` (output folder) or `path`
/// (exact output file, single photo), `ids` (default: the selection, else the active photo).
pub fn export_active(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use lightcraft_engine::export::{Destination, ExportOptions};
    let p = &app.session.export_params(p)?;
    // the format follows `path` (JPEG when it names none), and `bitDepth` is checked against it
    let opts = ExportOptions::from_params(p).map_err(|e| e.to_string())?;
    let ids: Vec<_> = match p.get("ids").filter(|v| !v.is_null()) {
        // `ids` that aren't photo ids are an error, not "export the selection"
        Some(v) => v
            .as_array()
            .ok_or("app.export: `ids` must be a list of photo ids")?
            .iter()
            .map(|v| v.as_u64().map(lightcraft_catalog::PhotoId).ok_or("app.export: `ids` must be photo ids (whole numbers)"))
            .collect::<Result<_, _>>()?,
        None => export_selection(app),
    };
    if ids.is_empty() {
        return Err("no photo selected".into());
    }
    // An exact output file needs no folder. A folder given but left blank (the Export dialog's Folder
    // field cleared) is an error, like Lightroom refusing to export to an unspecified folder, rather
    // than a silent write into the working directory. No folder at all (e.g. File → Export with
    // Preset): the last export's, else the default. "Same folder as original photo" needs none:
    // each photo goes to its own folder.
    let exact = p.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string);
    let dir = match p.get("dir").and_then(Value::as_str) {
        Some(d) => d.trim().to_string(),
        None => {
            let last_dir =
                app.session.last_export.as_ref().and_then(|l| l.get("dir")).and_then(Value::as_str).map(str::trim).filter(|d| !d.is_empty());
            last_dir.map(str::to_string).unwrap_or_else(default_export_dir)
        }
    };
    let own_folders = opts.destination_mode == lightcraft_engine::export::DestinationMode::SameAsOriginal;
    if dir.is_empty() && exact.is_none() && !own_folders {
        return Err(NO_EXPORT_FOLDER.into());
    }
    let to = Destination { dir: dir.clone(), exact };
    to.validate_count(ids.len())?;
    let background = p.get("background").and_then(Value::as_bool).unwrap_or(false) && app.services.write_shared.is_some();
    // Add to Apple Photos: refused here, before anything is written, when it can't be done. An export that
    // waits behind a running one reserves Photos when it starts (the running one may hold it; issue #2965), and
    // is refused now only for what it could never do.
    let after = if background && crate::export_task::exports_waiting_or_running(app) {
        app.session.check_after_export(&opts)?;
        None
    } else {
        Some(app.session.after_export(&opts)?)
    };
    // `{album}` in the subfolder that comes out empty: in the result, and in what the background export says when
    // it ends (the Export dialog, Export with Previous, Export with Preset)
    let warning = lightcraft_engine::export::subfolder_album_warning_for(&app.session, &opts, &to, &ids);
    let mut out = if background {
        crate::export_task::check_room(app)?;
        let items = lightcraft_engine::export::prepare_batch(&mut app.session, &ids, &opts)?;
        crate::export_task::start(app, items, opts, to, after, warning.clone())?
    } else {
        let after = match after {
            Some(after) => after,
            None => app.session.after_export(&opts)?,
        };
        let (files, not_saved) = export_here(app, &ids, &opts, &to)?;
        let mut out = json!({"files": files, "counts": lightcraft_engine::export::counts(&files)});
        if let Some(error) = not_saved {
            out["notSaved"] = json!(error);
        }
        // Photos may take minutes (and waits for the permission prompt): in the desktop app on a
        // worker, never on this (UI) thread; the app announces the outcome and
        // `export.photosImports` reports it. A window-less run (snapshot scripts) waits.
        if let Some(photos) = after.finish(&app.session, &files) {
            out["applePhotos"] = photos;
        }
        out
    };
    if let Some(w) = warning {
        out["warning"] = json!(w);
    }
    // remember for Export with Previous (and to prefill the dialog)
    let mut last = p.clone();
    if let Some(o) = last.as_object_mut() {
        o.remove("ids");
        o.remove("path");
        o.insert("dir".into(), json!(dir));
    }
    app.session.last_export = Some(last);
    let _ = app.session.save_prefs();
    Ok(out)
}

/// The largest coordinate or offset a gesture takes, in points (far past any screen).
const MAX_GESTURE_NUMBER: f64 = 1e6;

/// Every number of a gesture's parameters (and of `ui.pointer`'s events) is finite and within
/// ±[`MAX_GESTURE_NUMBER`]. A larger one turns into an infinite or NaN `f32` position or scroll
/// delta: egui asserts on NaN positions, and a release build would hand them to every widget.
/// `count` and `steps` are clamped where they are read instead, and `ui.zoom`'s `factor` (a
/// multiplier, not a position) is checked and clamped by its own branch. Checked when a request
/// is admitted and again here, for callers that resolve a gesture directly.
pub(crate) fn check_gesture_numbers(method: &str, p: &Value) -> Result<(), String> {
    fn check(method: &str, key: &str, v: &Value) -> Result<(), String> {
        match v {
            Value::Number(n) if !matches!(key, "count" | "steps" | "factor") => match n.as_f64() {
                Some(x) if x.abs() <= MAX_GESTURE_NUMBER => Ok(()),
                _ => Err(format!("{method}: `{key}` must be a number between -1000000 and 1000000")),
            },
            Value::Array(a) => a.iter().try_for_each(|v| check(method, key, v)),
            Value::Object(o) => o.iter().try_for_each(|(k, v)| check(method, k, v)),
            _ => Ok(()),
        }
    }
    check(method, "", p)
}

/// Owned focus/barrier facts from the request's own body; one clipboard eligibility engine.
#[derive(Clone, Copy)]
pub(crate) struct ClipboardFacts {
    barrier: Option<&'static str>,
    focused: bool,
    /// The focus is on a field naming a program Edit In starts: no paste from the system
    /// clipboard goes there, since the host's answer would pass for the user's own (#2551).
    program: bool,
}
impl ClipboardFacts {
    pub(crate) fn capture(app: &LightcraftApp, ctx: &egui::Context) -> Self {
        let barrier = if crate::panels::notices::blocks_input(app) {
            Some("a modal prompt")
        } else if crate::panels::library_problem::blocks_dialog_input(app) {
            Some("the blocking library window")
        } else {
            None
        };
        Self { barrier, focused: ctx.text_edit_focused(), program: crate::dialogs::settings::program_field_focused(ctx) }
    }
    fn check(self) -> Result<(), String> {
        if let Some(barrier) = self.barrier {
            return Err(format!("ui.clipboard: {barrier} is blocking background input"));
        }
        if !self.focused {
            return Err("ui.clipboard: no text field has the focus (click one first)".into());
        }
        Ok(())
    }
    pub(crate) fn append_paste(
        self,
        output: &mut egui::FullOutput,
        owner: egui::ViewportId,
        claim: &std::sync::atomic::AtomicU8,
        eligible: bool,
    ) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        // State is an output fact, NOT identity: 0 unclaimed, 1 claimed/no paste, 2 appended.
        if claim.compare_exchange(0, 1, SeqCst, SeqCst).is_err() {
            return claim.load(SeqCst) == 2;
        }
        if !eligible {
            return false;
        }
        if self.check().is_err() || self.program {
            return false;
        }
        let Some(viewport) = output.viewport_output.get_mut(&owner) else { return false };
        viewport.commands.push(egui::ViewportCommand::RequestPaste);
        claim.store(2, SeqCst);
        true
    }
}
#[derive(Clone, Copy)]
pub(crate) enum PasteDispatch {
    Context,
    /// Witness for this exact pending request, never inferred from output kind/count.
    OwnOutput(bool),
}

/// Resolve one queued synthetic-input control request against the **current** layout.
///
/// Called by the app only after a completed UI pass newer than admission (plan §4.5). Widget rects
/// and the image rect therefore come from that pass; nothing is retargeted. A successful return
/// has pushed the events onto `app.synthetic`; the app answers the request once the UI consumed
/// them.
pub(crate) fn gesture_events(app: &mut LightcraftApp, ctx: &egui::Context, method: &str, p: &Value) -> Result<GestureOutcome, String> {
    let clipboard = ClipboardFacts::capture(app, ctx);
    gesture_events_at(app, ctx, method, p, clipboard, PasteDispatch::Context)
}

pub(crate) fn gesture_events_at(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    method: &str,
    p: &Value,
    clipboard: ClipboardFacts,
    paste: PasteDispatch,
) -> Result<GestureOutcome, String> {
    check_gesture_numbers(method, p)?;
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    let f = |k: &str| p.get(k).and_then(Value::as_f64);
    match method {
        "ui.clickWidget" | "ui.dragWidget" | "ui.hoverWidget" => {
            let Some(id) = s("id") else { return Err("missing `id`".into()) };
            let Some(r) = widget_rect(app, id) else { return Err(format!("no widget `{id}` on screen (see ui.widgets)")) };
            let m = modifiers(p);
            let (fx, fy) = (f("fx").unwrap_or(0.5), f("fy").unwrap_or(0.5));
            let mut at = egui::pos2(r.left() + r.width() * fx as f32, r.top() + r.height() * fy as f32);
            // With no point asked for, aim at the middle of the part a person can see: a row wider than its
            // scrolled panel, or a control half under the edge of its pane, still takes a click there.
            if f("fx").is_none()
                && f("fy").is_none()
                && let Some(seen) = visible_part(ctx, widget_hit(app, id), r)
                && !seen.contains(at)
            {
                at = seen.center();
            }
            if !fx.is_finite() || !fy.is_finite() || !at.is_finite() {
                return Err(format!("{method}: fx and fy must resolve to a finite point"));
            }
            let hover = method == "ui.hoverWidget";
            if hover && !widget_target_visible(ctx, widget_hit(app, id), at) {
                return Err(format!("ui.hoverWidget: widget `{id}` has no visible interaction area at the requested point"));
            }
            if hover {
                app.synthetic.push(egui::Event::PointerMoved(at));
            } else if method == "ui.clickWidget" {
                let n = p.get("count").and_then(Value::as_u64).unwrap_or(1).min(MAX_CLICKS);
                let button = if s("button") == Some("right") { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
                app.synthetic.push(egui::Event::PointerMoved(at));
                for _ in 0..n {
                    app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: true, modifiers: m });
                    app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: false, modifiers: m });
                }
            } else {
                let to = egui::pos2(
                    f("toX").map(|v| v as f32).unwrap_or(at.x + f("dx").unwrap_or(0.0) as f32),
                    f("toY").map(|v| v as f32).unwrap_or(at.y + f("dy").unwrap_or(0.0) as f32),
                );
                push_drag(app, at, to, p.get("steps").and_then(Value::as_u64).unwrap_or(10).min(MAX_DRAG_STEPS), m);
            }
            ctx.request_repaint();
            Ok(GestureOutcome {
                result: json!({"rect": rect_json(r)}),
                target: Some(GestureTarget { id: id.to_string(), rect: r, at, check_release: method == "ui.clickWidget", check_visible: hover }),
            })
        }
        "ui.move" => {
            app.synthetic.push(egui::Event::PointerMoved(egui::pos2(f("x").unwrap_or(0.0) as f32, f("y").unwrap_or(0.0) as f32)));
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        "ui.click" | "ui.drag" => {
            let a = egui::pos2(f("x").unwrap_or(0.0) as f32, f("y").unwrap_or(0.0) as f32);
            let m = modifiers(p);
            let button = if s("button") == Some("right") { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
            if method == "ui.drag" {
                let b = egui::pos2(f("toX").unwrap_or(0.0) as f32, f("toY").unwrap_or(0.0) as f32);
                push_drag(app, a, b, p.get("steps").and_then(Value::as_u64).unwrap_or(10).min(MAX_DRAG_STEPS), m);
            } else {
                app.synthetic.push(egui::Event::PointerMoved(a));
                for _ in 0..p.get("count").and_then(Value::as_u64).unwrap_or(1).min(MAX_CLICKS) {
                    app.synthetic.push(egui::Event::PointerButton { pos: a, button, pressed: true, modifiers: m });
                    app.synthetic.push(egui::Event::PointerButton { pos: a, button, pressed: false, modifiers: m });
                }
            }
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        "ui.pointer" => {
            let Some(img) = app.image_rect else { return Err("no image on screen (switch to Detail view)".into()) };
            let Some(events) = p.get("events").and_then(Value::as_array) else { return Err("missing `events`".into()) };
            let m = modifiers(p);
            for e in events {
                let x = e.get("x").and_then(Value::as_f64).unwrap_or(0.5) as f32;
                let y = e.get("y").and_then(Value::as_f64).unwrap_or(0.5) as f32;
                let pos = egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
                match e.get("kind").and_then(Value::as_str).unwrap_or("move") {
                    "down" => {
                        app.synthetic.push(egui::Event::PointerMoved(pos));
                        app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: m });
                    }
                    "up" => {
                        app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: m })
                    }
                    _ => app.synthetic.push(egui::Event::PointerMoved(pos)),
                }
            }
            ctx.request_repaint();
            Ok(GestureOutcome::done(json!({"events": events.len()})))
        }
        "ui.key" => {
            let Some(k) = s("key").and_then(key_from) else { return Err("unknown or missing `key`".into()) };
            let m = modifiers(p);
            // {action?: "press" | "down" | "up"}: down … up holds the key across other input (Space
            // held over a drag); a press is both in one frame
            let (down, up) = match s("action").unwrap_or("press") {
                "press" => (true, true),
                "down" => (true, false),
                "up" => (false, true),
                other => return Err(format!("ui.key: action {other:?} (press, down or up)")),
            };
            for pressed in [down.then_some(true), up.then_some(false)].into_iter().flatten() {
                // egui overwrites `repeat` from its keys_down set: a first down is not a repeat,
                // later downs while the key is held are (see egui InputState::begin_pass).
                app.synthetic.push(egui::Event::Key { key: k, physical_key: None, pressed, repeat: false, modifiers: m });
            }
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        "ui.text" => {
            let Some(text) = s("text") else { return Err("ui.text: `text` must be a string".into()) };
            app.synthetic.push(egui::Event::Text(text.to_string()));
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        "ui.clipboard" => {
            // RequestPaste is a viewport command, not an event: the prompt/library input barrier
            // cannot inspect it after the fact. Refuse the command while either barrier owns input,
            // including a window created after this pass began resolving the gesture. Without
            // `text` this only queues RequestPaste in egui; it is not a host-dispatch or delivery
            // acknowledgement. egui 0.37 documents RequestPaste as asking the host to paste into
            // the focused text edit, with no completion or correlation id. egui-winit emits a later
            // Event::Paste only for non-empty text (or a PasteImage fallback; Wayland reads finish
            // later), so a barrier created after the request can drop that later event; the reply
            // below cannot promise dispatch or delivery. With `text`, the synthetic
            // Event::Paste is filtered and canceled like other injected input.
            // The exact request's successful own-output witness already passed this one eligibility engine.
            if p.get("text").is_some_and(|text| !text.is_string()) {
                return Err("ui.clipboard: `text` must be a string".into());
            }
            if !(matches!(paste, PasteDispatch::OwnOutput(true)) && s("action") == Some("paste") && s("text").is_none()) {
                clipboard.check()?;
            }
            match s("action") {
                Some("cut") => app.synthetic.push(egui::Event::Cut),
                Some("copy") => app.synthetic.push(egui::Event::Copy),
                Some("paste") => match s("text") {
                    Some(text) => app.synthetic.push(egui::Event::Paste(text.to_string())),
                    // the host's answer would pass for the user's own paste: never into the
                    // programs Edit In starts (#2551)
                    None if clipboard.program => {
                        return Err(
                            "ui.clipboard: no paste from the system clipboard into the programs Edit In starts: the user chooses those in Settings → External Editing".into(),
                        );
                    }
                    None => {
                        match paste {
                            PasteDispatch::Context => ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste),
                            PasteDispatch::OwnOutput(true) => {}
                            PasteDispatch::OwnOutput(false) => return Err("ui.clipboard: its own paste output is unavailable".into()),
                        }
                        // the user's click may move the focus into one of those before the host's answer comes
                        app.client_pastes_asked = app.client_pastes_asked.saturating_add(1);
                    }
                },
                _ => return Err("ui.clipboard: `action` is cut, copy or paste".into()),
            }
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        "ui.scroll" => {
            // Omitted keys keep the pre-0.37 request meaning; all other values are validated
            // before anything is queued.
            let source = match s("source") {
                None | Some("unknown") => egui::MouseWheelSource::Unknown,
                Some("wheel") => egui::MouseWheelSource::Wheel,
                Some("trackpad") => egui::MouseWheelSource::Trackpad,
                Some("momentum") => egui::MouseWheelSource::Momentum,
                Some(other) => return Err(format!("ui.scroll: `source` is wheel, trackpad, momentum or unknown, not {other:?}")),
            };
            let unit = match s("unit") {
                None | Some("point") => egui::MouseWheelUnit::Point,
                Some("line") => egui::MouseWheelUnit::Line,
                Some("page") => egui::MouseWheelUnit::Page,
                Some(other) => return Err(format!("ui.scroll: `unit` is point, line or page, not {other:?}")),
            };
            let phase = match s("phase") {
                None | Some("move") => egui::TouchPhase::Move,
                Some("start") => egui::TouchPhase::Start,
                Some("end") => egui::TouchPhase::End,
                Some("cancel") => egui::TouchPhase::Cancel,
                Some(other) => return Err(format!("ui.scroll: `phase` is start, move, end or cancel, not {other:?}")),
            };
            app.synthetic.push(egui::Event::MouseWheel {
                unit,
                delta: egui::vec2(f("dx").unwrap_or(0.0) as f32, f("dy").unwrap_or(0.0) as f32),
                phase,
                source,
                modifiers: modifiers(p),
            });
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        "ui.zoom" => {
            let Some(factor) = f("factor").map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0) else {
                return Err("ui.zoom: factor must be a finite positive number (1 = unchanged)".into());
            };
            app.synthetic.push(egui::Event::Zoom(factor));
            ctx.request_repaint();
            Ok(GestureOutcome::done(Value::Null))
        }
        other => Err(format!("not a synthetic-input gesture: `{other}`")),
    }
}

/// Encode `image` as PNG and write it to the capture's pinned target, returning the control
/// protocol's JSON result. The destination is revalidated before encoding; a new path is written
/// with create-new semantics (never replacing a file that appeared), and a missing encoder or
/// writer is an error. `None` only reports the image size without writing.
pub fn save_screenshot(app: &mut LightcraftApp, image: &egui::ColorImage, target: Option<&lightcraft_engine::originals::WriteTarget>) -> Value {
    let [w, h] = image.size;
    let Some(target) = target else {
        return json!({"ok": true, "result": {"width": w, "height": h}});
    };
    // Re-check the pinned destination immediately before encoding/writing. This is the point the
    // asynchronous renderer callback and the CPU fallback share.
    if let Err(error) = app.session.revalidate_write_target(target) {
        return json!({"ok": false, "error": error});
    }
    // Rgba8's buffer is the only extra full-image allocation while encoding (the PNG bytes are
    // the second transient; see MAX_SHOT_WORKING_SET_BYTES in `lib.rs`). Building it straight from
    // the `Color32` pixels avoids the former flat `Vec<u8>` copy of the same image.
    let Some(img) = lightcraft_raster::Rgba8::from_pixels(w, h, image.pixels.iter().map(|c| c.to_array())) else {
        return json!({"ok": false, "error": "bad screenshot buffer"});
    };
    let Some(png) = app.services.png.as_ref() else { return json!({"ok": false, "error": "no encoder"}) };
    let bytes = png(&img);
    let path = target.path();
    if target.was_absent() {
        // Publish a complete temp file with create-new semantics: a file that appeared after the
        // revalidation above is never replaced. Without this writer the capture fails closed.
        let Some(writer) = app.services.write_new.as_mut() else {
            return json!({"ok": false, "error": format!("{path}: no create-new writer configured for a new screenshot path")});
        };
        match writer(path, &bytes) {
            Ok(()) => json!({"ok": true, "result": {"path": path, "width": w, "height": h}}),
            Err(e) => json!({"ok": false, "error": e}),
        }
    } else {
        match app.services.write.as_mut() {
            Some(wr) => match wr(path, &bytes) {
                Ok(()) => json!({"ok": true, "result": {"path": path, "width": w, "height": h}}),
                Err(e) => json!({"ok": false, "error": e}),
            },
            None => json!({"ok": false, "error": "no writer configured"}),
        }
    }
}

/// The preview cache's numbers for `ui.inspect` → `perf.previewCache`: what memory holds, and the
/// disk cache's hits, misses and writes this session (notes 47 and 48: are built previews used?).
fn preview_cache_json(app: &crate::LightcraftApp) -> serde_json::Value {
    use std::sync::atomic::Ordering;
    let (entries, bytes) = app.session.media.rendered.mem_usage();
    let disk = app.session.media.rendered.disk();
    serde_json::json!({
        "memEntries": entries,
        "memBytes": bytes,
        "diskHits": disk.map(|d| d.hits.load(Ordering::Relaxed)),
        "diskMisses": disk.map(|d| d.misses.load(Ordering::Relaxed)),
        "diskWrites": disk.map(|d| d.writes.load(Ordering::Relaxed)),
        "diskBudget": disk.map(|d| d.budget()),
        "loupeEdge": app.session.loupe_edge,
    })
}

#[test]
fn ui_set_preserves_lens_lookup_runtime_state() {
    use lightcraft_catalog::PhotoId;

    let ctx = egui::Context::default();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    let library = app.session.library_generation();
    app.ui.lens_lookup_queue(library).push(PhotoId(1));
    app.ui.lens_lookup_committed_local.insert(PhotoId(2));
    app.ui.lens_replacement_ids.push(PhotoId(3));
    app.ui.lens_refreshed = Some((library, 4, 5));
    app.ui.lens_download_checked = true;

    let (req, _) = ControlRequest::new(
        "ui.set",
        json!({
            "showClipping": true,
            "lensDownloadChecked": false,
            "lensRefreshed": null,
            "lensLookupIds": [],
            "lensLookupCommittedLocal": [],
            "lensReplacementIds": [],
            "lensLookupLibrary": null,
        }),
    );
    let Outcome::Done(reply) = handle(&mut app, &ctx, &req) else { panic!("expected a reply") };
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(app.ui.show_clipping.any());
    assert!(app.ui.lens_download_checked);
    assert_eq!(app.ui.lens_refreshed, Some((library, 4, 5)));
    assert_eq!(app.ui.lens_lookup_library, Some(library));
    assert_eq!(app.ui.lens_lookup_ids, [PhotoId(1)]);
    assert_eq!(app.ui.lens_lookup_committed_local, std::collections::HashSet::from([PhotoId(2)]));
    assert_eq!(app.ui.lens_replacement_ids, [PhotoId(3)]);
    for key in req.params.as_object().unwrap().keys().filter(|key| key.starts_with("lens")) {
        assert!(reply["result"].get(key).is_none(), "serialized runtime field {key}");
    }
}

#[test]
fn ui_set_preserves_the_save_toast_state() {
    let ctx = egui::Context::default();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    app.ui.unsaved_seen = true;
    app.ui.toast_once_saved = Some(("both".to_string(), "the rest".to_string()));

    let (req, _) = ControlRequest::new("ui.set", json!({ "leftPanel": true }));
    let Outcome::Done(reply) = handle(&mut app, &ctx, &req) else { panic!("expected a reply") };
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(app.ui.unsaved_seen);
    assert_eq!(app.ui.toast_once_saved, Some(("both".to_string(), "the rest".to_string())));
}

#[test]
fn ui_set_marks_the_views_demand_for_originals_stale() {
    let ctx = egui::Context::default();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    assert!(!app.full_demand_stale);
    let (req, _) = ControlRequest::new("ui.set", json!({ "leftPanel": true }));
    let Outcome::Done(reply) = handle(&mut app, &ctx, &req) else { panic!("expected a reply") };
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(app.full_demand_stale, "only a UI pass can tell what the new view still needs");
}

#[cfg(test)]
mod completion_clipboard_tests {
    #[test]
    fn captured_clipboard_eligibility_and_exact_witness_do_not_revalidate_or_reemit() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let own = super::ClipboardFacts { barrier: None, focused: true, program: false };
        app.notices.push(crate::panels::notices::Notice::new(crate::panels::notices::SETTINGS_FILE_PROBLEM, "newer prompt"));
        let params = serde_json::json!({"action": "paste"});
        assert!(super::gesture_events(&mut app, &ctx, "ui.clipboard", &params).is_err(), "legacy caller uses current barrier");
        assert!(super::gesture_events_at(&mut app, &ctx, "ui.clipboard", &params, own, super::PasteDispatch::OwnOutput(true)).is_ok());
        assert!(super::gesture_events_at(&mut app, &ctx, "ui.clipboard", &params, own, super::PasteDispatch::OwnOutput(false)).is_err());
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
        assert!(output.viewport_output.values().all(|v| v.commands.iter().all(|c| !matches!(c, egui::ViewportCommand::RequestPaste))));
        assert!(app.synthetic.is_empty());
        let claim = std::sync::atomic::AtomicU8::new(0);
        assert!(!own.append_paste(&mut output, egui::ViewportId::ROOT, &claim, false));
        assert!(
            !own.append_paste(&mut output, egui::ViewportId::ROOT, &claim, true),
            "a later candidate cannot revive the earlier refused completion"
        );
    }
}
