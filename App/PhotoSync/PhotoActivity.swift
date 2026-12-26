import ActivityKit
import Foundation

/// The Live Activity of one manual photo sync.
@available(macOS 27.3, *) @MainActor
final class PhotoActivity {
    typealias State = PhotoSyncAttributes.ContentState
    private let activity: Activity<PhotoSyncAttributes>
    private var updates: Task<Void, Never>?

    /// Returns nil if Live Activities are turned off or the system declines one. The sync runs either way.
    init?(account: String, state: @escaping @MainActor () -> State?) {
        guard ActivityAuthorizationInfo().areActivitiesEnabled else { return nil }
        do {
            activity = try Activity.request(
                attributes: PhotoSyncAttributes(account: account),
                content: Self.content(State(phase: .preparing)))
        } catch {
            NSLog("Photo sync Live Activity failed: %@", error.localizedDescription)
            return nil
        }
        updates = Task { [activity] in
            var shown = State(phase: .preparing)
            var refreshed = Date.now
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled, let next = state() else { return }
                // A large video can take minutes, so refresh before the content goes stale.
                guard next != shown || refreshed.timeIntervalSinceNow < -60 else { continue }
                await activity.update(Self.content(next))
                shown = next
                refreshed = .now
            }
        }
    }

    /// Removes the activity as soon as the sync is over, whatever the result.
    func end() {
        updates?.cancel()
        Task { [activity, updates] in
            await updates?.value
            await activity.end(nil, dismissalPolicy: .immediate)
        }
    }

    nonisolated static func endAll() async {
        for activity in Activity<PhotoSyncAttributes>.activities {
            await activity.end(nil, dismissalPolicy: .immediate)
        }
    }

    private static func content(_ state: State) -> ActivityContent<State> {
        ActivityContent(state: state, staleDate: .now + 180)
    }
}
