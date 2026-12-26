import Photos
import SwiftUI

struct PhotoBackupView: View {
    let backup: PhotoBackup
    @State private var choosing = false
    @State private var showFailures = false
    @State private var access = PHPhotoLibrary.authorizationStatus(for: .readWrite)
    @State private var albums = [PhotoLibrary.Album]()
    @State private var years = [Int]()
    @State private var query = ""
    @State private var loading = true
    @State private var previewError: String?
    @State private var refreshID = 0

    private var allowed: Bool { access == .authorized || access == .limited }
    private var selection: Binding<PhotoFilter> {
        Binding(get: { backup.filter }, set: backup.updateFilter)
    }

    private struct PreviewKey: Equatable {
        let filter: PhotoFilter
        let folder: String?
        let allowed: Bool
        let refresh: Int
        let revision: Int
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Label("Photo Sync", systemImage: "photo.on.rectangle").font(.title2.bold())
                Spacer()
                Toggle("Automatic photo sync", isOn: Binding(get: { backup.automatic }, set: backup.setAutomatic))
                    .toggleStyle(.switch).disabled(backup.stopping || (!backup.automatic && !canStart))
                    .help("Run now and check again every 15 minutes while Drive is running.")
            }
            HStack {
                Label(backup.folder.map { backup.account.name + " / " + $0 } ?? "No folder selected", systemImage: "folder")
                    .lineLimit(1).truncationMode(.middle).help(backup.folder.map { "/" + $0 } ?? "Choose a Nextcloud folder")
                Spacer()
                Button("Choose Folder…") { choosing = true }.disabled(backup.running)
            }
            .sheet(isPresented: $choosing) { PhotoFolderPicker(backup: backup) }
            Divider()
            HStack(alignment: .top, spacing: 22) {
                albumList.frame(width: 264)
                Divider()
                filters
            }
            .frame(height: 290)
            .disabled(backup.running)
            Divider()
            status
            Spacer(minLength: 0)
            HStack {
                if backup.running {
                    Button("Stop") { backup.stop() }.disabled(backup.stopping)
                } else {
                    Button("Sync Now") { backup.start(manually: true) }.disabled(!canStart)
                }
                if !backup.failures.isEmpty {
                    Button("\(backup.failures.count) failed…") { showFailures = true }
                        .popover(isPresented: $showFailures) {
                            List(backup.failures) { failure in Text("\(failure.name) · \(failure.reason)") }
                                .frame(width: 380, height: 220)
                        }
                }
                Spacer()
                if backup.running {
                    Text("You can close this window. This continues in the background.")
                        .font(.callout).foregroundStyle(.secondary)
                }
            }
        }
        .padding(24).frame(width: 728, height: 598)
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            access = PHPhotoLibrary.authorizationStatus(for: .readWrite)
        }
        .task(id: "\(allowed)-\(refreshID)") {
            guard allowed else { albums = []; years = []; return }
            loading = true
            let catalog = await PhotoLibrary.catalog()
            guard !Task.isCancelled else { return }
            albums = catalog.albums
            years = catalog.years
            loading = false
        }
        .task(id: PreviewKey(filter: backup.filter, folder: backup.folder, allowed: allowed, refresh: refreshID,
                             revision: backup.revision)) {
            previewError = nil
            guard allowed, !backup.running else { return }
            do {
                try await Task.sleep(for: .milliseconds(180))
                try await backup.preview()
            } catch {
                if !Task.isCancelled { previewError = error.localizedDescription }
            }
        }
    }

    private var canStart: Bool {
        allowed && backup.folder != nil && previewError == nil && (backup.counts?.total ?? 0) > 0
    }

    private var albumList: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Albums").font(.headline)
                Spacer()
                Button("All Albums") { selection.albums.wrappedValue = [] }
                    .disabled(backup.filter.albums.isEmpty)
            }
            if allowed {
                TextField("Search albums", text: $query)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 9) {
                        if loading {
                            ProgressView().controlSize(.small)
                        } else {
                            let unavailable = backup.filter.albums.subtracting(albums.map(\.id))
                            ForEach(unavailable.sorted(), id: \.self) { id in
                                Toggle("Unavailable album", isOn: selection.albums.contains(id)).id("missing-" + id)
                            }
                            ForEach(albums.filter { query.isEmpty || $0.name.localizedCaseInsensitiveContains(query) }) { album in
                                Toggle(album.name, isOn: selection.albums.contains(album.id))
                                    .lineLimit(1).help(album.name)
                            }
                            if albums.isEmpty { Text("No albums available").foregroundStyle(.secondary) }
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
                Text(backup.filter.albums.isEmpty ? "Entire accessible library" : "Selected albums: \(backup.filter.albums.count)")
                    .font(.callout).foregroundStyle(.secondary)
            } else {
                Spacer()
                Text("Allow Photos access to choose albums and see how many items match. Nothing uploads until you start sync.")
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                if access == .notDetermined {
                    Button("Allow Photos Access…") {
                        Task { access = await PHPhotoLibrary.requestAuthorization(for: .readWrite) }
                    }
                } else {
                    Button("Open Photos Privacy Settings…") {
                        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Photos")!)
                    }
                }
                Spacer()
            }
        }
    }

    private static let monthNames: [String] = {
        var calendar = PhotoFilter.calendar
        calendar.locale = .autoupdatingCurrent
        return calendar.shortMonthSymbols
    }()

    private var filters: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Capture date").font(.headline)
                Spacer()
                Menu {
                    Button("All Years") { selection.years.wrappedValue = [] }
                    Divider()
                    ForEach(Set(years).union(backup.filter.years).sorted(by: >), id: \.self) { year in
                        Toggle(String(year), isOn: selection.years.contains(year))
                    }
                } label: {
                    Text(yearLabel)
                }.fixedSize().disabled(!allowed || loading)
            }
            HStack {
                Text(backup.filter.months.isEmpty ? "All months" : "Selected months: \(backup.filter.months.count)")
                Spacer()
                Button("All Months") { selection.months.wrappedValue = [] }
                    .disabled(backup.filter.months.isEmpty)
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 5), count: 6), spacing: 6) {
                ForEach(1...12, id: \.self) { month in
                    Toggle(isOn: selection.months.contains(month)) {
                        Text(Self.monthNames[month - 1]).frame(maxWidth: .infinity)
                    }.toggleStyle(.button).controlSize(.small)
                }
            }
            Divider()
            Picker("Media", selection: selection.media) {
                ForEach(PhotoFilter.Media.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented).labelsHidden()
            HStack(spacing: 20) {
                Toggle("Favourites only", isOn: selection.favoritesOnly)
                Toggle("Include hidden", isOn: selection.includeHidden)
            }
            Toggle("Convert HEIC photos to JPEG", isOn: Binding(get: { backup.convertsHEIC }, set: backup.setConvertsHEIC))
            Text(backup.convertsHEIC
                 ? "New uploads store a JPEG instead of the HEIC original. Photos already backed up stay as they are."
                 : "Originals are grouped by year and month (UTC). Live Photos count as one item.")
                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
    }

    private var yearLabel: String {
        let years = backup.filter.years
        if years.isEmpty { return "All Years" }
        if years.count <= 2 { return years.sorted().map(String.init).joined(separator: ", ") }
        return "\(years.count) years"
    }

    private var status: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                if allowed, let counts = backup.counts {
                    Text("\(counts.synced) of \(counts.total) synced").font(.headline).monospacedDigit()
                    Spacer()
                    Text("\(counts.remaining) remaining · \(counts.fraction.formatted(.percent.precision(.fractionLength(0))))").monospacedDigit()
                } else {
                    Text(!allowed ? "Waiting for Photos access" : previewError == nil ? "Counting selected items…" : "Count unavailable").font(.headline)
                    Spacer()
                }
                Button("Refresh count", systemImage: "arrow.clockwise") { refreshID += 1 }
                    .labelStyle(.iconOnly).buttonStyle(.borderless).disabled(!allowed || backup.running)
            }
            ProgressView(value: allowed ? backup.counts?.fraction ?? 0 : 0)
            if backup.running {
                HStack {
                    Text(backup.stopping ? "Stopping…" : backup.operation).lineLimit(1).truncationMode(.middle)
                    Spacer()
                    if let progress = backup.progress { Text(progress.formatted(.percent.precision(.fractionLength(0)))).monospacedDigit() }
                }
            } else if let problem = previewError ?? backup.problem {
                Text(problem).foregroundStyle(.red).lineLimit(2).help(problem)
            } else if let date = backup.lastSync {
                Text("Last successful sync: \(date.formatted())").foregroundStyle(.secondary)
            } else {
                Text("One-way backup. Changing filters never removes existing files.").foregroundStyle(.secondary)
            }
        }
    }
}

private extension Binding {
    func contains<Element: Hashable>(_ element: Element) -> Binding<Bool> where Value == Set<Element> {
        Binding<Bool>(get: { wrappedValue.contains(element) }, set: { enabled in
            if enabled { wrappedValue.insert(element) } else { wrappedValue.remove(element) }
        })
    }
}
