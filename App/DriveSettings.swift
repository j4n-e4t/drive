import ServiceManagement
import SwiftUI

struct DriveSettings: View {
    let sync: SyncStatus
    let updates: UpdateCheck
    private let service = SMAppService.mainApp
    @State private var status = SMAppService.mainApp.status
    @State private var errorMessage: String?

    var body: some View {
        Form {
            Section {
                Toggle("Start at Login", isOn: Binding(
                    get: { status == .enabled || status == .requiresApproval },
                    set: setStartAtLogin
                ))
                if status == .requiresApproval {
                    Text("Allow Drive in System Settings to finish enabling Start at Login.")
                    Button("Open Login Items…") { SMAppService.openSystemSettingsLoginItems() }
                }
                if let errorMessage {
                    Text(errorMessage).foregroundStyle(.red)
                }
            }
            Section("Updates") {
                Toggle("Check for updates automatically", isOn: Binding(
                    get: { updates.checksAutomatically }, set: updates.setChecksAutomatically
                ))
                Toggle("Download and install updates automatically", isOn: Binding(
                    get: { updates.installsAutomatically }, set: updates.setInstallsAutomatically
                )).disabled(!updates.checksAutomatically)
                LabeledContent {
                    Button(updates.available == nil ? "Check Now" : "Update…") { updates.check() }.disabled(!updates.canCheck)
                } label: {
                    Text("Version \(updates.current)")
                    if let version = updates.available { Text("Drive \(version) is available.") }
                }
            }
            PhotoDatabaseSettings(backups: sync.backups.values.sorted { $0.account.name < $1.account.name })
        }
        .formStyle(.grouped)
        .frame(width: 480)
        .fixedSize(horizontal: false, vertical: true)
        .onAppear { status = service.status }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            status = service.status
        }
    }

    private func setStartAtLogin(_ enabled: Bool) {
        errorMessage = nil
        do {
            if enabled {
                try service.register()
            } else {
                try service.unregister()
            }
        } catch { errorMessage = error.localizedDescription }
        status = service.status
    }
}

private struct PhotoDatabaseSettings: View {
    let backups: [PhotoBackup]
    @State private var selection: String?
    @State private var resetting = false
    @State private var errorMessage: String?

    private var backup: PhotoBackup? { backups.first { $0.account.id == selection } ?? backups.first }

    var body: some View {
        if let backup {
            Section("Photo Sync Database") {
                if backups.count > 1 {
                    Picker("Account", selection: Binding(get: { backup.account.id }, set: { selection = $0; errorMessage = nil })) {
                        ForEach(backups, id: \.account.id) { Text($0.account.name).tag($0.account.id) }
                    }
                }
                if backup.folder == nil {
                    Text("Choose a folder in Photo Sync first.").foregroundStyle(.secondary)
                } else {
                    rebuild(backup)
                    reset(backup)
                }
                if let message = errorMessage ?? backup.problem {
                    Text(message).foregroundStyle(.red)
                }
            }
        }
    }

    private func rebuild(_ backup: PhotoBackup) -> some View {
        LabeledContent {
            if backup.rebuilding {
                Button("Stop") { backup.stop() }.disabled(backup.stopping)
            } else {
                Button("Rebuild") { errorMessage = nil; backup.rebuild() }.disabled(backup.running)
            }
        } label: {
            Text("Rebuild from Photos and Nextcloud")
            Text("Compares names and sizes to find out what is already backed up. Uploads and deletes nothing. Photos whose backup you deleted on Nextcloud will upload again with the next sync.")
            if backup.rebuilding {
                ProgressView(value: backup.progress)
            } else if let result = backup.rebuildResult {
                Text(summary(result)).foregroundStyle(.primary)
            }
        }
    }

    private func reset(_ backup: PhotoBackup) -> some View {
        LabeledContent {
            Button("Reset…", role: .destructive) { resetting = true }
                .foregroundStyle(.red).disabled(backup.running)
        } label: {
            Text("Reset database")
            Text("Forgets which photos are backed up and turns off automatic sync. Photos and Nextcloud files stay.")
        }
        .confirmationDialog("Reset the photo sync database for “\(backup.account.name)”?", isPresented: $resetting) {
            Button("Reset Database", role: .destructive) {
                errorMessage = nil
                do { try backup.reset() } catch { errorMessage = error.localizedDescription }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This cannot be undone. The next sync checks every selected photo again, which can download originals from iCloud. Files already on Nextcloud are not uploaded twice. Use Rebuild to restore the database without downloads.")
        }
    }

    private func summary(_ result: SyncRebuild.Result) -> String {
        var text = "\(result.matched.formatted()) of \(result.total.formatted()) photos and videos are backed up."
        if result.unverified > 0 {
            text += " \(result.unverified.formatted()) could not be confirmed. The next sync checks them."
        }
        return text
    }
}
