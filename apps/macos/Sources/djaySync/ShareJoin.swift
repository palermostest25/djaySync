import AppKit
import SwiftUI

/// Share a djay playlist, then invite people.
struct ShareView: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.dismissWindow) private var dismissWindow
    @State private var selected: String?
    @State private var preview: SharePreview?
    @State private var audio = false
    @State private var shared: PlaylistSummary?
    @State private var role = "editor"
    @State private var allowDownload = true
    @State private var expiry = 72
    @State private var invite: InviteCreated?
    @State private var working = false
    @State private var error: String?
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if let shared {
                inviteStep(shared)
            } else {
                chooseStep
            }
            if let error { Text(error).foregroundStyle(.red).font(.callout) }
        }
        .padding(20)
        .frame(width: 460)
        .task {
            await model.loadNativePlaylists()
            if selected == nil { selected = model.shareTarget ?? model.nativePlaylists.first(where: { $0.shareable && $0.sharedPlaylistId == nil })?.uuid }
            model.shareTarget = nil
        }
        .onChange(of: selected) { _, new in
            preview = nil
            guard let new else { return }
            Task { preview = try? await model.agent.call("preview_share", ["native_uuid": new]) }
        }
    }

    private var chooseStep: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Share a Playlist").font(.title3.weight(.semibold))
            Picker("Playlist", selection: $selected) {
                Text("Choose…").tag(String?.none)
                ForEach(model.nativePlaylists.filter { $0.sharedPlaylistId == nil }) { p in
                    Text("\(p.name) (\(p.count))").tag(Optional(p.uuid)).disabled(!p.shareable)
                }
            }
            if let p = preview {
                GroupBox {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Shared: \(p.sharedFields.joined(separator: ", ")).").font(.caption)
                        Text("Never shared: \(p.neverShared.joined(separator: ", ")).").font(.caption).foregroundStyle(.secondary)
                        let local = p.tracks.filter(\.localFile).count
                        Text("\(p.count) tracks · \(local) local files · \(p.count - local) streaming or unavailable").font(.caption).foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            Toggle(isOn: $audio) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Also share audio files")
                    Text("Members can download your original files for this playlist from the server. Only share music you own or may distribute.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            HStack {
                Spacer()
                Button("Cancel") { dismissWindow() }
                Button("Share") { share() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(selected == nil || working || !model.status.signedIn)
            }
            if !model.status.signedIn {
                Text("Sign in to your server in Settings first.").font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func inviteStep(_ s: PlaylistSummary) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Label("“\(s.name)” is shared", systemImage: "checkmark.circle.fill").font(.title3.weight(.semibold)).foregroundStyle(.primary)
            if let invite {
                Text("Send this link to your friend. It works once and expires \(invite.expiresAt.prefix(10)).")
                    .foregroundStyle(.secondary)
                HStack {
                    Text(invite.deepLink).font(.system(.caption, design: .monospaced)).lineLimit(2).textSelection(.enabled)
                    Spacer()
                    Button(copied ? "Copied" : "Copy") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(invite.deepLink, forType: .string)
                        copied = true
                    }
                }
                .padding(8)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
                HStack { Spacer(); Button("Done") { dismissWindow() }.keyboardShortcut(.defaultAction) }
            } else {
                Form {
                    Picker("They can", selection: $role) {
                        Text("Edit the playlist").tag("editor")
                        Text("Only view it").tag("viewer")
                    }
                    if s.mediaSharing { Toggle("Download shared audio", isOn: $allowDownload) }
                    Picker("Link expires", selection: $expiry) {
                        Text("In 1 day").tag(24)
                        Text("In 3 days").tag(72)
                        Text("In 1 week").tag(168)
                    }
                }
                .formStyle(.grouped)
                HStack {
                    Button("Not Now") { dismissWindow() }
                    Spacer()
                    Button("Create Invitation") { createInvite(s) }.keyboardShortcut(.defaultAction).disabled(working)
                }
            }
        }
    }

    private func share() {
        guard let selected else { return }
        working = true
        error = nil
        Task {
            defer { working = false }
            do {
                shared = try await model.agent.call("share", ["native_uuid": selected, "media_sharing": audio])
                await model.refresh()
            } catch { self.error = error.localizedDescription }
        }
    }

    private func createInvite(_ s: PlaylistSummary) {
        working = true
        Task {
            defer { working = false }
            do {
                let req: [String: Any] = ["role": role, "can_download": s.mediaSharing && allowDownload, "can_upload": false, "expires_in_hours": expiry]
                invite = try await model.agent.call("invite", ["playlist_id": s.playlistId, "request": req])
            } catch { self.error = error.localizedDescription }
        }
    }
}

