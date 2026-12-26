import CryptoKit
import Foundation

/// Builds remote paths that depend only on the asset itself, so an interrupted
/// upload is retried at the same location instead of creating a duplicate.
///
///     Apple Photos/2024/06/IMG_1234_a1b2c3d4e5f6.HEIC
///
/// The hash of the asset ID keeps apart the many different photos that share a
/// camera filename. Files of one asset share the hash, so the two halves of a
/// Live Photo stay next to each other.
enum RemotePath {
    static func hash(of assetID: String) -> String {
        SHA256.hash(data: Data(assetID.utf8)).prefix(6).map { String(format: "%02x", $0) }.joined()
    }

    /// The hash of the asset that a file in the backup belongs to.
    static func hash(inPath path: String) -> String? {
        path.wholeMatch(of: #/.*_([0-9a-f]{12})(-[0-9]+)?(\.[^./]*)?/#).map { String($0.1) }
    }

    /// Returns one path per filename, in the same order.
    static func paths(folder: String, assetID: String, createdAt: Date?, filenames: [String]) -> [String] {
        let hash = hash(of: assetID)

        var directory = folder.split(separator: "/").map(String.init)
        if let createdAt {
            // UTC, so that travelling does not move a photo to another month.
            var calendar = Calendar(identifier: .gregorian)
            calendar.timeZone = .gmt
            let parts = calendar.dateComponents([.year, .month], from: createdAt)
            directory += [String(format: "%04d", parts.year!), String(format: "%02d", parts.month!)]
        } else {
            directory.append("Undated")
        }

        var used = Set<String>()
        return filenames.map { filename in
            let (stem, ext) = split(sanitize(filename))
            var name = "\(stem)_\(hash)\(ext)"
            var copy = 2
            while !used.insert(name.lowercased()).inserted {
                name = "\(stem)_\(hash)-\(copy)\(ext)"
                copy += 1
            }
            return (directory + [name]).joined(separator: "/")
        }
    }

    /// Replaces characters that Nextcloud or common sync clients reject.
    private static func sanitize(_ filename: String) -> String {
        let forbidden = CharacterSet(charactersIn: "/\\:*?\"<>|").union(.controlCharacters)
        let scalars = filename.precomposedStringWithCanonicalMapping.unicodeScalars
            .map { forbidden.contains($0) ? "_" : String($0) }
        return scalars.joined().trimmingCharacters(in: CharacterSet(charactersIn: ". "))
    }

    private static func split(_ filename: String) -> (stem: String, ext: String) {
        let name = filename as NSString
        let ext = name.pathExtension
        var stem = ext.isEmpty ? filename : name.deletingPathExtension
        // Nextcloud limits names to 250 bytes; leave room for hash and extension.
        while stem.utf8.count > 180 { stem.removeLast() }
        return (stem.isEmpty ? "Untitled" : stem, ext.isEmpty ? "" : ".\(ext)")
    }
}
