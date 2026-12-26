import Foundation
import FileProvider

// MARK: - Fakes

private struct FakeSource: AssetSource {
    /// Asset ID to filename and content.
    var assets: [(id: String, files: [(name: String, content: String)])]

    var unknownSizes = false

    func assetIDs() async throws -> [String] { assets.map(\.id) }

    func originals(of assetID: String) async throws -> AssetOriginals {
        AssetOriginals(createdAt: Date(timeIntervalSince1970: 1_718_000_000),
                       files: assets.first { $0.id == assetID }!.files.map {
                           ($0.name, unknownSizes ? nil : Int64($0.content.utf8.count))
                       })
    }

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
    func contents(of folder: String) async throws -> [RemoteItem]? {
        if let error = errors["list"] { throw error }
        var items = [String: RemoteItem]()
        for (path, data) in files where path.hasPrefix(folder + "/") {
            let parts = path.dropFirst(folder.count + 1).split(separator: "/").map(String.init)
            items[parts[0]] = RemoteItem(name: parts[0], folder: parts.count > 1, size: parts.count > 1 ? nil : Int64(data.count))
        }
        return items.isEmpty ? nil : Array(items.values)
    }
    func set(_ data: Data?, at path: String) { files[path] = data }
    func fail(_ key: String, _ error: any Error) { errors[key] = error }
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
    var filter = PhotoFilter()
    func matches(_ date: Date?, video: Bool = false, favorite: Bool = false, hidden: Bool = false) -> Bool {
        filter.matches(date: date, isVideo: video, isFavorite: favorite, isHidden: hidden)
    }
    let january = Date(timeIntervalSince1970: 1_735_689_600)
    let december = january.addingTimeInterval(-1)
    precondition(matches(nil) && matches(january, video: true, hidden: true))
    filter.years = [2024, 2025]
    filter.months = [1, 3]
    precondition(matches(january) && !matches(december) && !matches(nil))
    filter.months.insert(12)
    precondition(matches(december))
    filter.years.remove(2024)
    precondition(!matches(december))
    filter.media = .videos
    filter.favoritesOnly = true
    filter.includeHidden = false
    precondition(matches(january, video: true, favorite: true))
    precondition(!matches(january, favorite: true) && !matches(january, video: true))
    precondition(!matches(january, video: true, favorite: true, hidden: true))
    filter.albums = ["one", "two"]
    let saved = try JSONDecoder().decode(PhotoFilter.self, from: JSONEncoder().encode(filter))
    precondition(saved == filter)
    let counts = PhotoCounts(ids: ["one", "two", "three"], indexed: ["unrelated", "two"])
    precondition(counts.total == 3 && counts.synced == 1 && counts.remaining == 2)
    precondition(PhotoCounts(ids: [], indexed: ["one"]).fraction == 0)

    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: dir) }
    try await checkPhotoHistory(in: dir)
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
    let partialCounts = PhotoCounts(ids: try await source.assetIDs(), indexed: partial)
    precondition(partialCounts.synced == 1 && partialCounts.remaining == 1 && partialCounts.fraction == 0.5)
    await remote.clearErrors()
    try await engine.run { _ in }
    try await engine.run { _ in }
    let uploads = await remote.uploads
    let reopened = try SyncIndex(url: database)
    let paths = try await reopened.remotePaths(for: "live")!
    precondition(uploads == 3 && paths.count == 2 && paths[0].hasPrefix("Apple Photos/2024/06/IMG_"))
    precondition(!FileManager.default.fileExists(atPath: scratch.path))

    try await checkRebuild(source: source, remote: remote, original: reopened, in: dir)

    let replacement = dir.appendingPathComponent("replacement.sqlite")
    try await SyncIndex(url: replacement).insert(assetID: "live", remotePaths: paths)
    try SyncIndex.clearHistory(at: replacement)
    let fresh = try SyncIndex(url: replacement)
    let previous = try await fresh.syncedIDs()
    precondition(previous.isEmpty)
    let selected = SyncEngine(source: source, remote: remote, index: fresh,
                              folder: "Family/Backups", temporaryDirectory: scratch)
    try await selected.run { _ in }
    let newPaths = try await fresh.remotePaths(for: "live")!
    let originals = try await reopened.remotePaths(for: "live")
    precondition(newPaths.count == 2 && newPaths.allSatisfy { $0.hasPrefix("Family/Backups/2024/06/") })
    precondition(originals == paths)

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

