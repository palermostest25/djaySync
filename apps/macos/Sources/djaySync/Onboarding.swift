import AppKit
import SwiftUI

/// First-run setup: server → djay library → storage → background sync.
/// Every step after the server can be skipped; audio setup is optional.
struct OnboardingView: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.dismissWindow) private var dismissWindow
    @Environment(\.openWindow) private var openWindow
    @State private var step = 0
    @State private var url = ""
    @State private var username = ""
    @State private var password = ""
    @State private var info: ServerInfo?
    @State private var working = false
    @State private var error: String?

    private let titles = ["Welcome", "Server", "djay", "Storage", "Finish"]

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 6) {
                ForEach(titles.indices, id: \.self) { i in
                    Capsule().fill(i <= step ? Color.accentColor : Color.secondary.opacity(0.25)).frame(height: 4)
                }
            }
            .accessibilityLabel("Step \(step + 1) of \(titles.count): \(titles[step])")
            Group {
                switch step {
                case 0: welcome
                case 1: server
                case 2: library
                case 3: storage
                default: finish
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            if let error { Text(error).foregroundStyle(.red).font(.callout) }
            HStack {
                if step > 0 { Button("Back") { step -= 1; error = nil } }
                Spacer()
                primaryButton
            }
        }
        .padding(24)
        .frame(width: 520, height: 440)
        .onAppear { url = model.status.serverUrl ?? "" }
    }

    @ViewBuilder private var primaryButton: some View {
        switch step {
        case 1:
            if model.status.signedIn {
                Button("Continue") { step += 1 }.keyboardShortcut(.defaultAction)
            } else if info == nil {
                Button("Connect") { connect() }.keyboardShortcut(.defaultAction).disabled(url.isEmpty || working)
            } else {
                Button("Sign In") { signIn() }.keyboardShortcut(.defaultAction).disabled(username.isEmpty || password.isEmpty || working)
            }
        case 4:
            Button("Done") { dismissWindow(); model.syncNow() }.keyboardShortcut(.defaultAction)
        default:
            Button("Continue") { step += 1; error = nil }.keyboardShortcut(.defaultAction)
        }
    }

    private var welcome: some View {
        VStack(alignment: .leading, spacing: 12) {
            Image(systemName: "music.note.list").font(.system(size: 40)).foregroundStyle(Color.accentColor)
            Text("Share djay playlists with friends").font(.title2.weight(.semibold))
            Text("Pick a playlist, invite a friend, and both of you keep editing it in djay. djaySync lives in your menu bar and keeps it in step through your own server.")
                .foregroundStyle(.secondary)
            Text("Only the playlists you choose are shared. djaySync never changes djay while it's open, and everything keeps working offline.")
                .foregroundStyle(.secondary)
        }
    }

    private var server: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Connect to your server").font(.title2.weight(.semibold))
            if model.status.signedIn {
                Label("Signed in as \(model.status.username ?? "") on \(model.status.serverUrl ?? "")", systemImage: "checkmark.circle.fill")
            } else {
                TextField("https://djaysync.example.com", text: $url)
                    .textFieldStyle(.roundedBorder)
                    .disabled(info != nil)
                if let info {
                    Label("Connected to djaySync server \(info.serverVersion)", systemImage: "checkmark.circle").foregroundStyle(.secondary)
                    TextField("Username", text: $username).textFieldStyle(.roundedBorder)
                    SecureField("Password", text: $password).textFieldStyle(.roundedBorder)
                }
                Text("Got an invitation link instead? Close this and open the link — djaySync will set everything up from it.")
                    .font(.caption).foregroundStyle(.secondary)
                Button("Join with an Invitation…") { dismissWindow(); openWindow(id: "join") }.buttonStyle(.link)
            }
        }
    }

    private var library: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Your djay library").font(.title2.weight(.semibold))
            if let p = model.status.libraryPath {
                Label((p as NSString).abbreviatingWithTildeInPath, systemImage: "music.note.house").lineLimit(1).truncationMode(.middle)
                Text(model.status.writesEnabled
                     ? "This djay version is supported: shared playlists can be updated in djay while it's closed."
                     : (model.status.compatReasons.first ?? "djaySync can read and share your playlists. Writing friends' changes into djay is not yet available for this version."))
                    .foregroundStyle(.secondary)
            } else {
                Text(model.status.libraryError ?? "Looking for your djay library…").foregroundStyle(.secondary)
                Text("You can choose it later in Settings › djay Library.").font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private var storage: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Where should shared tracks go?").font(.title2.weight(.semibold))
            Text("If friends share audio files, djaySync saves them in a folder you choose — for example your music drive. You can skip this and share playlists only.")
                .foregroundStyle(.secondary)
            HStack {
                Text(model.settings?.musicDest.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? "Not chosen")
                    .foregroundStyle(model.settings?.musicDest == nil ? .secondary : .primary)
                    .lineLimit(1).truncationMode(.middle)
                Spacer()
                Button("Choose Folder…") {
                    let p = NSOpenPanel()
                    p.canChooseFiles = false
                    p.canChooseDirectories = true
                    p.canCreateDirectories = true
                    p.directoryURL = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Music")
                    if p.runModal() == .OK, let u = p.url { model.update { $0.musicDest = u.path } }
                }
            }
        }
        .task { await model.loadSettings() }
    }

    private var finish: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Keep in sync automatically").font(.title2.weight(.semibold))
            Toggle("Start djaySync's background sync when I log in", isOn: Binding(get: { model.loginItemEnabled }, set: { model.setLoginItem($0) }))
            Text("You can change this any time in Settings › General or System Settings › Login Items.")
                .font(.caption).foregroundStyle(.secondary)
            Text("djaySync lives in the menu bar. Click its icon to share a playlist, see sync status, or open Settings.")
                .foregroundStyle(.secondary)
        }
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
                step += 1
            } catch { self.error = error.localizedDescription }
        }
    }
}
