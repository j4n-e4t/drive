import SwiftUI
import FileProvider

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let updates = UpdateCheck()

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationDidFinishLaunching(_ notification: Notification) {
        updates.start()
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
struct DriveApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var accounts = [Account]()
    @State private var sync = SyncStatus()
    @State private var registered = Set<String>()

    var body: some Scene {
        Window("Drive", id: "accounts") {
            Accounts(accounts: $accounts, registered: $registered, sync: sync, updates: delegate.updates)
                .frame(minWidth: 720, minHeight: 490)
        }
        .defaultSize(width: 820, height: 560)
        .commands {
            CommandGroup(after: .appInfo) { UpdateButton(updates: delegate.updates) }
        }
        WindowGroup("Photo Sync", id: "photos", for: String.self) { $account in
            PhotoWindow(backup: account.flatMap { sync.backups[$0] })
        }
        .windowResizability(.contentSize)
        .restorationBehavior(.disabled)
        .commandsRemoved()
        Settings { DriveSettings(sync: sync, updates: delegate.updates) }
        MenuBarExtra {
            DriveMenu(accounts: accounts.filter { registered.contains($0.id) }, sync: sync, updates: delegate.updates)
        } label: {
            Image(systemName: sync.errorCount > 0 ? "exclamationmark.icloud" : "icloud")
                .accessibilityLabel(sync.errorCount > 0 ? "Drive · Sync error" : "Drive")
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

private struct UpdateButton: View {
    let updates: UpdateCheck

    var body: some View {
        if let version = updates.available {
            Button("Update to Drive \(version)…") { updates.check() }.disabled(!updates.canCheck)
        } else {
            Button("Check for Updates…") { updates.check() }.disabled(!updates.canCheck)
        }
    }
}

private struct DriveMenu: View {
    @Environment(\.openWindow) private var openWindow
    let accounts: [Account]
    let sync: SyncStatus
    let updates: UpdateCheck

    var body: some View {
        if sync.errorCount > 0 {
            Text("Sync errors: \(sync.errorCount)")
        }
        Button("Show Drive") {
            openWindow(id: "accounts")
            NSApp.activate(ignoringOtherApps: true)
        }
        Button("Sync All") {
            Task { await sync.syncAll(accounts) }
        }.disabled(accounts.isEmpty || sync.requestingSync)
        if !accounts.isEmpty {
            Divider()
            ForEach(accounts) { account in
                Button("Open \(account.name) in Finder") { account.openInFinder() }
            }
        }
        Divider()
        SettingsLink { Text("Settings…") }
        UpdateButton(updates: updates)
        Divider()
        Button("Quit Drive") { NSApp.terminate(nil) }.keyboardShortcut("q")
    }
}

private extension Account {
    var iconKey: String { "sidebarIcon." + id }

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

private struct AccountLabel: View {
    let account: Account
    let connected: Bool
    @AppStorage private var icon: String

    init(account: Account, connected: Bool) {
        self.account = account
        self.connected = connected
        _icon = AppStorage(wrappedValue: "cloud", account.iconKey)
    }

    var body: some View {
        Label(account.name, systemImage: connected ? icon : "cloud.slash")
            .contextMenu { AccountIconMenu(account: account) }
    }
}

private struct AccountIconMenu: View {
    @AppStorage private var icon: String

    init(account: Account) {
        _icon = AppStorage(wrappedValue: "cloud", account.iconKey)
    }

    var body: some View {
        Menu("Sidebar Icon") {
            Picker("Sidebar Icon", selection: $icon) {
                Label("Cloud (Default)", systemImage: "cloud").tag("cloud")
                Label("Personal", systemImage: "person").tag("person")
                Label("Home", systemImage: "house").tag("house")
                Label("Family", systemImage: "person.2").tag("person.2")
                Label("Work", systemImage: "briefcase").tag("briefcase")
                Label("University", systemImage: "graduationcap").tag("graduationcap")
                Label("Books", systemImage: "books.vertical").tag("books.vertical")
                Label("Organisation", systemImage: "building.2").tag("building.2")
                Label("Folder", systemImage: "folder").tag("folder")
                Label("Server", systemImage: "server.rack").tag("server.rack")
                Label("Photos", systemImage: "photo").tag("photo")
                Label("Star", systemImage: "star").tag("star")
            }.pickerStyle(.inline)
        }
    }
}

struct Accounts: View {
    @Environment(\.openWindow) private var openWindow
    @Binding var accounts: [Account]
    @Binding var registered: Set<String>
    let sync: SyncStatus
    let updates: UpdateCheck
    @State private var avatar: NSImage?
    @State private var online = "Checking…"
    @State private var local = "Checking…"
    @State private var localSummary: DomainSummary?
    @State private var showingStorage = false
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
                AccountLabel(account: account, connected: registered.contains(account.id))
                    .badge(sync.errors(for: account.id))
                    .tag(account.id)
            }
            .navigationTitle("Accounts")
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 0) {
                    if let version = updates.available {
                        Divider()
                        Button("Get \(version)…", systemImage: "arrow.down.circle.fill") { updates.check() }
                            .help("Drive \(version) is available")
                            .buttonStyle(.plain)
                            .foregroundStyle(.tint)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(14)
                    }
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
                            AccountIconMenu(account: account)
                            Divider()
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
                        Button("Details…") { showingStorage = true }
                            .disabled(localSummary == nil)
                            .accessibilityLabel("Local storage details")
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
                    Label("Drive", systemImage: "externaldrive.badge.icloud")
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
            localSummary = nil
            guard let selected, let manager = NSFileProviderManager(for: selected.domain) else {
                local = "Unavailable"
                return
            }
            while !Task.isCancelled {
                let reader = DomainSummary(manager: manager, local: true)
                let usage = await reader.read()
                guard !Task.isCancelled else { return }
                local = usage
                localSummary = reader.errors == 0 ? reader : nil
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
        .sheet(isPresented: $showingStorage) {
            if let selected {
                LocalStorageView(account: selected, total: local, summary: localSummary)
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
        .alert("Drive", isPresented: Binding(get: { !message.isEmpty }, set: { if !$0 { message = "" } })) {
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
            if let credentials = try? account.credentials() { await account.revoke(credentials) }
            try account.store(nil)
            for suffix in ["index", "activity", "account"] {
                let url = try account.file(suffix)
                if FileManager.default.fileExists(atPath: url.path) { try FileManager.default.removeItem(at: url) }
            }
            try account.removeConflicts()
            UserDefaults.standard.removeObject(forKey: account.iconKey)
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
    @State private var task: Task<Void, Never>?
    @State private var login: URL?
    @State private var errorText = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(existing ? "Reconnect account" : "Add Nextcloud account").font(.title2.bold())
            Form {
                TextField("Finder name", text: $account.name, prompt: Text("Personal"))
                TextField("Server", text: $server, prompt: Text(verbatim: "https://cloud.example.com"))
            }.disabled(existing || task != nil)
            if let login {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Sign in and grant access in your browser. This window continues on its own.")
                    HStack {
                        Button("Open Browser Again") { NSWorkspace.shared.open(login) }
                        Button("Copy Link") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(login.absoluteString, forType: .string)
                        }
                    }
                }
            } else if task == nil {
                Text(existing ? "Sign in as “\(account.user)” in your browser." : "You sign in with your browser. This app never sees your password.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if !errorText.isEmpty {
                Text(errorText).foregroundStyle(.red).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                if task != nil { ProgressView().controlSize(.small) }
                Spacer()
                Button("Cancel") { task?.cancel(); dismiss() }.keyboardShortcut(.cancelAction)
                Button("Sign In…") { task = Task { await connect(); task = nil } }.keyboardShortcut(.defaultAction)
                    .disabled(task != nil || account.name.isEmpty || server.isEmpty)
            }
        }.padding(24).frame(width: 480).interactiveDismissDisabled(task != nil)
            .onAppear { if existing { server = account.server.absoluteString } }
            .onDisappear { task?.cancel() }
    }

    private func connect() async {
        errorText = ""
        defer { login = nil }
        // An app password the server already created but that nothing uses yet.
        var unused: DAV?
        do {
            let address = existing ? account.server : try LoginFlow.address(server)
            let domains = try await NSFileProviderManager.domains()
            guard !domains.contains(where: { $0.displayName == account.domain.displayName && $0.identifier != account.domain.identifier })
            else { throw DriveError("Choose a unique Finder name.") }

            let flow = LoginFlow(server: address)
            let request = try await flow.start()
            try Task.checkCancellation()
            login = request.login
            NSWorkspace.shared.open(request.login)
            let grant = try await flow.wait(for: request)
            login = nil
            NSApp.activate(ignoringOtherApps: true)

            var next = account
            if !existing { next.server = grant.server }
            let secrets = Credentials(password: grant.appPassword, login: grant.loginName)
            unused = DAV(account: next, secrets: secrets)
            next.user = try await DAV(account: next, secrets: secrets).userID()
            guard !existing || next.user == account.user else {
                throw DriveError("You signed in as “\(next.user)”, but this location belongs to “\(account.user)”. Sign out in the browser and try again.")
            }
            let root = try await DAV(account: next, secrets: secrets).list([], parent: Entry.root, children: false)
            guard root[0].folder else { throw DriveError("Expected a Nextcloud folder") }
            try Task.checkCancellation()

            let previous = existing ? try? account.credentials() : nil
            try next.store(secrets)
            if existing { unused = nil }
            do {
                try JSONEncoder().encode(next).write(to: next.file("account"), options: .atomic)
                if !domains.contains(where: { $0.identifier == next.domain.identifier }) {
                    try await NSFileProviderManager.add(next.domain)
                }
            } catch {
                if !existing {
                    try next.store(nil)
                    try? FileManager.default.removeItem(at: next.file("account"))
                }
                throw error
            }
            unused = nil
            account = next
            if !existing { PhotoHistory(next).restore() }
            if let previous { await next.revoke(previous) }
            if let manager = NSFileProviderManager(for: next.domain) {
                try await manager.signalErrorResolved(NSFileProviderError(.notAuthenticated))
                try await manager.signalEnumerator(for: .workingSet)
            }
            await connected()
            dismiss()
        } catch {
            // Not part of this task, which may be cancelled.
            if let unused { Task.detached { try? await unused.revokeAppPassword() } }
            if !Task.isCancelled { errorText = error.localizedDescription }
        }
    }
}

private extension Account {
    /// Deletes an app password on the server, unless the user created it and may use it elsewhere.
    /// The account is removed or replaced even if that fails.
    func revoke(_ credentials: Credentials) async {
        guard credentials.login != nil else { return }
        do { try await DAV(account: self, secrets: credentials).revokeAppPassword() }
        catch { NSLog("App password was not revoked (%ld)", (error as NSError).code) }
    }
}
