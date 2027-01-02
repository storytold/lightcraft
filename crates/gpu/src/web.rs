//! The renderer in a browser: WebGPU, from a page or (as the app does) a Web Worker. The same kernels
//! and stages as natively; only creating the device and reading results back wait here, by
//! yielding to the event loop. A caller may drop a render it no longer wants. One render at a time per
//! thread: what a render records about itself (its failure, the buffers it dropped) is kept per thread.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;

use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::{RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_raster::Rgb32f;

use crate::render::{GpuStages, Output, Presentation, render};
use crate::{Fallback, ctx};

/// Create the device and its kernels (once), or say why there is none. The adapter's name.
#[cfg(target_arch = "wasm32")]
pub async fn start() -> Result<String, String> {
    use crate::GPU;
    let made = match GPU.get() {
        Some(g) => g,
        None => {
            let g = ctx::Gpu::request().await;
            GPU.get_or_init(|| g)
        }
    };
    made.as_ref().map(|g| g.info.name.clone()).map_err(Clone::clone)
}

/// Why the GPU is not used again after a failure, if it had one. Being switched off ([`crate::set_enabled`]) is none.
pub fn stopped() -> Option<String> {
    crate::stopped_reason()
}

static BUSY: AtomicBool = AtomicBool::new(false);

struct Turn;

impl Turn {
    fn take() -> Option<Turn> {
        // (made only when taken: dropping one gives the turn back)
        (!BUSY.swap(true, Ordering::Relaxed)).then(|| Turn)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Relaxed);
    }
}

/// [`crate::try_render`] for a caller that can wait. [`Fallback::NotTried`] until [`start`] made a
/// device, and while another render is waiting for the GPU. A render that is not done when `limit` is
/// fails, and the GPU is not used again: a browser that never answers a readback would keep it waiting forever.
pub async fn try_render(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    limit: impl Future<Output = ()>,
) -> Result<Rendered, Fallback> {
    let gpu = crate::existing_device().filter(|_| crate::enabled()).ok_or(Fallback::NotTried)?;
    let done = {
        let (mut render, mut limit) = (pin!(render_on(gpu, src, info, s, req, stages)), pin!(limit));
        std::future::poll_fn(|cx| match render.as_mut().poll(cx) {
            Poll::Ready(r) => Poll::Ready(Some(r)),
            Poll::Pending => limit.as_mut().poll(cx).map(|()| None),
        })
        .await
    };
    done.unwrap_or_else(|| {
        let reason = "the GPU did not answer in time; it is not used again".to_string();
        log::warn!("gpu: rendering on the CPU instead: {reason}");
        crate::mark_broken(&reason);
        crate::record_fallback(reason.clone());
        Err(Fallback::Failed(reason))
    })
}

async fn render_on(
    gpu: &ctx::Gpu,
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
) -> Result<Rendered, Fallback> {
    let effective = s.effective();
    let s = &*crate::gpu_settings(&effective, info, req)?;
    let _turn = Turn::take().ok_or(Fallback::NotTried)?;
    let ext = stages.map(|c| c.extension::<GpuStages>());
    let _ = ctx::take_failure();
    let mut declined = false;
    let (r, scoped) = {
        let _scope = ctx::RenderScope::new(gpu);
        let errors = ctx::ErrorScopes::push(gpu);
        let r = render(gpu, src, info, s, req, ext.as_deref(), None, Presentation::Pixels, &mut declined).await;
        (r, errors.pop().await)
    };
    if declined {
        return Err(Fallback::NotTried);
    }
    match crate::conclude(gpu, r, scoped, ext.as_deref(), None)? {
        Output::Image(r) => Ok(r),
        // (not asked for)
        Output::Display { .. } => Err(Fallback::NotTried),
    }
}
