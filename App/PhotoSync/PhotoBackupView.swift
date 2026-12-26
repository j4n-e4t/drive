import SwiftUI

struct PhotoBackupView: View {
    @Environment(\.dismiss) private var dismiss
    let backup: PhotoBackup

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Label("Photo Sync", systemImage: "photo.on.rectangle").font(.title2.bold())
            Text("\(backup.account.name) → Apple Photos").font(.headline)
            Text("Upload original photos and videos, including hidden items, bursts and Live Photos. Originals may download from iCloud. Files are grouped by year and month. Deletions never sync back to Photos or Nextcloud.")
                .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            Divider()
            Toggle(isOn: Binding(get: { backup.automatic }, set: backup.setAutomatic)) {
                Text("Automatic photo sync")
                Text("Sync now and check every 15 minutes while Drive is running.").font(.caption)
            }.toggleStyle(.switch).disabled(backup.stopping)
            if backup.running {
                Text(backup.stopping ? "Stopping…" : backup.operation).lineLimit(1).truncationMode(.middle)
                ProgressView(value: backup.progress)
                Text("\(backup.completed) of \(backup.pending) new items backed up").foregroundStyle(.secondary)
            } else if let date = backup.lastSync {
                Text("Last successful sync: \(date.formatted())").foregroundStyle(.secondary)
            }
            if let problem = backup.problem { Text(problem).foregroundStyle(.red) }
            if !backup.failures.isEmpty {
                Text("\(backup.failures.count) failed").foregroundStyle(.red)
                ScrollView {
                    LazyVStack(alignment: .leading) {
                        ForEach(backup.failures) { failure in Text("\(failure.name) · \(failure.reason)") }
                    }
                }.frame(maxHeight: 110)
            }
            HStack {
                if backup.running {
                    Button("Stop") { backup.stop() }.disabled(backup.stopping)
                } else {
                    Button("Sync Now") { backup.start() }
                }
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.padding(24).frame(width: 460)
    }
}
