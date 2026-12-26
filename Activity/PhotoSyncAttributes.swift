import ActivityKit

/// Shared by the app, which updates the activity, and the extension that draws it.
@available(macOS 27.3, *)
struct PhotoSyncAttributes: ActivityAttributes {
    enum Phase: String, Codable {
        case preparing, syncing
    }

    struct ContentState: Codable, Hashable {
        var phase: Phase
        var synced = 0
        var total = 0
        var failures = 0

        var fraction: Double { total == 0 ? 0 : Double(synced) / Double(total) }
    }

    let account: String
}
