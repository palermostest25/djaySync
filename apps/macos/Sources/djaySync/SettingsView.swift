import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// Settings window (⌘,): grouped sidebar, native grouped forms.
struct SettingsView: View {
    @EnvironmentObject var model: AppModel
    @State private var page: Page = .general

    enum Page: String, CaseIterable, Identifiable, Hashable {
        case general, server, library, storage, transfers, backups, diagnostics
        var id: String { rawValue }
        var title: String {
            switch self {
            case .general: return "General"
            case .server: return "Server & Account"
            case .library: return "djay Library"
            case .storage: return "Storage"
            case .transfers: return "Audio Transfers"
            case .backups: return "Backups"
            case .diagnostics: return "Diagnostics"
            }
        }
        var symbol: String {
            switch self {
            case .general: return "gearshape"
            case .server: return "server.rack"
            case .library: return "music.note.house"
            case .storage: return "internaldrive"
            case .transfers: return "arrow.up.arrow.down.circle"
            case .backups: return "clock.arrow.circlepath"
            case .diagnostics: return "stethoscope"
            }
        }
    }

    private let groups: [(String, [Page])] = [
        ("Essentials", [.general, .server]),
        ("Library", [.library, .storage, .transfers]),
        ("Advanced", [.backups, .diagnostics]),
    ]

    var body: some View {
        NavigationSplitView {
            List(selection: $page) {
                ForEach(groups, id: \.0) { group in
                    Section(group.0) {
                        ForEach(group.1) { p in
                            Label(p.title, systemImage: p.symbol).tag(p)
                        }
                    }
                }
            }
            .navigationSplitViewColumnWidth(200)
        } detail: {
            Group {
                switch page {
                case .general: GeneralSettings()
                case .server: ServerSettings()
                case .library: LibrarySettings()
                case .storage: StorageSettings()
                case .transfers: TransferSettings()
                case .backups: BackupSettings()
                case .diagnostics: DiagnosticsSettings()
                }
            }
            .formStyle(.grouped)
            .navigationTitle(page.title)
        }
        .frame(minWidth: 720, minHeight: 500)
        .task { await model.loadSettings() }
    }
}

// MARK: - General

