import Foundation

// Codable mirrors of the agent's IPC JSON (snake_case keys are converted).

struct AgentStatus: Decodable, Equatable {
    var serverUrl: String?
    var signedIn: Bool
    var username: String?
    var online: Bool
    var lastSyncUnix: Double?
    var syncing: Bool
    var paused: Bool
    var performanceLock: Bool
    var djayRunning: Bool
    var libraryPath: String?
    var djayVersion: String?
    var compatStatus: String?
    var compatReasons: [String]
    var writesEnabled: Bool
    var writeBlockReason: String?
    var pendingOps: Int
    var report: CycleReport
    var transfers: [TransferRow]
    var libraryError: String?
    var needsAttention: Bool
    var notice: String? = nil
    var writing: Bool? = nil
    var writeMode: String? = nil
    var version: String? = nil
    var updateAvailable: String? = nil

    static let empty = AgentStatus(
        serverUrl: nil, signedIn: false, username: nil, online: false, lastSyncUnix: nil, syncing: false,
        paused: false, performanceLock: false, djayRunning: false, libraryPath: nil, djayVersion: nil,
        compatStatus: nil, compatReasons: [], writesEnabled: false, writeBlockReason: nil, pendingOps: 0,
        report: CycleReport(online: false, signedIn: false, playlists: [], errors: []), transfers: [],
        libraryError: nil, needsAttention: false)

    var lastSync: Date? { lastSyncUnix.map { Date(timeIntervalSince1970: $0) } }
}

struct CycleReport: Decodable, Equatable {
    var online: Bool
    var signedIn: Bool
    var playlists: [PlaylistReport]
    var errors: [String]
}

struct PlaylistStatus: Decodable, Equatable {
    var state: String
    var count: Int?
    var reason: String?

    /// User-facing status text (docs/PROTOCOL.md "Status semantics").
    var label: String {
        switch state {
        case "up_to_date": return "Up to date"
        case "missing_files": return count == 1 ? "1 missing file" : "\(count ?? 0) missing files"
        case "waiting_for_djay": return "Waiting for djay to close"
        case "metadata_synced": return "Metadata synced"
        case "offline": return "Offline — local changes saved"
        default: return "Needs attention"
        }
    }

    var kind: StatusKind {
        switch state {
        case "up_to_date": return .good
        case "missing_files", "waiting_for_djay", "metadata_synced", "offline": return .pending
        default: return .attention
        }
    }
}

enum StatusKind { case good, pending, attention }

struct MissingTrack: Decodable, Equatable, Identifiable {
    var trackId: String
    var title: String
    var artist: String
    var assetAvailable: Bool
    var suggestions: [String]
    var id: String { trackId }
}

struct PlaylistReport: Decodable, Equatable, Identifiable {
    var playlistId: String
    var name: String
    var role: String
    var revision: Int
    var nativeUuid: String?
    var pendingOps: Int
    var entryCount: Int
    var status: PlaylistStatus
    var missing: [MissingTrack]
    var mediaSharing: Bool
    var canDownload: Bool
    var canUpload: Bool
    var mediaPolicy: String
    var uploadConsent: Bool
    var id: String { playlistId }
}

struct TransferRow: Decodable, Equatable, Identifiable {
    var id: String
    var playlistId: String
    var direction: String
    var state: String
    var title: String
    var bytesTotal: Int64
    var bytesDone: Int64
    var error: String?

    var fraction: Double { bytesTotal > 0 ? min(1, Double(bytesDone) / Double(bytesTotal)) : 0 }
}

struct NativePlaylist: Decodable, Equatable, Identifiable {
    var uuid: String
    var name: String
    var count: Int
    var shareable: Bool
    var reason: String?
    var sharedPlaylistId: String?
    var id: String { uuid }
}

struct SharePreview: Decodable {
    struct Track: Decodable, Identifiable {
        var title: String
        var artist: String
        var durationSecs: Double?
        var localFile: Bool
        var streaming: String?
        var id: String { "\(artist)|\(title)|\(durationSecs ?? 0)" }
    }
    var name: String
    var count: Int
    var tracks: [Track]
    var sharedFields: [String]
    var neverShared: [String]
}

struct UpdateInfo: Decodable {
    var current: String
    var latest: String?
    var available: Bool
    var notes: String?
    var assetName: String?
    var size: UInt64?
    var unsupported: String?
}

