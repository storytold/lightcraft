//! Render workers: dedicated Web Workers, each running a second instance of this wasm module
//! (`worker.js` → [`worker_main`]). The main thread compiles the module once and posts the
//! compiled `WebAssembly.Module` to every worker, so a worker starts in a few milliseconds.
//!
//! This doesn't need wasm threads (shared memory, `+atomics`, a nightly `build-std`), only
//! module workers: the main thread posts a [`WireJob`] as JSON, the worker renders it and
//! transfers the RGBA bytes back (no copy across the boundary).
//!
//! Main side: [`Workers`] implements the UI's [`RenderOffload`]: one job per worker at a time,
//! with affinity (a photo goes back to the worker that already decoded it), the rendered-
//! thumbnail memory cache checked before dispatch, and the thumbnail storage index
//! ([`ThumbIndex`]) kept and pruned here. If no worker comes up, jobs run inline.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use js_sys::{Array, Object, Reflect, Uint8Array, Uint32Array};
use lightcraft_engine::catalog::PhotoId;
use lightcraft_engine::media::{DecodedShape, RenderJob, RenderResult, SourceLevel};
use lightcraft_engine::pipeline::Rendered;
use lightcraft_engine::pipeline::upright::Solved;
use lightcraft_preview::{Hash128, PreviewCache};
use lightcraft_raster::{Histogram, Rgba8};
use lightcraft_ui_egui::render::{OffloadGpu, RenderOffload, Slot};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::backend::Backend;
use crate::wire::{Affinity, CacheWatch, ProfileSlots, ThumbIndex, WireJob, WorkerCore, WorkerSlots, WorkerState, thumb_storage_key};

/// Storage key of the thumbnail index.
pub const THUMB_INDEX: &str = "thumbs/index.json";

fn set(o: &Object, k: &str, v: &JsValue) {
    let _ = Reflect::set(o, &k.into(), v);
}

fn get(o: &JsValue, k: &str) -> JsValue {
    Reflect::get(o, &k.into()).unwrap_or(JsValue::UNDEFINED)
}

fn now() -> f64 {
    let perf = get(&js_sys::global(), "performance");
    let f = get(&perf, "now");
    f.dyn_ref::<js_sys::Function>().and_then(|f| f.call0(&perf).ok()).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------------
// worker side

thread_local! {
    static CORE: RefCell<WorkerCore> = RefCell::new(WorkerCore::default());
}

/// Entry point of a render worker (called by `worker.js` after instantiating the module).
/// `store` is the backend kind the page uses ("opfs", "idb" or "memory").
#[wasm_bindgen]
pub fn worker_main(store: String) {
    eframe::WebLogger::init(log::LevelFilter::Info).ok();
    let scope: web_sys::DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
    // The main thread sends jobs only after "ready", i.e. once storage is open, and one at a time.
    wasm_bindgen_futures::spawn_local(async move {
        let backend = match store.as_str() {
            "memory" => None,
            _ => match Backend::open(store == "idb").await {
                Ok(b) => Some(b),
                Err(e) => {
                    log::warn!("render worker: no storage ({e})");
                    None
                }
            },
        };
        let s = scope.clone();
        let onmessage = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
            let (s, b) = (s.clone(), backend.clone());
            if let Some(on) = get(&e.data(), "useGpu").as_bool() {
                use_gpu(s, on);
                return;
            }
            wasm_bindgen_futures::spawn_local(async move { handle(&s, b, e.data()).await });
        });
        scope.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        onmessage.forget();
        let ready = Object::new();
        set(&ready, "ready", &true.into());
        let _ = scope.post_message(&ready);
    });
}

