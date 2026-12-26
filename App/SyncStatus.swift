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
    private(set) var backups = [String: PhotoBackup]()
    private var monitoring: Task<Void, Never>?

    func monitor(_ accounts: [Account]) {
        let ids = Set(accounts.map(\.id))
        for (id, backup) in backups where !ids.contains(id) {
            backup.setAutomatic(false)
            backups[id] = nil
        }
        for account in accounts where backups[account.id] == nil {
            let backup = PhotoBackup(account: account)
            backups[account.id] = backup
            backup.onErrorsChanged = { [weak self] in self?.updateBadge() }
            if backup.automatic { backup.start() }
        }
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
        updateBadge()
    }

    private func updateBadge() {
        NSApp.dockTile.badgeLabel = errorCount > 0 ? String(errorCount) : nil
    }

    func errors(for id: String) -> Int {
        (summaries[id]?.errors ?? 0) + (backups[id]?.errorCount ?? 0)
    }

    var errorCount: Int {
        summaries.values.reduce(0) { $0 + $1.errors } + backups.values.reduce(0) { $0 + $1.errorCount }
    }
}
