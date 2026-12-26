import ServiceManagement
import SwiftUI

struct DriveSettings: View {
    private let service = SMAppService.mainApp
    @State private var status = SMAppService.mainApp.status
    @State private var errorMessage: String?

    var body: some View {
        Form {
            Toggle("Start at Login", isOn: Binding(
                get: { status == .enabled || status == .requiresApproval },
                set: setStartAtLogin
            ))
            if status == .requiresApproval {
                Text("Allow Drive for Nextcloud in System Settings to finish enabling Start at Login.")
                Button("Open Login Items…") { SMAppService.openSystemSettingsLoginItems() }
            }
            if let errorMessage {
                Text(errorMessage).foregroundStyle(.red)
            }
        }
        .formStyle(.grouped)
        .frame(width: 400)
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
