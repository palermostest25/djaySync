import SwiftUI

/// The menu bar panel: the primary, everyday UI. A compact header, an icon
/// tab strip, grouped cards, and a footer with Settings and Quit.
struct MenuBarPanel: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.openWindow) private var openWindow
    @Environment(\.openSettings) private var openSettings
    @State private var tab: Tab = .playlists

    enum Tab: String, CaseIterable, Identifiable {
        case playlists, transfers, djay
        var id: String { rawValue }
        var title: String {
            switch self {
            case .playlists: return "Playlists"
            case .transfers: return "Transfers"
            case .djay: return "djay"
            }
        }
        var symbol: String {
            switch self {
            case .playlists: return "music.note.list"
            case .transfers: return "arrow.down.circle"
            case .djay: return "hifispeaker"
            }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            tabStrip
            if let n = model.status.notice {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(n).font(.callout)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            if let b = model.banner {
                Banner(text: b, dismiss: { model.banner = nil })
            }
            if let v = model.status.updateAvailable {
                Banner(text: "djaySync \(v) is available.", action: ("Update", {
                    NSApp.activate(ignoringOtherApps: true)
                    openSettings()
                    model.checkForUpdates()
                }))
            }
            if let p = model.relaunchProgress {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(p).font(.callout)
                }
            }
            Group {
                if !model.agentReachable {
                    agentDown
                } else if model.needsOnboarding {
                    setupPrompt
                } else {
                    switch tab {
                    case .playlists: playlistsTab
                    case .transfers: transfersTab
                    case .djay: djayTab
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            footer
        }
        .padding(14)
        .frame(width: 360)
        .onAppear { model.panelVisible = true; Task { await model.refresh() } }
        .onDisappear { model.panelVisible = false }
    }

    // MARK: header & tabs

    private var header: some View {
        HStack(spacing: 8) {
            Image(systemName: "music.note.list")
                .font(.title3)
                .foregroundStyle(Color.accentColor)
            VStack(alignment: .leading, spacing: 0) {
                Text("djaySync").font(.headline)
                Text(syncLine).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            let c = model.connectionLabel
            Pill(text: c.0, kind: c.1)
        }
    }

    private var syncLine: String {
        if model.status.writing == true { return "Updating djay's library…" }
        if model.status.syncing { return "Syncing…" }
        if model.status.pendingOps > 0 { return "\(model.status.pendingOps) change\(model.status.pendingOps == 1 ? "" : "s") waiting to send" }
        return "Last sync \(Format.relative(model.status.lastSync))"
    }

    private var tabStrip: some View {
        HStack(spacing: 4) {
            ForEach(Tab.allCases) { t in
                Button {
                    tab = t
                } label: {
                    Image(systemName: t.symbol)
                        .frame(maxWidth: .infinity, minHeight: 26)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(tab == t ? Color.accentColor : Color.secondary)
                .background(tab == t ? Color.accentColor.opacity(0.15) : Color.clear, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .help(t.title)
                .accessibilityLabel(t.title)
                .accessibilityAddTraits(tab == t ? [.isSelected] : [])
            }
        }
        .padding(4)
        .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    // MARK: playlists

    private var playlistsTab: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionHeader(title: "Shared playlists") {
                Menu {
                    Button("Share a Playlist…") { open("share") }
                    Button("Join with an Invitation…") { open("join") }
                } label: {
                    Image(systemName: "plus")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .accessibilityLabel("Share or join")
            }
            let lists = model.status.report.playlists
            if lists.isEmpty {
                Card {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Nothing shared yet").font(.callout.weight(.medium))
                        Text("Share one of your djay playlists, or join a friend's with their invitation.")
                            .font(.caption).foregroundStyle(.secondary)
                        HStack {
                            Button("Share…") { open("share") }
                            Button("Join…") { open("join") }
                        }
                        .controlSize(.small)
                        .padding(.top, 2)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                }
            } else {
                Card {
                    ForEach(Array(lists.prefix(6).enumerated()), id: \.element.id) { i, p in
                        if i > 0 { CardDivider() }
                        Button {
                            open("library")
                        } label: {
                            Row {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(p.name.isEmpty ? "Untitled" : p.name).lineLimit(1)
                                    HStack(spacing: 5) {
                                        StatusDot(kind: p.status.kind)
                                        Text(p.status.label).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                                    }
                                }
                            } trailing: {
                                Text("\(p.entryCount)").font(.caption).foregroundStyle(.secondary).monospacedDigit()
                                Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.tertiary)
                            }
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("\(p.name), \(p.status.label), \(p.entryCount) tracks")
                    }
                    if lists.count > 6 {
                        CardDivider()
                        Button("Show all \(lists.count)…") { open("library") }
                            .buttonStyle(.link)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 4)
                    }
                }
            }
            quickToggles
        }
    }

    private var quickToggles: some View {
        Card {
            Row {
                Label("Pause syncing", systemImage: "pause.circle")
            } trailing: {
                Toggle("", isOn: Binding(get: { model.status.paused }, set: { model.setPaused($0) }))
                    .labelsHidden().toggleStyle(.switch).controlSize(.mini)
            }
            CardDivider()
            Row {
                VStack(alignment: .leading, spacing: 1) {
                    Label("Performance lock", systemImage: "lock")
                    Text("No downloads, cleanups or changes during a set").font(.caption2).foregroundStyle(.secondary)
                }
            } trailing: {
                Toggle("", isOn: Binding(get: { model.status.performanceLock }, set: { model.setPerformanceLock($0) }))
                    .labelsHidden().toggleStyle(.switch).controlSize(.mini)
            }
        }
    }

    // MARK: transfers

    private var transfersTab: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionHeader("Transfers")
            let rows = model.status.transfers
            if rows.isEmpty {
                Card {
                    Text("No transfers. Audio is only exchanged for playlists where you turned it on.")
                        .font(.caption).foregroundStyle(.secondary)
                        .padding(.horizontal, 12).padding(.vertical, 6)
                }
            } else {
                Card {
                    ForEach(Array(rows.prefix(8).enumerated()), id: \.element.id) { i, t in
                        if i > 0 { CardDivider() }
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Image(systemName: t.direction == "upload" ? "arrow.up" : "arrow.down").foregroundStyle(.secondary)
                                Text(t.title).lineLimit(1)
                                Spacer()
                                Text(stateLabel(t)).font(.caption).foregroundStyle(t.state == "failed" ? Color.red : Color.secondary)
                            }
                            if t.state == "active" {
                                ProgressView(value: t.fraction)
                            }
                            if let e = t.error, t.state != "completed" {
                                Text(e).font(.caption2).foregroundStyle(.secondary).lineLimit(2)
                            }
                        }
                        .padding(.horizontal, 12).padding(.vertical, 6)
                    }
                }
            }
            let missing = model.status.report.playlists.reduce(0) { $0 + $1.missing.count }
            if missing > 0 {
                Text("\(missing) track\(missing == 1 ? " is" : "s are") not playable on this Mac yet. Open a playlist to download or locate them.")
                    .font(.caption).foregroundStyle(.secondary).padding(.horizontal, 4)
            }
        }
    }

    private func stateLabel(_ t: TransferRow) -> String {
        switch t.state {
        case "active": return t.bytesTotal > 0 ? "\(Format.size(t.bytesDone)) of \(Format.size(t.bytesTotal))" : "In progress"
        case "completed": return "Done"
        case "paused": return "Paused"
        case "failed": return "Failed"
        default: return t.state.capitalized
        }
    }

    // MARK: djay

    private var djayTab: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionHeader("djay")
            Card {
                Row {
                    Label(model.status.djayRunning ? "djay is open" : "djay is closed", systemImage: "hifispeaker")
                } trailing: {
                    if let v = model.status.djayVersion { Text(v).foregroundStyle(.secondary) }
                }
                CardDivider()
                Row {
                    Label("Writing into djay", systemImage: "square.and.pencil")
                } trailing: {
                    Text(model.status.writesEnabled ? (model.status.writeMode == "experimental" ? "On (experimental)" : "On") : "Off")
                        .foregroundStyle(.secondary)
                }
                if let r = model.status.writeBlockReason ?? model.status.libraryError {
                    Text(r).font(.caption).foregroundStyle(.secondary)
                        .padding(.horizontal, 12).padding(.bottom, 6)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if model.status.writesEnabled {
                Button {
                    model.syncAndRelaunchDjay()
                } label: {
                    Label("Sync & Relaunch djay…", systemImage: "arrow.clockwise")
                        .frame(maxWidth: .infinity)
                }
                .disabled(model.relaunchProgress != nil || !model.status.djayRunning)
                .help("Asks djay to quit normally, applies waiting changes, then reopens djay.")
            } else {
                Text("Shared playlists stay in sync on the server. Changes are applied to djay when writing is on (Settings › djay Library) and djay is closed.")
                    .font(.caption).foregroundStyle(.secondary).padding(.horizontal, 4)
            }
        }
    }

    // MARK: states

    private var agentDown: some View {
        Card {
            VStack(alignment: .leading, spacing: 6) {
                Text("The background agent isn't running").font(.callout.weight(.medium))
                Text("djaySync needs its helper to read your djay library and sync.").font(.caption).foregroundStyle(.secondary)
                Button("Start Agent") {
                    Task { model.agentReachable = await AgentLauncher.ensureRunning(); await model.refresh() }
                }
                .controlSize(.small)
            }
            .padding(.horizontal, 12).padding(.vertical, 6)
        }
    }

    private var setupPrompt: some View {
        Card {
            VStack(alignment: .leading, spacing: 6) {
                Text("Welcome to djaySync").font(.callout.weight(.medium))
                Text("Connect to your server to start sharing playlists.").font(.caption).foregroundStyle(.secondary)
                Button("Set Up…") { open("onboarding") }.controlSize(.small)
            }
            .padding(.horizontal, 12).padding(.vertical, 6)
        }
    }

    // MARK: footer

    private var footer: some View {
        HStack(spacing: 8) {
            Button {
                model.syncNow()
            } label: {
                Label("Sync Now", systemImage: "arrow.triangle.2.circlepath").frame(maxWidth: .infinity)
            }
            .disabled(model.busy || !model.agentReachable)
            .keyboardShortcut("r")
            Button {
                NSApp.activate(ignoringOtherApps: true)
                openSettings()
            } label: {
                Label("Settings", systemImage: "gearshape").frame(maxWidth: .infinity)
            }
            .keyboardShortcut(",")
            Menu {
                Button("Open djaySync Window") { open("library") }
                Button("Check for Updates…") {
                    NSApp.activate(ignoringOtherApps: true)
                    openSettings()
                    model.checkForUpdates()
                }
                Divider()
                Button("Quit djaySync (keep syncing in background)") { NSApp.terminate(nil) }
                Button("Stop Background Sync and Quit") { model.stopBackgroundSyncAndQuit() }
            } label: {
                Image(systemName: "power")
            }
            .menuIndicator(.hidden)
            .fixedSize()
            .accessibilityLabel("Quit options")
        }
        .controlSize(.large)
    }

    private func open(_ id: String) {
        NSApp.activate(ignoringOtherApps: true)
        openWindow(id: id)
    }
}
