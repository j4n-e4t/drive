import Foundation
import SQLite3

/// The local source of truth for which assets have been uploaded.
actor SyncIndex {
    struct IndexError: LocalizedError {
        let message: String
        var errorDescription: String? { "The local index failed: \(message)" }
    }

    // Only touched on the actor; `nonisolated(unsafe)` is for `deinit`.
    private nonisolated(unsafe) var db: OpaquePointer?

    init(url: URL) throws {
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true)

        var handle: OpaquePointer?
        let status = sqlite3_open(url.path, &handle)
        db = handle
        guard status == SQLITE_OK else { throw Self.error(handle) }

        let schema = """
            CREATE TABLE IF NOT EXISTS synced_assets (
                asset_id TEXT PRIMARY KEY,
                remote_paths TEXT NOT NULL,
                synced_at DATETIME NOT NULL
            );
            """
        guard sqlite3_exec(handle, schema, nil, nil, nil) == SQLITE_OK else { throw Self.error(handle) }
    }

    deinit { sqlite3_close(db) }

    static func clearHistory(at url: URL) throws {
        if FileManager.default.fileExists(atPath: url.path) {
            try FileManager.default.removeItem(at: url)
        }
    }

    func syncedIDs() throws -> Set<String> {
        let statement = try prepare("SELECT asset_id FROM synced_assets")
        defer { sqlite3_finalize(statement) }

        var ids = Set<String>()
        while true {
            switch sqlite3_step(statement) {
            case SQLITE_ROW: ids.insert(String(cString: sqlite3_column_text(statement, 0)))
            case SQLITE_DONE: return ids
            default: throw Self.error(db)
            }
        }
    }

    func remotePaths(for assetID: String) throws -> [String]? {
        let statement = try prepare("SELECT remote_paths FROM synced_assets WHERE asset_id = ?")
        defer { sqlite3_finalize(statement) }
        bind(assetID, to: 1, in: statement)

        switch sqlite3_step(statement) {
        case SQLITE_ROW:
            let json = String(cString: sqlite3_column_text(statement, 0))
            return try JSONDecoder().decode([String].self, from: Data(json.utf8))
        case SQLITE_DONE: return nil
        default: throw Self.error(db)
        }
    }

    func insert(assetID: String, remotePaths: [String], syncedAt: Date = .now) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        let json = String(decoding: try encoder.encode(remotePaths), as: UTF8.self)

        let statement = try prepare(
            "INSERT OR REPLACE INTO synced_assets (asset_id, remote_paths, synced_at) VALUES (?, ?, ?)")
        defer { sqlite3_finalize(statement) }
        bind(assetID, to: 1, in: statement)
        bind(json, to: 2, in: statement)
        bind(syncedAt.formatted(.iso8601), to: 3, in: statement)
        guard sqlite3_step(statement) == SQLITE_DONE else { throw Self.error(db) }
    }

    /// Either all rows are replaced or none.
    func replaceAll(with assets: [String: [String]]) throws {
        try execute("BEGIN IMMEDIATE")
        do {
            try execute("DELETE FROM synced_assets")
            for (id, paths) in assets { try insert(assetID: id, remotePaths: paths) }
            try execute("COMMIT")
        } catch {
            try? execute("ROLLBACK")
            throw error
        }
    }

    private func execute(_ sql: String) throws {
        guard sqlite3_exec(db, sql, nil, nil, nil) == SQLITE_OK else { throw Self.error(db) }
    }

    private func prepare(_ sql: String) throws -> OpaquePointer? {
        var statement: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &statement, nil) == SQLITE_OK else { throw Self.error(db) }
        return statement
    }

    private func bind(_ text: String, to position: Int32, in statement: OpaquePointer?) {
        // SQLITE_TRANSIENT: SQLite copies the string before this call returns.
        let transient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        sqlite3_bind_text(statement, position, text, -1, transient)
    }

    private static func error(_ db: OpaquePointer?) -> IndexError {
        IndexError(message: db.map { String(cString: sqlite3_errmsg($0)) } ?? "could not open the database")
    }
}
