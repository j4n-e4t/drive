import FileProvider

/// A small stateful Nextcloud with the preconditions the app relies on.
private final class Server: URLProtocol {
    struct File { var id: Int; var version: Int; var body: Data?; var tag: String { "\"\(id)-\(version)\"" } }
    nonisolated(unsafe) static var files = [String: File]()
    nonisolated(unsafe) static var next = 100
    nonisolated(unsafe) static var beforePut: (() -> Void)?

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    private var sent: Data {
        guard let stream = request.httpBodyStream else { return request.httpBody ?? Data() }
        stream.open()
        defer { stream.close() }
        var data = Data(), buffer = [UInt8](repeating: 0, count: 4096)
        while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 { data.append(contentsOf: buffer[..<count]) }
        return data
    }

    override func startLoading() {
        let name = request.url!.lastPathComponent
        let match = request.value(forHTTPHeaderField: "If-Match")
        var code = 404, body = Data(), tag: String?
        switch request.httpMethod! {
        case "PROPFIND":
            guard let file = Self.files[name] else { break }
            code = 207
            body = Data("""
            <d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:response>
            <d:href>\(request.url!.absoluteString)</d:href><d:propstat><d:prop><oc:fileid>\(file.id)</oc:fileid>
            <d:resourcetype>\(file.body == nil ? "<d:collection/>" : "")</d:resourcetype><d:getetag>\(file.tag)</d:getetag>
            <d:getcontentlength>\(file.body?.count ?? 0)</d:getcontentlength></d:prop>
            <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>
            """.utf8)
        case "PUT":
            let data = sent
            Self.beforePut?()
            Self.beforePut = nil
            guard match == Self.files[name]?.tag else { code = 412; break }
            Self.next += 1
            var file = Self.files[name] ?? File(id: Self.next, version: 0)
            file.version += 1
            file.body = data
            Self.files[name] = file
            tag = file.tag
            code = 201
        case "MKCOL":
            guard Self.files[name] == nil else { code = 405; break }
            Self.next += 1
            Self.files[name] = File(id: Self.next, version: 1)
            code = 201
        default: fatalError("Unexpected method")
        }
        let response = HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: nil,
                                       headerFields: tag.map { ["ETag": $0] })!
        client!.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client!.urlProtocol(self, didLoad: body)
        client!.urlProtocolDidFinishLoading(self)
    }
}

func checkConflicts(_ client: DAV) async throws {
    let config = URLSessionConfiguration.ephemeral
    config.protocolClasses = [Server.self]
    var dav = client
    dav.session = URLSession(configuration: config)
    defer { dav.session.invalidateAndCancel() }
    let local = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: local) }
    let mine = Data("mine".utf8), theirs = Data("theirs".utf8)
    try mine.write(to: local)
    func reset() { Server.files = ["a.txt": .init(id: 7, version: 2, body: theirs), "Folder": .init(id: 8, version: 1)] }
    func server() async throws -> Entry { try await dav.find(["a.txt"], parent: Entry.root)! }
    let old = Data("\"7-1\"".utf8)

    // Without a choice, neither version is touched.
    reset()
    do {
        _ = try await dav.save(local, over: server(), base: old, choice: nil)
        fatalError("Conflicting edit accepted")
    } catch let conflict as EditConflict { precondition(conflict.server.etag == "\"7-2\"") }
    precondition(Server.files["a.txt"]!.body == theirs && Server.files.count == 2)

    var saved = try await dav.save(local, over: server(), base: Data("\"7-2\"".utf8), choice: nil)
    precondition(!saved.fetch && Server.files["a.txt"]!.body == mine)

    reset()
    saved = try await dav.save(local, over: server(), base: old, choice: .mine)
    precondition(!saved.fetch && saved.entry.id == "7" && Server.files["a.txt"]!.body == mine)

    reset()
    saved = try await dav.save(local, over: server(), base: old, choice: .server)
    precondition(saved.fetch && saved.copy == nil && Server.files["a.txt"]!.body == theirs && Server.files.count == 2)

    reset()
    saved = try await dav.save(local, over: server(), base: old, choice: .both)
    precondition(saved.fetch && saved.entry.etag == "\"7-2\"" && Server.files["a.txt"]!.body == theirs)
    precondition(saved.copy!.name.hasPrefix("a (conflicted copy ") && saved.copy!.name.hasSuffix(").txt"))
    precondition(Server.files[saved.copy!.name]!.body == mine)

    // A save that lands just before the upload wins, even if the user chose to overwrite.
    reset()
    let seen = try await server()
    Server.beforePut = { Server.files["a.txt"]!.version = 3 }
    do {
        _ = try await dav.save(local, over: seen, base: old, choice: .mine)
        fatalError("Overwrote a version the user never saw")
    } catch let conflict as EditConflict { precondition(conflict.server.etag == "\"7-3\"") }
    precondition(Server.files["a.txt"]!.body == theirs)

    // Creating over an existing name reuses folders and reports files to macOS.
    let folder = try await dav.create(["Folder"], parent: Entry.root, file: nil)
    precondition(folder.id == "8")
    for (name, file) in [("a.txt", local as URL?), ("a.txt", nil), ("Folder", local)] {
        do {
            _ = try await dav.create([name], parent: Entry.root, file: file)
            fatalError("Name clash accepted")
        } catch let error as NSError { precondition(error.code == NSFileProviderError.filenameCollision.rawValue) }
    }
    let missing = try await dav.find(["gone"], parent: Entry.root)
    precondition(missing == nil)

    // A choice counts only for the two versions it was made for, also after a round trip.
    let date = Date(timeIntervalSinceReferenceDate: 820_000_000.123456)
    let stored = Conflict(id: "7", path: ["a.txt"], serverTag: "\"7-2\"", serverModified: nil, serverSize: 6,
                          localModified: date, localSize: 4, choice: .server)
    let conflict = try JSONDecoder().decode(Conflict.self, from: JSONEncoder().encode(stored))
    precondition(conflict.choice(serverTag: "\"7-2\"", localModified: date, localSize: 4) == .server)
    precondition(conflict.choice(serverTag: "\"7-3\"", localModified: date, localSize: 4) == nil)
    precondition(conflict.choice(serverTag: "\"7-2\"", localModified: date + 1, localSize: 4) == nil)
    print("Edit conflicts, name clashes and stale choices checks passed")
}
