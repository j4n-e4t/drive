import Combine
import Observation
import Sparkle

/// Sparkle checks once a day, shows the update and installs it. This mirrors its state for SwiftUI.
@MainActor @Observable
final class UpdateCheck: NSObject, SPUUpdaterDelegate {
    /// The version to offer in the menus and sidebar.
    private(set) var available: String?
    private(set) var canCheck = false
    private(set) var checksAutomatically = false
    private(set) var installsAutomatically = false
    let current = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""

    @ObservationIgnored private var controller: SPUStandardUpdaterController!
    @ObservationIgnored private var observers = Set<AnyCancellable>()

    override init() {
        super.init()
        controller = SPUStandardUpdaterController(startingUpdater: false, updaterDelegate: self, userDriverDelegate: nil)
        let updater = controller.updater
        // Sparkle changes these itself, for example from the checkbox in its update window.
        updater.publisher(for: \.canCheckForUpdates).sink { [weak self] in self?.canCheck = $0 }.store(in: &observers)
        updater.publisher(for: \.automaticallyChecksForUpdates)
            .sink { [weak self] in self?.checksAutomatically = $0 }.store(in: &observers)
        updater.publisher(for: \.automaticallyDownloadsUpdates)
            .sink { [weak self] in self?.installsAutomatically = $0 }.store(in: &observers)
    }

    func start() { controller.startUpdater() }

    /// Also brings back the window of an update that was found earlier.
    func check() { controller.checkForUpdates(nil) }

    func setChecksAutomatically(_ enabled: Bool) { controller.updater.automaticallyChecksForUpdates = enabled }

    func setInstallsAutomatically(_ enabled: Bool) { controller.updater.automaticallyDownloadsUpdates = enabled }

    // Sparkle calls its delegate on the main thread.
    nonisolated func updater(_ updater: SPUUpdater, didFindValidUpdate item: SUAppcastItem) {
        MainActor.assumeIsolated { available = item.displayVersionString }
    }

    nonisolated func updaterDidNotFindUpdate(_ updater: SPUUpdater, error: Error) {
        MainActor.assumeIsolated { available = nil }
    }

    nonisolated func updater(_ updater: SPUUpdater, userDidMake choice: SPUUserUpdateChoice,
                             forUpdate item: SUAppcastItem, state: SPUUserUpdateState) {
        if choice == .skip { MainActor.assumeIsolated { available = nil } }
    }
}
