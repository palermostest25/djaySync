import AppKit
import SwiftUI

/// djaySync is a menu bar app (LSUIElement): the menu bar panel is the
/// primary UI; Settings and the library window open from it.
@main
struct DjaySyncApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var model = AppModel()

    var body: some Scene {
        MenuBarExtra {
            MenuBarPanel()
                .environmentObject(model)
        } label: {
            MenuBarLabel()
                .environmentObject(model)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView()
                .environmentObject(model)
        }

        Window("djaySync", id: "library") {
            LibraryWindow()
                .environmentObject(model)
        }
        .defaultSize(width: 880, height: 580)

        Window("Share a Playlist", id: "share") {
            ShareView().environmentObject(model)
        }
        .windowResizability(.contentSize)

        Window("Join a Shared Playlist", id: "join") {
            JoinView().environmentObject(model)
        }
        .windowResizability(.contentSize)

        Window("Welcome to djaySync", id: "onboarding") {
            OnboardingView().environmentObject(model)
        }
        .windowResizability(.contentSize)
    }
}

/// Always rendered (it's the menu bar icon), so it hands the model a way to
/// open windows from deep links and first-run.
struct MenuBarLabel: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.openWindow) private var openWindow
    @State private var didOnboard = false

    var body: some View {
        Image(systemName: model.menuSymbol)
            .accessibilityLabel("djaySync")
            .onAppear {
                model.openWindow = openWindow
                AppDelegate.shared?.model = model
            }
            .onChange(of: model.needsOnboarding) { _, needs in
                if needs && !didOnboard {
                    didOnboard = true
                    NSApp.activate(ignoringOtherApps: true)
                    openWindow(id: "onboarding")
                }
            }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    static weak var shared: AppDelegate?
    weak var model: AppModel? {
        didSet {
            if let model, !pendingURLs.isEmpty {
                let urls = pendingURLs
                pendingURLs = []
                Task { @MainActor in urls.forEach(model.handle(url:)) }
            }
        }
    }
    private var pendingURLs: [URL] = []

    override init() {
        super.init()
        AppDelegate.shared = self
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        guard let model else {
            pendingURLs.append(contentsOf: urls)
            return
        }
        Task { @MainActor in urls.forEach(model.handle(url:)) }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
}
