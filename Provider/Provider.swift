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
            if itemTemplate.contentType == .folder {
                return store.record(try await dav.create(path, parent: parent.id, file: nil))
            }
            guard let url, itemTemplate.contentType != .symbolicLink else {
                throw DriveError("Missing file contents or unsupported item type")
            }
            return store.record(try await dav.create(path, parent: parent.id, file: url))
        } finish: { result in
            do { completionHandler(try result.get(), [], false, nil) }
            catch { completionHandler(nil, [], false, error) }
        }
    }

    func modifyItem(_ item: NSFileProviderItem, baseVersion version: NSFileProviderItemVersion,
                    changedFields fields: NSFileProviderItemFields, contents url: URL?,
                    options: NSFileProviderModifyItemOptions, request: NSFileProviderRequest,
                    completionHandler: @escaping Saved) -> Progress {
        store.run("Change " + item.filename) { [self] dav -> Outcome? in
            let edits = fields.contains(.contents) && item.contentType != .folder
            guard edits || !fields.intersection([.filename, .parentItemIdentifier]).isEmpty else {
                // Tags, dates and the like are not stored on Nextcloud, so there is nothing to conflict.
                return outcome(try store.index.lookup(item.itemIdentifier), base: version)
            }
            guard edits else {
                guard let entry = try await store.current(item.itemIdentifier, dav: dav) else { return nil }
                return outcome(store.record(try await rename(entry, as: item, fields: fields, dav: dav)).entry, base: version)
            }
            guard let url else { throw DriveError("No upload data") }
            do { return try await saveEdit(url, item: item, version: version, fields: fields, dav: dav) }
            catch let error as NSFileProviderError where error.code == .noSuchItem {
                // Passing this on would make macOS delete the only copy of the edit.
                throw DriveError("The folder of this file no longer exists on Nextcloud. Move the file to another folder.")
            }
        } finish: { result in
            do {
                if let outcome = try result.get() {
                    completionHandler(outcome.item, [], outcome.fetch, nil)
                } else {
                    completionHandler(nil, [], false, NSFileProviderError(.noSuchItem))
                }
            } catch { completionHandler(nil, [], false, error) }
        }
    }

    private typealias Outcome = (item: Item, fetch: Bool)

    private func outcome(_ entry: Entry, base: NSFileProviderItemVersion) -> Outcome {
        (Item(entry), !entry.folder && Data(entry.etag.utf8) != base.contentVersion)
    }

    /// Applies only what changed locally, so a rename here and a move elsewhere both survive.
    private func rename(_ entry: Entry, as item: NSFileProviderItem, fields: NSFileProviderItemFields, dav: DAV) async throws -> Entry {
        let parent = try store.index.lookup(fields.contains(.parentItemIdentifier) ? item.parentItemIdentifier : ID(entry.parent))
        let path = parent.path + [fields.contains(.filename) ? item.filename : entry.name]
        guard path != entry.path else { return entry }
        do { return try await dav.move(entry, to: path, parent: parent.id) }
        catch DAVConflict.changed {
            guard let existing = try await dav.find(path, parent: parent.id), existing.id != entry.id else { throw DAVConflict.changed }
            throw NSError.fileProviderErrorForCollision(with: Item(existing))
        }
    }

    /// Returns nil if the edit is stored on Nextcloud as a different item than the one macOS knows.
    private func saveEdit(_ url: URL, item: NSFileProviderItem, version: NSFileProviderItemVersion,
                          fields: NSFileProviderItemFields, dav: DAV) async throws -> Outcome? {
        let account = dav.account
        let id = item.itemIdentifier.rawValue
        let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize.map(Int64.init)
        let modified = item.contentModificationDate ?? nil

        var server = try await store.current(item.itemIdentifier, dav: dav)
        let known = server != nil
        if server == nil {
            // Deleted on Nextcloud, or replaced by a new file with the same name.
            let parent = try store.index.lookup(item.parentItemIdentifier)
            let path = parent.path + [item.filename]
            server = try await dav.find(path, parent: parent.id)
            if server == nil {
                let created = try await dav.upload(url, to: path, parent: parent.id)
                forget(id, account: account)
                _ = store.record(created)
                signal()
                return nil
            }
            if server?.folder == true { throw DriveError("A folder on Nextcloud now has the name of this file. Rename the file.") }
        }
        guard var server else { return nil }
        // Rename first. If it fails after an upload, a retry would conflict with that upload.
        if known { server = try await rename(server, as: item, fields: fields, dav: dav) }

        do {
            let choice = account.conflict(for: id)?.choice(serverTag: server.etag, localModified: modified, localSize: size)
            let saved = try await dav.save(url, over: server, base: version.contentVersion, choice: choice)
            if let copy = saved.copy {
                _ = store.record(copy)
                signal()
            }
            guard known else {
                forget(id, account: account)
                _ = store.record(saved.entry)
                signal()
                return nil
            }
            account.removeConflict(for: id)
            return (store.record(saved.entry), saved.fetch)
        } catch let conflict as EditConflict {
            try account.store(Conflict(
                id: id, path: conflict.server.path, serverTag: conflict.server.etag,
                serverModified: conflict.server.modified, serverSize: conflict.server.size,
                localModified: modified, localSize: size))
            throw conflict
        }
    }

    private func forget(_ id: String, account: Account) {
        if let stale = store.index.items[id] { store.remove(stale) }
        account.removeConflict(for: id)
    }

    func deleteItem(identifier: ID, baseVersion version: NSFileProviderItemVersion,
                    options: NSFileProviderDeleteItemOptions, request: NSFileProviderRequest,
                    completionHandler: @escaping (Error?) -> Void) -> Progress {
        store.run("Delete \(identifier.rawValue)") { [store] dav in
            let entry = try store.index.lookup(identifier)
            try await dav.delete(entry, version: version, recursive: options.contains(.recursive))
            store.remove(entry)
            dav.account.removeConflict(for: identifier.rawValue)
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
