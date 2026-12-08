// Photos import and export and drag and drop for the Rust app (apps/lightcraft-ios/src/native.rs).
// Imported originals are copied into Documents/Imports; the Photos library items are not changed.

import Photos
import PhotosUI
import UIKit
import UniformTypeIdentifiers

private let exportAlbumTitle = "PhotoLight Exports"

/// Collects the results of loads that finish on background queues.
private final class ImportBatch: @unchecked Sendable {
    let group = DispatchGroup()
    private let lock = NSLock()
    private var paths: [String] = []
    private var failures = 0

    func finish(_ url: URL?) {
        lock.lock()
        if let url { paths.append(url.path) } else { failures += 1 }
        lock.unlock()
        group.leave()
    }

    func result() -> (paths: [String], failures: Int) {
        lock.lock()
        defer { lock.unlock() }
        return (paths.sorted(), failures)
    }
}

/// A fresh place for one imported file, so equal camera file names never collide.
private func importDestination(named name: String) -> URL? {
    let files = FileManager.default
    guard let documents = files.urls(for: .documentDirectory, in: .userDomainMask).first else { return nil }
    let folder = documents.appendingPathComponent("Imports/\(UUID().uuidString)", isDirectory: true)
    do {
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
    } catch {
        return nil
    }
    let safeName = name.replacingOccurrences(of: "/", with: "-").replacingOccurrences(of: "\n", with: " ")
    return folder.appendingPathComponent(safeName)
}

private func isRaw(_ identifier: String) -> Bool {
    UTType(identifier)?.conforms(to: .rawImage) ?? false
}

/// Copy a picked or dropped item, taking its raw representation when it offers one.
private func copyItem(_ provider: NSItemProvider, into batch: ImportBatch) {
    batch.group.enter()
    let types = provider.registeredTypeIdentifiers
    guard let type = types.first(where: isRaw)
        ?? types.first(where: { UTType($0)?.conforms(to: .image) ?? false })
    else {
        batch.finish(nil)
        return
    }
    let suggested = provider.suggestedName
    _ = provider.loadFileRepresentation(forTypeIdentifier: type) { url, _ in
        // The file at `url` is deleted when this closure returns, so copy it here.
        guard let url else { return batch.finish(nil) }
        var name = suggested ?? url.deletingPathExtension().lastPathComponent
        let fileExtension = url.pathExtension.isEmpty
            ? (UTType(type)?.preferredFilenameExtension ?? "")
            : url.pathExtension
        if !fileExtension.isEmpty && (name as NSString).pathExtension.lowercased() != fileExtension.lowercased() {
            name += ".\(fileExtension)"
        }
        guard let destination = importDestination(named: name),
              (try? FileManager.default.copyItem(at: url, to: destination)) != nil
        else { return batch.finish(nil) }
        batch.finish(destination)
    }
}

/// Copy an asset's original file. For a raw + JPEG pair this takes the raw one.
private func copyOriginal(_ asset: PHAsset, into batch: ImportBatch) -> Bool {
    let resources = PHAssetResource.assetResources(for: asset)
    guard let resource = resources.first(where: { isRaw($0.uniformTypeIdentifier) })
        ?? resources.first(where: { $0.type == .photo }),
        let destination = importDestination(named: resource.originalFilename)
    else { return false }

    batch.group.enter()
    let options = PHAssetResourceRequestOptions()
    options.isNetworkAccessAllowed = true // originals that are only in iCloud
    PHAssetResourceManager.default().writeData(for: resource, toFile: destination, options: options) { error in
        batch.finish(error == nil ? destination : nil)
    }
    return true
}

@MainActor
private func appWindow() -> UIWindow? {
    let windows = UIApplication.shared.connectedScenes
        .compactMap { $0 as? UIWindowScene }
        .flatMap { $0.windows }
    return windows.first(where: { $0.isKeyWindow }) ?? windows.first
}

@MainActor
private func topViewController() -> UIViewController? {
    var controller = appWindow()?.rootViewController
    while let presented = controller?.presentedViewController {
        controller = presented
    }
    return controller
}

@MainActor
private func tell(_ message: String) {
    let alert = UIAlertController(title: "PhotoLight", message: message, preferredStyle: .alert)
    alert.addAction(UIAlertAction(title: "OK", style: .default))
    topViewController()?.present(alert, animated: true)
}

