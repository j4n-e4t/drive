import FileProvider
import Security

struct Account: Codable, Identifiable {
    var id = UUID().uuidString
    var name: String
    var server: URL
    var user: String

    var domain: NSFileProviderDomain {
        NSFileProviderDomain(identifier: .init(rawValue: id), displayName: name)
    }

    static var group: String {
        Bundle.main.object(forInfoDictionaryKey: "DriveGroup") as! String
    }

    static func directory() throws -> URL {
        guard let url = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)
        else { throw DriveError("Shared container unavailable. Check app signing.") }
        return url
    }

    func file(_ suffix: String) throws -> URL {
        try Self.directory().appendingPathComponent(id + "." + suffix)
    }

    static func load(_ id: String) throws -> Account {
        guard UUID(uuidString: id) != nil else { throw DriveError("Unknown account") }
        let data = try Data(contentsOf: directory().appendingPathComponent(id + ".account"))
        let account = try JSONDecoder().decode(Self.self, from: data)
        guard account.id == id else { throw DriveError("Invalid account") }
        return account
    }

    private var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrAccount as String: id,
         kSecAttrService as String: "NCDrive", kSecAttrAccessGroup as String: Self.group,
         kSecUseDataProtectionKeychain as String: true]
    }

    func credentials(migrate: Bool = false) throws -> Credentials {
        var result: CFTypeRef?
        var lookup = query
        lookup[kSecReturnData as String] = true
        guard SecItemCopyMatching(lookup as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data else { throw NSFileProviderError(.notAuthenticated) }
        let credentials = try JSONDecoder().decode(Credentials.self, from: data)
        if migrate, let fields = try JSONSerialization.jsonObject(with: data) as? [String: Any],
           !Set(fields.keys).isSubset(of: ["password", "login"]) {
            try store(credentials)
        }
        return credentials
    }

    func store(_ credentials: Credentials?) throws {
        var status: OSStatus
        if let credentials {
            let attributes: [String: Any] = [
                kSecValueData as String: try JSONEncoder().encode(credentials),
                kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            ]
            status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
            if status == errSecItemNotFound {
                status = SecItemAdd(query.merging(attributes) { _, value in value } as CFDictionary, nil)
            }
        } else {
            status = SecItemDelete(query as CFDictionary)
            if status == errSecItemNotFound { return }
        }
        guard status == errSecSuccess else { throw NSError(domain: NSOSStatusErrorDomain, code: Int(status)) }
    }
}

struct Credentials: Codable {
    var password: String
    /// The name to sign in with, which can differ from the user ID. Only set for an app
    /// password from the login flow. Older accounts use one the user created themselves.
    var login: String?
}

struct DriveError: LocalizedError {
    var errorDescription: String?
    init(_ message: String) { errorDescription = message }
}
