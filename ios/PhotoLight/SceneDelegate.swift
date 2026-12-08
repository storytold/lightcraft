import UIKit

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else {
            return
        }

        // Winit 0.30 creates its UIWindow without a UIWindowScene. The
        // bridge attaches Winit's windows to this scene.
        PhotoLightSetWindowScene(windowScene)
    }
}
