import AppKit
import FileProvider
import Observation

@MainActor @Observable
final class SyncStatus {
    struct Summary {
        let text: String
        let errors: Int
    }

    private(set) var summaries = [String: Summary]()
    private var monitoring: Task<Void, Never>?

    func monitor(_ accounts: [Account]) {
        monitoring?.cancel()
        monitoring = Task { [weak self] in
            let notifications = NotificationCenter.default.notifications(named: .fileProviderPendingSetDidChange)
            await self?.refresh(accounts)
            for await _ in notifications {
                guard !Task.isCancelled else { return }
                await self?.refresh(accounts)
            }
        }
    }

    private func refresh(_ accounts: [Account]) async {
        var next = [String: Summary]()
        for account in accounts {
            guard let manager = NSFileProviderManager(for: account.domain) else { continue }
            let reader = DomainSummary(manager: manager, local: false)
            let text = await reader.read()
            guard !Task.isCancelled else { return }
            next[account.id] = Summary(text: text, errors: reader.errors)
        }
        guard !Task.isCancelled else { return }
        summaries = next
        NSApp.dockTile.badgeLabel = errorCount > 0 ? String(errorCount) : nil
    }

    var errorCount: Int { summaries.values.reduce(0) { $0 + $1.errors } }
}