/// Draw on the GPU from the next job on, or no longer. The first time, the device is opened: until it is up, the CPU draws.
fn use_gpu(scope: web_sys::DedicatedWorkerGlobalScope, on: bool) {
    thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });
    lightcraft_gpu::set_enabled(on);
    if !on || STARTED.replace(true) {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let started = lightcraft_gpu::web::start().await;
        match &started {
            Ok(name) => log::info!("render worker: renders on the GPU ({name})"),
            Err(e) => log::info!("render worker: renders on the CPU: {e}"),
        }
        report_gpu(&scope, started);
    });
}

/// Tell the page what its Settings show: the adapter, or why the CPU draws.
fn report_gpu(scope: &web_sys::DedicatedWorkerGlobalScope, state: Result<String, String>) {
    let msg = Object::new();
    match state {
        Ok(name) => set(&msg, "gpuName", &name.into()),
        Err(why) => set(&msg, "gpuError", &why.into()),
    }
    let _ = scope.post_message(&msg);
}

/// Longest wait for a render on the GPU (they take a fraction of a second): then the CPU draws it, and what comes after.
const GPU_LIMIT_MS: i32 = 20_000;

/// Wait `ms`, from the first poll on. Dropped earlier, it leaves no timer behind, and nothing else: a `JsFuture`
/// (its callbacks and the waker) is only freed once its promise settles, so that is done here too.
async fn sleep(scope: &web_sys::DedicatedWorkerGlobalScope, ms: i32) {
    struct Timer<'a>(&'a web_sys::DedicatedWorkerGlobalScope, i32, js_sys::Function);
    impl Drop for Timer<'_> {
        fn drop(&mut self) {
            self.0.clear_timeout_with_handle(self.1);
            let _ = self.2.call0(&JsValue::NULL);
        }
    }
    let mut timer = None;
    let done = js_sys::Promise::new(&mut |resolve, _| {
        timer = scope.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms).ok().map(|id| Timer(scope, id, resolve));
    });
    let _ = wasm_bindgen_futures::JsFuture::from(done).await;
    drop(timer);
}

