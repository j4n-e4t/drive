import Foundation

/// The names and sizes of an asset's originals, known without downloading them.
struct AssetOriginals: Sendable {
    let createdAt: Date?
    /// In the order of the export. The size is nil if Photos does not know it.
    let files: [(name: String, size: Int64?)]
}

struct RemoteItem: Sendable {
    let name: String
    let folder: Bool
    let size: Int64?
}

/// Restores the index from what is in Photos and on Nextcloud. Transfers no
/// photos and changes neither side.
struct SyncRebuild: Sendable {
    struct Result: Equatable, Sendable {
        var total = 0
        var matched = 0
        /// Backed up under the right name, but incomplete or of a different or unknown size.
        var unverified = 0
    }

    let source: any AssetSource
    let remote: any RemoteStore
    let index: SyncIndex
    let folder: String

    /// Replaces the index only at the end, so stopping or failing keeps the old one.
    func run(progress: @escaping @Sendable (Double) -> Void) async throws -> Result {
        try Task.checkCancellation()
        try await remote.checkConnection()
        let sizes = try await remoteFiles()
        let hashes = Set(sizes.keys.compactMap(RemotePath.hash(inPath:)))

        let ids = try await source.assetIDs()
        var result = Result(total: ids.count)
        var found = [String: [String]]()
        for (position, id) in ids.enumerated() {
            try Task.checkCancellation()
            if position % 50 == 0 { progress(Double(position) / Double(ids.count)) }
            guard hashes.contains(RemotePath.hash(of: id)) else { continue }
            let originals = try await source.originals(of: id)
            if let paths = backup(of: id, originals, in: sizes) {
                found[id] = paths
            } else {
                result.unverified += 1
            }
        }
        try Task.checkCancellation()
        try await index.replaceAll(with: found)
        result.matched = found.count
        return result
    }

    /// The paths of a complete backup, either of the originals or with HEIC photos as JPEG.
    private func backup(of id: String, _ originals: AssetOriginals, in sizes: [String: Int64]) -> [String]? {
        guard !originals.files.isEmpty else { return nil }
        for converts in [false, true] {
            let files = originals.files.map { file -> (name: String, size: Int64?, converted: Bool) in
                if converts, let jpeg = SyncJPEG.name(for: file.name) { return (jpeg, nil, true) }
                return (file.name, file.size, false)
            }
            let paths = RemotePath.paths(folder: folder, assetID: id, createdAt: originals.createdAt,
                                         filenames: files.map(\.name))
            if zip(paths, files).allSatisfy({ path, file in
                guard let size = sizes[path] else { return false }
                // Photos cannot tell how large the JPEG was.
                return file.converted ? size > 0 : size == file.size
            }) { return paths }
        }
        return nil
    }

    /// Only looks where the backup puts files: YYYY/MM and Undated.
    private func remoteFiles() async throws -> [String: Int64] {
        var sizes = [String: Int64]()
        func number(_ name: String, digits: Int) -> Bool {
            name.utf8.count == digits && name.utf8.allSatisfy { (48...57).contains($0) }
        }
        func collect(_ directory: String) async throws {
            try Task.checkCancellation()
            for item in try await remote.contents(of: directory) ?? [] where !item.folder {
                sizes[directory + "/" + item.name] = item.size
            }
        }
        for item in try await remote.contents(of: folder) ?? [] where item.folder {
            let directory = folder + "/" + item.name
            if item.name == "Undated" {
                try await collect(directory)
            } else if number(item.name, digits: 4) {
                try Task.checkCancellation()
                for month in try await remote.contents(of: directory) ?? [] where month.folder && number(month.name, digits: 2) {
                    try await collect(directory + "/" + month.name)
                }
            }
        }
        return sizes
    }
}
