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
        var req = try request("GET", [])
        req.url = account.server.appendingPathComponent("ocs/v2.php/cloud/user")
            .appending(queryItems: [.init(name: "format", value: "json")])
        req.setValue("true", forHTTPHeaderField: "OCS-APIRequest")
        let (data, response) = try await session.data(for: req)
        _ = try Self.check(response, allowed: [200])
        struct Response: Decodable {
            struct Body: Decodable {
                struct User: Decodable { let quota: Quota }
                let data: User
            }
            let ocs: Body
        }
        return try JSONDecoder().decode(Response.self, from: data).ocs.data.quota
    }
}
