import FileProvider
import Observation
import Photos

@MainActor @Observable
final class PhotoBackup {
    let account: Account
    private(set) var automatic = false
    private(set) var folder: String?
    private(set) var running = false
    private(set) var rebuilding = false
    private(set) var stopping = false
    private(set) var rebuildResult: SyncRebuild.Result?
    /// Changes when the index was replaced, so that shown counts are out of date.
    private(set) var revision = 0
    private(set) var operation = ""
    private(set) var progress: Double?
    private(set) var counts: PhotoCounts?
    private(set) var filter = PhotoFilter()
    private(set) var convertsHEIC = false
    private(set) var completed = 0
    private(set) var failures = [SyncFailure]()
    private(set) var problem: String?
    private(set) var lastSync: Date?
    var onErrorsChanged: () -> Void = {}

    /// Whether `counts` comes from the current run rather than an earlier preview.
    private var counted = false
    private var task: Task<Void, Never>?
    private var timer: Task<Void, Never>?
    private let history: PhotoHistory
    private var key: String { history.key }
    var errorCount: Int { failures.count + (problem == nil ? 0 : 1) }

    init(account: Account) {
        self.account = account
        history = PhotoHistory(account)
        convertsHEIC = UserDefaults.standard.bool(forKey: key + ".jpeg")
        if let data = UserDefaults.standard.data(forKey: key + ".filter") {
            do { filter = try JSONDecoder().decode(PhotoFilter.self, from: data) }
            catch {
                problem = "Could not load photo filters. Review the selection before syncing."
                UserDefaults.standard.set(false, forKey: key)
            }
        }
        folder = UserDefaults.standard.string(forKey: key + ".folder")
        if folder != nil {
            automatic = UserDefaults.standard.bool(forKey: key)
            lastSync = UserDefaults.standard.object(forKey: key + ".last") as? Date
        }
    }

    /// Applies to photos that are not backed up yet.
    func setConvertsHEIC(_ enabled: Bool) {
        guard !running else { return }
        convertsHEIC = enabled
        UserDefaults.standard.set(enabled, forKey: key + ".jpeg")
    }

    func updateFilter(_ selection: PhotoFilter) {
        guard !running, selection != filter else { return }
        do {
            UserDefaults.standard.set(try JSONEncoder().encode(selection), forKey: key + ".filter")
            filter = selection
            counts = nil
            failures = []
            problem = nil
            onErrorsChanged()
        } catch { problem = error.localizedDescription }
    }

    func preview() async throws {
        guard !running else { return }
        let selection = filter
        let ids = try await PhotoLibrary(filter: selection).assetIDs()
        let url = try history.database()
        let indexed = FileManager.default.fileExists(atPath: url.path)
            ? try await SyncIndex(url: url).syncedIDs() : []
        try Task.checkCancellation()
        guard !running, selection == filter else { return }
        counts = PhotoCounts(ids: ids, indexed: indexed)
    }

    private func resetHistory() throws {
        setAutomatic(false)
        try SyncIndex.clearHistory(at: history.database())
        UserDefaults.standard.removeObject(forKey: key + ".last")
        lastSync = nil
        rebuildResult = nil
        revision += 1
        counts = nil
        problem = nil
        failures = []
        onErrorsChanged()
    }

    /// Forgets which photos are backed up. Destination, filters and all files stay.
    func reset() throws {
        guard !running else { throw DriveError("Stop the photo sync first.") }
        try resetHistory()
    }

    func rebuild() {
        guard !running, let folder else { return }
        timer?.cancel()
        running = true
        rebuilding = true
        rebuildResult = nil
        operation = "Comparing Photos with Nextcloud…"
        progress = nil
        problem = nil
        failures = []
        onErrorsChanged()
        task = Task { [self] in
            defer {
                running = false
                rebuilding = false
                stopping = false
                progress = nil
                task = nil
                revision += 1
                onErrorsChanged()
                if automatic { scheduleNext() }
            }
            guard await allowed() else { return }
            do {
                let rebuild = try SyncRebuild(
                    source: PhotoLibrary(filter: PhotoFilter()),
                    remote: DAV(account: account, secrets: account.credentials()),
                    index: SyncIndex(url: history.database()), folder: folder)
                let (steps, continuation) = AsyncStream.makeStream(of: Double.self, bufferingPolicy: .bufferingNewest(1))
                async let run: SyncRebuild.Result = {
                    defer { continuation.finish() }
                    return try await rebuild.run { continuation.yield($0) }
                }()
                for await step in steps { progress = step }
                rebuildResult = try await run
            } catch {
                if !Task.isCancelled { problem = error.localizedDescription }
            }
        }
    }