struct GeneralSettings: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        Form {
            Section {
                Toggle("Keep syncing in the background after login", isOn: Binding(get: { model.loginItemEnabled }, set: { model.setLoginItem($0) }))
                if AgentLauncher.loginItemNeedsApproval {
                    HStack {
                        Text("Allow djaySync in System Settings › Login Items.").foregroundStyle(.secondary)
                        Button("Open Login Items") { AgentLauncher.openLoginItemsSettings() }
                    }
                }
            } footer: {
                Text("A small background helper keeps your shared playlists up to date. It never quits or changes djay on its own.")
            }
            if let s = model.settings {
                Section("Syncing") {
                    Picker("Check for changes", selection: Binding(get: { s.syncIntervalSecs }, set: { v in model.update { $0.syncIntervalSecs = v } })) {
                        Text("Every 30 seconds").tag(UInt64(30))
                        Text("Every minute").tag(UInt64(60))
                        Text("Every 5 minutes").tag(UInt64(300))
                        Text("Every 15 minutes").tag(UInt64(900))
                    }
                    Toggle("Pause syncing", isOn: Binding(get: { model.status.paused }, set: { model.setPaused($0) }))
                    Toggle("Performance lock", isOn: Binding(get: { model.status.performanceLock }, set: { model.setPerformanceLock($0) }))
                    Text("While locked, nothing is downloaded, cleaned up or written into djay.").font(.caption).foregroundStyle(.secondary)
                }
            }
            Section("Updates") {
                LabeledContent("Version", value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "development")
                if let u = model.update, u.available, let latest = u.latest {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Version \(latest) is available.").font(.headline)
                        if let notes = u.notes, !notes.isEmpty {
                            Text(notes).font(.caption).foregroundStyle(.secondary).lineLimit(6)
                        }
                        if let why = u.unsupported {
                            Text(why).font(.caption).foregroundStyle(.orange)
                        } else {
                            Button("Install and Restart") { model.installUpdate() }
                                .buttonStyle(.borderedProminent)
                        }
                    }
                }
                HStack {
                    Button("Check for Updates") { model.checkForUpdates() }
                    if let st = model.updateState { Text(st).font(.caption).foregroundStyle(.secondary) }
                }
            }
            Section("About") {
                Text("djaySync is an independent project. It is not affiliated with or endorsed by Algoriddim.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

// MARK: - Server & account

struct ServerSettings: View {
    @EnvironmentObject var model: AppModel
    @State private var url = ""
    @State private var info: ServerInfo?
    @State private var username = ""
    @State private var password = ""
    @State private var setupToken = ""
    @State private var showSetup = false
    @State private var working = false
    @State private var error: String?

    var body: some View {
        Form {
            Section {
                TextField("Server address", text: $url, prompt: Text("https://djaysync.example.com"))
                    .textContentType(.URL)
                    .disableAutocorrection(true)
                HStack {
                    if let info {
                        Label("Server \(info.serverVersion)\(info.mediaEnabled ? " · audio transfer on" : "")", systemImage: "checkmark.circle")
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button(model.status.serverUrl == nil ? "Connect" : "Change Server") { connect() }
                        .disabled(url.isEmpty || working || url == model.status.serverUrl)
                }
            } header: {
                Text("Server")
            } footer: {
                Text("Use the HTTPS address your server's owner gave you. djaySync never sends your password to a server named in an invitation link without asking.")
            }

            if model.status.serverUrl != nil {
                Section("Account") {
                    if model.status.signedIn {
                        LabeledContent("Signed in as", value: model.status.username ?? "—")
                        Button("Sign Out", role: .destructive) {
                            model.run { try await model.agent.send("logout") }
                        }
                    } else {
                        TextField("Username", text: $username).textContentType(.username)
                        SecureField("Password", text: $password).textContentType(.password)
                        HStack {
                            Button("Set up a new server…") { showSetup = true }.buttonStyle(.link)
                            Spacer()
                            Button("Sign In") { signIn() }
                                .keyboardShortcut(.defaultAction)
                                .disabled(username.isEmpty || password.isEmpty || working)
                        }
                        Text("New here? Use “Join with an Invitation” from the menu bar to create your account.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            if let error {
                Section { Text(error).foregroundStyle(.red) }
            }
        }
        .onAppear { url = model.status.serverUrl ?? "" }
        .sheet(isPresented: $showSetup) { setupSheet }
    }

    private var setupSheet: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Create the first administrator").font(.headline)
            Text("On the NAS, run this and paste the token it prints:").foregroundStyle(.secondary)
            Text("docker exec djaysync djaysync-server admin bootstrap-token")
                .font(.system(.caption, design: .monospaced))
                .textSelection(.enabled)
                .padding(8)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
            Form {
                TextField("Setup token", text: $setupToken)
                TextField("Username", text: $username)
                SecureField("Password (at least 10 characters)", text: $password)
            }
            HStack {
                Spacer()
                Button("Cancel") { showSetup = false }
                Button("Create") {
                    working = true
                    Task {
                        defer { working = false }
                        do {
                            try await model.agent.send("bootstrap", ["token": setupToken, "username": username, "password": password, "device_name": Host.current().localizedName ?? "Mac"])
                            password = ""
                            showSetup = false
                            await model.refresh()
                        } catch { self.error = error.localizedDescription }
                    }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(setupToken.isEmpty || username.isEmpty || password.count < 10 || working)
            }
        }
        .padding(20)
        .frame(width: 460)
    }

    private func connect() {
        working = true
        error = nil
        Task {
            defer { working = false }
            do {
                info = try await model.agent.call("connect", ["server_url": url])
                await model.refresh()
            } catch { self.error = error.localizedDescription }
        }
    }

    private func signIn() {
        working = true
        error = nil
        Task {
            defer { working = false }
            do {
                try await model.agent.send("login", ["username": username, "password": password, "device_name": Host.current().localizedName ?? "Mac"])
                password = ""
                await model.refresh()
            } catch { self.error = error.localizedDescription }
        }
    }
}

// MARK: - djay library

struct LibrarySettings: View {
    @EnvironmentObject var model: AppModel
    @State private var discovery: Discovery?
    @State private var showConsent = false

    var body: some View {
        Form {
            Section("Library") {
                LabeledContent("Location") {
                    Text(model.status.libraryPath.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? "Not found")
                        .lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                }
                if let e = model.status.libraryError { Text(e).foregroundStyle(.orange) }
                HStack {
                    if let p = model.status.libraryPath {
                        Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: p)]) }
                    }
                    Spacer()
                    Button("Choose Library…") { choose() }
                }
                if let libs = discovery?.libraries.filter(\.exists), libs.count > 1 {
                    Text("\(libs.count) djay libraries were found. djaySync never guesses — choose the one you use.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            Section {
                LabeledContent("djay version", value: model.status.djayVersion ?? "Unknown")
                LabeledContent("Compatibility", value: compatLabel)
                ForEach(model.status.compatReasons, id: \.self) { r in
                    Text(r).font(.caption).foregroundStyle(.secondary)
                }
            } header: {
                Text("Compatibility")
            } footer: {
                Text("djaySync reads your library through a private snapshot and never changes it while djay is open.")
            }
            if let s = model.settings {
                Section {
                    Toggle("Update shared playlists in djay", isOn: Binding(
                        get: { s.writeConsent },
                        set: { on in
                            if on { showConsent = true } else { model.update { $0.writeConsent = false } }
                        }))
                    Toggle("Also on djay versions that haven't been tested (experimental)", isOn: Binding(
                        get: { s.experimentalWrites },
                        set: { v in model.update { $0.experimentalWrites = v } }))
                    .disabled(!s.writeConsent)
                    LabeledContent("Mode", value: modeLabel)
                } header: {
                    Text("Writing into djay")
                } footer: {
                    Text("Changes are applied only while djay is closed, right after a verified backup of your library (see Backups). If you open djay during an update, djaySync asks it to wait and reopens it a moment later. Algoriddim does not support third-party changes to its database.")
                }
                .alert("Allow djaySync to update djay?", isPresented: $showConsent) {
                    Button("Cancel", role: .cancel) {}
                    Button("Allow") { model.update { $0.writeConsent = true } }
                } message: {
                    Text("djaySync will create shared playlists and add, remove and reorder their entries in djay's library while djay is closed, after making a backup. Your other playlists, cues and history are never changed.")
                }
            }
        }
        .task { discovery = try? await model.agent.call("discover_libraries") }
    }

    private var modeLabel: String {
        switch model.status.writeMode {
        case "verified": return "On (tested djay version)"
        case "experimental": return model.status.writesEnabled ? "On (experimental)" : "Off"
        default: return "Off"
        }
    }

    private var compatLabel: String {
        switch model.status.compatStatus {
        case "verified": return "Tested"
        case "unverified": return "Not yet tested"
        case "unsupported": return "Unsupported"
        default: return "Unknown"
        }
    }

    private func choose() {
        let panel = NSOpenPanel()
        panel.message = "Choose djay's MediaLibrary.db (inside “djay Media Library” in your Music folder)."
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.treatsFilePackagesAsDirectories = true
        panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Music/djay")
        guard panel.runModal() == .OK, let url = panel.url, var s = model.settings else { return }
        s.libraryDb = url.path
        Task { await model.saveSettings(s) }
    }
}

// MARK: - Storage

struct StorageSettings: View {
    @EnvironmentObject var model: AppModel
    @State private var report: StorageReport?
    private static let gib: UInt64 = 1024 * 1024 * 1024

    var body: some View {
        Form {
            if let s = model.settings {
                Section {
                    folderRow("Shared tracks", path: s.musicDest, empty: "Not chosen — no downloads") { p in model.update { $0.musicDest = p } }
                    if report?.musicDestState == "disconnected" {
                        Label("Destination disconnected. Downloads are paused until the drive is back; nothing is saved to your internal disk instead.", systemImage: "externaldrive.badge.exclamationmark")
                            .foregroundStyle(.orange).font(.caption)
                    }
                    Toggle("Unlimited", isOn: Binding(get: { s.musicQuotaBytes == UInt64.max }, set: { v in model.update { $0.musicQuotaBytes = v ? UInt64.max : 10 * Self.gib } }))
                    if s.musicQuotaBytes != UInt64.max {
                        Stepper("Limit: \(s.musicQuotaBytes / Self.gib) GB", value: Binding(get: { Int(s.musicQuotaBytes / Self.gib) }, set: { v in model.update { $0.musicQuotaBytes = UInt64(max(1, v)) * Self.gib } }), in: 1...4000)
                    }
                    if let r = report {
                        UsageBar(label: "Downloaded by djaySync", used: r.managedMusicBytes, limit: s.musicQuotaBytes == UInt64.max ? nil : s.musicQuotaBytes)
                    }
                } header: {
                    Text("Shared tracks")
                } footer: {
                    Text("Where audio shared by friends is saved. djay plays files from here, so choose a folder that's available when you DJ. Your own music is never moved or deleted.")
                }
                Section {
                    folderRow("Cache", path: s.cacheDir, empty: "~/Library/Caches/djaySync") { p in model.update { $0.cacheDir = p } }
                    Stepper("Limit: \(s.cacheQuotaBytes / Self.gib) GB", value: Binding(get: { Int(max(1, s.cacheQuotaBytes / Self.gib)) }, set: { v in model.update { $0.cacheQuotaBytes = UInt64(max(1, v)) * Self.gib } }), in: 1...500)
                    if let r = report { UsageBar(label: "Cache", used: r.cache.usedBytes, limit: s.cacheQuotaBytes) }
                } header: {
                    Text("Cache")
                } footer: {
                    Text("Temporary data only; safe to clear. Shared tracks are never kept here.")
                }
                Section("Safety") {
                    Stepper("Always keep \(s.minFreeReserveBytes / Self.gib) GB free", value: Binding(get: { Int(s.minFreeReserveBytes / Self.gib) }, set: { v in model.update { $0.minFreeReserveBytes = UInt64(max(0, v)) * Self.gib } }), in: 0...500)
                    folderRow("Library backups", path: s.backupDir, empty: "Application Support/djaySync/Backups") { p in model.update { $0.backupDir = p } }
                    Stepper("Keep \(s.backupRetention) backups", value: Binding(get: { s.backupRetention }, set: { v in model.update { $0.backupRetention = v } }), in: 1...100)
                    if let r = report { UsageBar(label: "Backups", used: r.backups.usedBytes, limit: nil) }
                }
            }
        }
        .task(id: model.settings) { report = try? await model.agent.call("storage") }
    }


    @ViewBuilder
    private func folderRow(_ title: String, path: String?, empty: String, set: @escaping (String?) -> Void) -> some View {
        LabeledContent(title) {
            HStack {
                Text(path.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? empty)
                    .foregroundStyle(path == nil ? .secondary : .primary)
                    .lineLimit(1).truncationMode(.middle)
                if let path {
                    Button { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)]) } label: { Image(systemName: "magnifyingglass") }
                        .buttonStyle(.borderless).help("Show in Finder")
                }
                Button("Choose…") {
                    let p = NSOpenPanel()
                    p.canChooseFiles = false
                    p.canChooseDirectories = true
                    p.canCreateDirectories = true
                    p.prompt = "Choose"
                    if p.runModal() == .OK, let u = p.url { set(u.path) }
                }
            }
        }
    }
}

