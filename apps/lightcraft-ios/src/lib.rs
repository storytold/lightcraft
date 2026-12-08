//! iOS static-library host for PhotoLight.
//!
//! `main.swift` calls this exported entry point before UIKit is running, so Winit can call
//! UIApplicationMain and own the rendering surface and lifecycle; the original LightCraft egui frontend is
//! reused without rebuilding its editing interface in SwiftUI.

#![deny(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use lightcraft_engine::Session;
use lightcraft_ui_egui::{LightcraftApp, Services};

struct PhotoLightHost(LightcraftApp);

impl eframe::App for PhotoLightHost {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.0.logic(ctx);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.raw_input_hook(ctx, raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // egui's root covers the whole screen. Keep the app clear of the home indicator and
        // other system areas, and fill what is left around it.
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        let safe_area = ui.ctx().content_rect();
        let mut safe_ui = ui.new_child(egui::UiBuilder::new().max_rect(safe_area));
        self.0.ui(&mut safe_ui);
    }

    fn on_exit(&mut self) {
        let _ = self.0.shutdown(std::time::Duration::from_secs(2));
        let _ = self.0.session.close_library();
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
        viewport: egui::ViewportBuilder::default()
            .with_title("PhotoLight")
            .with_inner_size([1024.0, 768.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "PhotoLight",
        options,
        Box::new(|cc| {
            // Apps built with Xcode 27 can only hide the status bar from their view controller.
            #[cfg(target_os = "ios")]
            if let Some(window) = cc.winit_window() {
                use winit::platform::ios::WindowExtIOS as _;
                window.set_prefers_status_bar_hidden(true);
            }
            let app = LightcraftApp::new(Session::new(), Services::default());
            app.try_install_framework(&cc.egui_ctx)?;
            Ok(Box::new(PhotoLightHost(app)))
        }),
    );

    if let Err(error) = result {
        log::error!("PhotoLight failed to start: {error}");
    }
}
