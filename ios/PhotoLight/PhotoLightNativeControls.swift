import UIKit

@_silgen_name("photolight_slider_event")
private func photolightSliderEvent(_ id: UnsafePointer<CChar>, _ value: Double, _ phase: UInt32)

/// Retains the UIKit target while the native Exposure slider is mounted.
private final class PhotoLightSliderTarget: NSObject {
    let controlID: String

    init(controlID: String) {
        self.controlID = controlID
    }

    @objc func began(_ sender: UISlider) {
        send(sender, phase: 0)
    }

    @objc func changed(_ sender: UISlider) {
        send(sender, phase: 1)
    }

    @objc func committed(_ sender: UISlider) {
        send(sender, phase: 2)
    }

    @objc func cancelled(_ sender: UISlider) {
        send(sender, phase: 3)
    }

    private func send(_ sender: UISlider, phase: UInt32) {
        controlID.withCString {
            photolightSliderEvent($0, Double(sender.value), phase)
        }
    }
}

private var photoLightExposureSlider: UISlider?
private var photoLightExposureTarget: PhotoLightSliderTarget?

private func photoLightKeyWindow() -> UIWindow? {
    UIApplication.shared.connectedScenes
        .compactMap { $0 as? UIWindowScene }
        .flatMap { $0.windows }
        .first { $0.isKeyWindow }
}

/// Called by Rust after each egui frame. The track remains painted by egui; this transparent
/// UISlider supplies UIKit's native touch tracking and a larger iPad-friendly hit target.
@_cdecl("photolight_sync_native_slider")
public func photoLightSyncNativeSlider(
    _ id: UnsafePointer<CChar>,
    _ minimum: Double,
    _ maximum: Double,
    _ value: Double,
    _ x: Float,
    _ y: Float,
    _ width: Float,
    _ height: Float,
    _ enabled: Int32
) {
    guard minimum.isFinite, maximum.isFinite, value.isFinite,
          width.isFinite, height.isFinite, width > 0, height > 0,
          let window = photoLightKeyWindow() else {
        return
    }

    let controlID = String(cString: id)
    guard controlID == "light.exposure" else {
        return
    }

    let slider: UISlider
    if let existing = photoLightExposureSlider {
        slider = existing
    } else {
        slider = UISlider(frame: .zero)
        slider.minimumTrackTintColor = .clear
        slider.maximumTrackTintColor = .clear
        slider.thumbTintColor = .white
        slider.backgroundColor = .clear
        slider.isOpaque = false
        slider.isContinuous = true
        slider.accessibilityLabel = "Exposure"

        let target = PhotoLightSliderTarget(controlID: controlID)
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.began(_:)), for: .touchDown)
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.changed(_:)), for: .valueChanged)
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.committed(_:)), for: [.touchUpInside, .touchUpOutside])
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.cancelled(_:)), for: .touchCancel)
        photoLightExposureTarget = target
        photoLightExposureSlider = slider
    }

    if slider.superview !== window {
        slider.removeFromSuperview()
        window.addSubview(slider)
    }

    slider.frame = CGRect(
        // UISlider keeps roughly half a thumb-width at each end of its frame.
        // Compensate so its thumb travel lines up with egui's actual track endpoints.
        x: CGFloat(x) - 14,
        y: CGFloat(y) + CGFloat(height) / 2 - 22,
        width: CGFloat(width) + 28,
        height: 44
    )
    slider.minimumValue = Float(minimum)
    slider.maximumValue = Float(maximum)
    if !slider.isTracking {
        slider.setValue(Float(value), animated: false)
    }
    slider.isEnabled = enabled != 0
    slider.isUserInteractionEnabled = enabled != 0
    slider.isHidden = enabled == 0
}

/// Remove the overlay when Exposure is no longer in the visible egui layout.
@_cdecl("photolight_hide_native_slider")
public func photoLightHideNativeSlider() {
    if let slider = photoLightExposureSlider, slider.isTracking {
        photoLightExposureTarget?.cancelled(slider)
    }
    photoLightExposureSlider?.removeFromSuperview()
    photoLightExposureSlider = nil
    photoLightExposureTarget = nil
}
