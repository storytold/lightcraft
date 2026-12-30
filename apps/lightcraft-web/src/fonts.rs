//! Fetches served craft-fonts faces (`fonts/ui/...`, staged by `cargo xtask web`) and the fonts the
//! host lists in `fonts/manifest.txt` on demand for the browser UI font stack.

use craft::ui::fonts::{FetchDone, FetchWake, FontFetcher};
use lightcraft_engine::ServedFace;
use lightcraft_engine::host_fonts::{MANIFEST_URL, read_manifest};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;

/// Per-face download timeout (ms).
const FONT_FETCH_TIMEOUT_MS: i32 = 60_000;

/// How long the host's font list may take (ms). The app starts without it after that.
const MANIFEST_TIMEOUT_MS: i32 = 1_500;

/// Fetches the UI font stack's served faces with the browser's `fetch` API and Subresource
/// Integrity checks, using `performance.now()` and `setTimeout` for retry scheduling.
pub struct BrowserFetcher;

impl FontFetcher for BrowserFetcher {
    fn fetch(&self, url: &'static str, integrity: &'static str, done: FetchDone) {
        wasm_bindgen_futures::spawn_local(async move {
            done(fetch(url, integrity, FONT_FETCH_TIMEOUT_MS).await);
        });
    }

    fn now(&self) -> f64 {
        web_sys::window().and_then(|w| w.performance()).map(|p| p.now() / 1000.0).unwrap_or(0.0)
    }

    fn after(&self, seconds: f64, wake: FetchWake) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let ms = (seconds * 1000.0).ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
        let callback = Closure::once_into_js(move || {
            wake();
        });
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms);
    }
}

/// Ask for the host's font list, which the app reads before its first frame so that text goes to
/// the host's font from the start. The request runs while the library opens; [`host_faces`] waits
/// for what is left of it.
pub fn request_host_manifest() -> js_sys::Promise {
    wasm_bindgen_futures::future_to_promise(async {
        let text = match fetch(MANIFEST_URL, "", MANIFEST_TIMEOUT_MS).await {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            // most sites have none
            Err(e) => {
                log::info!("lightcraft: no fonts from the host ({e})");
                String::new()
            }
        };
        Ok(wasm_bindgen::JsValue::from_str(&text))
    })
}

/// The fonts of the list [`request_host_manifest`] asked for; none if there is none or it took too long.
pub async fn host_faces(request: js_sys::Promise) -> Vec<ServedFace> {
    let text = JsFuture::from(request).await.ok().and_then(|text| text.as_string()).unwrap_or_default();
    let manifest = read_manifest(&text);
    for warning in &manifest.warnings {
        log::warn!("lightcraft: {MANIFEST_URL}: {warning}");
    }
    manifest.faces
}

/// GET `url` (relative to the page) checked against `integrity` when non-empty, aborted after
/// `timeout_ms`.
async fn fetch(url: &str, integrity: &str, timeout_ms: i32) -> Result<Vec<u8>, String> {
    let window = web_sys::window().ok_or("no window")?;
    let abort = web_sys::AbortController::new().map_err(js)?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    if !integrity.is_empty() {
        init.set_integrity(integrity);
    }
    init.set_signal(Some(&abort.signal()));
    let on_timeout = {
        let abort = abort.clone();
        Closure::<dyn FnMut()>::new(move || abort.abort())
    };
    let timer = window.set_timeout_with_callback_and_timeout_and_arguments_0(on_timeout.as_ref().unchecked_ref(), timeout_ms).map_err(js)?;
    let result = async {
        let response: web_sys::Response = JsFuture::from(window.fetch_with_str_and_init(url, &init)).await.map_err(js)?.dyn_into().map_err(js)?;
        if !response.ok() {
            return Err(format!("HTTP {} for {url}", response.status()));
        }
        let buffer = JsFuture::from(response.array_buffer().map_err(js)?).await.map_err(js)?;
        Ok(js_sys::Uint8Array::new(&buffer).to_vec())
    }
    .await;
    window.clear_timeout_with_handle(timer);
    drop(on_timeout);
    result
}

fn js(e: wasm_bindgen::JsValue) -> String {
    format!("{e:?}")
}