private func checkRebuild(source: FakeSource, remote: FakeRemote, original: SyncIndex, in dir: URL) async throws {
    let index = try SyncIndex(url: dir.appendingPathComponent("rebuilt.sqlite"))
    func rebuild(_ source: FakeSource, folder: String = "Apple Photos") async throws -> SyncRebuild.Result {
        try await SyncRebuild(source: source, remote: remote, index: index, folder: folder).run { _ in }
    }
    var library = source
    library.assets.append(("new", [("IMG.HEIC", "never uploaded")]))
    let uploads = await remote.uploads

    // An item that is gone from Photos does not survive, a complete backup does.
    try await index.insert(assetID: "deleted", remotePaths: ["Apple Photos/2024/06/x"])
    let complete = try await rebuild(library)
    precondition(complete == .init(total: 3, matched: 2, unverified: 0))
    let ids = try await index.syncedIDs()
    precondition(ids == ["live", "other"])
    let paths = try await index.remotePaths(for: "live")!
    let expected = try await original.remotePaths(for: "live")!
    precondition(paths == expected)
    precondition(RemotePath.hash(inPath: paths[0]) == RemotePath.hash(of: "live"))
    precondition(RemotePath.hash(inPath: "Apple Photos/2024/06/IMG_0123456789ab-2") == "0123456789ab")
    precondition(RemotePath.hash(inPath: "Apple Photos/2024/06/IMG_1234.HEIC") == nil)

    // Failing keeps the index.
    await remote.fail("list", DAVConflict.locked)
    do { _ = try await rebuild(library); fatalError("Failed listing accepted") } catch is DAVConflict {}
    await remote.clearErrors()
    let kept = try await index.syncedIDs()
    precondition(kept == ids)

    // Half a Live Photo, a truncated file and an unknown size are not backups.
    let movie = await remote.files[paths[1]]!
    await remote.set(nil, at: paths[1])
    let half = try await rebuild(library)
    await remote.set(movie.dropLast(), at: paths[1])
    let truncated = try await rebuild(library)
    precondition(half == .init(total: 3, matched: 1, unverified: 1) && truncated == half)
    await remote.set(movie, at: paths[1])
    library.unknownSizes = true
    let unknown = try await rebuild(library)
    precondition(unknown == .init(total: 3, matched: 0, unverified: 2))
    library.unknownSizes = false
    let elsewhere = try await rebuild(library, folder: "Missing")
    precondition(elsewhere == .init(total: 3, matched: 0, unverified: 0))
    let transferred = await remote.uploads
    precondition(transferred == uploads)
    print("Photo index rebuild checks passed")
}

private func checkPhotoHistory(in directory: URL) async throws {
    let suite = "PhotoHistoryTests." + UUID().uuidString
    let defaults = UserDefaults(suiteName: suite)!
    defer { defaults.removePersistentDomain(forName: suite) }

    func mount(_ url: String, user: String = "alice") -> PhotoHistory {
        let account = Account(name: UUID().uuidString, server: URL(string: url)!, user: user)
        return PhotoHistory(account, defaults: defaults)
    }

    let original = mount("https://Cloud.Example.org:443/nc/")
    let legacy = directory.appendingPathComponent(original.account.id + ".photos.sqlite")
    try await SyncIndex(url: legacy).insert(assetID: "live", remotePaths: ["My Photos/still.heic", "My Photos/video.mov"])
    let key = "photos." + original.account.id
    defaults.set(true, forKey: key)
    defaults.set("My Photos", forKey: key + ".folder")
    let filters = try JSONEncoder().encode(PhotoFilter(years: [2025]))
    defaults.set(filters, forKey: key + ".filter")
    defaults.set(Date(timeIntervalSince1970: 123), forKey: key + ".last")
    original.detach()

    let url = "https://cloud.example.org/nc"
    for other in [mount(url, user: "bob"), mount("https://other.example.org/nc"),
                  mount("https://cloud.example.org/other"), mount("https://cloud.example.org:8443/nc")] {
        other.restore()
        precondition(other.key != key)
    }

    let restored = mount(url)
    restored.restore()
    precondition(restored.account.id != original.account.id && restored.key == key)
    precondition(!defaults.bool(forKey: restored.key))
    precondition(defaults.string(forKey: restored.key + ".folder") == "My Photos")
    precondition(defaults.data(forKey: restored.key + ".filter") == filters)
    precondition(defaults.object(forKey: restored.key + ".last") as? Date == Date(timeIntervalSince1970: 123))
    let reopened = try SyncIndex(url: directory.appendingPathComponent(restored.filename))
    let paths = try await reopened.remotePaths(for: "live")
    precondition(paths == ["My Photos/still.heic", "My Photos/video.mov"])
    let sameLogin = mount(url)
    sameLogin.restore()
    precondition(sameLogin.filename != restored.filename)
    restored.detach()
    let again = mount(url)
    again.restore()
    precondition(again.key == key)
    print("Photo history reattachment, repeat removal and account isolation checks passed")
}
