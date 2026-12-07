import UIKit

@_silgen_name("start_winit_app")
private func startWinitApp()

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Let UIKit finish launching before Winit creates the app's rendering window.
        DispatchQueue.main.async {
            startWinitApp()
        }
        return true
    }

    func applicationWillResignActive(_ application: UIApplication) {
        // Winit receives the corresponding UIKit lifecycle event.
    }
}
