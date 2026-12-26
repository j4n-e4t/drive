import Foundation

struct PhotoFilter: Codable, Equatable, Sendable {
    enum Media: String, Codable, CaseIterable {
        case all = "All"
        case photos = "Photos"
        case videos = "Videos"
    }

    var albums = Set<String>()
    var years = Set<Int>()
    var months = Set<Int>()
    var media = Media.all
    var favoritesOnly = false
    var includeHidden = true

    static let calendar: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = .gmt
        return calendar
    }()

    func matches(date: Date?, isVideo: Bool, isFavorite: Bool, isHidden: Bool) -> Bool {
        guard includeHidden || !isHidden, !favoritesOnly || isFavorite,
              media == .all || (isVideo ? media == .videos : media == .photos) else { return false }
        if years.isEmpty && months.isEmpty { return true }
        guard let date else { return false }
        let parts = Self.calendar.dateComponents([.year, .month], from: date)
        return (years.isEmpty || years.contains(parts.year!)) && (months.isEmpty || months.contains(parts.month!))
    }
}

struct PhotoCounts: Equatable, Sendable {
    let total: Int
    var synced: Int
    var remaining: Int { total - synced }
    var fraction: Double { total == 0 ? 0 : Double(synced) / Double(total) }

    init(ids: [String], indexed: Set<String>) {
        total = ids.count
        synced = ids.count { indexed.contains($0) }
    }
}
