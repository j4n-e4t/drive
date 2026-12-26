import FileProvider

struct Quota: Decodable {
    let used: Int64
    let total: Int64

    var summary: String {
        let usage = used.formatted(.byteCount(style: .file))
        return total > 0 ? "\(usage) of \(total.formatted(.byteCount(style: .file)))" : "\(usage) used"
    }
}

extension DAV {
    func avatar() async throws -> Data {
        var req = try request("GET", [])
        req.url = account.server.appendingPathComponent("index.php/avatar")
            .appendingPathComponent(account.user).appendingPathComponent("128")
        let (data, response) = try await session.data(for: req)
        _ = try Self.check(response, allowed: [200])
        return data
    }

    func quota() async throws -> Quota {
        struct User: Decodable { let quota: Quota }
        return try await currentUser(User.self).quota
    }

    func currentUser<User: Decodable>(_ type: User.Type) async throws -> User {
        let (data, response) = try await session.data(for: ocs("GET", "cloud/user"))
        _ = try Self.check(response, allowed: [200])
        return try JSONDecoder().decode(OCS<User>.self, from: data).ocs.data
    }
}

private struct OCS<Content: Decodable>: Decodable {
    struct Body: Decodable { let data: Content }
    let ocs: Body
}
