import UniformTypeIdentifiers
import FileProvider

final class DomainSummary: NSObject, NSFileProviderEnumerationObserver {
    private let enumerator: NSFileProviderEnumerator
    private let local: Bool
    private let manager: NSFileProviderManager
    private var missingSizes = [NSFileProviderItemIdentifier]()
    private var bytes: Int64 = 0
    private(set) var errors = 0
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
                guard item.contentType != .folder, item.itemIdentifier != .rootContainer else { continue }
                if let size = item.documentSize ?? nil, size.int64Value > 0 {
                    bytes += size.int64Value
                } else {
                    missingSizes.append(item.itemIdentifier)
                }
                continue
            }
            let error = (item.uploadingError ?? nil) ?? (item.downloadingError ?? nil)
            let status: String
            if let error {
                errors += 1
                if (error as? NSFileProviderError)?.code == .cannotSynchronize {
                    status = "Sync stopped. Check recent activity for the failed operation."
                } else {
                    status = error.localizedDescription
                }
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
                    for id in missingSizes {
                        let url = try await manager.getUserVisibleURL(for: id)
                        let scoped = url.startAccessingSecurityScopedResource()
                        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                        var info = stat()
                        guard url.withUnsafeFileSystemRepresentation({ lstat($0, &info) }) == 0 else {
                            throw POSIXError(.init(rawValue: errno) ?? .EIO)
                        }
                        if info.st_mode & S_IFMT == S_IFREG && info.st_flags & UInt32(SF_DATALESS) == 0 {
                            bytes += info.st_size
                        }
                    }
                    finish(bytes == 0 ? "0 KB" : bytes.formatted(.byteCount(style: .file)))
                } catch { finish("Unavailable") }
            }
            return
        }
        if (enumerator as? NSFileProviderPendingSetEnumerator)?.isMaximumSizeReached == true { rows.append("More items pending…") }
        finish(rows.isEmpty ? "No pending items reported" : rows.joined(separator: "\n"))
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
