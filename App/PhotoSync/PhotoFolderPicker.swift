import SwiftUI

struct PhotoFolderPicker: View {
    @Environment(\.dismiss) private var dismiss
    let backup: PhotoBackup
    @State private var path = [String]()
    @State private var folders = [String]()
    @State private var loading = true
    @State private var problem: String?
    @State private var newName = ""

    private var destination: [String] {
        newName.isEmpty ? path : path + [newName]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Choose Photo Sync Folder").font(.title2.bold())
            HStack {
                Button("Up", systemImage: "chevron.left") {
                    path.removeLast()
                }.labelStyle(.iconOnly).disabled(path.isEmpty)
                Text(([backup.account.name] + path).joined(separator: " / "))
                    .lineLimit(1).truncationMode(.middle).help("/" + path.joined(separator: "/"))
            }
            List(folders, id: \.self) { name in
                Button {
                    path.append(name)
                } label: {
                    HStack {
                        Label(name, systemImage: "folder")
                        Spacer()
                        Image(systemName: "chevron.right").foregroundStyle(.secondary)
                    }.contentShape(Rectangle())
                }.buttonStyle(.plain)
            }
            .frame(height: 220)
            .overlay {
                if loading {
                    ProgressView()
                } else if let problem {
                    VStack {
                        Text(problem).multilineTextAlignment(.center)
                        Button("Retry") { Task { await load() } }
                    }.padding()
                } else if folders.isEmpty {
                    Text("No subfolders").foregroundStyle(.secondary)
                }
            }
            TextField("New subfolder name (optional)", text: $newName)
            if !newName.isEmpty && !validName(newName) {
                Text("Enter one folder name without a slash.").foregroundStyle(.red)
            } else {
                Text("Changing folders resets local sync history and turns off automatic sync. Existing backups stay in place. New folders are created during sync.")
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Use This Folder") {
                    do {
                        try backup.chooseFolder(destination)
                        dismiss()
                    } catch { problem = error.localizedDescription }
                }.keyboardShortcut(.defaultAction)
                    .disabled(loading || problem != nil || backup.running || !destination.allSatisfy(validName))
            }
        }
        .padding(20).frame(width: 440)
        .task(id: path) { await load() }
    }

    private func load() async {
        loading = true
        folders = []
        problem = nil
        newName = ""
        let requested = path
        do {
            let account = backup.account
            let dav = try DAV(account: account, secrets: account.credentials())
            let entries = try await dav.list(requested, parent: Entry.root, children: true)
            guard !Task.isCancelled, path == requested else { return }
            folders = entries.dropFirst().filter(\.folder).map(\.name)
                .sorted { $0.localizedStandardCompare($1) == .orderedAscending }
        } catch {
            guard !Task.isCancelled, path == requested else { return }
            problem = error.localizedDescription
        }
        loading = false
    }
}
