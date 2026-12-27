import UniformTypeIdentifiers
import FileProvider

struct SyncIssue: Identifiable {
    enum Kind { case conflict, signIn, other }

    let id: String
    let name: String
    let message: String
    let kind: Kind
}

extension NSFileProviderManager {
    /// The imported async version crashes when macOS returns neither a URL nor an error,
    /// for example while the extension restarts.
    func visibleURL(for item: NSFileProviderItemIdentifier) async throws -> URL {
        try await withCheckedThrowingContinuation { continuation in
            getUserVisibleURL(for: item) { url, error in
                if let url { continuation.resume(returning: url) }
                else { continuation.resume(throwing: error ?? DriveError("This item is not available right now.")) }
            }
        }
    }
}

struct LocalFile: Identifiable {
    let id: NSFileProviderItemIdentifier
    let name: String
    let parent: NSFileProviderItemIdentifier
    let bytes: Int64
}

final class DomainSummary: NSObject, NSFileProviderEnumerationObserver {
    private let enumerator: NSFileProviderEnumerator
    private let local: Bool
    private let manager: NSFileProviderManager
    private var missingSizes = [(NSFileProviderItemIdentifier, NSFileProviderItemIdentifier)]()
    private var folders = [NSFileProviderItemIdentifier: (name: String, parent: NSFileProviderItemIdentifier)]()
    private(set) var files = [LocalFile]()
    private(set) var errors = 0
    private(set) var issues = [SyncIssue]()
    private var rows = [String]()
    private var completion: CheckedContinuation<String, Never>?

    init(manager: NSFileProviderManager, local: Bool) {
        self.manager = manager
        self.local = local
        enumerator = local ? manager.enumeratorForMaterializedItems() : manager.enumeratorForPendingItems()
    }

    func read() async -> String {
        await withCheckedContinuation { continuation in
            completion = continuation
            enumerator.enumerateItems(for: self, startingAt: NSFileProviderPage(Data()))
        }
    }

    func didEnumerate(_ updatedItems: [NSFileProviderItem]) {
        for item in updatedItems {
            if local {
                guard item.itemIdentifier != .rootContainer else { continue }
                if item.contentType == .folder {
                    folders[item.itemIdentifier] = (item.filename, item.parentItemIdentifier)
                    continue
                }
                if let size = item.documentSize ?? nil, size.int64Value > 0 {
                    files.append(LocalFile(id: item.itemIdentifier, name: item.filename,
                                           parent: item.parentItemIdentifier, bytes: size.int64Value))
                } else {
                    missingSizes.append((item.itemIdentifier, item.parentItemIdentifier))
                }
                continue
            }
            let error = (item.uploadingError ?? nil) ?? (item.downloadingError ?? nil)
            let status: String
            if let error {
                errors += 1
                let code = (error as? NSFileProviderError)?.code
                issues.append(SyncIssue(
                    id: item.itemIdentifier.rawValue, name: item.filename,
                    message: code == .cannotSynchronize
                        ? "Sync stopped. The reason is in Recent activity." : error.localizedDescription,
                    kind: code == .notAuthenticated ? .signIn : .other))
                continue
            } else {
                status = item.isDownloading == true ? "Downloading" : item.isUploading == true ? "Uploading" : "Pending"
            }
            rows.append("\(item.filename) · \(status)")
        }
    }

    func finishEnumerating(upTo nextPage: NSFileProviderPage?) {
        if let nextPage {
            enumerator.enumerateItems(for: self, startingAt: nextPage)
            return
        }
        if local {
            Task {
                do {
                    for (id, parent) in missingSizes {
                        let url = try await manager.visibleURL(for: id)
                        let scoped = url.startAccessingSecurityScopedResource()
                        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                        var info = stat()
                        guard url.withUnsafeFileSystemRepresentation({ lstat($0, &info) }) == 0 else {
                            throw POSIXError(.init(rawValue: errno) ?? .EIO)
                        }
                        if info.st_mode & S_IFMT == S_IFREG && info.st_flags & UInt32(SF_DATALESS) == 0 {
                            files.append(LocalFile(id: id, name: url.lastPathComponent, parent: parent, bytes: info.st_size))
                        }
                    }
                    files.sort { $0.bytes == $1.bytes ? $0.name < $1.name : $0.bytes > $1.bytes }
                    finish(storageSize(files.reduce(0) { $0 + $1.bytes }))
                } catch {
                    errors += 1
                    finish("Unavailable")
                }
            }
            return
        }
        if (enumerator as? NSFileProviderPendingSetEnumerator)?.isMaximumSizeReached == true { rows.append("More items pending…") }
        finish(rows.isEmpty && issues.isEmpty ? "No pending items reported" : rows.joined(separator: "\n"))
    }

    func folderPath(for file: LocalFile) -> String {
        var parts = [String]()
        var id = file.parent
        while id != .rootContainer, let folder = folders[id], parts.count < folders.count {
            parts.append(folder.name)
            id = folder.parent
        }
        if id != .rootContainer { parts.append("…") }
        return parts.reversed().joined(separator: " / ")
    }

    func finishEnumeratingWithError(_ error: Error) {
        errors += 1
        finish(error.localizedDescription)
    }

    private func finish(_ summary: String) {
        enumerator.invalidate()
        completion?.resume(returning: summary)
        completion = nil
    }
}
