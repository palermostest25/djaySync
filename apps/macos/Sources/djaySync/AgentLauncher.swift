import AppKit
import ServiceManagement

/// Starts the bundled Rust agent. With "Start at login" on, launchd runs it
/// as a per-user launch agent registered through SMAppService (visible in
/// System Settings › General › Login Items). Otherwise the app starts it on
/// demand; it keeps running after the window/menu is closed until the user
/// chooses "Stop background sync".
enum AgentLauncher {
    static let plistName = "com.djaysync.agent.plist"

    static var service: SMAppService { SMAppService.agent(plistName: plistName) }

    static var loginItemEnabled: Bool { service.status == .enabled }
    static var loginItemNeedsApproval: Bool { service.status == .requiresApproval }

    static func setLoginItem(_ enabled: Bool) throws {
        if enabled {
            try service.register()
        } else {
            try service.unregister()
        }
    }

    static var agentExecutable: URL? {
        Bundle.main.url(forResource: "djaysync-agent", withExtension: nil)
    }

    /// Make sure an agent is answering; start the bundled one if needed.
    static func ensureRunning() async -> Bool {
        if AgentClient.shared.isReachable { return true }
        if loginItemEnabled {
            // launchd starts it; give it a moment.
            for _ in 0..<20 {
                try? await Task.sleep(nanoseconds: 250_000_000)
                if AgentClient.shared.isReachable { return true }
            }
        }
        guard let exe = agentExecutable else { return false }
        let p = Process()
        p.executableURL = exe
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return false }
        for _ in 0..<40 {
            try? await Task.sleep(nanoseconds: 250_000_000)
            if AgentClient.shared.isReachable { return true }
        }
        return false
    }

    static func openLoginItemsSettings() {
        SMAppService.openSystemSettingsLoginItems()
    }
}

/// Finds and controls djay without UI scripting: normal quit requests only.
enum DjayApp {
    static func running() -> NSRunningApplication? {
        NSWorkspace.shared.runningApplications.first { app in
            guard let name = app.localizedName?.lowercased() else { return false }
            return name.hasPrefix("djay") && !name.hasPrefix("djaysync")
        }
    }

    static func bundleURL() -> URL? {
        if let r = running(), let u = r.bundleURL { return u }
        for name in ["djay Pro.app", "djay Pro AI.app", "djay.app"] {
            for base in ["/Applications", NSHomeDirectory() + "/Applications"] {
                let u = URL(fileURLWithPath: base).appendingPathComponent(name)
                if FileManager.default.fileExists(atPath: u.path) { return u }
            }
        }
        return nil
    }

    /// Ask djay to quit normally (it may ask the user to save) and wait.
    /// Returns false if djay is still running after `timeout` seconds,
    /// e.g. because the user cancelled the quit.
    static func requestQuit(timeout: TimeInterval = 90) async -> Bool {
        guard let app = running() else { return true }
        _ = app.terminate()
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if app.isTerminated || running() == nil { return true }
            try? await Task.sleep(nanoseconds: 500_000_000)
        }
        return false
    }

    static func relaunch(_ url: URL?) {
        guard let url else { return }
        NSWorkspace.shared.openApplication(at: url, configuration: NSWorkspace.OpenConfiguration())
    }
}
