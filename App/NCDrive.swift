import SwiftUI
import FileProvider

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Left over if the app crashed during a sync.
        if #available(macOS 27.3, *) { Task { await PhotoActivity.endAll() } }
    }

    func applicationWillTerminate(_ notification: Notification) {
        guard #available(macOS 27.3, *) else { return }
        let ended = DispatchSemaphore(value: 0)
        Task.detached {
            await PhotoActivity.endAll()
            ended.signal()
        }
        _ = ended.wait(timeout: .now() + 1)
    }
}

@main
struct NCDrive: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var accounts = [Account]()
    @State private var sync = SyncStatus()
    @State private var registered = Set<String>()

    var body: some Scene {
        Window("Drive for Nextcloud", id: "accounts") {
            Accounts(accounts: $accounts, registered: $registered, sync: sync).frame(minWidth: 720, minHeight: 490)
        }.defaultSize(width: 820, height: 560)
        WindowGroup("Photo Sync", id: "photos", for: String.self) { $account in
            PhotoWindow(backup: account.flatMap { sync.backups[$0] })
        }
        .windowResizability(.contentSize)
        .restorationBehavior(.disabled)
        .commandsRemoved()
        Settings { DriveSettings(sync: sync) }
        MenuBarExtra {
            DriveMenu(accounts: accounts.filter { registered.contains($0.id) }, sync: sync)
        } label: {
            Image(systemName: sync.errorCount > 0 ? "exclamationmark.icloud" : "icloud")
                .accessibilityLabel(sync.errorCount > 0 ? "Drive for Nextcloud · Sync error" : "Drive for Nextcloud")
        }
    }
}

/// Closes itself when its account is removed. Closing it does not stop a running sync.
private struct PhotoWindow: View {
    @Environment(\.dismiss) private var dismiss
    let backup: PhotoBackup?

    var body: some View {
        Group {
            if let backup {
                PhotoBackupView(backup: backup).navigationTitle("Photo Sync – " + backup.account.name)
            } else {
                Color.clear.frame(width: 1, height: 1)
            }
        }
        .onChange(of: backup == nil, initial: true) { _, removed in if removed { dismiss() } }
    }
}

private struct DriveMenu: View {
    @Environment(\.openWindow) private var openWindow
    let accounts: [Account]
    let sync: SyncStatus

    var body: some View {
        if sync.errorCount > 0 {
            Text("Sync errors: \(sync.errorCount)")
        }
        Button("Show Drive for Nextcloud") {
            openWindow(id: "accounts")
            NSApp.activate(ignoringOtherApps: true)
        }
        if !accounts.isEmpty {
            Divider()
            ForEach(accounts) { account in
                Button("Open \(account.name) in Finder") { account.openInFinder() }
            }
        }
        Divider()
        SettingsLink { Text("Settings…") }
        Divider()
        Button("Quit Drive for Nextcloud") { NSApp.terminate(nil) }.keyboardShortcut("q")
    }
}

private extension Account {
    func openInFinder() {
        Task { @MainActor in
            do {
                guard let manager = NSFileProviderManager(for: domain) else { throw DriveError("Domain unavailable") }
                let root = try await manager.visibleURL(for: .rootContainer)
                let scoped = root.startAccessingSecurityScopedResource()
                defer { if scoped { root.stopAccessingSecurityScopedResource() } }
                guard NSWorkspace.shared.open(root) else { throw DriveError("Finder could not open this location.") }
            } catch { NSApp.presentError(error) }
        }
    }
}

struct Accounts: View {
    @Environment(\.openWindow) private var openWindow
    @Binding var accounts: [Account]
    @Binding var registered: Set<String>
    let sync: SyncStatus
    @State private var avatar: NSImage?
    @State private var online = "Checking…"
    @State private var local = "Checking…"
    @State private var revision = 0
    @State private var materializedRevision = 0
    @State private var selection: String?
    @State private var editing: Account?
    @State private var removing: Account?
    @State private var message = ""
    @State private var resolving: Conflict?
    @State private var activity = ""
    private var selected: Account? { accounts.first { $0.id == selection } }

