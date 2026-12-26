import Foundation

private final class Server: URLProtocol {
    nonisolated(unsafe) static var endpoint = ""
    nonisolated(unsafe) static var grantServer = ""
    nonisolated(unsafe) static var startStatus = 200
    nonisolated(unsafe) static var polls = [Int]()
    nonisolated(unsafe) static var revoked = 0

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        let url = request.url!
        var code = 200, body = ""
        let auth = request.value(forHTTPHeaderField: "Authorization")
        switch (request.httpMethod!, url.path) {
        case ("POST", "/nc/index.php/login/v2"):
            precondition(auth == nil && request.value(forHTTPHeaderField: "User-Agent") == "Drive for Nextcloud (macOS)")
            code = Self.startStatus
            body = #"{"poll":{"token":"a+b/c=&d","endpoint":"\#(Self.endpoint)"},"login":"https:\/\/cloud.example.org\/nc\/login\/v2\/flow\/x"}"#
        case ("POST", "/nc/login/v2/poll"):
            let stream = request.httpBodyStream!
            stream.open()
            var buffer = [UInt8](repeating: 0, count: 200)
            let sent = String(decoding: buffer[..<stream.read(&buffer, maxLength: 200)], as: UTF8.self)
            stream.close()
            precondition(sent == "token=a%2Bb/c%3D%26d" && auth == nil)
            precondition(request.value(forHTTPHeaderField: "Content-Type") == "application/x-www-form-urlencoded")
            code = Self.polls.removeFirst()
            if code == 0 {
                client!.urlProtocol(self, didFailWithError: URLError(.networkConnectionLost))
                return
            }
            body = #"{"server":"\#(Self.grantServer)","loginName":"alice@example.org","appPassword":"secret"}"#
        case ("GET", "/nc/ocs/v2.php/cloud/user"):
            // Signs in with the login name, not with the ID.
            precondition(auth == "Basic " + Data("alice@example.org:secret".utf8).base64EncodedString())
            body = #"{"ocs":{"data":{"id":"a1b2","quota":{"used":1,"total":2}}}}"#
        case ("DELETE", "/nc/ocs/v2.php/core/apppassword"):
            precondition(auth != nil && request.value(forHTTPHeaderField: "OCS-APIRequest") == "true")
            Self.revoked += 1
        default: fatalError("Unexpected request \(url)")
        }
        client!.urlProtocol(self, didReceive: HTTPURLResponse(url: url, statusCode: code, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client!.urlProtocol(self, didLoad: Data(body.utf8))
        client!.urlProtocolDidFinishLoading(self)
    }
}

func checkLogin() async throws {
    for text in ["cloud.example.org/nc", " https://cloud.example.org/nc/ ", "https://cloud.example.org/nc/index.php/"] {
        let address = try LoginFlow.address(text)
        precondition(address.absoluteString == "https://cloud.example.org/nc")
    }
    for text in ["", "http://cloud.example.org", "https://", "https://a:b@cloud.example.org", "https://cloud.example.org/?x=1"] {
        rejects { _ = try LoginFlow.address(text) }
    }

    let config = URLSessionConfiguration.ephemeral
    config.protocolClasses = [Server.self]
    let session = URLSession(configuration: config)
    defer { session.invalidateAndCancel() }
    var flow = LoginFlow(server: try LoginFlow.address("cloud.example.org/nc"), session: session, interval: .milliseconds(1))
    func fails(_ operation: () async throws -> Void) async {
        do { try await operation(); fatalError("Expected failure") } catch {}
    }
    let endpoint = "https://cloud.example.org/nc/login/v2/poll"

    // Never send the token over HTTP or to another host.
    for bad in ["http://cloud.example.org/nc/login/v2/poll", "https://evil.example/nc/login/v2/poll", "https://cloud.example.org:8443/nc/login/v2/poll"] {
        Server.endpoint = bad
        await fails { _ = try await flow.start() }
    }
    Server.endpoint = endpoint
    for status in [302, 404] {
        Server.startStatus = status
        await fails { _ = try await flow.start() }
    }
    Server.startStatus = 200

    let request = try await flow.start()
    Server.grantServer = "https://cloud.example.org/nc"
    Server.polls = [404, 404, 0, 503, 200]
    let grant = try await flow.wait(for: request)
    precondition(Server.polls.isEmpty && grant.loginName == "alice@example.org" && grant.appPassword == "secret")

    Server.polls = [403]
    await fails { _ = try await flow.wait(for: request) }
    Server.polls = [200]
    Server.grantServer = "https://evil.example"
    await fails { _ = try await flow.wait(for: request) }
    Server.polls = Array(repeating: 404, count: 100_000)
    flow.lifetime = .milliseconds(50)
    await fails { _ = try await flow.wait(for: request) }
    flow.lifetime = .seconds(60)
    let waiting = Task { [flow] in try await flow.wait(for: request) }
    try await Task.sleep(for: .milliseconds(20))
    waiting.cancel()
    await fails { _ = try await waiting.value }

    var dav = DAV(account: Account(name: "", server: grant.server, user: ""),
                  secrets: Credentials(password: grant.appPassword, login: grant.loginName))
    dav.session = session
    let user = try await dav.userID()
    precondition(user == "a1b2")
    try await dav.revokeAppPassword()
    precondition(Server.revoked == 1)

    // Accounts from before the login flow have no login name.
    let old = try JSONDecoder().decode(Credentials.self, from: Data(#"{"password":"p"}"#.utf8))
    precondition(old.login == nil)
    let signed = try DAV(account: Account(name: "", server: grant.server, user: "bob"), secrets: old).request("GET", [])
    precondition(signed.value(forHTTPHeaderField: "Authorization") == "Basic " + Data("bob:p".utf8).base64EncodedString())
    print("Login flow checks passed")
}
