import FileProvider

extension DAV: RemoteStore {
    func checkConnection() async throws {
        _ = try await list([], parent: Entry.root, children: false)
    }

    private func metadata(_ path: String) async throws -> Entry? {
        do {
            return try await list(path.components(separatedBy: "/"), parent: Entry.root, children: false)[0]
        } catch let error as NSFileProviderError where error.code == .noSuchItem {
            return nil
        }
    }

    func size(of path: String) async throws -> Int64? {
        guard let entry = try await metadata(path) else { return nil }
        guard !entry.folder, let size = entry.size else { throw DriveError("Expected a file at \(path).") }
        return size
    }

    func contents(of folder: String) async throws -> [RemoteItem]? {
        do {
            return try await list(folder.components(separatedBy: "/"), parent: Entry.root, children: true)
                .dropFirst().map { RemoteItem(name: $0.name, folder: $0.folder, size: $0.size) }
        } catch let error as NSFileProviderError where error.code == .noSuchItem {
            return nil
        }
    }

    func createDirectory(_ path: String) async throws {
        if let existing = try await metadata(path) {
            guard existing.folder else { throw DriveError("A file already exists at \(path).") }
            return
        }
        try await write("MKCOL", path: path.components(separatedBy: "/"))
    }

    func upload(_ file: URL, to path: String, modifiedAt: Date?,
                progress: @escaping @Sendable (Double) -> Void) async throws {
        var req = try request("PUT", path.components(separatedBy: "/"))
        req.timeoutInterval = 300
        req.setValue("*", forHTTPHeaderField: "If-None-Match")
        req.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
        if let date = modifiedAt, date.timeIntervalSince1970 > 0 {
            req.setValue(String(Int(date.timeIntervalSince1970)), forHTTPHeaderField: "X-OC-MTime")
        }
        let (_, response) = try await session.upload(for: req, fromFile: file, delegate: PhotoUpload(progress))
        _ = try Self.check(response, allowed: [201, 204])
    }
}

private final class PhotoUpload: NSObject, URLSessionTaskDelegate {
    let progress: @Sendable (Double) -> Void
    init(_ progress: @escaping @Sendable (Double) -> Void) { self.progress = progress }

    func urlSession(_ session: URLSession, task: URLSessionTask, didSendBodyData bytesSent: Int64,
                    totalBytesSent: Int64, totalBytesExpectedToSend: Int64) {
        guard totalBytesExpectedToSend > 0 else { return }
        progress(Double(totalBytesSent) / Double(totalBytesExpectedToSend))
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest) async -> URLRequest? { nil }
}
