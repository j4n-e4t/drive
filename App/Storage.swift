import FileProvider

struct Quota: Decodable {
    let used: Int64
    let total: Int64

    var summary: String {
        let usage = storageSize(used)
        return total > 0 ? "\(usage) of \(storageSize(total))" : "\(usage) used"
    }
}

// Nextcloud labels powers of 1024 as KB, MB, GB, etc.
func storageSize(_ bytes: Int64) -> String {
    var value = Double(bytes)
    var unit = "B"
    for next in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        guard value >= 1024 else { break }
        value /= 1024
        unit = next
    }
    return value.formatted(.number.precision(.fractionLength(0...1))) + " " + unit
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
