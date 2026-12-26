import FileProvider
import Observation
import Photos

@MainActor @Observable
final class PhotoBackup {
    let account: Account
    private(set) var automatic: Bool
    private(set) var running = false
    private(set) var stopping = false
    private(set) var operation = ""
    private(set) var progress: Double?
    private(set) var pending = 0
    private(set) var completed = 0
    private(set) var failures = [SyncFailure]()
    private(set) var problem: String?
    private(set) var lastSync: Date?
    var onErrorsChanged: () -> Void = {}

    private var task: Task<Void, Never>?
    private var timer: Task<Void, Never>?
    private var key: String { "photos.\(account.id)" }
    var errorCount: Int { failures.count + (problem == nil ? 0 : 1) }

    init(account: Account) {
        self.account = account
        automatic = UserDefaults.standard.bool(forKey: "photos.\(account.id)")
        lastSync = UserDefaults.standard.object(forKey: key + ".last") as? Date
    }

    func setAutomatic(_ enabled: Bool) {
        automatic = enabled
        UserDefaults.standard.set(enabled, forKey: key)
        timer?.cancel()
        if enabled { start() } else { stop() }
    }

    func start() {
        guard !running else { return }
        timer?.cancel()
        running = true
        operation = "Checking access to Photos…"
        pending = 0
        completed = 0
        progress = nil
        problem = nil
        failures = []
        onErrorsChanged()
        task = Task { [self] in
            defer {
                running = false
                stopping = false
                task = nil
                onErrorsChanged()
                if automatic {
                    timer = Task { [weak self] in
                        try? await Task.sleep(for: .seconds(900))
                        if !Task.isCancelled { self?.start() }
                    }
                }
            }
            let access = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
            guard !Task.isCancelled else { return }
            guard access == .authorized || access == .limited else {
                problem = "Allow access in System Settings → Privacy & Security → Photos."
                setAutomatic(false)
                return
            }
            do {
                operation = "Checking Nextcloud and Photos…"
                let engine = try SyncEngine(
                    source: PhotoLibrary(),
                    remote: DAV(account: account, secrets: account.credentials()),
                    index: SyncIndex(url: account.file("photos.sqlite")),
                    folder: "Apple Photos",
                    temporaryDirectory: URL.temporaryDirectory.appendingPathComponent(key))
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

    func stop() {
        guard running else { return }
        stopping = true
        task?.cancel()
    }

    func disconnect() async {
        setAutomatic(false)
        await task?.value
        UserDefaults.standard.removeObject(forKey: key)
        UserDefaults.standard.removeObject(forKey: key + ".last")
    }

    private func handle(_ event: SyncEvent) {
        switch event {
        case .started(let count): pending = count
        case .downloading(let fraction):
            operation = "Getting original from Photos…"
            progress = fraction
        case .uploading(let filename, let fraction):
            operation = "Uploading " + filename
            progress = fraction
        case .synced: completed += 1
        case .failed(let failure):
            failures.append(failure)
            onErrorsChanged()
        }
    }
}
