import UIKit

@_silgen_name("start_winit_app")
private func startWinitApp()

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    private static var didStartWinit = false

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else {
            return
        }

        // Winit 0.30 creates its UIWindow without a UIWindowScene. Install
        // the bridge before starting Winit so its window is attached as soon
        // as it is created.
        PhotoLightSetWindowScene(windowScene)

        guard !Self.didStartWinit else {
            return
        }
        Self.didStartWinit = true

        DispatchQueue.main.async {
            startWinitApp()
        }
    }
}