    private func allowed() async -> Bool {
        let access = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
        guard !Task.isCancelled else { return false }
        if access == .authorized || access == .limited { return true }
        problem = "Allow access in System Settings → Privacy & Security → Photos."
        setAutomatic(false)
        return false
    }

    private func scheduleNext() {
        timer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(900))
            if !Task.isCancelled { self?.start() }
        }
    }

    func chooseFolder(_ path: [String]) throws {
        guard !running, path.allSatisfy(validName) else { throw DriveError("Cannot change the destination now.") }
        let destination = path.joined(separator: "/")
        guard destination != folder else { return }
        try resetHistory()
        folder = destination
        UserDefaults.standard.set(destination, forKey: key + ".folder")
    }

    func setAutomatic(_ enabled: Bool) {
        guard !enabled || folder != nil else { return }
        automatic = enabled
        UserDefaults.standard.set(enabled, forKey: key)
        timer?.cancel()
        if enabled { start() } else { stop() }
    }

    /// Only a sync the user started by hand shows a Live Activity.
    func start(manually manual: Bool = false) {
        guard !running, let folder else { return }
        timer?.cancel()
        running = true
        operation = "Checking access to Photos…"
        completed = 0
        counted = false
        progress = nil
        problem = nil
        failures = []
        onErrorsChanged()
        let endActivity = manual ? showActivity() : nil
        task = Task { [self] in
            defer {
                endActivity?()
                running = false
                stopping = false
                task = nil
                onErrorsChanged()
                if automatic { scheduleNext() }
            }
            guard await allowed() else { return }
            do {
                operation = "Checking Nextcloud and Photos…"
                let engine = try SyncEngine(
                    source: PhotoLibrary(filter: filter),
                    remote: DAV(account: account, secrets: account.credentials()),
                    index: SyncIndex(url: history.database()),
                    folder: folder,
                    temporaryDirectory: URL.temporaryDirectory.appendingPathComponent(key),
                    convertsHEIC: convertsHEIC)
                let (events, continuation) = AsyncStream.makeStream(of: SyncEvent.self)
                async let run: Void = {
                    defer { continuation.finish() }
                    try await engine.run { continuation.yield($0) }
                }()
                for await event in events { handle(event) }
                try await run
                try Task.checkCancellation()
                if failures.isEmpty {
                    lastSync = .now
                    UserDefaults.standard.set(lastSync, forKey: key + ".last")
                }
            } catch {
                if !Task.isCancelled { problem = error.localizedDescription }
            }
            if completed > 0, let manager = NSFileProviderManager(for: account.domain) {
                do { try await manager.signalEnumerator(for: .workingSet) }
                catch { NSLog("Photo backup refresh failed (%ld)", (error as NSError).code) }
            }
        }
    }

    /// Returns the action that removes the activity when the run is over.
    private func showActivity() -> (@MainActor () -> Void)? {
        guard #available(macOS 27.3, *) else { return nil }
        let activity = PhotoActivity(account: account.name) { [weak self] in
            guard let self else { return nil }
            guard counted, let counts else { return .init(phase: .preparing) }
            return .init(phase: .syncing, synced: counts.synced, total: counts.total, failures: failures.count)
        }
        return { activity?.end() }
    }

    func stop() {
        guard running else { return }
        stopping = true
        task?.cancel()
    }

    func disconnect() async {
        setAutomatic(false)
        await task?.value
    }

    private func handle(_ event: SyncEvent) {
        switch event {
        case .started(let initial):
            counts = initial
            counted = true
        case .downloading(let fraction):
            operation = "Getting original from Photos…"
            progress = fraction
        case .uploading(let filename, let fraction):
            operation = "Uploading " + filename
            progress = fraction
        case .synced:
            completed += 1
            counts?.synced += 1
        case .failed(let failure):
            failures.append(failure)
            onErrorsChanged()
        }
    }
}
