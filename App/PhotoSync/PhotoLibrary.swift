import Foundation
import Photos

private extension PHAssetResource {
    var backupName: String {
        if #available(macOS 27, *) { return filename ?? "Untitled" }
        return originalFilename
    }
}

/// Read-only access to Apple Photos.
struct PhotoLibrary: AssetSource {
    enum LibraryError: LocalizedError {
        case assetMissing
        var errorDescription: String? { "The item is no longer in Photos." }
    }

    @concurrent
    func assetIDs() async -> [String] {
        let options = PHFetchOptions()
        options.sortDescriptors = [NSSortDescriptor(key: "creationDate", ascending: true)]
        options.includeAssetSourceTypes = .typeUserLibrary
        options.includeHiddenAssets = true
        options.includeAllBurstAssets = true

        var ids: [String] = []
        PHAsset.fetchAssets(with: options).enumerateObjects { asset, _, stop in
            if Task.isCancelled { stop.pointee = true; return }
            ids.append(asset.localIdentifier)
        }
        return ids
    }

    @concurrent
    func export(
        assetID: String, to directory: URL, progress: @escaping @Sendable (Double) -> Void
    ) async throws -> ExportedAsset {
        let options = PHFetchOptions()
        options.includeHiddenAssets = true
        options.includeAllBurstAssets = true
        guard let asset = PHAsset.fetchAssets(withLocalIdentifiers: [assetID], options: options).firstObject
        else { throw LibraryError.assetMissing }

        // Originals only: no edited renditions and no adjustment data. The sort
        // keeps the order, and with it the remote filenames, stable.
        let originals: Set<PHAssetResourceType> = [.photo, .video, .audio, .alternatePhoto, .pairedVideo]
        let resources = PHAssetResource.assetResources(for: asset)
            .filter { originals.contains($0.type) }
            .sorted { ($0.type.rawValue, $0.backupName) < ($1.type.rawValue, $1.backupName) }

        var files: [ExportedAsset.File] = []
        for (position, resource) in resources.enumerated() {
            try Task.checkCancellation()
            let url = directory.appending(path: String(position))
            let count = Double(resources.count)
            try await ResourceDownload(destination: url).run(resource) {
                progress((Double(position) + $0) / count)
            }
            files.append(.init(url: url, originalFilename: resource.backupName))
        }
        return ExportedAsset(createdAt: asset.creationDate, files: files)
    }
}

/// Streams one resource to disk. Unlike `writeData(for:toFile:)`, this can be
/// cancelled while a large original is still downloading from iCloud.
private final class ResourceDownload: @unchecked Sendable {
    private let destination: URL
    private let lock = NSLock()
    // Guarded by `lock`.
    private var continuation: CheckedContinuation<Void, any Error>?
    private var request: PHAssetResourceDataRequestID?
    private var file: FileHandle?
    private var finished = false

    init(destination: URL) { self.destination = destination }

    func run(_ resource: PHAssetResource, progress: @escaping @Sendable (Double) -> Void) async throws {
        try Data().write(to: destination)
        file = try FileHandle(forWritingTo: destination)

        let options = PHAssetResourceRequestOptions()
        options.isNetworkAccessAllowed = true
        options.progressHandler = progress

        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                let alreadyFinished = lock.withLock {
                    if !finished { self.continuation = continuation }
                    return finished
                }
                if alreadyFinished { return continuation.resume(throwing: CancellationError()) }

                let request = PHAssetResourceManager.default().requestData(
                    for: resource, options: options,
                    dataReceivedHandler: { @Sendable in self.write($0) },
                    completionHandler: { @Sendable in self.finish($0) })

                let cancelNow = lock.withLock {
                    self.request = request
                    return finished
                }
                if cancelNow { PHAssetResourceManager.default().cancelDataRequest(request) }
            }
        } onCancel: {
            finish(CancellationError(), cancelRequest: true)
        }
    }

    private func write(_ data: Data) {
        do {
            try lock.withLock { try file?.write(contentsOf: data) }
        } catch {
            finish(error, cancelRequest: true)
        }
    }

    private func finish(_ error: (any Error)?, cancelRequest: Bool = false) {
        let (continuation, request, closeError) = lock.withLock {
            () -> (CheckedContinuation<Void, any Error>?, PHAssetResourceDataRequestID?, (any Error)?) in
            guard !finished else { return (nil, nil, nil) }
            finished = true
            var closeError: (any Error)?
            do { try file?.close() } catch { closeError = error }
            file = nil
            defer { self.continuation = nil }
            return (self.continuation, self.request, closeError)
        }
        if cancelRequest, let request { PHAssetResourceManager.default().cancelDataRequest(request) }
        if let error = error ?? closeError {
            continuation?.resume(throwing: error)
        } else {
            continuation?.resume()
        }
    }
}