    var body: some View {
        NavigationSplitView {
            List(accounts, selection: $selection) { account in
                Label(account.name, systemImage: registered.contains(account.id) ? "cloud" : "cloud.slash")
                    .badge(sync.errors(for: account.id))
                    .tag(account.id)
            }
            .navigationTitle("Accounts")
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 0) {
                    Divider()
                    Button("Add Account…", systemImage: "plus") {
                        editing = Account(name: "", server: URL(string: "https://")!, user: "")
                    }
                    .buttonStyle(.plain)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(14)
                }
            }
        } detail: {
            if let account = selected {
                VStack(alignment: .leading, spacing: 14) {
                    HStack(spacing: 14) {
                        Group {
                            if let avatar {
                                Image(nsImage: avatar).resizable().scaledToFill()
                            } else {
                                Image(systemName: "person.crop.circle.fill").resizable().foregroundStyle(.secondary)
                            }
                        }.frame(width: 56, height: 56).clipShape(Circle())
                        VStack(alignment: .leading, spacing: 4) {
                            Text(account.server.host() ?? "").font(.title2.bold()).textSelection(.enabled)
                            Text(account.user)
                                .foregroundStyle(.secondary).textSelection(.enabled).lineLimit(1)
                        }
                    }
                    HStack {
                        Button("Open in Finder", systemImage: "folder") { account.openInFinder() }
                            .buttonStyle(.borderedProminent).disabled(!registered.contains(account.id))
                        if let backup = sync.backups[account.id] {
                            Button(backup.rebuilding ? "Rebuilding…" : backup.running ? "Syncing Photos…" : "Photo Sync…",
                                   systemImage: backup.errorCount > 0 ? "exclamationmark.triangle" : "photo.on.rectangle") {
                                openWindow(id: "photos", value: account.id)
                            }.tint(backup.errorCount > 0 ? .red : nil)
                        }
                        Button("Refresh") { Task { await refresh(account) } }
                        Spacer()
                        Menu("Account") {
                            Button("Reconnect…") { editing = account }
                            Button("Remove…", role: .destructive) { removing = account }
                        }.fixedSize()
                    }
                    if !registered.contains(account.id) { Text("Disconnected from Finder").foregroundStyle(.secondary) }
                    Divider()
                    HStack(alignment: .top) {
                        storage("Online storage", icon: "icloud", value: online)
                        storage("Local storage", icon: "internaldrive", value: local)
                            .help("Total size of downloaded files in this account")
                    }
                    Divider()
                    let pending = sync.summaries[account.id]
                    HStack {
                        Text("Pending changes").font(.headline)
                        if let count = pending?.errors, count > 0 {
                            Label(count == 1 ? "1 error" : "\(count) errors", systemImage: "exclamationmark.triangle.fill")
                                .font(.callout.weight(.medium)).foregroundStyle(.red)
                        }
                    }
                    ScrollView {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(pending?.issues ?? []) { issue in
                                issueRow(issue, conflict: pending?.conflicts[issue.id], account: account)
                            }
                            let text = pending?.text ?? "Checking…"
                            if !text.isEmpty { Text(text).textSelection(.enabled) }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: (pending?.issues.count ?? 0) > 1 ? 150 : 80)
                    Text("Recent activity").font(.headline)
                    ScrollView {
                        Text(activity.isEmpty ? "No recorded activity" : activity)
                            .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                    }
                }.padding(24)
            } else {
                ContentUnavailableView {
                    Label("Drive for Nextcloud", systemImage: "externaldrive.badge.icloud")
                } description: { Text("Connect an account to browse its files in Finder.") }
                actions: {
                    Button("Add Account…") {
                        editing = Account(name: "", server: URL(string: "https://")!, user: "")
                    }
                }
            }
        }
        .task { await load() }
        .task(id: "\(selection ?? "")-\(revision)") {
            avatar = nil
            online = "Checking…"
            guard let selected else { return }
            do {
                let dav = DAV(account: selected, secrets: try selected.credentials())
                async let photo = try? dav.avatar()
                let quota = try? await dav.quota()
                guard !Task.isCancelled else { return }
                online = quota?.summary ?? "Unavailable"
                let data = await photo
                guard !Task.isCancelled else { return }
                avatar = data.flatMap(NSImage.init(data:))
            } catch { if !Task.isCancelled { online = error.localizedDescription } }
        }
        .onReceive(NotificationCenter.default.publisher(for: .fileProviderMaterializedSetDidChange)) { _ in
            materializedRevision += 1
        }
        .task(id: "\(selection ?? "")-\(revision)-\(materializedRevision)") {
            local = "Checking…"
            guard let selected, let manager = NSFileProviderManager(for: selected.domain) else {
                local = "Unavailable"
                return
            }
            while !Task.isCancelled {
                let usage = await DomainSummary(manager: manager, local: true).read()
                guard !Task.isCancelled else { return }
                local = usage
                try? await Task.sleep(for: .seconds(60))
            }
        }
        .task(id: selection) {
            activity = ""
            guard let selected else { return }
            while !Task.isCancelled {
                activity = (try? String(contentsOf: selected.file("activity"), encoding: .utf8)) ?? ""
                try? await Task.sleep(for: .seconds(5))
            }
        }
        .sheet(item: $resolving) { conflict in
            if let account = selected {
                ConflictView(conflict: conflict) { try await sync.resolve(conflict, with: $0, in: account) }
            }
        }
        .sheet(item: $editing) { account in
            Connect(account: account, existing: accounts.contains { $0.id == account.id }) {
                await load()
                selection = account.id
            }
        }
        .confirmationDialog("Remove this account from Finder and forget its credentials?",
                            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), presenting: removing) { account in
            Button("Remove Account", role: .destructive) { Task { await remove(account) } }
            Button("Cancel", role: .cancel) { removing = nil }
        } message: { _ in Text("Downloaded files and photo backup history stay on this Mac. Re-adding the same account restores the history with automatic photo sync off. Remote files stay in Nextcloud.") }
        .alert("Drive for Nextcloud", isPresented: Binding(get: { !message.isEmpty }, set: { if !$0 { message = "" } })) {
            Button("OK") { message = "" }
        } message: { Text(message) }
    }

    private func issueRow(_ issue: SyncIssue, conflict: Conflict?, account: Account) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(issue.name).lineLimit(1).truncationMode(.middle)
                Text(conflict == nil ? issue.message : "Changed on this Mac and on Nextcloud.")
                    .font(.callout).foregroundStyle(.secondary).lineLimit(2)
            }
            Spacer()
            if let conflict {
                if conflict.choice == nil {
                    Button("Resolve…") { resolving = conflict }
                } else {
                    Text("Resolving…").foregroundStyle(.secondary)
                    Button("Try Again") { retry(account) }
                }
            } else if issue.kind == .signIn {
                Button("Reconnect…") { editing = account }
            } else {
                Button("Try Again") { retry(account) }
            }
        }
    }

    private func retry(_ account: Account) {
        Task {
            do { try await sync.retry(account) } catch { message = error.localizedDescription }
        }
    }

    private func storage(_ name: String, icon: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Label(name, systemImage: icon).foregroundStyle(.secondary)
            Text(value).font(.headline).textSelection(.enabled)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func load() async {
        do {
            accounts = try FileManager.default.contentsOfDirectory(at: Account.directory(), includingPropertiesForKeys: nil)
                .filter { $0.pathExtension == "account" }
                .map { try Account.load($0.deletingPathExtension().lastPathComponent) }
                .sorted { $0.name < $1.name }
            for account in accounts {
                do { _ = try account.credentials(migrate: true) }
                catch { message = "\(account.name) · \(error.localizedDescription)" }
            }
            revision += 1
            if selected == nil { selection = accounts.first?.id }
            let domains = try await NSFileProviderManager.domains()
            registered = Set(domains.map { $0.identifier.rawValue })
            sync.monitor(accounts.filter { registered.contains($0.id) })
            for account in accounts {
                let domain = account.domain
                guard let current = domains.first(where: { $0.identifier == domain.identifier }),
                      current.displayName == "Cloud – " + account.name else { continue }
                domain.isHidden = current.isHidden
                try await NSFileProviderManager.add(domain)
            }
        } catch { message = error.localizedDescription }
    }

    private func refresh(_ account: Account) async {
        revision += 1
        sync.monitor(accounts.filter { registered.contains($0.id) })
        do {
            guard let manager = NSFileProviderManager(for: account.domain) else { throw DriveError("Domain unavailable") }
            try await manager.signalEnumerator(for: .workingSet)
            try await manager.signalEnumerator(for: .rootContainer)
        } catch { message = error.localizedDescription }
    }

    private func remove(_ account: Account) async {
        removing = nil
        do {
            await sync.backups[account.id]?.disconnect()
            if try await NSFileProviderManager.domains().contains(where: { $0.identifier == account.domain.identifier }) {
                if let url = try await NSFileProviderManager.remove(account.domain, mode: .preserveDownloadedUserData) {
                    message = "Preserved files at " + url.path
                }
            }
            try account.store(nil)
            for suffix in ["index", "activity", "account"] {
                let url = try account.file(suffix)
                if FileManager.default.fileExists(atPath: url.path) { try FileManager.default.removeItem(at: url) }
            }
            try account.removeConflicts()
            PhotoHistory(account).detach()
        } catch { message = error.localizedDescription }
        await load()
    }
}

