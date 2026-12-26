import Foundation
import Photos

private extension PHAssetResource {
    var backupName: String {
        if #available(macOS 27, *) { return filename ?? "Untitled" }
        else { return originalFilename }
    }

    var backupSize: Int64? {
        if #available(macOS 27, *) { return dataSize.map { Int64($0) } }
        else { return nil }
    }
}

/// Read-only access to Apple Photos.
struct PhotoLibrary: AssetSource {
    enum LibraryError: LocalizedError {
        case assetMissing
        var errorDescription: String? { "The item is no longer in Photos." }
    }

    let filter: PhotoFilter

    struct Album: Identifiable, Sendable {
        let id: String
        let name: String
    }

    private static func options() -> PHFetchOptions {
        let options = PHFetchOptions()
        options.sortDescriptors = [NSSortDescriptor(key: "creationDate", ascending: true)]
        options.includeAssetSourceTypes = .typeUserLibrary
        options.includeHiddenAssets = true
        options.includeAllBurstAssets = true
        return options
    }

    @concurrent
    static func catalog() async -> (albums: [Album], years: [Int]) {
        var albums = [Album]()
        PHAssetCollection.fetchAssetCollections(with: .album, subtype: .any, options: nil)
            .enumerateObjects { album, _, _ in
                albums.append(Album(id: album.localIdentifier, name: album.localizedTitle ?? "Untitled album"))
            }
        var years = Set<Int>()
        PHAsset.fetchAssets(with: options()).enumerateObjects { asset, _, stop in
            if Task.isCancelled { stop.pointee = true; return }
            if let date = asset.creationDate { years.insert(PhotoFilter.calendar.component(.year, from: date)) }
        }
        return (albums.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }, years.sorted(by: >))
    }

    @concurrent
    func assetIDs() async throws -> [String] {
        let options = Self.options()
        var ids = [String]()
        var seen = Set<String>()
        func collect(_ result: PHFetchResult<PHAsset>) {
            result.enumerateObjects { asset, _, stop in
                if Task.isCancelled { stop.pointee = true; return }
                guard filter.matches(date: asset.creationDate, isVideo: asset.mediaType == .video,
                                     isFavorite: asset.isFavorite, isHidden: asset.isHidden) else { return }
                if filter.albums.isEmpty || seen.insert(asset.localIdentifier).inserted {
                    ids.append(asset.localIdentifier)
                }
            }
        }

        if filter.albums.isEmpty {
            collect(PHAsset.fetchAssets(with: options))
        } else {
            let collections = PHAssetCollection.fetchAssetCollections(
                withLocalIdentifiers: Array(filter.albums), options: nil)
            guard collections.count == filter.albums.count else {
                throw DriveError("A selected album is unavailable. Review the album selection or Photos access.")
            }
            for i in 0..<collections.count {
                try Task.checkCancellation()
                collect(PHAsset.fetchAssets(in: collections.object(at: i), options: options))
            }
        }
        try Task.checkCancellation()
        return ids
    }

    /// The asset with its original files: no edited renditions and no adjustment data.
    /// The sort keeps the order, and with it the remote filenames, stable.
    private static func resources(of assetID: String) throws -> (asset: PHAsset, resources: [PHAssetResource]) {
        let options = PHFetchOptions()
        options.includeHiddenAssets = true
        options.includeAllBurstAssets = true
        guard let asset = PHAsset.fetchAssets(withLocalIdentifiers: [assetID], options: options).firstObject
        else { throw LibraryError.assetMissing }
        let originals: Set<PHAssetResourceType> = [.photo, .video, .audio, .alternatePhoto, .pairedVideo]
        return (asset, PHAssetResource.assetResources(for: asset)
            .filter { originals.contains($0.type) }
            .sorted { ($0.type.rawValue, $0.backupName) < ($1.type.rawValue, $1.backupName) })
    }

    @concurrent
    func originals(of assetID: String) async throws -> AssetOriginals {
        let (asset, resources) = try Self.resources(of: assetID)
        return AssetOriginals(createdAt: asset.creationDate,
                              files: resources.map { ($0.backupName, $0.backupSize) })
    }

    @concurrent
    func export(
        assetID: String, to directory: URL, progress: @escaping @Sendable (Double) -> Void
    ) async throws -> ExportedAsset {
        let (asset, resources) = try Self.resources(of: assetID)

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
