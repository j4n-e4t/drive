import Foundation

/// Nextcloud Login Flow v2: the user signs in with their browser and the server
/// hands this app its own app password. The app never sees the real one.
/// https://docs.nextcloud.com/server/latest/developer_manual/client_apis/LoginFlow/
struct LoginFlow: Sendable {
    struct Request: Decodable, Sendable {
        struct Poll: Decodable, Sendable {
            let token: String
            let endpoint: URL
        }
        let poll: Poll
        /// To be opened in the default browser.
        let login: URL
    }

    struct Grant: Decodable, Sendable {
        let server: URL
        let loginName: String
        let appPassword: String
    }

    let server: URL
    var session = DAV.transport
    var interval = Duration.seconds(1)
    /// The server forgets the token after 20 minutes.
    var lifetime = Duration.seconds(20 * 60)

    /// Accepts what people type or copy from the browser, such as `cloud.example.com/`.
    static func address(_ text: String) throws -> URL {
        var text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !text.contains("://") { text = "https://" + text }
        while text.hasSuffix("/") { text.removeLast() }
        if text.hasSuffix("/index.php") { text.removeLast("/index.php".count) }
        guard let url = URL(string: text), url.scheme?.lowercased() == "https", url.host()?.isEmpty == false,
              url.user() == nil, url.password() == nil, url.query() == nil, url.fragment() == nil
        else { throw DriveError("Enter the HTTPS address of your Nextcloud, for example https://cloud.example.com.") }
        return url
    }

    func start() async throws -> Request {
        let (data, status) = try await post(server.appendingPathComponent("index.php/login/v2"))
        switch status {
        case 200: break
        case 300...399: throw DriveError("This address redirects. Enter the address your browser shows when Nextcloud is open.")
        default: throw DriveError("No Nextcloud sign-in found at this address (HTTP \(status)).")
        }
        guard let request = try? JSONDecoder().decode(Request.self, from: data) else {
            throw DriveError("No Nextcloud sign-in found at this address.")
        }
        try check(request.poll.endpoint)
        try check(request.login)
        return request
    }

    /// Waits until the user has granted access. The server returns the grant only once.
    func wait(for request: Request) async throws -> Grant {
        var form = URLComponents()
        form.queryItems = [URLQueryItem(name: "token", value: request.poll.token)]
        // A plus sign would mean a space in a form.
        let body = Data((form.percentEncodedQuery ?? "").replacingOccurrences(of: "+", with: "%2B").utf8)
        let end = ContinuousClock.now + lifetime
        while ContinuousClock.now < end {
            do {
                let (data, status) = try await post(request.poll.endpoint, body: body)
                switch status {
                case 200:
                    let grant = try JSONDecoder().decode(Grant.self, from: data)
                    try check(grant.server)
                    guard !grant.loginName.isEmpty, !grant.appPassword.isEmpty else { throw DriveError("Nextcloud returned an incomplete sign-in.") }
                    return grant
                case 404, 429, 500...599: break // Not granted yet, or busy.
                default: throw DriveError("Nextcloud stopped the sign-in (HTTP \(status)).")
                }
            } catch let error as URLError where error.code != .cancelled {
                // Keep waiting: the network may change while the user is in the browser.
            }
            try await Task.sleep(for: interval)
        }
        throw DriveError("The sign-in expired. Try again.")
    }

    /// The server chooses these addresses. Never send the token or password anywhere else, or unencrypted.
    private func check(_ url: URL) throws {
        guard url.scheme?.lowercased() == "https", url.host()?.lowercased() == server.host()?.lowercased(),
              (url.port ?? 443) == (server.port ?? 443) else {
            throw DriveError("Nextcloud returned a sign-in address on another server (\(url.scheme ?? "")://\(url.host() ?? "")). Enter that address if it is right, or check “overwrite.cli.url” and “overwriteprotocol” on the server.")
        }
    }

    private func post(_ url: URL, body: Data? = nil) async throws -> (Data, Int) {
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 30)
        request.httpMethod = "POST"
        request.httpShouldHandleCookies = false
        request.httpBody = body
        if body != nil { request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type") }
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        // Names the app password in the user's Nextcloud security settings.
        request.setValue("Drive for Nextcloud (macOS)", forHTTPHeaderField: "User-Agent")
        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else { throw URLError(.badServerResponse) }
        return (data, http.statusCode)
    }
}

extension DAV {
    /// The ID used in WebDAV paths. People can also sign in with an email address, which is not the ID.
    func userID() async throws -> String {
        struct User: Decodable { let id: String }
        let id = try await currentUser(User.self).id
        guard validName(id) else { throw DriveError("Nextcloud returned an invalid user ID.") }
        return id
    }

    /// Deletes the app password that this request is signed with.
    func revokeAppPassword() async throws {
        var req = try ocs("DELETE", "core/apppassword")
        req.timeoutInterval = 10
        _ = try Self.check(try await session.data(for: req).1, allowed: [200])
    }
}
