@_silgen_name("start_winit_app")
private func startWinitApp()

// Winit must own UIApplicationMain: its event loop calls it and panics if a
// UIApplication already exists, so nothing here may start UIKit first.
startWinitApp()
