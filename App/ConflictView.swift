import SwiftUI

struct ConflictView: View {
    @Environment(\.dismiss) private var dismiss
    let conflict: Conflict
    let resolve: (Conflict.Choice) async throws -> Void
    @State private var choice = Conflict.Choice.both
    @State private var busy = false
    @State private var errorText = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Resolve conflict").font(.title2.bold())
            Text("“\(conflict.name)” was changed on this Mac and on Nextcloud.")
                .fixedSize(horizontal: false, vertical: true)
            HStack(alignment: .top, spacing: 12) {
                version("This Mac", icon: "laptopcomputer", date: conflict.localModified, size: conflict.localSize)
                version("Nextcloud", icon: "cloud", date: conflict.serverModified, size: conflict.serverSize)
            }
            Picker("Keep", selection: $choice) {
                Text("Both versions").tag(Conflict.Choice.both)
                Text("This Mac’s version").tag(Conflict.Choice.mine)
                Text("Nextcloud’s version").tag(Conflict.Choice.server)
            }.pickerStyle(.radioGroup)
            Text(explanation).font(.callout).foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, minHeight: 34, alignment: .topLeading)
            if !errorText.isEmpty { Text(errorText).foregroundStyle(.red) }
            HStack {
                if busy { ProgressView().controlSize(.small) }
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(action: apply) { Text(label) }
                    .keyboardShortcut(choice == .both ? .defaultAction : nil)
            }
        }
        .padding(24).frame(width: 460).disabled(busy).interactiveDismissDisabled(busy)
    }

    private var label: String {
        switch choice {
        case .both: "Keep Both"
        case .mine: "Replace on Nextcloud"
        case .server: "Discard My Changes"
        }
    }

    private var explanation: String {
        switch choice {
        case .both: "Your version is uploaded next to the original as a “conflicted copy”."
        case .mine: "Your version replaces the one on Nextcloud. The replaced version may still be in Nextcloud’s version history."
        case .server: "The changes you made on this Mac are lost."
        }
    }

    private func version(_ title: String, icon: String, date: Date?, size: Int64?) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Label(title, systemImage: icon).font(.headline)
            Text(date?.formatted(date: .abbreviated, time: .standard) ?? "Unknown date")
            Text(size?.formatted(.byteCount(style: .file)) ?? "Unknown size").foregroundStyle(.secondary)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func apply() {
        busy = true
        Task {
            do { try await resolve(choice); dismiss() }
            catch { errorText = error.localizedDescription }
            busy = false
        }
    }
}
