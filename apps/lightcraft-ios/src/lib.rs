//! iOS static-library host for PhotoLight.
//!
//! `main.swift` calls this exported entry point before UIKit is running, so Winit can call
//! UIApplicationMain and own the rendering surface and lifecycle; the original LightCraft egui frontend is
//! reused without rebuilding its editing interface in SwiftUI.

#![deny(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod library;
mod native;

use std::path::PathBuf;
use std::sync::Arc;

use lightcraft_ui_egui::{LightcraftApp, Services};

struct PhotoLightHost {
    app: LightcraftApp,
    accepts_drops: bool,
}

/// A file iPadOS dropped on the app, in the form egui's own drops take.
#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn services() -> Services {
    Services {
        picker: Some(Box::new(native::pick)),
        write: Some(Box::new(native::save_export)),
        write_shared: Some(Arc::new(native::save_export)),
        ..Services::default()
    }
}

impl eframe::App for PhotoLightHost {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        for event in native::take_slider_events() {
            let Some(spec) = lightcraft_develop::controls::find(&event.id) else { continue };
            match event.phase {
                0 => {
                    let _ = self.app.run("develop.beginInteraction", serde_json::json!({"label": spec.label}));
                }
                1 => {
                    let _ = self.app.run("develop.set", serde_json::json!({"control": event.id, "value": event.value}));
                }
                2 => {
                    let _ = self.app.run("develop.set", serde_json::json!({"control": event.id, "value": event.value}));
                    let _ = self.app.run("develop.endInteraction", serde_json::json!({}));
                }
                3 => {
                    let _ = self.app.run("develop.cancelInteraction", serde_json::json!({}));
                }
                _ => {}
            }
        }
        self.app.logic(ctx);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        raw.dropped_files.extend(native::take_dropped().into_iter().map(|path| Arc::new(Dropped(path)) as egui::DroppedFileHandle));
        self.app.raw_input_hook(ctx, raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // egui's root covers the whole screen. Keep the app clear of the home indicator and
        // other system areas, and fill what is left around it.
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        let safe_area = ui.ctx().content_rect();
        lightcraft_ui_egui::widgets::begin_native_slider_frame(ui.ctx());
        let mut safe_ui = ui.new_child(egui::UiBuilder::new().max_rect(safe_area));
        self.app.ui(&mut safe_ui);
        let native_sliders = lightcraft_ui_egui::widgets::take_native_sliders(ui.ctx());
        native::sync_sliders(&native_sliders);
        if !self.accepts_drops {
            self.accepts_drops = native::attach_drop();
        }
    }

    fn on_exit(&mut self) {
        let _ = self.app.shutdown(std::time::Duration::from_secs(2));
        let _ = self.app.session.close_library();
    }
}

/// Called by `main.swift`; does not return, because Winit runs UIApplicationMain.
///
/// # Safety
/// This function is an FFI entry point and takes no pointers or references from the caller.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn start_winit_app() {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default().with_title("PhotoLight").with_inner_size([1024.0, 768.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "PhotoLight",
        options,
        Box::new(|cc| {
            // Apps built with Xcode 27 can only hide the status bar from their view controller.
            #[cfg(target_os = "ios")]
            if let Some(window) = cc.winit_window() {
                use winit::platform::ios::{ScreenEdge, WindowExtIOS as _};
                window.set_prefers_status_bar_hidden(true);
                // Give the app's controls priority at the top and bottom edges.
                // iPadOS still allows its system gestures after the follow-up gesture.
                window.set_preferred_screen_edges_deferring_system_gestures(
                    ScreenEdge::TOP | ScreenEdge::BOTTOM,
                );
            }
            native::set_context(cc.egui_ctx.clone());
            let (session, problem) = library::open();
            let mut app = LightcraftApp::new(session, services());
            app.library_problem = problem;
            app.try_install_framework(&cc.egui_ctx)?;
            Ok(Box::new(PhotoLightHost { app, accepts_drops: false }))
        }),
    );

    if let Err(error) = result {
        log::error!("PhotoLight failed to start: {error}");
    }
}
