import FileProvider

struct RejectedDeletion: LocalizedError {
    let entry: Entry
    let reason: String

    var errorDescription: String? { "\(entry.name) · \(reason) Keeping the server copy in Finder." }

    // File Provider needs the surviving item's metadata to undo a local deletion.
    var providerError: NSError { .fileProviderErrorForRejectedDeletion(of: Item(entry)) }
}

extension DAV {
    func delete(_ entry: Entry, version: NSFileProviderItemVersion, recursive: Bool) async throws {
        guard entry.id != Entry.root, Item(entry).matches(version) else {
            throw RejectedDeletion(entry: entry, reason: "The requested version is out of date.")
        }
        let checkChildren = entry.folder && !recursive
        var current = entry
        do {
            let listing = try await list(entry.path, parent: entry.parent, children: checkChildren)
            guard listing[0].id == entry.id else {
                throw RejectedDeletion(entry: entry, reason: "A different item now occupies this path.")
            }
            current = listing[0]
            current.pinned = entry.pinned
            guard current.etag == entry.etag else {
                throw RejectedDeletion(entry: current, reason: "The remote version changed.")
            }
            if checkChildren && listing.count > 1 { throw NSFileProviderError(.directoryNotEmpty) }
            try await write("DELETE", path: entry.path, match: entry.etag)
        } catch let conflict as DAVConflict {
            throw RejectedDeletion(entry: current, reason: conflict.localizedDescription)
        }
    }
}