/// Run one job message and post the result.
async fn handle(scope: &web_sys::DedicatedWorkerGlobalScope, backend: Option<Backend>, msg: JsValue) {
    let id = get(&msg, "id");
    let t0 = now();
    let out = Object::new();
    set(&out, "id", &id);
    let job: Result<WireJob, String> =
        get(&msg, "job").as_string().ok_or("no job".to_string()).and_then(|j| serde_json::from_str(&j).map_err(|e| e.to_string()));
    // the profile it brings is taken in now, before anything is awaited, so jobs take theirs in the order they were
    // sent (the order the main thread's mirror of this worker followed)
    let job = job.and_then(|job| CORE.with(|c| c.borrow_mut().receive_profile(&job)).map(|()| job));
    let mut transfer = Array::new();
    let result: Result<(Rendered, Option<Solved>, Option<DecodedShape>, u32), String> = async {
        let job = job?;
        let mut cache_miss = false;
        // cached thumbnail?
        if job.thumb_cached
            && let (Some(b), Some(key)) = (&backend, job.thumb_key())
        {
            let cached = match b.read(&key).await {
                Ok(bytes) => bytes.and_then(|bytes| lightcraft_preview::decode_jpeg(&bytes)),
                Err(e) => {
                    log::warn!("render worker: reading {key}: {e}");
                    None
                }
            };
            match cached {
                Some(image) => {
                    let histogram = Histogram::of_srgb8(&image);
                    return Ok((Rendered { image, histogram, deep: None, alpha: None }, None, None, 0));
                }
                None => cache_miss = true,
            }
        }
        set(&out, "cacheMiss", &cache_miss.into());
        let original = match CORE.with(|c| c.borrow_mut().needs_original(&job)) {
            Some(hash) => match &backend {
                Some(b) => b.read(&crate::store::storage_key(&hash)).await?,
                None => None,
            },
            None => None,
        };
        let prepared = CORE.with(|c| c.borrow_mut().prepare(&job, original.as_deref()))?;
        let rendered = match prepared.render_gpu(&job, sleep(scope, GPU_LIMIT_MS)).await {
            Ok(r) => {
                set(&out, "gpu", &true.into());
                r
            }
            Err(_) => {
                // (also when it was not tried: the device may have been lost between two jobs)
                if let Some(why) = lightcraft_gpu::web::stopped() {
                    report_gpu(scope, Err(why));
                }
                prepared.render(&job)?
            }
        };
        let solved = prepared.solved(&job);
        let shape = prepared.shape;
        set(&out, "keepView", &CORE.with(|c| c.borrow().keeps_view(&job)).into());
        let mut stored = 0;
        if let (Some(b), Some(key)) = (&backend, job.thumb_key())
            && let Some(jpeg) = lightcraft_preview::encode_jpeg(&rendered.image)
        {
            match b.write(&key, &jpeg).await {
                Ok(()) => stored = jpeg.len() as u32,
                Err(e) => log::warn!("thumbnail cache write: {e}"),
            }
        }
        Ok((rendered, solved, shape, stored))
    }
    .await;
    match result {
        Ok((r, solved, shape, stored)) => {
            let rgba = Uint8Array::from(r.image.as_bytes().as_ref());
            let h = &r.histogram;
            let hist = Uint32Array::from(h.to_words().as_slice());
            set(&out, "ok", &true.into());
            set(&out, "w", &(r.image.width as u32).into());
            set(&out, "h", &(r.image.height as u32).into());
            set(&out, "rgba", &rgba);
            set(&out, "hist", &hist);
            set(&out, "stored", &stored.into());
            if let Some(shape) = shape.and_then(|s| serde_json::to_string(&s).ok()) {
                set(&out, "shape", &shape.into());
            }
            if let Some(solved) = solved.and_then(|solved| serde_json::to_string(&solved).ok()) {
                set(&out, "upright", &solved.into());
            }
            transfer = Array::of2(&rgba.buffer(), &hist.buffer());
        }
        Err(e) => {
            set(&out, "ok", &false.into());
            set(&out, "err", &e.into());
        }
    }
    set(&out, "ms", &(now() - t0).into());
    if let Err(e) = scope.post_message_with_transfer(&out, &transfer) {
        log::error!("render worker: post: {e:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// main side

struct Busy {
    disk_key: Option<String>,
    namespace: u64,
    request_id: u64,
    source_key: Option<Hash128>,
    last_read: u64,
    cache_generation: u64,
    id: u32,
    slot: Slot,
    photo: PhotoId,
    level: SourceLevel,
    key: u64,
    cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// Where a prefetch's render is kept as the photo's view preview.
    view_cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// A slideshow slide: the worker renders the photo, it is composed here when it comes back.
    slide: Option<Arc<lightcraft_engine::slide::SlideCompose>>,
}

struct W {
    worker: web_sys::Worker,
    ready: bool,
    dead: bool,
    busy: Option<Busy>,
    /// The imported profiles the worker holds, as it holds them (see [`ProfileSlots`]).
    profiles: ProfileSlots<()>,
    /// The adapter its GPU device runs on, or why it has none; `None` until it said.
    gpu: Option<Result<String, String>>,
}

impl W {
    fn tell_gpu(&self, on: bool) {
        let msg = Object::new();
        set(&msg, "useGpu", &on.into());
        if let Err(e) = self.worker.post_message(&msg) {
            log::warn!("render worker: {e:?}");
        }
    }
}

impl W {
    fn state(&self) -> WorkerState {
        match self {
            W { dead: true, .. } => WorkerState::Dead,
            W { ready: true, busy: None, .. } => WorkerState::Free,
            _ => WorkerState::Busy,
        }
    }
}

struct Inner {
    /// The rendered-thumbnail cache the stored thumbnails belong to.
    preview_generation: CacheWatch,
    workers: Vec<W>,
    done: Vec<(Slot, RenderResult, f64)>,
    next_id: u32,
    affinity: Affinity,
    index: ThumbIndex,
    /// The session's thumbnail cache budget in bytes. Kept here because the prune happens on a
    /// worker message, where the session is out of reach; the app refreshes it every frame.
    budget: u64,
    backend: Option<Backend>,
    ctx: egui::Context,
    /// Jobs finished by workers / inline (for diagnostics).
    remote_done: u64,
    inline_done: u64,
    inline_this_frame: bool,
    /// Of `remote_done`, those drawn on the GPU.
    gpu_done: u64,
    /// Whether the workers may draw on the GPU (Settings ▸ Performance).
    gpu: bool,
}

impl Inner {
    fn observe_cache(&mut self, cache: &Arc<PreviewCache>, generation: u64) {
        let gone = self.preview_generation.observe(cache, generation, &mut self.index);
        if !gone.is_empty()
            && let Some(backend) = self.backend.clone()
        {
            wasm_bindgen_futures::spawn_local(async move {
                for key in gone {
                    let _ = backend.remove(&thumb_storage_key(&key)).await;
                }
            });
        }
    }
}

/// The most workers started, whatever `?workers=` asks: more than this brings nothing to a
/// render queue and a link can't make the page spawn workers (and their copies of the module)
/// without end.
pub const MAX_WORKERS: usize = 16;

/// Worker constructions failing in a row after which the rest are not tried: a browser that
/// refused this many refuses the next ones too.
const MAX_FAILED_STARTS: usize = 3;

/// The main thread's handle on the render workers.
#[derive(Clone)]
pub struct Workers(Rc<RefCell<Inner>>);

impl Workers {
    /// Start `n` workers (none: every job runs inline). `store` is the backend kind for workers.
    /// `index` lists the stored thumbnails of `cache`, the session's rendered-thumbnail cache
    /// now: watching it from the start, a clear before the first render request still counts.
    pub fn start(
        n: usize,
        store: &str,
        backend: Option<Backend>,
        index: ThumbIndex,
        cache: &Arc<PreviewCache>,
        budget: u64,
        ctx: egui::Context,
    ) -> Workers {
        let w = Workers(Rc::new(RefCell::new(Inner {
            preview_generation: CacheWatch::new(cache),
            workers: Vec::new(),
            done: Vec::new(),
            next_id: 0,
            affinity: Affinity::default(),
            index,
            budget,
            backend,
            ctx,
            remote_done: 0,
            inline_done: 0,
            inline_this_frame: false,
            gpu_done: 0,
            gpu: false,
        })));
        let module = get(&js_sys::global(), "lightcraftModule");
        if module.is_undefined() {
            log::warn!("render workers: no compiled module on the page (window.lightcraftModule); rendering on the main thread");
            return w;
        }
        let mut slots = WorkerSlots::default();
        let mut failed = 0;
        for attempt in 0..n.min(MAX_WORKERS) {
            if failed >= MAX_FAILED_STARTS {
                log::warn!("render workers: {failed} failed to start in a row; not trying the rest");
                break;
            }
            // The callbacks name their worker by its place in `workers`; a failed attempt takes none.
            let i = slots.peek();
            let opts = web_sys::WorkerOptions::new();
            opts.set_type(web_sys::WorkerType::Module);
            opts.set_name(&format!("lightcraft-render-{attempt}"));
            let worker = match web_sys::Worker::new_with_options("./worker.js", &opts) {
                Ok(x) => x,
                Err(e) => {
                    log::warn!("render worker {attempt}: {e:?}");
                    failed += 1;
                    continue;
                }
            };
            let me = w.clone();
            let onmessage = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| me.on_message(i, e.data()));
            worker.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
            onmessage.forget();
            let me = w.clone();
            let onerror = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| me.on_error(i, e));
            worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));
            onerror.forget();
            let init = Object::new();
            set(&init, "module", &module);
            set(&init, "store", &store.into());
            if let Err(e) = worker.post_message(&init) {
                log::warn!("render worker {attempt}: {e:?}");
                // It never joins the list, so it must not answer to the index of the next worker.
                worker.set_onmessage(None);
                worker.set_onerror(None);
                worker.terminate();
                failed += 1;
                continue;
            }
            w.0.borrow_mut().workers.push(W { worker, ready: false, dead: false, busy: None, profiles: ProfileSlots::default(), gpu: None });
            slots.commit();
            failed = 0;
        }
        w
    }

    fn on_error(&self, i: usize, e: JsValue) {
        let msg = get(&e, "message").as_string().unwrap_or_else(|| format!("{e:?}"));
        log::error!("render worker {i} failed: {msg}");
        let mut g = self.0.borrow_mut();
        if let Some(w) = g.workers.get_mut(i) {
            w.dead = true;
            w.worker.terminate();
            if let Some(b) = w.busy.take() {
                let r = RenderResult {
                    request_id: b.request_id,
                    source_key: None,
                    last_read: 0,
                    photo: b.photo,
                    level: b.level,
                    key: b.key,
                    rendered: Err(msg),
                    gpu_fallback: None,
                    loaded: None,
                    quick: None,
                    display: None,
                    frame: None,
                    slide_photo: None,
                    decoded: None,
                    solved_upright: None,
                };
                g.done.push((b.slot, r, 0.0));
            }
        }
        g.ctx.request_repaint();
    }

    fn on_message(&self, i: usize, data: JsValue) {
        let mut g = self.0.borrow_mut();
        let g = &mut *g;
        g.ctx.request_repaint();
        let Some(w) = g.workers.get_mut(i) else { return };
        if get(&data, "ready").is_truthy() {
            w.ready = true;
            if g.gpu {
                w.tell_gpu(true);
            }
            return;
        }
        if let Some(name) = get(&data, "gpuName").as_string() {
            w.gpu = Some(Ok(name));
            return;
        }
        if let Some(why) = get(&data, "gpuError").as_string() {
            w.gpu = Some(Err(why));
            return;
        }
        let id = get(&data, "id").as_f64().unwrap_or(-1.0) as u32;
        let Some(b) = w.busy.take_if(|b| b.id == id) else { return };
        let ms = get(&data, "ms").as_f64().unwrap_or(0.0);
        let rendered = if get(&data, "ok").is_truthy() {
            let (wd, ht) = (get(&data, "w").as_f64().unwrap_or(0.0) as usize, get(&data, "h").as_f64().unwrap_or(0.0) as usize);
            let rgba = Uint8Array::new(&get(&data, "rgba")).to_vec();
            let hist = Uint32Array::new(&get(&data, "hist")).to_vec();
            match (Rgba8::from_bytes(wd, ht, &rgba), Histogram::from_words(&hist)) {
                (Some(image), Some(histogram)) => Ok(Rendered { image, histogram, deep: None, alpha: None }),
                _ => Err("render worker: bad image".to_string()),
            }
        } else {
            Err(get(&data, "err").as_string().unwrap_or_else(|| "render worker failed".into()))
        };
        if let Ok(r) = &rendered
            && let Some((cache, key)) = &b.cache
            && cache.generation() == b.cache_generation
            && b.namespace == g.index.namespace()
        {
            cache.put_at(b.cache_generation, *key, Arc::new(r.image.clone()));
            let hex = b.disk_key.clone().unwrap_or_else(|| key.to_string());
            let stored = get(&data, "stored").as_f64().unwrap_or(0.0) as u64;
            if get(&data, "cacheMiss").is_truthy() {
                g.index.remove(&hex);
            }
            if stored > 0 {
                g.index.insert(&hex, stored);
                // The session's own budget (`library.preferences ▸ cacheMb`), not the native
                // default: the browser accepted the setting, so it has to be the one enforced
                // (#245).
                let gone = g.index.prune(g.budget);
                if !gone.is_empty()
                    && let Some(be) = g.backend.clone()
                {
                    log::info!("thumbnail cache: pruning {} files", gone.len());
                    wasm_bindgen_futures::spawn_local(async move {
                        for k in gone {
                            let _ = be.remove(&thumb_storage_key(&k)).await;
                        }
                    });
                }
            }
        }
        if let Ok(r) = &rendered
            && let Some((cache, key)) = &b.view_cache
            && get(&data, "keepView").is_truthy()
        {
            crate::wire::keep_view(cache, b.cache_generation, *key, &r.image);
        }
        g.affinity.finished(b.photo, b.level, i, rendered.is_ok());
        // A cleared worker may finish writing after the initial deletion. Its old namespace
        // is never reused, so removing this file cannot delete a replacement's cache entry.
        if let Some((cache, _)) = &b.cache
            && (cache.generation() != b.cache_generation || b.namespace != g.index.namespace())
            && let (Some(backend), Some(key)) = (g.backend.clone(), b.disk_key.clone())
        {
            wasm_bindgen_futures::spawn_local(async move {
                let _ = backend.remove(&thumb_storage_key(&key)).await;
            });
        }
        g.remote_done += 1;
        g.gpu_done += u64::from(get(&data, "gpu").is_truthy());
        let mut slide_photo = None;
        let rendered = match (rendered, &b.slide) {
            (Ok(mut r), Some(slide)) => {
                slide_photo = Some([r.image.width, r.image.height]);
                r.image = slide.compose(&r.image);
                Ok(r)
            }
            (r, _) => r,
        };
        g.done.push((
            b.slot,
            RenderResult {
                request_id: b.request_id,
                source_key: b.source_key,
                last_read: b.last_read,
                photo: b.photo,
                level: b.level,
                key: b.key,
                rendered,
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                slide_photo,
                decoded: get(&data, "shape").as_string().and_then(|s| serde_json::from_str(&s).ok()),
                solved_upright: get(&data, "upright").as_string().and_then(|solved| serde_json::from_str(&solved).ok()),
            },
            ms,
        ));
    }

    /// The thumbnail index as JSON if it changed since the last call (the host saves it).
    pub fn take_index_if_dirty(&self) -> Option<Vec<u8>> {
        let mut g = self.0.borrow_mut();
        if !g.index.dirty {
            return None;
        }
        g.index.dirty = false;
        Some(g.index.to_json())
    }

    /// Jobs the workers drew on the GPU.
    pub fn gpu_jobs(&self) -> u64 {
        self.0.borrow().gpu_done
    }

    /// (workers alive, workers ready, jobs done remotely, jobs done inline).
    pub fn stats(&self) -> (usize, usize, u64, u64) {
        let g = self.0.borrow();
        let alive = g.workers.iter().filter(|w| !w.dead).count();
        let ready = g.workers.iter().filter(|w| w.ready && !w.dead).count();
        (alive, ready, g.remote_done, g.inline_done)
    }

    /// The budget the thumbnail index is pruned to. The app refreshes it from the session every
    /// frame, so `library.preferences ▸ cacheMb` applies to the next stored thumbnail.
    pub fn set_budget(&self, bytes: u64) {
        self.0.borrow_mut().budget = bytes;
    }
}