@MainActor
private final class PhotoLightImporter: NSObject, PHPickerViewControllerDelegate,
    UIAdaptivePresentationControllerDelegate, UIDropInteractionDelegate {
    static let shared = PhotoLightImporter()
    private weak var dropView: UIView?

    func presentPicker() {
        // Ask first: full access is what lets the original raw file be read.
        PHPhotoLibrary.requestAuthorization(for: .readWrite) { @Sendable _ in
            DispatchQueue.main.async { PhotoLightImporter.shared.showPicker() }
        }
    }

    private func showPicker() {
        var configuration = PHPickerConfiguration(photoLibrary: .shared())
        configuration.filter = .images
        configuration.selectionLimit = 0
        configuration.preferredAssetRepresentationMode = .current
        let picker = PHPickerViewController(configuration: configuration)
        picker.delegate = self
        guard let presenter = topViewController() else { return deliverPicked([]) }
        presenter.present(picker, animated: true)
        picker.presentationController?.delegate = self
    }

    private func deliverPicked(_ paths: [String]) {
        paths.joined(separator: "\n").withCString { photolight_picked($0) }
    }

    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        deliverPicked([])
    }

    func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
        picker.dismiss(animated: true)
        let batch = ImportBatch()
        for result in results {
            let asset = result.assetIdentifier.flatMap {
                PHAsset.fetchAssets(withLocalIdentifiers: [$0], options: nil).firstObject
            }
            if let asset, copyOriginal(asset, into: batch) { continue }
            copyItem(result.itemProvider, into: batch)
        }
        batch.group.notify(queue: .main) {
            MainActor.assumeIsolated {
                let (paths, failures) = batch.result()
                PhotoLightImporter.shared.deliverPicked(paths)
                if failures > 0 { tell("\(failures) photo(s) could not be loaded.") }
            }
        }
    }

    func attachDrop() -> Bool {
        if dropView != nil { return true }
        guard let view = appWindow()?.rootViewController?.view else { return false }
        view.addInteraction(UIDropInteraction(delegate: self))
        dropView = view
        return true
    }

    func dropInteraction(_ interaction: UIDropInteraction, canHandle session: UIDropSession) -> Bool {
        session.hasItemsConforming(toTypeIdentifiers: [UTType.image.identifier])
    }

    func dropInteraction(_ interaction: UIDropInteraction, sessionDidUpdate session: UIDropSession) -> UIDropProposal {
        UIDropProposal(operation: .copy)
    }

    func dropInteraction(_ interaction: UIDropInteraction, performDrop session: UIDropSession) {
        let batch = ImportBatch()
        for item in session.items {
            copyItem(item.itemProvider, into: batch)
        }
        batch.group.notify(queue: .main) {
            MainActor.assumeIsolated {
                let (paths, failures) = batch.result()
                if !paths.isEmpty {
                    paths.joined(separator: "\n").withCString { photolight_dropped($0) }
                }
                if failures > 0 { tell("\(failures) dropped item(s) could not be loaded.") }
            }
        }
    }
}

/// Called by Rust on the main thread.
@_cdecl("photolight_present_picker")
public func photoLightPresentPicker() {
    MainActor.assumeIsolated { PhotoLightImporter.shared.presentPicker() }
}

/// Called by Rust on the main thread. False until there is a view to drop on.
@_cdecl("photolight_attach_drop")
public func photoLightAttachDrop() -> Bool {
    MainActor.assumeIsolated { PhotoLightImporter.shared.attachDrop() }
}

/// Save one exported file to the export album and wait for Photos to take it.
/// Returns 0 when saved, 1 without full Photos access, 2 when Photos refused the file.
@_cdecl("photolight_save_to_photos")
public func photoLightSaveToPhotos(_ path: UnsafePointer<CChar>) -> Int32 {
    guard PHPhotoLibrary.authorizationStatus(for: .readWrite) == .authorized else {
        // Does not wait: this may be the main thread, which the permission prompt needs.
        PHPhotoLibrary.requestAuthorization(for: .readWrite) { @Sendable _ in }
        return 1
    }
    let url = URL(fileURLWithPath: String(cString: path))
    let query = PHFetchOptions()
    query.predicate = NSPredicate(format: "title = %@", exportAlbumTitle)
    let album = PHAssetCollection.fetchAssetCollections(with: .album, subtype: .albumRegular, options: query).firstObject

    do {
        try PHPhotoLibrary.shared().performChangesAndWait {
            let creation = PHAssetCreationRequest.forAsset()
            let options = PHAssetResourceCreationOptions()
            options.originalFilename = url.lastPathComponent
            creation.addResource(with: .photo, fileURL: url, options: options)

            let albumChange: PHAssetCollectionChangeRequest?
            if let album {
                albumChange = PHAssetCollectionChangeRequest(for: album)
            } else {
                albumChange = PHAssetCollectionChangeRequest.creationRequestForAssetCollection(withTitle: exportAlbumTitle)
            }
            if let placeholder = creation.placeholderForCreatedAsset {
                albumChange?.addAssets([placeholder] as NSArray)
            }
        }
        return 0
    } catch {
        return 2
    }
}
