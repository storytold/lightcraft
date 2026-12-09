//! The calls between the Rust app and `ios/PhotoLight/PhotoLightPhotos.swift`: choosing photos,
//! receiving drops and saving exports to Photos.

// The C boundary with Swift needs `unsafe`; it is kept to this module.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

use lightcraft_ui_egui::pick::{PickKind, PickRequest};

/// Woken when Swift answers, since an idle app does not draw.
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();
/// The answer channel of the photo picker that is up.
static PICK: Mutex<Option<Sender<Vec<String>>>> = Mutex::new(None);
/// Files dropped on the app and not yet handed to it.
static DROPPED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static SLIDER_EVENTS: Mutex<Vec<NativeSliderEvent>> = Mutex::new(Vec::new());

#[derive(Clone, Debug)]
pub struct NativeSliderEvent {
    pub id: String,
    pub value: f64,
    /// 0 = begin, 1 = update, 2 = commit, 3 = cancel.
    pub phase: u32,
}

#[cfg(target_os = "ios")]
mod swift {
    use std::ffi::c_char;

    unsafe extern "C" {
        pub safe fn photolight_present_picker();
        pub safe fn photolight_attach_drop() -> bool;
        /// `path` must be a NUL-terminated string.
        pub fn photolight_save_to_photos(path: *const c_char) -> i32;
        pub fn photolight_begin_native_slider_frame();
        pub fn photolight_sync_native_slider(
            id: *const c_char, min: f64, max: f64, value: f64,
            x: f32, y: f32, width: f32, track_y: f32, enabled: i32,
        );
        pub fn photolight_finish_native_slider_frame();
    }
}

pub fn set_context(context: egui::Context) {
    let _ = CONTEXT.set(context);
}

fn wake() {
    if let Some(context) = CONTEXT.get() {
        context.request_repaint();
    }
}

/// The app's file picker. Only choosing photos is supported.
pub fn pick(request: PickRequest) -> Result<Receiver<Vec<String>>, String> {
    if request.kind != PickKind::Files || request.filter.is_none_or(|(_, extensions)| extensions != lightcraft_engine::import::EXTENSIONS) {
        return Err("PhotoLight can only choose photos so far".into());
    }
    let (sender, receiver) = channel();
    *PICK.lock().map_err(|e| e.to_string())? = Some(sender);
    #[cfg(target_os = "ios")]
    swift::photolight_present_picker();
    Ok(receiver)
}

/// Accept drops once the window exists. False means try again on a later frame.
pub fn attach_drop() -> bool {
    #[cfg(target_os = "ios")]
    return swift::photolight_attach_drop();
    #[cfg(not(target_os = "ios"))]
    true
}

pub fn take_dropped() -> Vec<PathBuf> {
    DROPPED.lock().map(|mut files| std::mem::take(&mut *files)).unwrap_or_default()
}

/// Synchronize every visible UIKit slider with the current egui layout.
pub fn sync_sliders(sliders: &[lightcraft_ui_egui::widgets::NativeSlider]) {
    #[cfg(target_os = "ios")]
    {
        // UIKit hides controls not seen in this frame after all visible sliders are synchronized.
        unsafe { swift::photolight_begin_native_slider_frame() };
        for slider in sliders.iter().filter(|slider| slider.rect.width() > 0.0 && slider.rect.height() > 0.0) {
            if let Ok(id) = std::ffi::CString::new(slider.id.as_str()) {
                // SAFETY: the string remains alive for the call; Swift copies it.
                unsafe {
                    swift::photolight_sync_native_slider(
                        id.as_ptr(), slider.min, slider.max, slider.value,
                        slider.rect.min.x, slider.rect.min.y, slider.rect.width(), slider.track_y,
                        if slider.enabled { 1 } else { 0 },
                    );
                }
            }
        }
        unsafe { swift::photolight_finish_native_slider_frame() };
    }
    #[cfg(not(target_os = "ios"))]
    let _ = sliders;
}

/// Drain touch events produced by the native UIKit slider.
pub fn take_slider_events() -> Vec<NativeSliderEvent> {
    SLIDER_EVENTS.lock().map(|mut events| std::mem::take(&mut *events)).unwrap_or_default()
}

/// # Safety
/// `paths` must be null or a NUL-terminated string that stays valid for this call.
unsafe fn lines(paths: *const c_char) -> Vec<String> {
    if paths.is_null() {
        return Vec::new();
    }
    // SAFETY: not null, and NUL-terminated by this function's contract.
    let text = unsafe { CStr::from_ptr(paths) }.to_string_lossy();
    text.lines().filter(|line| !line.is_empty()).map(str::to_string).collect()
}

/// Swift's answer from the photo picker; an empty string means cancelled.
///
/// # Safety
/// `paths` must be null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn photolight_picked(paths: *const c_char) {
    // SAFETY: the caller's contract is the one `lines` asks for.
    let paths = unsafe { lines(paths) };
    if let Some(sender) = PICK.lock().ok().and_then(|mut pick| pick.take()) {
        let _ = sender.send(paths);
    }
    wake();
}

/// Files dropped on the app, already copied into its folder.
///
/// # Safety
/// `paths` must be null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn photolight_dropped(paths: *const c_char) {
    // SAFETY: the caller's contract is the one `lines` asks for.
    let paths = unsafe { lines(paths) };
    if let Ok(mut files) = DROPPED.lock() {
        files.extend(paths.into_iter().map(PathBuf::from));
    }
    wake();
}

/// The app's export writer: the file goes to the "PhotoLight Exports" album, whatever folder the
/// export named.
pub fn save_export(path: &str, bytes: &[u8]) -> Result<(), String> {
    let path = Path::new(path);
    let name = path.file_name().ok_or("the export has no file name")?;
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !matches!(extension.as_str(), "jpg" | "jpeg" | "png" | "tif" | "tiff") {
        return Err("PhotoLight can only save JPEG, PNG and TIFF exports to Photos so far".into());
    }
    let staged = std::env::temp_dir().join(name);
    std::fs::write(&staged, bytes).map_err(|e| format!("can't prepare the export: {e}"))?;
    let saved = add_to_photos(&staged);
    let _ = std::fs::remove_file(&staged);
    saved
}

#[cfg(target_os = "ios")]
fn add_to_photos(file: &Path) -> Result<(), String> {
    let path = std::ffi::CString::new(file.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: `path` is NUL-terminated and outlives the call, which does not keep the pointer.
    match unsafe { swift::photolight_save_to_photos(path.as_ptr()) } {
        0 => Ok(()),
        1 => Err("allow PhotoLight full access to Photos in Settings, then export again".into()),
        _ => Err("Photos could not save the export".into()),
    }
}

#[cfg(not(target_os = "ios"))]
fn add_to_photos(_file: &Path) -> Result<(), String> {
    Err("Photos is only available on iOS".into())
}


/// A native UIKit slider's touch/value event.
///
/// # Safety
/// `id` must be null or a NUL-terminated string valid for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn photolight_slider_event(id: *const c_char, value: f64, phase: u32) {
    if id.is_null() || !value.is_finite() {
        return;
    }
    // SAFETY: null was rejected and the Swift caller supplies a NUL-terminated string.
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    if phase > 3 {
        return;
    }
    if let Ok(mut events) = SLIDER_EVENTS.lock() {
        events.push(NativeSliderEvent { id, value, phase });
    }
    wake();
}
