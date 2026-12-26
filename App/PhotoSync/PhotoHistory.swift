import CryptoKit
import Foundation

/// A Finder domain gets a new UUID on re-add. Keep its original photo index
/// in place so existing databases and their SQLite sidecars never need moving.
struct PhotoHistory {
    let account: Account
    let defaults: UserDefaults

    init(_ account: Account, defaults: UserDefaults = .standard) {
        self.account = account
        self.defaults = defaults
    }

    private var binding: String { "photos.binding." + account.id }
    private var id: String { defaults.string(forKey: binding) ?? account.id }
    var key: String { "photos." + id }
    var filename: String { id + ".photos.sqlite" }

    func database() throws -> URL {
        try Account.directory().appendingPathComponent(filename)
    }

    private var archive: String {
        let server = account.server
        let path = server.standardized.path(percentEncoded: true).replacingOccurrences(
            of: "/+$", with: "", options: .regularExpression)
        let identity = [server.scheme?.lowercased() ?? "", server.host()?.lowercased() ?? "",
                        String(server.port ?? 443), path, account.user].joined(separator: "\0")
        return "photos.saved." + Data(SHA256.hash(data: Data(identity.utf8))).base64EncodedString()
    }

    func detach() {
        defaults.removeObject(forKey: key)
        if defaults.string(forKey: key + ".folder") != nil {
            var saved = defaults.stringArray(forKey: archive) ?? []
            if !saved.contains(id) { saved.append(id) }
            defaults.set(saved, forKey: archive)
        }
        defaults.removeObject(forKey: binding)
    }

    // Only called after authentication and successful domain registration.
    // Claim a history once so concurrent mounts never share a writable index.
    func restore() {
        guard defaults.string(forKey: binding) == nil,
              var saved = defaults.stringArray(forKey: archive),
              let previous = saved.popLast(), UUID(uuidString: previous) != nil else { return }
        defaults.set(previous, forKey: binding)
        defaults.removeObject(forKey: key)
        defaults.set(saved, forKey: archive)
    }
}
