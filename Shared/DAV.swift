import FileProvider

struct Entry: Codable, Equatable {
    var id: String
    var parent: String
    var path: [String]
    var folder: Bool
    var etag: String
    var size: Int64?
    var modified: Date?
    var pinned = false
    var name: String { path.last ?? "Cloud" }
    static let root = NSFileProviderItemIdentifier.rootContainer.rawValue
}

private final class NoRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

enum DAVConflict: Int, LocalizedError {
    case conflict = 409
    case changed = 412
    case locked = 423

    var errorDescription: String? {
        switch self {
        case .conflict: return "Nextcloud reported a conflict (HTTP 409)."
        case .changed: return "The remote version changed (HTTP 412)."
        case .locked: return "The item is locked on Nextcloud (HTTP 423)."
        }
    }
}

struct UnexpectedStatus: LocalizedError {
    let code: Int
    var errorDescription: String? { "Unexpected WebDAV response (HTTP \(code))" }
}

struct DAV: Sendable {
    let account: Account
    let secrets: Credentials
    var session = DAV.transport
    static let transport: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.urlCredentialStorage = nil
        config.httpCookieStorage = nil
        config.urlCache = nil
        return URLSession(configuration: config, delegate: NoRedirect(), delegateQueue: nil)
    }()

    private func base() throws -> URL {
        let base = account.server
        guard base.scheme?.lowercased() == "https", base.host != nil, base.user == nil,
              base.password == nil, base.query == nil, base.fragment == nil
        else { throw DriveError("Invalid Nextcloud address") }
        return base
    }

    func url(_ path: [String]) throws -> URL {
        try ([account.user] + path).reduce(base().appendingPathComponent("remote.php/dav/files")) {
            guard validName($1) else { throw DriveError("Invalid WebDAV path component") }
            return $0.appendingPathComponent($1, isDirectory: false)
        }
    }

    func request(_ method: String, _ path: [String], match: String? = nil) throws -> URLRequest {
        var request = try signed(method, url(path))
        request.setValue(match, forHTTPHeaderField: "If-Match")
        return request
    }

    /// A request to the account API, which works before the user ID is known.
    func ocs(_ method: String, _ path: String) throws -> URLRequest {
        var request = try signed(method, base().appendingPathComponent("ocs/v2.php").appendingPathComponent(path)
            .appending(queryItems: [.init(name: "format", value: "json")]))
        request.setValue("true", forHTTPHeaderField: "OCS-APIRequest")
        return request
    }

    private func signed(_ method: String, _ url: URL) throws -> URLRequest {
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.httpMethod = method
        request.httpShouldHandleCookies = false
        let login = secrets.login ?? account.user
        guard !login.contains(":") else { throw DriveError("Sign in with a user name without a colon.") }
        let auth = Data("\(login):\(secrets.password)".utf8).base64EncodedString()
        request.setValue("Basic " + auth, forHTTPHeaderField: "Authorization")
        return request
    }

    static func check(_ response: URLResponse, allowed: [Int]) throws -> HTTPURLResponse {
        guard let http = response as? HTTPURLResponse else { throw URLError(.badServerResponse) }
        if let conflict = DAVConflict(rawValue: http.statusCode) { throw conflict }
        switch http.statusCode {
        case let code where allowed.contains(code): return http
        case 300...399, 401, 403: throw NSFileProviderError(.notAuthenticated)
        case 404: throw NSFileProviderError(.noSuchItem)
        case 507: throw NSFileProviderError(.insufficientQuota)
        case 500...599: throw NSFileProviderError(.serverUnreachable)
        default: throw UnexpectedStatus(code: http.statusCode)
        }
    }

    func list(_ path: [String], parent: String, children: Bool) async throws -> [Entry] {
        var req = try request("PROPFIND", path)
        req.setValue(children ? "1" : "0", forHTTPHeaderField: "Depth")
        req.setValue("application/xml", forHTTPHeaderField: "Content-Type")
        req.httpBody = Data("""
        <d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop>
        <oc:fileid/><d:resourcetype/><d:getetag/><d:getcontentlength/><d:getlastmodified/>
        </d:prop></d:propfind>
        """.utf8)
        let (data, response) = try await session.data(for: req)
        _ = try Self.check(response, allowed: [207])
        return try Listing.parse(data, url: req.url!, path: path, parent: parent)
    }

    func download(_ item: Entry, to target: URL) async throws {
        let req = try request("GET", item.path, match: item.etag)
        let (file, response) = try await session.download(for: req)
        defer { try? FileManager.default.removeItem(at: file) }
        let http = try Self.check(response, allowed: [200])
        guard http.value(forHTTPHeaderField: "ETag") == item.etag,
              let size = item.size, try file.resourceValues(forKeys: [.fileSizeKey]).fileSize.map(Int64.init) == size
        else { throw NSFileProviderError(.versionNoLongerAvailable) }
        try FileManager.default.moveItem(at: file, to: target)
    }

    func move(_ entry: Entry, to path: [String], parent: String) async throws -> Entry {
        // SabreDAV compares specific If-Match tags only for files. Check folder identity
        // immediately before requiring existence on MOVE. Its ETag changes with anything
        // inside it, which a move keeps, so a different one is no conflict.
        if entry.folder {
            let source = try await list(entry.path, parent: entry.parent, children: false)[0]
            guard source.folder, source.id == entry.id else {
                throw DAVConflict.changed
            }
        }
        try await write("MOVE", path: entry.path, match: entry.folder ? "*" : entry.etag, destination: path)
        let moved = try await list(path, parent: parent, children: false)[0]
        guard moved.id == entry.id, moved.folder == entry.folder, entry.folder || moved.etag == entry.etag else {
            throw DriveError("Moved item changed")
        }
        return moved
    }

    @discardableResult
    func write(_ method: String, path: [String], match: String? = nil,
               file: URL? = nil, destination: [String]? = nil) async throws -> String? {
        guard !path.isEmpty, match != nil || method == "PUT" || method == "MKCOL" else {
            throw DriveError("Missing WebDAV write precondition")
        }
        var req = try request(method, path, match: match)
        if match == nil { req.setValue("*", forHTTPHeaderField: "If-None-Match") }
        if let destination {
            req.setValue(try url(destination).absoluteString, forHTTPHeaderField: "Destination")
            req.setValue("F", forHTTPHeaderField: "Overwrite")
        }
        let response: URLResponse
        if let file {
            response = try await session.upload(for: req, fromFile: file).1
        } else {
            response = try await session.data(for: req).1
        }
        let http = try Self.check(response, allowed: method == "DELETE" ? [204] : [201, 204])
        return http.value(forHTTPHeaderField: "ETag")
    }
}

func validName(_ name: String) -> Bool {
    !name.isEmpty && name != "." && name != ".." && !name.contains("/") && !name.contains("\0")
}
