# Test report

**Build:** release candidate 0.1.0, 2026-12-02. **Verdict: candidate awaiting real-djay verification — not production-ready.** No Mac with djay Pro 6 was available during development; every djay-specific claim below is marked accordingly.

## Environments actually used

| Where | What ran |
|---|---|
| Linux x86_64 container (Rust 1.97 → pinned 1.99.1) | All Rust tests, clippy, benchmarks, Docker build (amd64), compose deployment, web UI in headless Chromium (light/dark) |
| GitHub Actions `ubuntu-24.04` | Docker build + smoke test, multi-arch (amd64 + arm64) push to GHCR with SBOM and provenance |
| GitHub Actions `macos-15` (Apple silicon runner) | Rust tests (adapter, platform, sync engine, two-device e2e), `swift test`, `scripts/build-macos.sh` → universal ad-hoc-signed DMG |
| GitHub Actions `windows-latest` | Core crate tests (write-pipeline tests are Unix-only: no Windows writer) |

Not used: any real djay installation, any real music library, a physical Mac (UI not interacted with by a person; VoiceOver/keyboard/sleep-wake not exercised), Intel Mac runtime, a real NAS or Cloudflare Tunnel.

## Automated tests

| Suite | Count | Result |
|---|---|---|
| Core: sequencing, diff, conflict rules (property tests: 512 cases × 2 incl. two-client random interleavings) | 9 | pass |
| Protocol | 2 | pass |
| TSAF codec vs 14 published djay 5 records (byte-exact round trip), 2 000-case fuzz/mutation/round-trip properties; CI runs 20 000 | 7 + 9 unit | pass |
| Write pipeline on synthetic libraries (13 safety scenarios, see DB_ADAPTER.md) | 13 | pass |
| Server API over HTTP (collaboration, ACL/IDOR, sessions, rate limits, media resume across restart, ranges, revocation, WSS, admin settings/users/exposure) | 8 + 5 unit | pass |
| Media (hash cache, matching incl. remix safety, placement, quotas) | 6 | pass |
| Platform (paths, volume disconnect) | 2 | pass |
| Sync engine unit | 2 | pass |
| **Two-device end-to-end** (real server, two synthetic libraries, different layouts) | 2 | pass |
| Swift model tests | 2 | pass (macOS CI) |

## Required scenarios

| Scenario | Result |
|---|---|
| Share one of many playlists; only it and minimal descriptors leave the device | **Pass** (e2e asserts no paths/private names in server state) |
| Bob accepts invite; native playlist created, nothing else modified | **Pass on synthetic library**; real djay: **unverified** (writes disabled) |
| Offline concurrent adds converge | **Pass** (property tests + e2e) |
| Add/reorder/delete/rename/repeat track | **Pass** (sequencer + e2e); djay duplicate-entry semantics **unverified** |
| Concurrent remove/move, rename, duplicate requests | **Pass** |
| Existing local track in a different folder reused | **Pass** (e2e: matched by SHA-256, Bob's own record used) |
| Missing authorised track: resumable download + placement | **Pass**; registration into djay **not implemented** — entry stays "missing" until the user adds the file to djay, then auto-matches (**pass** in e2e) |
| Same-title different remix never auto-matched | **Pass** |
| djay open for hours: reads OK, writes queued, no quit | **Pass** (e2e "waiting for djay"); real process detection **unverified on macOS** |
| djay relaunched during a write | **Pass** (abort + no change at every probe point) |
| Crash before/after commit | **Pass** (journal recovery: aborted / verified / uncertain-blocks-writes) |
| WAL, lock, corruption, unsupported structure | **Pass** (WAL snapshot; not-SQLite; foreign schema; symlink refused) |
| Backup volume full | **Pass** (write refused, no change) |
| Private playlists/history untouched | **Pass** (digest of all unrelated tables) |
| Cache quota / destination full | **Pass** (reservation refused, unit) |
| External disk removed | **Pass** (volume check, unit); real macOS volume behaviour **unverified** |
| NAS restart mid-upload | **Pass** (verified chunks kept) |
| Sender offline after upload | **Pass** |
| Revoked collaborator by asset/upload ID | **Pass** (404) |
| WSS drop / 413 / 429 / 5xx | Client handles typed errors with jittered backoff (**unit-level**); WSS reconnect **not tested end-to-end** |
| Server offline during a gig | **Pass** (local edits queued; djay unaffected) |
| Fresh install / logout / uninstall | Logout/session revocation **pass**; install/uninstall on a Mac **unverified** |
| Upgrade with queued ops | Outbox survives restart (**pass**); server refuses downgrade (**implemented**, not tested) |
| 10k tracks / 100k rows | 30 k-row synthetic read **pass**; 100 k rows **not run** |
| Real two-device test with djay Pro 6 | **Not run — blocker** |

## Measurements (measured, Linux x86_64, release build)

| Measure | Value |
|---|---|
| Agent idle (unconfigured) over 60 s | 0.0 % CPU, 6 MB RSS |
| Server idle over 60 s | 0.0 % CPU, 8 MB RSS |
| Snapshot + read of synthetic library: 10 000 tracks, 101 playlists, 30 101 rows, 12 MB | 80 ms snapshot, 111 ms parse |
| Two-device e2e (share, invite, download, 3 edit rounds, outage) | ~1.7 s total (debug build) |
| Server image | 46 MB (amd64) |
| Binaries | agent 8.0 MB, server 6.3 MB (stripped) |

Apple-silicon idle CPU/RSS of the configured agent and UI launch time: **not measured** (needs a Mac).

## Artifacts

- Server image: `ghcr.io/palermostest25/djaysync-server:latest` (linux/amd64 + linux/arm64, SBOM, signed provenance), plus `:<branch>` and `:sha-<commit>` tags.
- macOS: `djaySync-0.1.0-universal-unsigned.dmg` + `.sha256` as the `djaySync-macos` artifact of each CI run (ad-hoc signed; no Developer ID available).

## Release acceptance checklist

| Item | Status |
|---|---|
| Server builds, deploys from GHCR, healthy, web UI works | pass |
| Multi-user isolation, invitations, sessions | pass |
| Two-way sync, conflicts, offline, recovery (server side + engine) | pass |
| Storage policy (quotas, reservations, volume checks, safe placement) | pass (unit/e2e) |
| macOS app compiles, tests, packages | pass (CI) |
| App UI exercised by a person (light/dark, small window, keyboard, VoiceOver, sleep/wake) | **unverified** — no screenshots of the Mac UI exist yet (offscreen rendering under `swift test` crashed and was removed) |
| Native create/add/reorder/remove/rename in **real djay 6** | **unverified — blocker** |
| Media registration into djay | **not implemented — blocker for automatic downloads into djay** |
| Developer ID signing + notarisation | **blocked** (no credentials) |
| Apple silicon and Intel runtime | **unverified** |
| Cloudflare Tunnel deployment | **unverified** (compose config validated; cloudflared flags verified against 2026.11.2) |

## Remaining blockers

1. Validate djay Pro 6 on a disposable library (procedure in COMPATIBILITY.md) and add registry entries.
2. Find an app-supported way to register new local files, or document manual import as the supported path.
3. Developer ID signing/notarisation credentials.
4. Hands-on UI review on a Mac, including accessibility.