impl RenderOffload for Workers {
    fn set_gpu(&mut self, on: bool) {
        let mut g = self.0.borrow_mut();
        if std::mem::replace(&mut g.gpu, on) != on {
            // (one that is not ready yet is told when it is)
            g.workers.iter().filter(|w| w.ready && !w.dead).for_each(|w| w.tell_gpu(on));
        }
    }

    fn gpu(&self) -> Option<OffloadGpu> {
        let g = self.0.borrow();
        if !g.gpu {
            return Some(OffloadGpu::Off);
        }
        let mut failed = None;
        let mut starting = false;
        for w in g.workers.iter().filter(|w| !w.dead) {
            match &w.gpu {
                Some(Ok(name)) => return Some(OffloadGpu::On(name.clone())),
                Some(Err(why)) => failed = Some(why.clone()),
                None => starting = true,
            }
        }
        Some(match failed {
            _ if starting => OffloadGpu::Starting,
            Some(why) => OffloadGpu::Failed(why),
            None => OffloadGpu::Failed("no render worker is running".into()),
        })
    }

    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        let mut g = self.0.borrow_mut();
        let g = &mut *g;
        if let Some((cache, _)) = job.cache.as_ref().or(job.view_cache.as_ref()) {
            g.observe_cache(cache, job.cache_generation);
        }
        // rendered thumbnail in memory: no worker needed
        if let Some((cache, key)) = &job.cache
            && let Some(img) = cache.get_at(job.cache_generation, *key)
        {
            let image = Arc::unwrap_or_clone(img);
            let histogram = Histogram::of_srgb8(&image);
            let r = RenderResult {
                request_id: job.request_id,
                source_key: job.source_key,
                last_read: job.last_read,
                photo: job.photo,
                level: job.level,
                key: job.key,
                rendered: Ok(Rendered { image, histogram, deep: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                frame: None,
                slide_photo: None,
                decoded: None,
                solved_upright: None,
            };
            g.done.push((slot, r, 0.0));
            return None;
        }
        if g.workers.iter().all(|w| w.dead) {
            // no workers: render here, one job per frame (as without workers)
            if g.inline_this_frame {
                return Some(job);
            }
            g.inline_this_frame = true;
            let t0 = now();
            let r = job.run();
            g.inline_done += 1;
            g.done.push((slot, r, now() - t0));
            return None;
        }
        let states: Vec<_> = g.workers.iter().map(W::state).collect();
        let Some(i) = g.affinity.pick(job.photo, job.level, job.stages.is_some(), &states) else { return Some(job) };
        let disk_key = job.cache.as_ref().map(|(_, key)| g.index.cache_key(*key));
        let thumb_cached = disk_key.as_ref().is_some_and(|key| g.index.touch(key));
        let mut wire = WireJob::from_job(&job, thumb_cached, &format!("{slot:?}"));
        // The namespace also changes when a new library's cache starts again at generation zero.
        wire.cache_generation = g.index.namespace();
        wire.thumb = disk_key.clone();
        // the profile's content only to a worker that doesn't hold it; its mirror moves on once the job is posted
        let mut profiles = g.workers.get(i).map(|w| w.profiles.clone()).unwrap_or_default();
        wire.ship_profile(&mut profiles);
        let Ok(text) = serde_json::to_string(&wire) else { return Some(job) };
        g.next_id = g.next_id.wrapping_add(1);
        let id = g.next_id;
        let msg = Object::new();
        set(&msg, "id", &id.into());
        set(&msg, "job", &text.into());
        let namespace = g.index.namespace();
        let w = &mut g.workers[i];
        if let Err(e) = w.worker.post_message(&msg) {
            log::warn!("render worker {i}: {e:?}");
            return Some(job);
        }
        w.profiles = profiles;
        w.busy = Some(Busy {
            disk_key,
            namespace,
            request_id: job.request_id,
            source_key: job.source_key,
            last_read: job.last_read,
            cache_generation: job.cache_generation,
            id,
            slot,
            photo: job.photo,
            level: job.level,
            key: job.key,
            cache: job.cache,
            view_cache: job.view_cache.filter(|_| matches!(slot, Slot::Prefetch(_))),
            slide: job.slide,
        });
        None
    }

    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        let mut g = self.0.borrow_mut();
        // Persist invalidation even when the cleared library has no visible render requests.
        if let Some(cache) = g.preview_generation.cache() {
            g.observe_cache(&cache, cache.generation());
        }
        g.inline_this_frame = false;
        std::mem::take(&mut g.done)
    }
}
