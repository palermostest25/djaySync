import AppKit
import SwiftUI

/// Optional main window: shared playlists in detail, your djay playlists,
/// transfers. Editing happens in djay; this window shows and manages sharing.
struct LibraryWindow: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.openWindow) private var openWindow
    @State private var selection: Selection? = .mine

    enum Selection: Hashable {
        case shared(String)
        case mine
        case transfers
    }

    var body: some View {
        NavigationSplitView {
            List(selection: $selection) {
                Section("Shared Playlists") {
                    ForEach(model.status.report.playlists) { p in
                        HStack {
                            Label(p.name.isEmpty ? "Untitled" : p.name, systemImage: "music.note.list")
                            Spacer()
                            StatusDot(kind: p.status.kind)
                        }
                        .tag(Selection.shared(p.playlistId))
                    }
                }
                Section("djay") {
                    Label("My Playlists", systemImage: "music.note.house").tag(Selection.mine)
                    Label("Transfers", systemImage: "arrow.up.arrow.down.circle").tag(Selection.transfers)
                }
            }
            .navigationSplitViewColumnWidth(min: 190, ideal: 220)
        } detail: {
            switch selection {
            case .shared(let id): SharedPlaylistDetail(playlistId: id).id(id)
            case .transfers: TransfersList()
            default: MyPlaylists()
            }
        }
        .toolbar {
            ToolbarItemGroup {
                Button { openWindow(id: "share") } label: { Label("Share", systemImage: "square.and.arrow.up") }
                Button { openWindow(id: "join") } label: { Label("Join", systemImage: "person.badge.plus") }
                Button { model.syncNow() } label: { Label("Sync Now", systemImage: "arrow.triangle.2.circlepath") }
                    .disabled(model.busy)
            }
        }
        .safeAreaInset(edge: .bottom) { statusBar }
        .frame(minWidth: 720, minHeight: 460)
        .task { await model.loadNativePlaylists() }
    }

    private var statusBar: some View {
        HStack(spacing: 8) {
            let c = model.connectionLabel
            StatusDot(kind: c.1)
            Text(c.0)
            Text("·").foregroundStyle(.tertiary)
            Text("Last sync \(Format.relative(model.status.lastSync))").foregroundStyle(.secondary)
            if let b = model.banner {
                Text("·").foregroundStyle(.tertiary)
                Text(b).foregroundStyle(.orange).lineLimit(1)
            }
            Spacer()
        }
        .font(.caption)
        .padding(.horizontal, 12)
        .padding(.vertical, 5)
        .background(.bar)
    }
}

