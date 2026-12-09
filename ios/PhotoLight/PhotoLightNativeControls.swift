import UIKit

@_silgen_name("photolight_slider_event")
private func photolightSliderEvent(_ id: UnsafePointer<CChar>, _ value: Double, _ phase: UInt32)

private final class PhotoLightSliderTarget: NSObject {
    let controlID: String

    init(controlID: String) {
        self.controlID = controlID
    }

    @objc func began(_ sender: UISlider) { send(sender, phase: 0) }
    @objc func changed(_ sender: UISlider) { send(sender, phase: 1) }
    @objc func committed(_ sender: UISlider) { send(sender, phase: 2) }
    @objc func cancelled(_ sender: UISlider) { send(sender, phase: 3) }

    private func send(_ sender: UISlider, phase: UInt32) {
        controlID.withCString { photolightSliderEvent($0, Double(sender.value), phase) }
    }
}

private var photoLightSliders: [String: UISlider] = [:]
private var photoLightSliderTargets: [String: PhotoLightSliderTarget] = [:]
private var photoLightSeenSliders: Set<String> = []

private func photoLightKeyWindow() -> UIWindow? {
    UIApplication.shared.connectedScenes
        .compactMap { $0 as? UIWindowScene }
        .flatMap { $0.windows }
        .first { $0.isKeyWindow }
}

private func photoLightThumbImage() -> UIImage {
    let size = CGSize(width: 24, height: 24)
    return UIGraphicsImageRenderer(size: size).image { context in
        let rect = CGRect(x: 1, y: 1, width: 22, height: 22)
        context.cgContext.setShadow(offset: CGSize(width: 0, height: 1), blur: 2, color: UIColor.black.withAlphaComponent(0.65).cgColor)
        UIColor.white.setFill()
        context.cgContext.fillEllipse(in: rect)
        context.cgContext.setShadow(offset: .zero, blur: 0)
        UIColor(white: 0.22, alpha: 1).setStroke()
        context.cgContext.setLineWidth(1.5)
        context.cgContext.strokeEllipse(in: rect.insetBy(dx: 0.5, dy: 0.5))
    }
}

/// Start a synchronization pass. Controls not seen by the end of the pass are hidden.
@_cdecl("photolight_begin_native_slider_frame")
public func photoLightBeginNativeSliderFrame() {
    photoLightSeenSliders.removeAll(keepingCapacity: true)
}

/// UIKit owns touch tracking for each visible slider; egui still paints its track and value.
@_cdecl("photolight_sync_native_slider")
public func photoLightSyncNativeSlider(
    _ id: UnsafePointer<CChar>,
    _ minimum: Double,
    _ maximum: Double,
    _ value: Double,
    _ x: Float,
    _ y: Float,
    _ width: Float,
    _ trackY: Float,
    _ enabled: Int32
) {
    guard minimum.isFinite, maximum.isFinite, value.isFinite,
          x.isFinite, y.isFinite, width.isFinite, trackY.isFinite,
          width > 0, maximum > minimum,
          let window = photoLightKeyWindow() else { return }

    let controlID = String(cString: id)
    photoLightSeenSliders.insert(controlID)

    let slider: UISlider
    if let existing = photoLightSliders[controlID] {
        slider = existing
    } else {
        slider = UISlider(frame: .zero)
        slider.minimumTrackTintColor = .clear
        slider.maximumTrackTintColor = .clear
        slider.backgroundColor = .clear
        slider.isOpaque = false
        slider.isContinuous = true
        slider.setThumbImage(photoLightThumbImage(), for: .normal)
        slider.setThumbImage(photoLightThumbImage(), for: .highlighted)

        let target = PhotoLightSliderTarget(controlID: controlID)
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.began(_:)), for: .touchDown)
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.changed(_:)), for: .valueChanged)
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.committed(_:)), for: [.touchUpInside, .touchUpOutside])
        slider.addTarget(target, action: #selector(PhotoLightSliderTarget.cancelled(_:)), for: .touchCancel)
        photoLightSliderTargets[controlID] = target
        photoLightSliders[controlID] = slider
    }

    if slider.superview !== window {
        slider.removeFromSuperview()
        window.addSubview(slider)
    }

    // Centre the UIKit control on the actual painted track, not the enclosing semantic widget.
    // Extend its frame by half a thumb at each end so the travel matches egui's track endpoints.
    slider.frame = CGRect(
        x: CGFloat(x) - 12,
        y: CGFloat(trackY) - 22,
        width: CGFloat(width) + 24,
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

/// Hide sliders that are no longer part of the visible panel.
@_cdecl("photolight_finish_native_slider_frame")
public func photoLightFinishNativeSliderFrame() {
    for (id, slider) in photoLightSliders where !photoLightSeenSliders.contains(id) {
        if slider.isTracking {
            photoLightSliderTargets[id]?.cancelled(slider)
        }
        slider.isHidden = true
    }
}
