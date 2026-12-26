import FileProvider
import UniformTypeIdentifiers

typealias ID = NSFileProviderItemIdentifier

final class Item: NSObject, NSFileProviderItem {
    let entry: Entry
    init(_ entry: Entry) { self.entry = entry }
    var itemIdentifier: ID { ID(entry.id) }
    var parentItemIdentifier: ID { ID(entry.parent) }
    var filename: String { entry.name }
    var contentType: UTType {
        entry.folder ? .folder : UTType(filenameExtension: (filename as NSString).pathExtension) ?? .data
    }
    var documentSize: NSNumber? { entry.size.map(NSNumber.init) }
    var contentModificationDate: Date? { entry.modified }
    var capabilities: NSFileProviderItemCapabilities {
        var result: NSFileProviderItemCapabilities = [.allowsReading]
        if entry.folder { result.formUnion([.allowsContentEnumerating, .allowsAddingSubItems]) }
        else { result.insert(.allowsWriting) }
        if itemIdentifier != .rootContainer { result.formUnion([.allowsDeleting, .allowsRenaming, .allowsReparenting]) }
        return result
    }
    var contentPolicy: NSFileProviderContentPolicy {
        if entry.pinned { return .downloadEagerlyAndKeepDownloaded }
        return itemIdentifier == .rootContainer ? .downloadLazily : .inherited
    }
    // A pin changes the Finder policy but never invalidates an outstanding edit.
    func matches(_ base: NSFileProviderItemVersion) -> Bool {
        base.contentVersion == itemVersion.contentVersion && matchesMetadata(base)
    }

    func matchesMetadata(_ base: NSFileProviderItemVersion) -> Bool {
        let metadata = String(decoding: base.metadataVersion, as: UTF8.self)
        return metadata == "\(entry.parent)/true/\(entry.name)" || metadata == "\(entry.parent)/false/\(entry.name)"
    }

    var itemVersion: NSFileProviderItemVersion {
        .init(contentVersion: Data(entry.etag.utf8),
              metadataVersion: Data("\(entry.parent)/\(entry.pinned)/\(entry.name)".utf8))
    }
}

struct Index: Codable {
    var items = [String: Entry]()
    var listings = [String: String]()
    private var revision = 0
    private var changed = [String: Int]()
    private struct Deletion: Codable {
        let revision: Int
        let parent: String
    }
    private var removed = [String: Deletion]()
    private var generation = UUID().uuidString

    var anchor: NSFileProviderSyncAnchor { .init(Data("\(generation):\(revision)".utf8)) }

    func lookup(_ id: ID) throws -> Entry {
        guard let entry = items[id.rawValue] else { throw NSFileProviderError(.noSuchItem) }
        return entry
    }

    mutating func put(_ incoming: Entry) {
        var entry = incoming
        if let old = items[entry.id] {
            entry.pinned = old.pinned
            if old == entry { return }
            if old.folder && old.path != entry.path {
                for var child in items.values where child.path.starts(with: old.path) && child.id != old.id {
                    child.path = entry.path + child.path.dropFirst(old.path.count)
                    items[child.id] = child
                }
            }
        }
        revision += 1
        items[entry.id] = entry
        changed[entry.id] = revision
        removed[entry.id] = nil
    }

    mutating func pin(_ id: ID, enabled: Bool) throws {
        var entry = try lookup(id)
        entry.pinned = enabled
        items[entry.id] = entry
        revision += 1
        changed[entry.id] = revision
    }

    mutating func remove(_ entry: Entry) {
        for child in items.values where child.path.starts(with: entry.path) {
            revision += 1
            removed[child.id] = Deletion(revision: revision, parent: child.parent)
            items[child.id] = nil
            changed[child.id] = nil
            listings[child.id] = nil
        }
    }

    mutating func merge(_ listing: [Entry]) {
        let folder = listing[0]
        if listings[folder.id] != folder.etag {
            listings[folder.id] = folder.etag
            revision += 1
        }
        let current = Set(listing.map(\.id))
        for old in items.values where old.parent == folder.id && !current.contains(old.id) {
            remove(old)
        }
        for item in listing { put(item) }
    }

    func changes(from anchor: NSFileProviderSyncAnchor, in scope: ID) throws -> ([Item], [ID]) {
        let parts = String(decoding: anchor.rawValue, as: UTF8.self).split(separator: ":")
        guard parts.count == 2, parts[0] == generation, let since = Int(parts[1]), since <= revision
        else { throw NSFileProviderError(.syncAnchorExpired) }
        let updates = items.values.filter {
            $0.id != Entry.root && (scope == .workingSet || $0.parent == scope.rawValue)
                && changed[$0.id, default: 0] > since
        }
        let deletes = removed.compactMap { id, deletion in
            deletion.revision > since && (scope == .workingSet || deletion.parent == scope.rawValue) ? ID(id) : nil
        }
        return (updates.map(Item.init), deletes)
    }
}