struct SharedPlaylistDetail: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.openWindow) private var openWindow
    let playlistId: String
    @State private var detail: SharedDetail?
    @State private var error: String?
    @State private var showActivity = false
    @State private var confirmDelete = false

    private var report: PlaylistReport? { model.status.report.playlists.first { $0.playlistId == playlistId } }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let d = detail {
                header(d)
                if let r = report, r.status.kind != .good {
                    Banner(text: explanation(r), action: r.missing.contains(where: \.assetAvailable) && r.canDownload ? ("Download", download) : nil)
                        .padding(.horizontal, 16).padding(.bottom, 8)
                }
                Table(d.entries) {
                    TableColumn("Title", value: \.title)
                    TableColumn("Artist", value: \.artist)
                    TableColumn("Time") { e in Text(Format.duration(ms: e.durationMs)).monospacedDigit().foregroundStyle(.secondary) }
                        .width(50)
                    TableColumn("On this Mac") { e in
                        if e.availableLocally {
                            Image(systemName: "checkmark.circle.fill").foregroundStyle(.green).accessibilityLabel("Available")
                        } else {
                            Label(e.audioShared ? "Downloadable" : "Missing", systemImage: e.audioShared ? "arrow.down.circle" : "questionmark.circle")
                                .foregroundStyle(.secondary)
                        }
                    }
                    .width(120)
                    TableColumn("Added by") { e in Text(e.addedBy ?? "").foregroundStyle(.secondary) }
                        .width(90)
                }
            } else if let error {
                ContentUnavailableView("Couldn't load this playlist", systemImage: "exclamationmark.triangle", description: Text(error))
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: report?.revision) { await load() }
        .alert("Delete this shared playlist for everyone?", isPresented: $confirmDelete) {
            Button("Cancel", role: .cancel) {}
            Button("Delete for Everyone", role: .destructive) {
                model.run { try await model.agent.send("delete_shared", ["playlist_id": playlistId, "confirm": true]) }
            }
        } message: {
            Text("Members keep their copy in djay and any downloaded files, but it stops syncing. Your playlist in djay is kept.")
        }
    }

    private func header(_ d: SharedDetail) -> some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 3) {
                Text(d.name).font(.title2.weight(.semibold))
                HStack(spacing: 6) {
                    if let r = report { StatusDot(kind: r.status.kind); Text(r.status.label) }
                    Text("·").foregroundStyle(.tertiary)
                    Text("\(d.entries.count) tracks")
                    Text("·").foregroundStyle(.tertiary)
                    Text(d.role.capitalized)
                    if let m = d.members {
                        Text("·").foregroundStyle(.tertiary)
                        Text(m.map(\.username).joined(separator: ", ")).lineLimit(1)
                    }
                }
                .font(.callout).foregroundStyle(.secondary)
            }
            Spacer()
            if d.role == "owner" {
                Button("Invite…") { openWindow(id: "share") }
            }
            Button { showActivity.toggle() } label: { Label("Activity", systemImage: "clock") }
                .popover(isPresented: $showActivity, arrowEdge: .bottom) { activity(d) }
            Menu {
                if d.role == "owner" {
                    Button("Delete for Everyone…", role: .destructive) { confirmDelete = true }
                } else {
                    Button("Leave Playlist") { model.run { try await model.agent.send("leave", ["playlist_id": playlistId]) } }
                }
                Button("Stop Syncing on This Mac") { model.run { try await model.agent.send("detach", ["playlist_id": playlistId]) } }
            } label: {
                Image(systemName: "ellipsis.circle")
            }
            .menuIndicator(.hidden)
            .fixedSize()
            .accessibilityLabel("More")
        }
        .padding(16)
    }

    private func activity(_ d: SharedDetail) -> some View {
        List(d.activity) { a in
            VStack(alignment: .leading, spacing: 2) {
                Text(a.summary)
                Text([a.by, a.at.hasPrefix("@") ? nil : a.at].compactMap { $0 }.joined(separator: " · "))
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .overlay { if d.activity.isEmpty { Text("No activity yet").foregroundStyle(.secondary) } }
        .frame(width: 320, height: 360)
    }

    private func explanation(_ r: PlaylistReport) -> String {
        switch r.status.state {
        case "missing_files":
            return "\(r.missing.count) track\(r.missing.count == 1 ? " isn't" : "s aren't") in your djay library yet, so \(r.missing.count == 1 ? "it's" : "they're") not in your djay playlist."
        case "waiting_for_djay": return "Changes will appear in djay after you quit it (or use Sync & Relaunch djay)."
        case "metadata_synced": return r.status.reason ?? "This playlist is synced, but djaySync can't write it into this djay version yet."
        case "offline": return "You're offline. Your changes are saved and will be sent when the server is reachable."
        default: return r.status.reason ?? "This playlist needs attention."
        }
    }

    private func load() async {
        do {
            detail = try await model.agent.call("shared_detail", ["playlist_id": playlistId])
            error = nil
        } catch { self.error = error.localizedDescription }
    }

    private func download() {
        model.run { try await model.agent.send("download_missing", ["playlist_id": playlistId], timeout: 3600) }
    }
}

struct MyPlaylists: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.openWindow) private var openWindow
    @State private var search = ""

    var filtered: [NativePlaylist] {
        search.isEmpty ? model.nativePlaylists : model.nativePlaylists.filter { $0.name.localizedCaseInsensitiveContains(search) }
    }

    var body: some View {
        Table(filtered) {
            TableColumn("Playlist") { p in
                HStack {
                    Text(p.name)
                    if p.sharedPlaylistId != nil {
                        Image(systemName: "person.2.fill").foregroundStyle(.secondary).help("Shared").accessibilityLabel("Shared")
                    }
                }
            }
            TableColumn("Tracks") { p in Text("\(p.count)").monospacedDigit().foregroundStyle(.secondary) }.width(60)
            TableColumn("") { p in
                if p.sharedPlaylistId == nil {
                    Button("Share…") {
                        model.shareTarget = p.uuid
                        openWindow(id: "share")
                    }
                    .disabled(!p.shareable)
                    .help(p.reason ?? "Share this playlist")
                }
            }
            .width(90)
        }
        .searchable(text: $search, prompt: "Search playlists")
        .overlay {
            if model.nativePlaylists.isEmpty {
                ContentUnavailableView("No playlists", systemImage: "music.note.list", description: Text(model.status.libraryError ?? "Your djay playlists appear here. Only the ones you share leave this Mac."))
            }
        }
        .navigationTitle("My Playlists")
        .task { await model.loadNativePlaylists() }
    }
}

struct TransfersList: View {
    @EnvironmentObject var model: AppModel
    var body: some View {
        Table(model.status.transfers) {
            TableColumn("File", value: \.title)
            TableColumn("Direction") { t in Text(t.direction == "upload" ? "Upload" : "Download").foregroundStyle(.secondary) }.width(80)
            TableColumn("Progress") { t in
                if t.state == "active" { ProgressView(value: t.fraction) } else { Text(t.state.capitalized).foregroundStyle(.secondary) }
            }
            .width(120)
            TableColumn("Details") { t in Text(t.error ?? (t.bytesTotal > 0 ? Format.size(t.bytesTotal) : "")).foregroundStyle(.secondary).lineLimit(1) }
        }
        .overlay {
            if model.status.transfers.isEmpty {
                ContentUnavailableView("No transfers", systemImage: "arrow.up.arrow.down.circle", description: Text("Audio is only exchanged for playlists where you turned it on."))
            }
        }
        .navigationTitle("Transfers")
    }
}
