import AppKit
import Foundation
import SwiftUI

/// UI state mirrored from the background agent. All agent calls are async
/// and never block the main thread.
@MainActor
final class AppModel: ObservableObject {
    @Published var status: AgentStatus = .empty
    @Published var agentReachable = false
    @Published var nativePlaylists: [NativePlaylist] = []
    @Published var settings: AgentSettings?
    @Published var banner: String?
    @Published var busy = false
    @Published var relaunchProgress: String?
    /// Invitation opened through a djaysync:// link, waiting for the Join sheet.
    @Published var pendingInvite: String?
    /// Native playlist preselected in the Share window.
    @Published var shareTarget: String?
    @Published var loginItemEnabled = AgentLauncher.loginItemEnabled

    /// Set by the always-rendered menu bar label so non-view code can open windows.
    var openWindow: OpenWindowAction?
    var panelVisible = false

    let agent = AgentClient.shared
    private var pollTask: Task<Void, Never>?

    var needsOnboarding: Bool { agentReachable && status.serverUrl == nil }

    /// `autostart: false` is for previews and tests (no agent, no polling).
    init(autostart: Bool = true) {
        guard autostart else { return }
        pollTask = Task { [weak self] in
            guard let self else { return }
            self.agentReachable = await AgentLauncher.ensureRunning()
            while !Task.isCancelled {
                await self.refresh()
                let fast = self.panelVisible || NSApp.windows.contains { $0.isVisible && $0.canBecomeKey }
                try? await Task.sleep(nanoseconds: (fast ? 2 : 10) * 1_000_000_000)
            }
        }
    }

    func refresh() async {
        do {
            let s: AgentStatus = try await agent.call("status")
            if s != status { status = s }
            agentReachable = true
        } catch {
            agentReachable = false
        }
        loginItemEnabled = AgentLauncher.loginItemEnabled
    }

    func loadNativePlaylists() async {
        do { nativePlaylists = try await agent.call("native_playlists") } catch { nativePlaylists = [] }
    }

    func loadSettings() async {
        settings = try? await agent.call("settings_get")
    }

    func saveSettings(_ s: AgentSettings) async {
        do {
            let enc = JSONEncoder()
            enc.keyEncodingStrategy = .convertToSnakeCase
            let obj = try JSONSerialization.jsonObject(with: enc.encode(s))
            try await agent.send("settings_set", ["settings": obj])
            settings = s
            await refresh()
        } catch {
            report(error)
            await loadSettings()
        }
    }

    // MARK: actions

    func run(_ label: String? = nil, _ body: @escaping () async throws -> Void) {
        Task {
            busy = true
            defer { busy = false }
            do {
                try await body()
                banner = nil
            } catch {
                report(error)
            }
            await refresh()
        }
    }

    func report(_ error: Error) {
        banner = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }

    func syncNow() {
        run { try await self.agent.send("sync_now", timeout: 300) }
    }

    func setPaused(_ on: Bool) {
        run { try await self.agent.send("set_paused", ["paused": on]) }
    }

    func setPerformanceLock(_ on: Bool) {
        run { try await self.agent.send("set_performance_lock", ["on": on]) }
    }

    func setLoginItem(_ on: Bool) {
        do {
            try AgentLauncher.setLoginItem(on)
        } catch {
            report(error)
        }
        loginItemEnabled = AgentLauncher.loginItemEnabled
    }

    /// Explicit, user-requested: ask djay to quit normally, sync, relaunch.
    func syncAndRelaunchDjay() {
        Task {
            let url = DjayApp.bundleURL()
            relaunchProgress = "Asking djay to quit…"
            guard await DjayApp.requestQuit() else {
                relaunchProgress = nil
                banner = "djay is still open, so nothing was changed. Quit djay when you're ready and try again."
                return
            }
            relaunchProgress = "Syncing…"
            do {
                try await agent.send("sync_now", timeout: 600)
            } catch {
                report(error)
            }
            await refresh()
            let waiting = status.report.playlists.contains { $0.status.state == "waiting_for_djay" || $0.status.state == "needs_attention" }
            relaunchProgress = "Opening djay…"
            DjayApp.relaunch(url)
            relaunchProgress = nil
            if waiting {
                banner = "Some changes could not be applied. djay was reopened; see the playlist status for details."
            }
        }
    }

    // MARK: updates

    @Published var update: UpdateInfo?
    @Published var updateState: String?

    func checkForUpdates() {
        updateState = "Checking…"
        Task {
            do {
                update = try await agent.call("check_update", timeout: 60)
                updateState = update?.available == true ? nil : "djaySync is up to date (version \(update?.current ?? "?"))."
            } catch {
                updateState = (error as? LocalizedError)?.errorDescription ?? "Couldn't check for updates."
            }
        }
    }

    func installUpdate() {
        updateState = "Downloading the update…"
        Task {
            do {
                try await agent.send("install_update", ["ui_pid": Int(ProcessInfo.processInfo.processIdentifier)], timeout: 900)
                updateState = "Installing — djaySync will reopen in a moment."
                try? await Task.sleep(nanoseconds: 600_000_000)
                NSApp.terminate(nil)
            } catch {
                updateState = (error as? LocalizedError)?.errorDescription ?? "The update failed."
            }
        }
    }

    func stopBackgroundSyncAndQuit() {
        Task {
            try? await agent.send("shutdown", timeout: 5)
            NSApp.terminate(nil)
        }
    }

    func handle(url: URL) {
        guard url.scheme == "djaysync" else { return }
        pendingInvite = url.absoluteString
        NSApp.activate(ignoringOtherApps: true)
        if let open = openWindow { open(id: "join") }
    }

    // MARK: derived

    var menuSymbol: String {
        if !agentReachable || status.needsAttention { return "exclamationmark.triangle" }
        if status.syncing { return "arrow.triangle.2.circlepath" }
        if status.paused { return "pause.circle" }
        if status.serverUrl != nil && !status.online { return "icloud.slash" }
        return "music.note.list"
    }

    var connectionLabel: (String, StatusKind) {
        if !agentReachable { return ("Agent not running", .attention) }
        if status.serverUrl == nil { return ("Not set up", .pending) }
        if !status.signedIn { return ("Signed out", .attention) }
        if status.paused { return ("Paused", .pending) }
        if !status.online { return ("Offline", .pending) }
        return ("Connected", .good)
    }
}

extension AppModel {
    /// Apply a change to the agent settings and save it.
    func update(_ change: (inout AgentSettings) -> Void) {
        guard var s = settings else { return }
        change(&s)
        Task { await saveSettings(s) }
    }
}
