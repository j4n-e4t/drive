import Foundation

enum Listing {
    static func parse(_ data: Data, url: URL, path: [String], parent: String) throws -> [Entry] {
        let invalid = DriveError("Incomplete or unexpected Nextcloud listing")
        guard let xml = String(data: data, encoding: .utf8), !xml.contains("<!DOCTYPE"),
              let root = try XMLDocument(data: data, options: .nodeLoadExternalEntitiesNever).rootElement(),
              root.localName == "multistatus", root.uri == "DAV:" else { throw invalid }
        let base = url.pathComponents
        let date = DateFormatter()
        date.locale = Locale(identifier: "en_US_POSIX")
        date.dateFormat = "EEE, dd MMM yyyy HH:mm:ss zzz"
        var entries = [Entry]()
        var ids = Set<String>()
        for response in root.elements(forLocalName: "response", uri: "DAV:") {
            guard let href = response.value("href"), let location = URL(string: href, relativeTo: url),
                  location.pathComponents.starts(with: base) else { throw invalid }
            let suffix = location.pathComponents.dropFirst(base.count)
            guard suffix.count <= 1, suffix.allSatisfy(validName) else { throw invalid }
            let props = response.elements(forLocalName: "propstat", uri: "DAV:").compactMap {
                $0.value("status")?.split(separator: " ").dropFirst().first == "200" ? $0.child("prop") : nil
            }
            func value(_ key: String, uri: String = "DAV:") -> String? {
                props.compactMap { $0.elements(forLocalName: key, uri: uri).first?.stringValue }.first
            }
            guard let remoteID = value("fileid", uri: "http://owncloud.org/ns"),
                  UInt64(remoteID) != nil, ids.insert(remoteID).inserted,
                  let tag = value("getetag"), tag.first == "\"", tag.last == "\"", tag.count > 2,
                  !tag.dropFirst().dropLast().contains("\""), !tag.contains("\n"), !tag.contains("\r"),
                  let type = props.compactMap({ $0.child("resourcetype") }).first else { throw invalid }
            let full = path + suffix
            let folder = type.child("collection") != nil
            let size = value("getcontentlength").flatMap(Int64.init)
            guard folder || (size ?? -1) >= 0 else { throw invalid }
            entries.append(Entry(id: full.isEmpty ? Entry.root : remoteID, parent: parent,
                                 path: full, folder: folder, etag: tag, size: size,
                                 modified: value("getlastmodified").flatMap(date.date)))
        }
        guard let index = entries.firstIndex(where: { $0.path == path }),
              Set(entries.map(\.path)).count == entries.count else { throw invalid }
        let item = entries.remove(at: index)
        return [item] + entries.map { var child = $0; child.parent = item.id; return child }
    }
}

private extension XMLElement {
    func child(_ key: String) -> XMLElement? { elements(forLocalName: key, uri: "DAV:").first }
    func value(_ key: String) -> String? { child(key)?.stringValue }
}
