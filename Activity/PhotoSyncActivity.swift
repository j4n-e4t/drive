import ActivityKit
import SwiftUI
import WidgetKit

@main
struct DriveActivityBundle: WidgetBundle {
    var body: some Widget { PhotoSyncActivity() }
}

struct PhotoSyncActivity: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: PhotoSyncAttributes.self) { context in
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Label("Photo Sync", systemImage: context.symbol).font(.headline)
                    Spacer()
                    Text(context.attributes.account).foregroundStyle(.secondary).lineLimit(1)
                }
                PhotoSyncProgress(context: context)
            }
            .padding(14)
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    Label("Photo Sync", systemImage: context.symbol).font(.headline)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    Text(context.attributes.account).foregroundStyle(.secondary).lineLimit(1)
                }
                DynamicIslandExpandedRegion(.bottom) { PhotoSyncProgress(context: context) }
            } compactLeading: {
                Image(systemName: context.symbol)
            } compactTrailing: {
                if !context.isStale && context.state.total > 0 {
                    Text(context.state.percent).monospacedDigit()
                }
            } minimal: {
                Image(systemName: context.symbol)
            }
        }
    }
}

private struct PhotoSyncProgress: View {
    let context: ActivityViewContext<PhotoSyncAttributes>
    private var state: PhotoSyncAttributes.ContentState { context.state }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if state.total > 0 {
                ProgressView(value: state.fraction)
                    .tint(.blue)
            }
            HStack {
                Text(context.title).lineLimit(1)
                Spacer()
                if state.total > 0 {
                    Text("\(state.synced) of \(state.total)").monospacedDigit()
                }
            }
            .font(.callout)
            if state.failures > 0 {
                Text(state.failures == 1 ? "1 item failed" : "\(state.failures) items failed")
                    .font(.callout).foregroundStyle(.red)
            }
        }
    }
}

private extension PhotoSyncAttributes.ContentState {
    var percent: String { fraction.formatted(.percent.precision(.fractionLength(0)).rounded(rule: .down)) }
}

private extension ActivityViewContext<PhotoSyncAttributes> {
    // The app refreshes a running activity, so a stale one means that the app is gone.
    var title: String {
        if isStale { return "Sync interrupted" }
        return state.phase == .preparing ? "Checking Nextcloud and Photos…" : "Backing up…"
    }

    var symbol: String { isStale ? "exclamationmark.triangle" : "photo.on.rectangle" }
}