/// Join a shared playlist from a djaysync:// link or a pasted code.
struct JoinView: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.dismissWindow) private var dismissWindow
    @State private var text = ""
    @State private var parsed: ParsedInvite?
    @State private var preview: InvitePreview?
    @State private var username = ""
    @State private var password = ""
    @State private var working = false
    @State private var error: String?
    @State private var joined: PlaylistSummary?

    private var server: String? { parsed?.serverUrl ?? model.status.serverUrl }
    private var serverMatches: Bool { server != nil && server == model.status.serverUrl }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Join a Shared Playlist").font(.title3.weight(.semibold))
            if let joined {
                Label("You joined “\(joined.name)”", systemImage: "checkmark.circle.fill")
                Text(model.status.writesEnabled
                     ? "It appears in djay after the next safe sync (when djay is closed)."
                     : "It's synced in djaySync. This djay version is read-only for now, so it won't appear in djay yet.")
                    .foregroundStyle(.secondary)
                HStack { Spacer(); Button("Done") { dismissWindow() }.keyboardShortcut(.defaultAction) }
            } else if let p = preview, let server {
                GroupBox {
                    VStack(alignment: .leading, spacing: 4) {
                        LabeledContent("Playlist", value: p.playlistName)
                        LabeledContent("From", value: p.invitedBy)
                        LabeledContent("Access", value: p.role == "editor" ? "Can edit" : "Can view")
                        LabeledContent("Server", value: server)
                    }
                }
                if !serverMatches {
                    Text(model.status.serverUrl == nil
                         ? "djaySync will connect to this server."
                         : "This invitation is for a different server than the one you use (\(model.status.serverUrl ?? "")). Joining will switch servers.")
                        .font(.callout).foregroundStyle(.orange)
                }
                if serverMatches && model.status.signedIn {
                    HStack { Spacer(); Button("Cancel") { dismissWindow() }; Button("Join") { accept() }.keyboardShortcut(.defaultAction).disabled(working) }
                } else {
                    Form {
                        TextField("Choose a username", text: $username).textContentType(.username)
                        SecureField("Choose a password (10+ characters)", text: $password).textContentType(.newPassword)
                    }
                    .formStyle(.grouped)
                    Text("Already have an account on this server? Sign in from Settings › Server & Account, then open the link again.")
                        .font(.caption).foregroundStyle(.secondary)
                    HStack {
                        Spacer()
                        Button("Cancel") { dismissWindow() }
                        Button("Create Account & Join") { register() }
                            .keyboardShortcut(.defaultAction)
                            .disabled(username.count < 3 || password.count < 10 || working)
                    }
                }
            } else {
                TextField("Paste the invitation link or code", text: $text)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(check)
                HStack { Spacer(); Button("Cancel") { dismissWindow() }; Button("Continue") { check() }.keyboardShortcut(.defaultAction).disabled(text.isEmpty || working) }
            }
            if let error { Text(error).foregroundStyle(.red).font(.callout) }
        }
        .padding(20)
        .frame(width: 440)
        .onAppear {
            if let p = model.pendingInvite {
                text = p
                model.pendingInvite = nil
                check()
            }
        }
    }

    private func check() {
        working = true
        error = nil
        Task {
            defer { working = false }
            do {
                let p: ParsedInvite = try await model.agent.call("parse_invite", ["text": text])
                parsed = p
                guard let srv = p.serverUrl ?? model.status.serverUrl else {
                    error = "Connect to your server in Settings first, or paste the full invitation link."
                    return
                }
                // Unauthenticated preview: nothing is sent except the code.
                preview = try await model.agent.call("preview_invite", ["server_url": srv, "code": p.code])
            } catch { self.error = error.localizedDescription }
        }
    }

    private func ensureServer() async throws {
        guard let server, !serverMatches else { return }
        try await model.agent.send("connect", ["server_url": server])
        await model.refresh()
    }

    private func accept() {
        guard let code = parsed?.code else { return }
        working = true
        Task {
            defer { working = false }
            do {
                joined = try await model.agent.call("accept_invite", ["code": code])
                await model.refresh()
            } catch { self.error = error.localizedDescription }
        }
    }

    private func register() {
        guard let code = parsed?.code else { return }
        working = true
        Task {
            defer { working = false }
            do {
                try await ensureServer()
                try await model.agent.send("register", ["code": code, "username": username, "password": password, "device_name": Host.current().localizedName ?? "Mac"])
                password = ""
                try await model.agent.send("sync_now", timeout: 300)
                await model.refresh()
                if let p = model.status.report.playlists.first(where: { $0.name == preview?.playlistName }) {
                    joined = PlaylistSummary(playlistId: p.playlistId, name: p.name, revision: p.revision, role: p.role, owner: preview?.invitedBy ?? "", memberCount: 0, entryCount: p.entryCount, mediaSharing: p.mediaSharing)
                } else {
                    dismissWindow()
                }
            } catch { self.error = error.localizedDescription }
        }
    }
}
