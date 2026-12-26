import FileProvider

func rejects(_ test: () throws -> Void) {
    do { try test(); fatalError("Expected failure") } catch {}
}

@main
struct Checks {
    static func main() async throws {
        let account = Account(name: "Personal", server: URL(string: "https://cloud.example.org/nc")!, user: "a b")
        let dav = DAV(account: account, secrets: Credentials(password: "fixture"))
        try await checkTransport(dav)
        try await checkPhotos()
        try await checkConflicts(dav)
        try await checkJPEG()
        try await checkLogin()
        let root = try dav.url([])
        precondition(root.absoluteString == "https://cloud.example.org/nc/remote.php/dav/files/a%20b")
        let request = try dav.request("GET", ["résumé #1%.txt"], match: "\"v1\"")
        precondition(request.url!.absoluteString.hasSuffix("r%C3%A9sum%C3%A9%20%231%25.txt"))
        precondition(request.value(forHTTPHeaderField: "If-Match") == "\"v1\"")
        precondition(request.allHTTPHeaderFields?.keys.contains { $0.lowercased().hasPrefix("cf-access-") } == false)
        for name in ["..", ".", "a/b", ""] { rejects { _ = try dav.url([name]) } }
        for code in [207, 302, 401, 403, 404, 409, 412, 423, 500, 507] {
            let response = HTTPURLResponse(url: root, statusCode: code, httpVersion: nil, headerFields: nil)!
            rejects { _ = try DAV.check(response, allowed: [200, 201, 204]) }
        }

        func row(_ suffix: String, _ id: Int, folder: Bool) -> String {
            """
            <d:response><d:href>/nc/remote.php/dav/files/a%20b/\(suffix)</d:href>
            <d:propstat><d:prop><oc:fileid>\(id)</oc:fileid><d:getetag>&quot;v1&quot;</d:getetag>
            <d:resourcetype>\(folder ? "<d:collection/>" : "")</d:resourcetype>
            <d:getcontentlength>12</d:getcontentlength></d:prop>
            <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
            """
        }
        func listing(_ rows: String) throws -> [Entry] {
            let xml = "<d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">" + rows + "</d:multistatus>"
            return try Listing.parse(Data(xml.utf8), url: root, path: [], parent: Entry.root)
        }
        let base = row("", 1, folder: true)
        let child = row("A%20B/", 2, folder: true)
        let entries = try listing(child + base)
        precondition(entries[1].name == "A B" && entries[1].parent == Entry.root)
        rejects { _ = try listing(child) }
        rejects { _ = try listing(base + child + child) }
        rejects { _ = try listing(base + row("a%2Fb", 3, folder: false)) }
        rejects { _ = try listing(base + child.replacingOccurrences(of: "200 OK", with: "404 Not Found")) }

        var index = Index()
        index.merge(entries)
        let anchor = index.anchor
        try index.pin(ID("2"), enabled: true)
        let file = Entry(id: "3", parent: "2", path: ["A B", "file"], folder: false, etag: "\"v1\"", size: 12)
        index.merge([entries[1], file])
        let restored = try JSONDecoder().decode(Index.self, from: JSONEncoder().encode(index))
        let changes = try restored.changes(from: anchor, in: .workingSet)
        precondition(changes.0.count == 2 && changes.1.isEmpty)
        let parent = Item(try restored.lookup(ID("2")))
        precondition(parent.matches(Item(entries[1]).itemVersion))
        precondition(parent.contentPolicy == .downloadEagerlyAndKeepDownloaded)
        precondition(Item(file).contentPolicy == .inherited)
        precondition(Item(file).itemVersion.isEqual(Item(file).itemVersion))
        var moved = entries[1]
        moved.path = ["moved"]
        index.put(moved)
        precondition(index.items["3"]?.path == ["moved", "file"])
        var modified = file
        modified.etag = "\"v2\""
        precondition(!Item(file).matches(Item(modified).itemVersion))
        index.merge([entries[0]])
        let deleted = try index.changes(from: restored.anchor, in: .workingSet)
        precondition(Set(deleted.1) == [ID("2"), ID("3")])
        rejects { _ = try Index().changes(from: anchor, in: .workingSet) }
        print("DAV, metadata, versions, pins and restart checks passed")
    }
}
