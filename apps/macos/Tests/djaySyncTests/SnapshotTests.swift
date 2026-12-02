import AppKit
import SwiftUI
import XCTest
@testable import djaySync

/// Renders the real views in an offscreen window to PNGs (light and dark) so
/// the UI can be reviewed from CI artifacts. Set SNAPSHOT_DIR to choose the
/// output folder; otherwise the test only checks that rendering works.
@MainActor
final class SnapshotTests: XCTestCase {
    override func setUp() async throws {
        // Windows need an application object, even offscreen.
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
    }

    private func sampleModel() -> AppModel {
        let m = AppModel(autostart: false)
        var s = AgentStatus.empty
        s.serverUrl = "https://djaysync.example.com"
        s.signedIn = true
        s.username = "alice"
        s.online = true
        s.lastSyncUnix = Date().addingTimeInterval(-90).timeIntervalSince1970
        s.libraryPath = NSHomeDirectory() + "/Music/djay/djay Media Library.djayMediaLibrary/MediaLibrary.db"
        s.djayVersion = "6.0"
        s.compatStatus = "unverified"
        s.compatReasons = ["djay 6.0 (60001) has not been validated with djaySync yet. Playlists can be read and shared, but changes from collaborators cannot be written into djay."]
        s.writeBlockReason = s.compatReasons.first
        func pl(_ id: String, _ name: String, _ state: String, _ count: Int?, _ entries: Int) -> PlaylistReport {
            PlaylistReport(playlistId: id, name: name, role: "owner", revision: 12, nativeUuid: "X", pendingOps: 0, entryCount: entries,
                           status: PlaylistStatus(state: state, count: count), missing: [], mediaSharing: true, canDownload: true, canUpload: true,
                           mediaPolicy: "manual", uploadConsent: true)
        }
        s.report = CycleReport(online: true, signedIn: true, playlists: [
            pl("1", "Friday Warm-up", "up_to_date", nil, 42),
            pl("2", "Wedding — Jan & An", "missing_files", 3, 87),
            pl("3", "Techno B2B", "metadata_synced", nil, 25),
        ], errors: [])
        s.transfers = [
            TransferRow(id: "a", playlistId: "2", direction: "download", state: "active", title: "Artist – Track One", bytesTotal: 9_000_000, bytesDone: 6_100_000, error: nil),
            TransferRow(id: "b", playlistId: "2", direction: "upload", state: "completed", title: "Someone – Another Track", bytesTotal: 7_400_000, bytesDone: 7_400_000, error: nil),
        ]
        m.status = s
        m.agentReachable = true
        m.settings = AgentSettings(serverUrl: s.serverUrl, libraryDb: nil, musicDest: NSHomeDirectory() + "/Music/djaySync/Shared Tracks",
                                   musicDestVolume: nil, cacheDir: nil, backupDir: nil, scanRoots: [], cacheQuotaBytes: 2 << 30,
                                   musicQuotaBytes: 10 << 30, minFreeReserveBytes: 5 << 30, backupRetention: 10, writeConsent: false,
                                   paused: false, performanceLock: false, syncIntervalSecs: 60)
        return m
    }

    private func render<V: View>(_ view: V, size: CGSize, name: String) throws {
        for scheme in [ColorScheme.light, .dark] {
            let host = NSHostingView(rootView: view.environment(\.colorScheme, scheme))
            host.frame = CGRect(origin: .zero, size: size)
            let window = NSWindow(contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
            window.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
            window.contentView = host
            host.layoutSubtreeIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.3))
            let bounds = host.bounds
            guard let rep = host.bitmapImageRepForCachingDisplay(in: bounds) else { throw XCTSkip("no bitmap") }
            host.cacheDisplay(in: bounds, to: rep)
            let png = try XCTUnwrap(rep.representation(using: .png, properties: [:]))
            XCTAssertGreaterThan(png.count, 1000)
            if let dir = ProcessInfo.processInfo.environment["SNAPSHOT_DIR"] {
                try FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
                try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name)-\(scheme == .dark ? "dark" : "light").png"))
            }
            window.close()
        }
    }

    func testMenuBarPanel() throws {
        let m = sampleModel()
        try render(MenuBarPanel().environmentObject(m).background(Color(nsColor: .windowBackgroundColor)),
                   size: CGSize(width: 360, height: 560), name: "menu-panel")
    }

    func testSettingsPages() throws {
        let m = sampleModel()
        try render(StorageSettings().environmentObject(m).formStyle(.grouped).frame(width: 560, height: 560),
                   size: CGSize(width: 560, height: 560), name: "settings-storage")
        try render(LibrarySettings().environmentObject(m).formStyle(.grouped).frame(width: 560, height: 560),
                   size: CGSize(width: 560, height: 560), name: "settings-library")
        try render(GeneralSettings().environmentObject(m).formStyle(.grouped).frame(width: 560, height: 480),
                   size: CGSize(width: 560, height: 480), name: "settings-general")
    }

}
