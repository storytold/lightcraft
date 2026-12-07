//! iOS static-library host for PhotoLight.
//!
//! UIKit starts this exported entry point after UIApplicationMain has initialized. Winit owns
//! the rendering surface and lifecycle from there; the original LightCraft egui frontend is
//! reused without rebuilding its editing interface in SwiftUI.

#![forbid(unsafe_code)]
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
        self.0.ui(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.0.shutdown(std::time::Duration::from_secs(2));
        let _ = self.0.session.close_library();
    }
}

/// Called by the UIKit application delegate after UIApplicationMain has initialized.
///
/// # Safety
/// This function is an FFI entry point and takes no pointers or references from the caller.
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
            let app = LightcraftApp::new(Session::new(), Services::default());
            app.try_install_framework(&cc.egui_ctx)?;
            Ok(Box::new(PhotoLightHost(app)))
        }),
    );

    if let Err(error) = result {
        log::error!("PhotoLight failed to start: {error}");
    }
}
