import FileProvider

private final class Fixture: URLProtocol {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        let url = request.url!
        let match = request.value(forHTTPHeaderField: "If-Match")
        var body = Data("test".utf8)
        let code: Int
        switch request.httpMethod {
        case "PUT":
            if match == nil { precondition(request.value(forHTTPHeaderField: "If-None-Match") == "*") }
            code = match == "\"old\"" ? 412 : 201
        case "MOVE":
            precondition(match == (["folder", "changed"].contains(url.lastPathComponent) ? "*" : "\"v1\""))
            precondition(request.value(forHTTPHeaderField: "Overwrite") == "F")
            precondition(request.value(forHTTPHeaderField: "Destination")?.hasSuffix("/new%20name") == true)
            code = 201
        case "PROPFIND":
            let children = request.value(forHTTPHeaderField: "Depth") == "1"
            let child = children && url.lastPathComponent == "changed" ? """
              <d:response><d:href>\(url.absoluteString)/new</d:href><d:propstat><d:prop>
                <oc:fileid>4</oc:fileid><d:resourcetype><d:collection/></d:resourcetype>
                <d:getetag>"v1"</d:getetag>
              </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
            """ : ""
            let tag = ["changed", "empty"].contains(url.lastPathComponent) ? "v2" : "v1"
            body = Data("""
            <d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
              <d:response><d:href>\(url.absoluteString)</d:href><d:propstat><d:prop>
                <oc:fileid>3</oc:fileid><d:resourcetype><d:collection/></d:resourcetype>
                <d:getetag>"\(tag)"</d:getetag>
              </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
            \(child)
            </d:multistatus>
            """.utf8)
            code = 207
        case "DELETE":
            precondition(match == (url.lastPathComponent == "new name" ? "\"v1\"" : "*"))
            precondition(url.lastPathComponent != "changed")
            code = Int(url.lastPathComponent) ?? 204
        case "GET" where url.path == "/nc/ocs/v2.php/cloud/user":
            precondition(request.value(forHTTPHeaderField: "OCS-APIRequest") == "true")
            precondition(url.query == "format=json")
            body = Data(#"{"ocs":{"data":{"quota":{"used":4096,"total":8192}}}}"#.utf8)
            code = 200
        case "GET" where url.path == "/nc/index.php/avatar/a b/128":
            precondition(request.value(forHTTPHeaderField: "Authorization") != nil)
            code = 200
        case "GET":
            precondition(match == "\"v1\"")
            code = 200
        default: fatalError("Unexpected method")
        }
        let response = HTTPURLResponse(url: url, statusCode: code, httpVersion: nil, headerFields: ["ETag": "\"v1\""])!
        client!.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        if code == 200 || code == 207 { client!.urlProtocol(self, didLoad: body) }
        client!.urlProtocolDidFinishLoading(self)
    }
}

func checkTransport(_ client: DAV) async throws {
    let config = URLSessionConfiguration.ephemeral
    config.protocolClasses = [Fixture.self]
    var dav = client
    dav.session = URLSession(configuration: config)
    defer { dav.session.invalidateAndCancel() }
    let quota = try await dav.quota()
    precondition(quota.used == 4096 && quota.total == 8192)
    precondition(storageSize(0) == "0 B")
    precondition(storageSize(1_023) == "\(1023.formatted()) B")
    precondition(storageSize(1_024 * 1_024) == "1 MB")
    precondition(quota.summary == "4 KB of 8 KB")
    let capped = Quota(used: 8_560_000_000, total: 100 * 1_024 * 1_024 * 1_024)
    precondition(capped.summary == "8 GB of 100 GB")
    let unlimited = Quota(used: 100_240_000_000, total: -3)
    precondition(unlimited.summary == "\(93.4.formatted()) GB used")
    let avatar = try await dav.avatar()
    precondition(avatar == Data("test".utf8))
    let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: url) }
    var item = Entry(id: "3", parent: Entry.root, path: ["file"], folder: false, etag: "\"v1\"", size: 5)
    do {
        try await dav.download(item, to: url)
        fatalError("Truncated transfer accepted")
    } catch { precondition(!FileManager.default.fileExists(atPath: url.path)) }
    item.size = 4
    try await dav.download(item, to: url)
    let contents = try Data(contentsOf: url)
    precondition(contents == Data("test".utf8))
    try await dav.write("PUT", path: item.path, file: url)
    do {
        try await dav.write("PUT", path: item.path, match: "\"old\"", file: url)
        fatalError("Conflict accepted")
    } catch DAVConflict.changed {}
    var folder = Entry(id: "3", parent: Entry.root, path: ["folder"], folder: true, etag: "\"v1\"")
    let moved = try await dav.move(folder, to: ["new name"], parent: Entry.root)
    precondition(moved.id == folder.id && moved.name == "new name")
    try await dav.delete(folder, version: Item(folder).itemVersion, recursive: true)
    folder.path = ["empty"]
    try await dav.delete(folder, version: Item(folder).itemVersion, recursive: false)
    folder.path = ["changed"]
    // Uploads into a folder change its version, which must not block renaming it.
    let renamed = try await dav.move(folder, to: ["new name"], parent: Entry.root)
    precondition(renamed.id == folder.id)
    folder.id = "9"
    do {
        _ = try await dav.move(folder, to: ["new name"], parent: Entry.root)
        fatalError("Replaced folder moved")
    } catch DAVConflict.changed {}
    for name in ["409", "412", "423", "changed"] {
        let folder = Entry(id: "3", parent: Entry.root, path: [name], folder: true, etag: "\"v1\"", pinned: true)
        do {
            try await dav.delete(folder, version: Item(folder).itemVersion, recursive: true)
            fatalError("Conflicting deletion accepted")
        } catch let failure as RejectedDeletion {
            precondition(failure.providerError.code == NSFileProviderError.deletionRejected.rawValue)
            precondition(failure.entry.id == folder.id && failure.entry.pinned)
            if name == "changed" { precondition(failure.entry.etag == "\"v2\"") }
            else { precondition(failure.reason.contains(name)) }
        }
    }
    try await dav.write("MOVE", path: item.path, match: item.etag, destination: ["new name"])
    try await dav.write("DELETE", path: ["new name"], match: item.etag)
}