// MARK: - Audio transfers

struct TransferSettings: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        Form {
            Section {
                Text("Audio files are only exchanged for playlists where you turn it on, and only for music you own or may share. Streaming tracks are never transferred.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            ForEach(model.status.report.playlists) { p in
                Section(p.name) {
                    if !p.mediaSharing {
                        Text("Audio sharing is off for this playlist on the server.").foregroundStyle(.secondary)
                    } else {
                        Picker("Missing tracks", selection: Binding(get: { p.mediaPolicy }, set: { v in
                            model.run { try await model.agent.send("set_media_policy", ["playlist_id": p.playlistId, "policy": v]) }
                        })) {
                            Text("Don't download").tag("metadata_only")
                            Text("Download when I ask").tag("manual")
                            Text("Download automatically").tag("automatic")
                        }
                        .disabled(!p.canDownload)
                        if p.canUpload {
                            Toggle("Share my audio files for this playlist", isOn: Binding(get: { p.uploadConsent }, set: { v in
                                model.run { try await model.agent.send("set_media_policy", ["playlist_id": p.playlistId, "upload_consent": v]) }
                            }))
                        }
                    }
                }
            }
        }
    }
}

// MARK: - Backups

struct BackupSettings: View {
    @EnvironmentObject var model: AppModel
    @State private var backups: [BackupManifest] = []
    @State private var confirm: BackupManifest?

