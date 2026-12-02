import XCTest
@testable import djaySync

final class ModelTests: XCTestCase {
    func testDecodesAgentStatus() throws {
        let json = """
        {"server_url":"https://x.example","signed_in":true,"username":"bob","online":true,"last_sync_unix":1700000000,
         "syncing":false,"paused":false,"performance_lock":false,"djay_running":true,"library_path":"/Users/b/Music/djay/x/MediaLibrary.db",
         "djay_version":"6.0","compat_status":"unverified","compat_reasons":["read-only"],"writes_enabled":false,
         "write_block_reason":"not validated","pending_ops":2,"library_error":null,"needs_attention":false,
         "report":{"online":true,"signed_in":true,"errors":[],"playlists":[{"playlist_id":"p1","name":"Set","role":"editor","revision":4,
           "native_uuid":null,"pending_ops":0,"entry_count":3,"status":{"state":"missing_files","count":1},
           "missing":[{"track_id":"t","title":"A","artist":"B","asset_available":true,"suggestions":[]}],
           "media_sharing":true,"can_download":true,"can_upload":false,"media_policy":"manual","upload_consent":false}]},
         "transfers":[{"id":"d","playlist_id":"p1","direction":"download","state":"active","title":"B – A","bytes_total":100,"bytes_done":50,"error":null}]}
        """
        let dec = JSONDecoder()
        dec.keyDecodingStrategy = .convertFromSnakeCase
        let s = try dec.decode(AgentStatus.self, from: Data(json.utf8))
        XCTAssertEqual(s.report.playlists.first?.status.label, "1 missing file")
        XCTAssertEqual(s.transfers.first?.fraction, 0.5)
        XCTAssertEqual(s.pendingOps, 2)
    }

    func testStatusLabelsNeverClaimUpToDateWhenWaiting() {
        XCTAssertEqual(PlaylistStatus(state: "waiting_for_djay").label, "Waiting for djay to close")
        XCTAssertEqual(PlaylistStatus(state: "waiting_for_djay").kind, .pending)
        XCTAssertEqual(PlaylistStatus(state: "needs_attention", reason: "x").kind, .attention)
    }
}
