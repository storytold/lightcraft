//! The renderer in a browser: WebGPU, from a page or (as the app does) a Web Worker. The same kernels
//! and stages as natively; only creating the device and reading results back wait here, by
//! yielding to the event loop. One render at a time per thread: what a render records about
//! itself (its failure, the buffers it dropped) is kept per thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::{RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_raster::Rgb32f;

use crate::render::{GpuStages, Output, Presentation, render};
use crate::{Fallback, GPU, ctx};

/// Create the device and its kernels (once), or say why there is none. The adapter's name.
pub async fn start() -> Result<String, String> {
    let made = match GPU.get() {
        Some(g) => g,
        None => {
            let g = ctx::Gpu::request().await;
            GPU.get_or_init(|| g)
        }
    };
    made.as_ref().map(|g| g.info.name.clone()).map_err(Clone::clone)
}

static BUSY: AtomicBool = AtomicBool::new(false);

struct Turn;

impl Turn {
    fn take() -> Option<Turn> {
        (!BUSY.swap(true, Ordering::Relaxed)).then_some(Turn)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Relaxed);
    }
}

/// [`crate::try_render`] for a caller that can wait. [`Fallback::NotTried`] until [`start`] made a
/// device, and while another render is waiting for the GPU.
pub async fn try_render(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
) -> Result<Rendered, Fallback> {
    let effective = s.effective();
    if !crate::enabled() || !crate::will_try(req) {
        return Err(Fallback::NotTried);
    }
    let s = &*lightcraft_pipeline::settings_for(&effective, req);
    let gpu = crate::existing_device().ok_or(Fallback::NotTried)?;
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
