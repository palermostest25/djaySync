# djaySync

Share a djay playlist with a friend and both keep editing it **in djay**. djaySync is a small menu bar app for macOS plus a self-hosted server on your NAS. Only the playlists you choose are shared, there is no subscription, no vendor cloud and no telemetry, and DJing keeps working when the server is offline.

> **Status: release candidate awaiting real-djay verification.** Everything below the djay database has been built and tested (server, sync engine, transfers, web UI, Mac app build). Writing changes into djay's own library is implemented behind safety gates but **switched off for every djay version** until it has been validated against a real djay Pro 6 installation. Until then djaySync shares and syncs playlists, and shows friends' changes in the app, but does not change djay. See [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) and [docs/TEST_REPORT.md](docs/TEST_REPORT.md).
>
> djaySync is an independent project. It is not affiliated with or endorsed by Algoriddim.

## How it fits together

```
 Your Mac                                         Friend's Mac
 djay Pro ── djaySync (menu bar + helper)          djay Pro ── djaySync
                     │  HTTPS / WSS                              │
                     └──────────► Cloudflare Tunnel ◄────────────┘
                                        │
                              NAS: djaysync-server (Docker)
                              playlists · invitations · shared audio
```

- **Mac app** (`apps/macos`): menu bar panel, Settings, share/join, transfers. Bundles a Rust background helper that reads djay's library through a private snapshot and syncs with the server.
- **Server** (`crates/server`): one container from `ghcr.io/palermostest25/djaysync-server`. Orders changes per playlist, handles invitations, stores shared audio, and has a web page for its settings.

## Five-minute setup

### 1. Server on the NAS

```bash
mkdir -p djaysync && cd djaysync
curl -fsSLO https://raw.githubusercontent.com/palermostest25/djaySync/HEAD/deploy/docker-compose.yml
curl -fsSL -o .env https://raw.githubusercontent.com/palermostest25/djaySync/HEAD/deploy/.env.example
```

Edit `.env`: set `DJAYSYNC_PUBLIC_URL` and the four folders, then:

```bash
docker compose up -d
```

```bash
docker exec djaysync djaysync-server admin bootstrap-token
```

Open `http://<nas-address>:8080`, paste the token, and create your administrator. All server settings are on that page. Remote access goes through a Cloudflare Tunnel — see [docs/NAS_SETUP.md](docs/NAS_SETUP.md).

### 2. The Mac app

Build it (until signed releases are published) with [docs/MAC_SETUP.md](docs/MAC_SETUP.md), open `djaySync.app`, and follow the welcome window: server address → sign in → djay library → where shared tracks go.

### 3. Share

Menu bar icon → **+** → *Share a Playlist…* → pick a playlist → *Create Invitation* → send the link. Your friend opens the link, creates an account, and the playlist appears in their djaySync (and, on validated djay versions, in djay after the next safe sync).

## What leaves your Mac

Only for playlists you share: title, artist, album, duration, ISRC, a SHA-256 fingerprint and size of local files, streaming provider track IDs, and the order of entries. Never: file paths, other playlists, history, cues/grids/ratings, or your library. Audio files are only uploaded if you turn on audio sharing for that playlist.

## Documentation

| | |
|---|---|
| [docs/NAS_SETUP.md](docs/NAS_SETUP.md) | Docker / TrueNAS, Cloudflare Tunnel, web UI, backups, upgrades |
| [docs/MAC_SETUP.md](docs/MAC_SETUP.md) | Building, signing, installing, uninstalling the Mac app |
| [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) | djay versions, what is verified, how to validate a build |
| [docs/DB_ADAPTER.md](docs/DB_ADAPTER.md) | How djay's library is read, and the write safety pipeline |
| [docs/PROTOCOL.md](docs/PROTOCOL.md) · [docs/openapi.yaml](docs/openapi.yaml) | Sync model, conflict rules, API |
| [docs/SECURITY.md](docs/SECURITY.md) | Threat model and security properties |
| [docs/RECOVERY.md](docs/RECOVERY.md) | Backups, restores, troubleshooting |
| [docs/TEST_REPORT.md](docs/TEST_REPORT.md) | What was tested, results, remaining blockers |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Engineering decisions |

## Development

```bash
scripts/bootstrap.sh          # toolchain check, tests
cargo test --workspace        # Rust tests (incl. two-device end-to-end)
scripts/build-macos.sh        # on a Mac: djaySync.app + DMG
```

Licensed under the MIT license ([LICENSE](LICENSE)); see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