struct PlaylistSummary: Decodable {
    var playlistId: String
    var name: String
    var revision: Int
    var role: String
    var owner: String
    var memberCount: Int
    var entryCount: Int
    var mediaSharing: Bool
}

struct InviteCreated: Decodable {
    var inviteId: String
    var code: String
    var expiresAt: String
    var serverUrl: String
    var deepLink: String
}

struct ParsedInvite: Decodable {
    var serverUrl: String?
    var code: String
}

struct InvitePreview: Decodable {
    var playlistName: String
    var invitedBy: String
    var role: String
    var canDownload: Bool
    var serverUrl: String
    var expiresAt: String
}

struct ServerInfo: Decodable {
    var protocolVersion: Int
    var serverVersion: String
    var publicUrl: String
    var mediaEnabled: Bool
    var registration: String
}

struct Member: Decodable, Identifiable {
    var accountId: String
    var username: String
    var role: String
    var canUpload: Bool
    var canDownload: Bool
    var joinedAt: String
    var id: String { accountId }
}

struct SharedDetail: Decodable {
    struct Entry: Decodable, Identifiable {
        var entryId: String
        var title: String
        var artist: String
        var durationMs: Int?
        var availableLocally: Bool
        var audioShared: Bool
        var addedBy: String?
        var id: String { entryId }
    }
    struct ActivityItem: Decodable, Identifiable {
        var summary: String
        var at: String
        var revision: Int?
        var by: String?
        var id: String { "\(revision ?? 0)-\(at)-\(summary)" }
    }
    var name: String
    var revision: Int
    var role: String
    var entries: [Entry]
    var members: [Member]?
    var activity: [ActivityItem]
    var mediaPolicy: String
    var uploadConsent: Bool
}

/// Agent settings (the full object round-trips through settings_get/set).
struct AgentSettings: Codable, Equatable {
    var serverUrl: String?
    var libraryDb: String?
    var musicDest: String?
    var musicDestVolume: VolumeRef?
    var cacheDir: String?
    var backupDir: String?
    var scanRoots: [String]
    var cacheQuotaBytes: UInt64
    var musicQuotaBytes: UInt64
    var minFreeReserveBytes: UInt64
    var backupRetention: Int
    var writeConsent: Bool
    var experimentalWrites: Bool
    var paused: Bool
    var performanceLock: Bool
    var syncIntervalSecs: UInt64

    struct VolumeRef: Codable, Equatable {
        var mountPoint: String
        var isRoot: Bool
    }
}

struct StorageReport: Decodable {
    struct Volume: Decodable {
        var path: String
        var freeBytes: UInt64?
        var usedBytes: UInt64
    }
    var cache: Volume
    var cacheQuotaBytes: UInt64
    var musicDest: Volume?
    var musicDestState: String?
    var managedMusicBytes: UInt64
    var musicQuotaBytes: UInt64
    var backups: Volume
    var backupRetention: Int
    var minFreeReserveBytes: UInt64
}

struct BackupManifest: Decodable, Identifiable {
    var id: String
    var createdAtUnix: Double
    var file: String
    var sizeBytes: UInt64
    var reason: String
}

struct LibraryCandidate: Decodable, Identifiable {
    var dbPath: String
    var exists: Bool
    var sizeBytes: UInt64?
    var hasWal: Bool
    var id: String { dbPath }
}

struct AppInstall: Decodable {
    var bundlePath: String
    var version: String?
    var build: String?
}

struct Discovery: Decodable {
    var libraries: [LibraryCandidate]
    var apps: [AppInstall]
}

enum Format {
    static let bytes: ByteCountFormatter = {
        let f = ByteCountFormatter()
        f.countStyle = .file
        return f
    }()

    static func size(_ n: UInt64) -> String { bytes.string(fromByteCount: Int64(clamping: n)) }
    static func size(_ n: Int64) -> String { bytes.string(fromByteCount: n) }

    static func relative(_ d: Date?) -> String {
        guard let d else { return "Never" }
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .short
        return f.localizedString(for: d, relativeTo: Date())
    }

    static func duration(ms: Int?) -> String {
        guard let ms, ms > 0 else { return "" }
        let s = ms / 1000
        return String(format: "%d:%02d", s / 60, s % 60)
    }
}
