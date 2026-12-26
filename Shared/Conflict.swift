import Foundation

/// A file edited on this Mac and on Nextcloud. The extension records it, the app adds
/// the user's choice, and the extension applies that when macOS retries the change.
struct Conflict: Codable, Equatable, Identifiable {
    enum Choice: String, Codable {
        case mine, server, both
    }

    let id: String
    let path: [String]
    let serverTag: String
    let serverModified: Date?
    let serverSize: Int64?
    let localModified: Date?
    let localSize: Int64?
    var choice: Choice?

    var name: String { path.last ?? "" }

    /// The choice, if it was made for exactly these two versions.
    func choice(serverTag: String, localModified: Date?, localSize: Int64?) -> Choice? {
        self.serverTag == serverTag && self.localModified == localModified && self.localSize == localSize ? choice : nil
    }
}

extension Account {
    private static let marker = "conflict-"

    private func conflictFile(_ item: String) throws -> URL {
        guard validName(item) else { throw DriveError("Invalid item") }
        return try file(Self.marker + item)
    }

    func conflict(for item: String) -> Conflict? {
        guard let data = try? Data(contentsOf: conflictFile(item)) else { return nil }
        return try? JSONDecoder().decode(Conflict.self, from: data)
    }

    func store(_ conflict: Conflict) throws {
        try JSONEncoder().encode(conflict).write(to: conflictFile(conflict.id), options: .atomic)
    }

    func removeConflict(for item: String) {
        if let url = try? conflictFile(item) { try? FileManager.default.removeItem(at: url) }
    }

    func removeConflicts() throws {
        for url in try FileManager.default.contentsOfDirectory(at: Self.directory(), includingPropertiesForKeys: nil)
        where url.lastPathComponent.hasPrefix(id + "." + Self.marker) {
            try FileManager.default.removeItem(at: url)
        }
    }
}