struct Connect: View {
    @Environment(\.dismiss) private var dismiss
    @State var account: Account
    let existing: Bool
    let connected: () async -> Void
    @State private var server = ""
    @State private var secrets = Credentials(password: "")
    @State private var busy = false
    @State private var errorText = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(existing ? "Reconnect account" : "Add Nextcloud account").font(.title2.bold())
            Form {
                Group {
                    TextField("Finder name", text: $account.name, prompt: Text("Personal"))
                    TextField("Server", text: $server, prompt: Text("https://cloud.example.com"))
                    TextField("User ID", text: $account.user)
                }.disabled(existing)
                SecureField("App password", text: $secrets.password)
            }
            if !errorText.isEmpty { Text(errorText).foregroundStyle(.red).textSelection(.enabled) }
            HStack {
                if busy { ProgressView().controlSize(.small) }
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Connect") { Task { await connect() } }.keyboardShortcut(.defaultAction)
                    .disabled(account.name.isEmpty || account.user.isEmpty || secrets.password.isEmpty)
            }
        }.padding(24).frame(width: 480).disabled(busy).interactiveDismissDisabled(busy)
            .onAppear { if existing { server = account.server.absoluteString } }
    }

    private func connect() async {
        busy = true
        defer { busy = false }
        do {
            guard let url = URL(string: server) else { throw DriveError("Invalid server URL") }
            account.server = url
            let root = try await DAV(account: account, secrets: secrets).list([], parent: Entry.root, children: false)
            guard root[0].folder else { throw DriveError("Expected a Nextcloud folder") }
            let domains = try await NSFileProviderManager.domains()
            guard !domains.contains(where: { $0.displayName == account.domain.displayName && $0.identifier != account.domain.identifier })
            else { throw DriveError("Choose a unique Finder name.") }
            try account.store(secrets)
            do {
                try JSONEncoder().encode(account).write(to: account.file("account"), options: .atomic)
                if !domains.contains(where: { $0.identifier == account.domain.identifier }) {
                    try await NSFileProviderManager.add(account.domain)
                }
            } catch {
                if !existing {
                    try account.store(nil)
                    try? FileManager.default.removeItem(at: account.file("account"))
                }
                throw error
            }
            if !existing { PhotoHistory(account).restore() }
            if let manager = NSFileProviderManager(for: account.domain) {
                try await manager.signalErrorResolved(NSFileProviderError(.notAuthenticated))
                try await manager.signalEnumerator(for: .workingSet)
            }
            await connected()
            dismiss()
        } catch { errorText = error.localizedDescription }
    }
}
