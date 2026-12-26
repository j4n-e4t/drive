import FileProvider

struct ExportedAsset: Sendable {
    struct File: Sendable {
        let url: URL
        let originalFilename: String
    }

    let createdAt: Date?
    let files: [File]
}

protocol AssetSource: Sendable {
    func assetIDs() async throws -> [String]
    /// Writes all original files of the asset into `directory`, always in the same order.
    func export(
        assetID: String, to directory: URL, progress: @escaping @Sendable (Double) -> Void
    ) async throws -> ExportedAsset
}

protocol RemoteStore: Sendable {
    func checkConnection() async throws
    /// The size of the file in bytes, or nil if it does not exist.
    func size(of path: String) async throws -> Int64?
    func createDirectory(_ path: String) async throws
    func upload(
        _ file: URL, to path: String, modifiedAt: Date?, progress: @escaping @Sendable (Double) -> Void
    ) async throws
}

struct SyncFailure: Identifiable, Equatable, Sendable {
    let id: String
    let name: String
    let reason: String
}

enum SyncEvent: Equatable, Sendable {
    case started(pending: Int)
    case downloading(progress: Double)
    case uploading(filename: String, progress: Double)
    case synced(assetID: String)
    case failed(SyncFailure)
}

enum SyncError: LocalizedError {
    case noOriginals
    case sizeMismatch(String)

    var errorDescription: String? {
        switch self {
        case .noOriginals: "Photos did not provide an original file."
        case .sizeMismatch(let name): "\(name) has a different size on Nextcloud. The remote file was left unchanged."
        }
    }
}

/// Exports every asset that is not in the index and uploads it.
struct SyncEngine: Sendable {
    let source: any AssetSource
    let remote: any RemoteStore
    let index: SyncIndex
    let folder: String
    let temporaryDirectory: URL

    /// Assets that fail are reported and skipped. Throws `CancellationError`
    /// when stopped, or the underlying error when continuing is pointless,
    /// for example because the server is offline.
    func run(onEvent: @escaping @Sendable (SyncEvent) -> Void) async throws {
        try Task.checkCancellation()
        try await remote.checkConnection()

        let synced = try await index.syncedIDs()
        let missing = try await source.assetIDs().filter { !synced.contains($0) }
        onEvent(.started(pending: missing.count))

        // Also clears leftovers of a run that crashed.
        try? FileManager.default.removeItem(at: temporaryDirectory)
        defer { try? FileManager.default.removeItem(at: temporaryDirectory) }

        var knownDirectories = Set<String>()
        for assetID in missing {
            try Task.checkCancellation()
            var name: String?
            do {
                try await sync(assetID, name: &name, knownDirectories: &knownDirectories, onEvent: onEvent)
                onEvent(.synced(assetID: assetID))
            } catch {
                if Task.isCancelled { throw CancellationError() }
                if Self.isFatal(error) { throw error }
                onEvent(.failed(SyncFailure(
                    id: assetID, name: name ?? "Unnamed item", reason: error.localizedDescription)))
            }
        }
    }

    private func sync(
        _ assetID: String, name: inout String?, knownDirectories: inout Set<String>,
        onEvent: @escaping @Sendable (SyncEvent) -> Void
    ) async throws {
        let directory = temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        onEvent(.downloading(progress: 0))
        let asset = try await source.export(assetID: assetID, to: directory) {
            onEvent(.downloading(progress: $0))
        }
        guard !asset.files.isEmpty else { throw SyncError.noOriginals }
        name = asset.files[0].originalFilename

        let paths = RemotePath.paths(
            folder: folder, assetID: assetID, createdAt: asset.createdAt,
            filenames: asset.files.map(\.originalFilename))

        for (file, path) in zip(asset.files, paths) {
            try Task.checkCancellation()
            name = file.originalFilename
            let attributes = try FileManager.default.attributesOfItem(atPath: file.url.path)
            let size = (attributes[.size] as? NSNumber)?.int64Value ?? 0

            // Already there if an earlier run was interrupted before indexing.
            if let existing = try await remote.size(of: path) {
                guard existing == size else { throw SyncError.sizeMismatch(file.originalFilename) }
                continue
            }

            try await createParents(of: path, known: &knownDirectories)
            try Task.checkCancellation()
            let filename = file.originalFilename
            onEvent(.uploading(filename: filename, progress: 0))
            try await remote.upload(file.url, to: path, modifiedAt: asset.createdAt) {
                onEvent(.uploading(filename: filename, progress: $0))
            }
            guard try await remote.size(of: path) == size else { throw SyncError.sizeMismatch(filename) }
        }

        try Task.checkCancellation()
        try await index.insert(assetID: assetID, remotePaths: paths)
    }

    private func createParents(of path: String, known: inout Set<String>) async throws {
        var directory = ""
        for component in path.split(separator: "/").dropLast() {
            directory += directory.isEmpty ? String(component) : "/\(component)"
            if known.contains(directory) { continue }
            try Task.checkCancellation()
            try await remote.createDirectory(directory)
            known.insert(directory)
        }
    }

    /// Errors that would hit every remaining asset too. Timeouts and dropped
    /// connections are not among them: a single oversized video can cause those,
    /// and it must not block everything behind it.
    private static func isFatal(_ error: any Error) -> Bool {
        switch error {
        case is SyncIndex.IndexError: true
        case let error as NSFileProviderError:
            [.notAuthenticated, .serverUnreachable, .insufficientQuota].contains(error.code)
        case let error as URLError:
            [.notConnectedToInternet, .cannotFindHost, .cannotConnectToHost, .dnsLookupFailed,
             .secureConnectionFailed, .serverCertificateUntrusted, .serverCertificateHasBadDate,
             .serverCertificateHasUnknownRoot, .appTransportSecurityRequiresSecureConnection]
                .contains(error.code)
        default: false
        }
    }
}
