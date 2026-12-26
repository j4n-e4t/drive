import FileProvider

/// The file changed on both sides and the user has not chosen a version yet.
struct EditConflict: LocalizedError {
    let server: Entry
    var errorDescription: String? { "\(server.name) was changed on this Mac and on Nextcloud. Choose which version to keep." }
}

struct SavedEdit {
    /// The item as it now is on Nextcloud.
    let entry: Entry
    /// The local edit, if it was stored next to the original.
    var copy: Entry?
    /// Whether the server contents must replace the local contents.
    var fetch = false
}

extension DAV {
    /// The item at a path, or nil if there is none.
    func find(_ path: [String], parent: String) async throws -> Entry? {
        do { return try await list(path, parent: parent, children: false)[0] }
        catch let error as NSFileProviderError where error.code == .noSuchItem { return nil }
    }

    func upload(_ file: URL, to path: [String], parent: String, replacing old: Entry? = nil) async throws -> Entry {
        let tag = try await write("PUT", path: path, match: old?.etag, file: file)
        let saved = try await list(path, parent: parent, children: false)[0]
        guard !saved.folder, saved.etag == tag, old == nil || old?.id == saved.id else {
            throw DriveError("Cannot verify uploaded version")
        }
        return saved
    }

    /// Creates an item. An existing folder is reused, any other name clash is left to macOS,
    /// which renames one of the two items and tries again.
    func create(_ path: [String], parent: String, file: URL?) async throws -> Entry {
        do {
            if let file { return try await upload(file, to: path, parent: parent) }
            try await write("MKCOL", path: path)
        } catch let error where error is DAVConflict || error is UnexpectedStatus {
            guard let existing = try await find(path, parent: parent) else { throw error }
            if file == nil && existing.folder { return existing }
            throw NSError.fileProviderErrorForCollision(with: Item(existing))
        }
        let created = try await list(path, parent: parent, children: false)[0]
        guard created.folder else { throw DriveError("Cannot verify created folder") }
        return created
    }

    /// Uploads an edit that was based on the version `base`. If the server has another
    /// version by now, only `choice` decides what happens to either of them.
    func save(_ file: URL, over server: Entry, base: Data, choice: Conflict.Choice?, now: Date = .now) async throws -> SavedEdit {
        do {
            if base == Data(server.etag.utf8) {
                return SavedEdit(entry: try await upload(file, to: server.path, parent: server.parent, replacing: server))
            }
            switch choice {
            case nil: throw EditConflict(server: server)
            case .mine:
                return SavedEdit(entry: try await upload(file, to: server.path, parent: server.parent, replacing: server))
            case .server: return SavedEdit(entry: server, fetch: true)
            case .both:
                let path = server.path.dropLast() + [Self.copyName(server.name, date: now)]
                let copy = try await upload(file, to: Array(path), parent: server.parent)
                return SavedEdit(entry: server, copy: copy, fetch: true)
            }
        } catch DAVConflict.changed {
            // Someone else saved between the check and the upload.
            guard let latest = try await find(server.path, parent: server.parent), !latest.folder else {
                throw DAVConflict.changed
            }
            throw EditConflict(server: latest)
        }
    }

    static func copyName(_ name: String, date: Date) -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd HHmmss"
        let suffix = " (conflicted copy \(format.string(from: date)))"
        let parts = name as NSString
        guard !parts.pathExtension.isEmpty else { return name + suffix }
        return parts.deletingPathExtension + suffix + "." + parts.pathExtension
    }
}