    var body: some View {
        Form {
            Section {
                if backups.isEmpty {
                    Text("No backups yet. A verified backup is made before every change to your djay library.").foregroundStyle(.secondary)
                }
                ForEach(backups) { b in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(Date(timeIntervalSince1970: b.createdAtUnix), style: .date) + Text(" ") + Text(Date(timeIntervalSince1970: b.createdAtUnix), style: .time)
                            Text("\(Format.size(b.sizeBytes)) · \(b.reason)").font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Restore…") { confirm = b }
                    }
                }
            } header: {
                Text("djay library backups")
            } footer: {
                Text("Restoring replaces your whole djay library with the backup, including changes made since. Quit djay first; a safety backup of the current library is made automatically.")
            }
        }
        .task { backups = (try? await model.agent.call("backups")) ?? [] }
        .alert("Restore this backup?", isPresented: Binding(get: { confirm != nil }, set: { if !$0 { confirm = nil } }), presenting: confirm) { b in
            Button("Cancel", role: .cancel) {}
            Button("Restore", role: .destructive) {
                model.run { try await model.agent.send("restore_backup", ["id": b.id, "confirm": true], timeout: 300) }
            }
        } message: { _ in
            Text("Everything in djay's library will return to how it was at that time. djay must be closed.")
        }
    }
}

// MARK: - Diagnostics

struct DiagnosticsSettings: View {
    @EnvironmentObject var model: AppModel
    @State private var copied = false

    var body: some View {
        Form {
            Section("Status") {
                LabeledContent("Background agent", value: model.agentReachable ? "Running" : "Not running")
                LabeledContent("Server", value: model.status.serverUrl ?? "—")
                LabeledContent("Changes waiting to send", value: "\(model.status.pendingOps)")
                ForEach(model.status.report.errors, id: \.self) { e in Text(e).font(.caption).foregroundStyle(.secondary) }
            }
            Section {
                Button(copied ? "Copied" : "Copy Compatibility Report") { copyReport() }
                Button("Open Logs Folder") {
                    let logs = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/djaySync")
                    NSWorkspace.shared.open(logs)
                }
            } footer: {
                Text("The report contains versions, structure fingerprints and counts only — no playlist names, titles or file locations.")
            }
        }
    }

    private func copyReport() {
        Task {
            guard let data = try? await model.agent.callData("compat_report", [:], timeout: 30),
                  let text = String(data: data, encoding: .utf8) else { return }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(text, forType: .string)
            copied = true
        }
    }
}
