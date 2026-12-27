import FileProvider
import SwiftUI

struct LocalStorageView: View {
    @Environment(\.dismiss) private var dismiss
    let account: Account
    let total: String
    let summary: DomainSummary?
    @State private var problem = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label("Local storage", systemImage: "internaldrive").font(.title2.bold())
                Spacer()
                Text(total).font(.title2.monospacedDigit())
            }
            Text(account.name).foregroundStyle(.secondary).lineLimit(1)
            if let summary {
                if summary.files.isEmpty {
                    ContentUnavailableView("No downloaded files", systemImage: "icloud")
                } else {
                    List(summary.files) { file in
                        HStack(spacing: 12) {
                            Image(systemName: "doc").foregroundStyle(.secondary)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(file.name).lineLimit(1).truncationMode(.middle).help(file.name)
                                let folder = summary.folderPath(for: file)
                                Text(folder.isEmpty ? account.name : folder)
                                    .lineLimit(1).truncationMode(.middle).font(.callout).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Text(storageSize(file.bytes)).monospacedDigit()
                            Button("Show in Finder", systemImage: "magnifyingglass") {
                                Task { await reveal(file) }
                            }.labelStyle(.iconOnly).buttonStyle(.borderless).help("Show in Finder")
                        }.padding(.vertical, 3)
                    }
                }
            } else {
                ContentUnavailableView(total, systemImage: "internaldrive")
            }
            HStack {
                if let summary, !summary.files.isEmpty {
                    Text(summary.files.count == 1 ? "1 downloaded file" : "\(summary.files.count.formatted()) downloaded files · Largest first")
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(24).frame(width: 580, height: 440)
        .alert("Couldn’t show file in Finder", isPresented: Binding(get: { !problem.isEmpty }, set: { if !$0 { problem = "" } })) {
            Button("OK") { problem = "" }
        } message: { Text(problem) }
    }

    private func reveal(_ file: LocalFile) async {
        do {
            guard let manager = NSFileProviderManager(for: account.domain) else { throw DriveError("Domain unavailable") }
            let url = try await manager.visibleURL(for: file.id)
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            NSWorkspace.shared.activateFileViewerSelecting([url])
        } catch { problem = error.localizedDescription }
    }
}
