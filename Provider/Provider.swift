import FileProvider
import UniformTypeIdentifiers

final class Provider: NSObject, NSFileProviderReplicatedExtension, NSFileProviderCustomAction {
    private let store: Store
    private let timer = DispatchSource.makeTimerSource(queue: .global(qos: .utility))

    required init(domain: NSFileProviderDomain) {
        store = Store(domain)
        super.init()
        timer.schedule(deadline: .now() + 60, repeating: 60)
        timer.setEventHandler { [weak self] in self?.signal() }
        timer.resume()
    }

    private func signal() {
        store.manager?.signalEnumerator(for: .workingSet) { error in
            if let error { NSLog("NCDrive refresh failed (%ld)", (error as NSError).code) }
        }
    }

    func invalidate() { timer.cancel() }

    func enumerator(for containerItemIdentifier: ID, request: NSFileProviderRequest) throws -> NSFileProviderEnumerator {
        if containerItemIdentifier == .trashContainer { throw NSFileProviderError(.noSuchItem) }
        return Enumerator(containerItemIdentifier, store: store)
    }

    func item(for identifier: ID, request: NSFileProviderRequest,
              completionHandler: @escaping (NSFileProviderItem?, Error?) -> Void) -> Progress {
        store.run("") { [store] dav in
            if identifier == .rootContainer && store.index.items[Entry.root] == nil {
                return store.record(try await dav.list([], parent: Entry.root, children: false)[0])
            }
            return Item(try store.index.lookup(identifier))
        } finish: { result in
            do { completionHandler(try result.get(), nil) } catch { completionHandler(nil, error) }
        }
    }

    func fetchContents(for identifier: ID, version: NSFileProviderItemVersion?, request: NSFileProviderRequest,
                       completionHandler: @escaping (URL?, NSFileProviderItem?, Error?) -> Void) -> Progress {
        store.run("Download \(identifier.rawValue)") { [store] dav in
            let item = Item(try store.index.lookup(identifier))
            guard version == nil || version?.contentVersion == item.itemVersion.contentVersion,
                  let directory = try store.manager?.temporaryDirectoryURL() else {
                throw NSFileProviderError(.versionNoLongerAvailable)
            }
            let target = directory.appendingPathComponent(UUID().uuidString)
            try await dav.download(item.entry, to: target)
            return (target, item)
        } finish: { result in
            do {
                let (url, item) = try result.get()
                completionHandler(url, item, nil)
            } catch { completionHandler(nil, nil, error) }
        }
    }

    typealias Saved = (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void

    func createItem(basedOn itemTemplate: NSFileProviderItem, fields: NSFileProviderItemFields,
                    contents url: URL?, options: NSFileProviderCreateItemOptions, request: NSFileProviderRequest,
                    completionHandler: @escaping Saved) -> Progress {
        store.run("Create " + itemTemplate.filename) { [store] dav in
            let parent = try store.index.lookup(itemTemplate.parentItemIdentifier)
            let path = parent.path + [itemTemplate.filename]
            var uploadedTag: String?
            if itemTemplate.contentType == .folder {
                try await dav.write("MKCOL", path: path)
            } else if let url, itemTemplate.contentType != .symbolicLink {
                uploadedTag = try await dav.write("PUT", path: path, file: url)
            } else { throw DriveError("Missing file contents or unsupported item type") }
            let created = try await dav.list(path, parent: parent.id, children: false)[0]
            guard created.folder == (itemTemplate.contentType == .folder),
                  created.folder || uploadedTag == created.etag else { throw DriveError("Cannot verify created file version") }
            return store.record(created)
        } finish: { result in
            do { completionHandler(try result.get(), [], false, nil) }
            catch { completionHandler(nil, [], false, error) }
        }
    }

    func modifyItem(_ item: NSFileProviderItem, baseVersion version: NSFileProviderItemVersion,
                    changedFields fields: NSFileProviderItemFields, contents url: URL?,
                    options: NSFileProviderModifyItemOptions, request: NSFileProviderRequest,
                    completionHandler: @escaping Saved) -> Progress {
        store.run("Change " + item.filename) { [store] dav in
            var entry = try store.index.lookup(item.itemIdentifier)
            guard Item(entry).matches(version) else { throw DriveError("Remote version changed") }
            if !fields.intersection([.filename, .parentItemIdentifier]).isEmpty {
                let parent = try store.index.lookup(item.parentItemIdentifier)
                let path = parent.path + [item.filename]
                if path != entry.path {
                    try await dav.write("MOVE", path: entry.path, match: entry.etag, destination: path)
                    let moved = try await dav.list(path, parent: parent.id, children: false)[0]
                    guard moved.id == entry.id, moved.etag == entry.etag else { throw DriveError("Moved item changed") }
                    entry = moved
                }
            }
            if fields.contains(.contents) {
                guard let url, !entry.folder else { throw DriveError("No upload data") }
                let tag = try await dav.write("PUT", path: entry.path, match: entry.etag, file: url)
                let updated = try await dav.list(entry.path, parent: entry.parent, children: false)[0]
                guard updated.id == entry.id, updated.etag == tag else { throw DriveError("Cannot verify uploaded version") }
                entry = updated
            }
            return store.record(entry)
        } finish: { result in
            do { completionHandler(try result.get(), [], false, nil) }
            catch { completionHandler(nil, [], false, error) }
        }
    }

    func deleteItem(identifier: ID, baseVersion version: NSFileProviderItemVersion,
                    options: NSFileProviderDeleteItemOptions, request: NSFileProviderRequest,
                    completionHandler: @escaping (Error?) -> Void) -> Progress {
        store.run("Delete \(identifier.rawValue)") { [store] dav in
            let entry = try store.index.lookup(identifier)
            try await dav.delete(entry, version: version, recursive: options.contains(.recursive))
            store.remove(entry)
        } finish: { result in
            do { try result.get(); completionHandler(nil) } catch { completionHandler(error) }
        }
    }

    func performAction(identifier: NSFileProviderExtensionActionIdentifier, onItemsWithIdentifiers ids: [ID],
                       completionHandler: @escaping (Error?) -> Void) -> Progress {
        store.run(identifier.rawValue) { [store] _ in
            guard ["pin", "unpin"].contains(identifier.rawValue) else { throw CocoaError(.featureUnsupported) }
            for id in ids { try store.pin(id, enabled: identifier.rawValue == "pin") }
        } finish: { [self] result in
            do { try result.get(); signal(); completionHandler(nil) } catch { completionHandler(error) }
        }
    }
}
