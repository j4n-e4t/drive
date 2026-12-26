import Foundation
import FileProvider

// MARK: - Fakes

private struct FakeSource: AssetSource {
    /// Asset ID to filename and content.
    var assets: [(id: String, files: [(name: String, content: String)])]

    func assetIDs() async throws -> [String] { assets.map(\.id) }

    func export(
        assetID: String, to directory: URL, progress: @escaping @Sendable (Double) -> Void
    ) async throws -> ExportedAsset {
        let files = try assets.first { $0.id == assetID }!.files.enumerated().map { position, file in
            let url = directory.appending(path: "\(position)")
            try Data(file.content.utf8).write(to: url)
            return ExportedAsset.File(url: url, originalFilename: file.name)
        }
        return ExportedAsset(createdAt: Date(timeIntervalSince1970: 1_718_000_000), files: files)
    }
}

private actor FakeRemote: RemoteStore {
    var files: [String: Data] = [:]
    var uploads = 0
    var errors: [String: any Error]
    var truncates = false

    init(errors: [String: any Error] = [:], truncates: Bool = false) {
        self.errors = errors
        self.truncates = truncates
    }

    func clearErrors() { errors = [:] }
    func checkConnection() async throws {}
    func size(of path: String) async throws -> Int64? { files[path].map { Int64($0.count) } }
    func createDirectory(_ path: String) async throws {}
    func upload(
        _ file: URL, to path: String, modifiedAt: Date?, progress: @escaping @Sendable (Double) -> Void
    ) async throws {
        for (fragment, error) in errors where path.contains(fragment) { throw error }
        uploads += 1
        let data = try Data(contentsOf: file)
        files[path] = truncates ? data.dropLast() : data
    }
}

func checkPhotos() async throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: dir) }
    let database = dir.appendingPathComponent("account.sqlite")
    let index = try SyncIndex(url: database)
    let source = FakeSource(assets: [("live", [("IMG.HEIC", "image"), ("IMG.MOV", "movie")]),
                                    ("other", [("IMG.HEIC", "other")])])
    let remote = FakeRemote(errors: [".MOV": DAVConflict.locked])
    let scratch = dir.appendingPathComponent("originals")
    let engine = SyncEngine(source: source, remote: remote, index: index,
                            folder: "Apple Photos", temporaryDirectory: scratch)
    try await engine.run { _ in }
    let partial = try await index.syncedIDs()
    precondition(partial == ["other"])
    await remote.clearErrors()
    try await engine.run { _ in }
    try await engine.run { _ in }
    let uploads = await remote.uploads
    let reopened = try SyncIndex(url: database)
    let paths = try await reopened.remotePaths(for: "live")!
    precondition(uploads == 3 && paths.count == 2 && paths[0].hasPrefix("Apple Photos/2024/06/IMG_"))
    precondition(!FileManager.default.fileExists(atPath: scratch.path))

    let other = try SyncIndex(url: dir.appendingPathComponent("other.sqlite"))
    let truncated = FakeRemote(truncates: true)
    let second = SyncEngine(source: source, remote: truncated, index: other, folder: "Apple Photos",
                            temporaryDirectory: scratch)
    try await second.run { _ in }
    try await second.run { _ in }
    let missing = try await other.syncedIDs()
    let attempts = await truncated.uploads
    precondition(missing.isEmpty && attempts == 2)
    do {
        try await Task {
            withUnsafeCurrentTask { $0?.cancel() }
            try await second.run { _ in }
        }.value
        fatalError("Cancelled photo sync ran")
    } catch is CancellationError {}
    print("Photo backup, Live Photo resume, account isolation and cancellation checks passed")
}
