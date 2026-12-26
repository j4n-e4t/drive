import FileProvider

// File Provider owns pending file data. Serialize DAV operations and index commits per domain.
final class Store {
    let domain: NSFileProviderDomain
    let manager: NSFileProviderManager?
    private let lock = NSLock()
    private var tail: Task<Void, Never>?
    private(set) var index = Index()
    private var loaded = false
    private var events = [String]()

    init(_ domain: NSFileProviderDomain) {
        self.domain = domain
        manager = NSFileProviderManager(for: domain)
    }

    private func log(_ message: String, account: Account) {
        events.insert("\(Date().formatted())  \(message)", at: 0)
        events = Array(events.prefix(100))
        do { try events.joined(separator: "\n").write(to: account.file("activity"), atomically: true, encoding: .utf8) }
        catch { NSLog("NCDrive activity write failed (%ld)", (error as NSError).code) }
    }

    @discardableResult
    func run<T>(_ label: String, _ operation: @escaping (DAV) async throws -> T,
                finish: @escaping (Result<T, Error>) -> Void) -> Progress {
        let progress = Progress(totalUnitCount: 1)
        lock.lock()
        defer { lock.unlock() }
        let previous = tail
        let task = Task {
            await previous?.value
            var account: Account?
            do {
                try Task.checkCancellation()
                let current = try Account.load(domain.identifier.rawValue)
                account = current
                let url = try current.file("index")
                if !loaded {
                    if FileManager.default.fileExists(atPath: url.path) {
                        index = try JSONDecoder().decode(Index.self, from: Data(contentsOf: url))
                    }
                    events = (try? String(contentsOf: current.file("activity"), encoding: .utf8).components(separatedBy: "\n")) ?? []
                    loaded = true
                }
                let dav = DAV(account: current, secrets: try current.credentials())
                if !label.isEmpty { log("Started · " + label, account: current) }
                let anchor = index.anchor
                let result = try await operation(dav)
                if anchor != index.anchor {
                    try JSONEncoder().encode(index).write(to: url, options: .atomic)
                }
                if !label.isEmpty { log("Finished · " + label, account: current) }
                progress.completedUnitCount = 1
                finish(.success(result))
            } catch {
                loaded = false
                if let account { log("\(label) · \(error.localizedDescription)", account: account) }
                if Task.isCancelled { finish(.failure(CocoaError(.userCancelled))) }
                else if error is URLError { finish(.failure(NSFileProviderError(.serverUnreachable))) }
                else if let rejection = error as? RejectedDeletion {
                    finish(.failure(rejection.providerError))
                }
                else if error is DriveError || error is DAVConflict || error is EditConflict || error is UnexpectedStatus { finish(.failure(NSFileProviderError(.cannotSynchronize))) }
                else { finish(.failure(error)) }
            }
        }
        tail = task
        progress.cancellationHandler = { task.cancel() }
        return progress
    }

    func refresh(_ id: ID, dav: DAV) async throws {
        if id == .workingSet {
            let folders = index.items.values.filter { index.listings[$0.id] != nil }
                .sorted { $0.path.count < $1.path.count }
            try await refresh(.rootContainer, dav: dav)
            for folder in folders where folder.id != Entry.root {
                guard let current = index.items[folder.id], current.etag != index.listings[folder.id] else { continue }
                try await refresh(ID(folder.id), dav: dav)
            }
            return
        }
        let folder = try id == .rootContainer ? nil : index.lookup(id)
        let listing = try await dav.list(folder?.path ?? [], parent: folder?.parent ?? Entry.root, children: true)
        guard listing[0].id == id.rawValue, listing[0].folder else { throw NSFileProviderError(.noSuchItem) }
        index.merge(listing)
    }

    /// The item as it is on the server now, or nil if it was deleted there.
    func current(_ id: ID, dav: DAV) async throws -> Entry? {
        func probe() async throws -> Entry? {
            guard let known = index.items[id.rawValue],
                  let found = try await dav.find(known.path, parent: known.parent), found.id == known.id else { return nil }
            return found
        }
        if let found = try await probe() { return found }
        // It may have been moved by another client since the last refresh.
        try await refresh(.workingSet, dav: dav)
        return try await probe()
    }

    func record(_ entry: Entry) -> Item {
        index.put(entry)
        return Item(index.items[entry.id]!)
    }

    func remove(_ entry: Entry) { index.remove(entry) }
    func pin(_ id: ID, enabled: Bool) throws { try index.pin(id, enabled: enabled) }
}

final class Enumerator: NSObject, NSFileProviderEnumerator {
    let scope: ID
    let store: Store
    init(_ scope: ID, store: Store) { self.scope = scope; self.store = store }
    func invalidate() {}

    func enumerateItems(for observer: NSFileProviderEnumerationObserver, startingAt page: NSFileProviderPage) {
        store.run("") { [self] dav in
            try await store.refresh(scope, dav: dav)
            return store.index.items.values.filter {
                $0.id != Entry.root && (scope == .workingSet || $0.parent == scope.rawValue)
            }.map(Item.init)
        } finish: { result in
            do {
                observer.didEnumerate(try result.get())
                observer.finishEnumerating(upTo: nil)
            } catch { observer.finishEnumeratingWithError(error) }
        }
    }

    func currentSyncAnchor(completionHandler: @escaping (NSFileProviderSyncAnchor?) -> Void) {
        store.run("") { [self] _ in store.index.anchor } finish: { completionHandler(try? $0.get()) }
    }

    func enumerateChanges(for observer: NSFileProviderChangeObserver, from anchor: NSFileProviderSyncAnchor) {
        store.run("") { [self] dav in
            try await store.refresh(scope, dav: dav)
            return (try store.index.changes(from: anchor, in: scope), store.index.anchor)
        } finish: { result in
            do {
                let ((updates, deletes), next) = try result.get()
                observer.didDeleteItems(withIdentifiers: deletes)
                observer.didUpdate(updates)
                observer.finishEnumeratingChanges(upTo: next, moreComing: false)
            } catch { observer.finishEnumeratingWithError(error) }
        }
    }
}
