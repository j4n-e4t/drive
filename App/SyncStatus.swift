import AppKit
import FileProvider
import Observation

@MainActor @Observable
final class SyncStatus {
    struct Summary {
        let text: String
        let errors: Int
        let issues: [SyncIssue]
        let conflicts: [String: Conflict]
    }

    private(set) var summaries = [String: Summary]()
    private(set) var backups = [String: PhotoBackup]()
    private(set) var requestingSync = false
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
            Task { try? await retry(account) }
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

    func syncAll(_ accounts: [Account]) async {
        guard !requestingSync else { return }
        requestingSync = true
        defer { requestingSync = false }
        var failures = [String]()
        for account in accounts {
            backups[account.id]?.start(manually: true)
            do { try await retry(account, includeRoot: true) }
            catch { failures.append("\(account.name) · \(error.localizedDescription)") }
        }
        if !failures.isEmpty { NSApp.presentError(DriveError(failures.joined(separator: "\n"))) }
    }

    /// macOS leaves a failed change alone until it hears that the cause is gone.
    func retry(_ account: Account, includeRoot: Bool = false) async throws {
        guard let manager = NSFileProviderManager(for: account.domain) else { throw DriveError("Domain unavailable") }
        for code in [NSFileProviderError.cannotSynchronize, .serverUnreachable, .insufficientQuota, .notAuthenticated] {
            try await manager.signalErrorResolved(NSFileProviderError(code))
        }
        try await manager.signalEnumerator(for: .workingSet)
        if includeRoot { try await manager.signalEnumerator(for: .rootContainer) }
    }

    func resolve(_ conflict: Conflict, with choice: Conflict.Choice, in account: Account) async throws {
        guard var latest = account.conflict(for: conflict.id) else { throw DriveError("This conflict is already resolved.") }
        var shown = latest
        shown.choice = conflict.choice
        guard shown == conflict else { throw DriveError("The file changed again. Review the new versions.") }
        latest.choice = choice
        try account.store(latest)
        try await retry(account)
    }

    private func refresh(_ accounts: [Account]) async {
        var next = [String: Summary]()
        for account in accounts {
            guard let manager = NSFileProviderManager(for: account.domain) else { continue }
            let reader = DomainSummary(manager: manager, local: false)
            let text = await reader.read()
            guard !Task.isCancelled else { return }
            let conflicts = reader.issues.compactMap { account.conflict(for: $0.id) }
            next[account.id] = Summary(text: text, errors: reader.errors, issues: reader.issues,
                                       conflicts: Dictionary(conflicts.map { ($0.id, $0) }) { $1 })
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
