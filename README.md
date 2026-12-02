# djaySync

Share a djay playlist with a friend and both keep editing it **in djay**. djaySync is a small menu bar app for macOS plus a self-hosted server on your NAS. Only the playlists you choose are shared, there is no subscription, no vendor cloud and no telemetry, and DJing keeps working when the server is offline.

> **Status: test builds.** Writing into djay's library is **on (experimental)**: changes are applied only while djay is closed, after a verified backup, and are checked after writing. The djay 6 format hasn't been confirmed against a real installation yet — test on a library you can afford to restore. See [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).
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

TrueNAS SCALE: *Apps → Discover Apps → ⋮ → Install via YAML*, paste [`deploy/compose.yaml`](deploy/compose.yaml), change the lines marked `← CHANGE` (address, storage folder, port), save. Other Docker hosts: save the file as `compose.yaml` and run `docker compose up -d`.

Open `http://<nas>:8080`, enter the setup code from the app's log (TrueNAS: *Apps → djaysync → Logs*) and create your administrator. All server settings are on that page. Details and remote access: [docs/NAS_SETUP.md](docs/NAS_SETUP.md).

### 2. The app

Download the latest build from [Releases](https://github.com/palermostest25/djaySync/releases):

- **Mac**: open the DMG, drag djaySync to Applications, right-click → Open the first time (test builds aren't notarised). It lives in the menu bar.
- **Windows**: unzip and run `djaySync.exe`. It lives in the notification area (tray). See [apps/windows/README.md](apps/windows/README.md).

Then: server address (e.g. `http://truenas:8080`) → sign in → djay library is found automatically. Later updates: *Check for Updates* in the menu / tray.

### 3. Share

Menu bar icon → **+** → *Share a Playlist…* → pick a playlist → *Create Invitation* → send the link. Your friend opens the link, creates an account, and the playlist appears in their djaySync (and, on validated djay versions, in djay after the next safe sync).

## What leaves your Mac

Only for playlists you share: title, artist, album, duration, ISRC, a SHA-256 fingerprint and size of local files, streaming provider track IDs, and the order of entries. Never: file paths, other playlists, history, cues/grids/ratings, or your library. Audio files are only uploaded if you turn on audio sharing for that playlist.

## Documentation

| | |
|---|---|
| [docs/NAS_SETUP.md](docs/NAS_SETUP.md) | Docker / TrueNAS, Cloudflare Tunnel, web UI, backups, upgrades |
| [docs/MAC_SETUP.md](docs/MAC_SETUP.md) | Building, signing, installing, uninstalling the Mac app |
| [apps/windows/README.md](apps/windows/README.md) | The Windows tray app |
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
scripts/build-macos.sh        # on a Mac: djaySync.app + DMG + update zip
```

**Publishing an update:** bump `version` in `Cargo.toml` and push to the default branch. The Release workflow builds the Mac and Windows apps, publishes them with `SHA256SUMS`, and installed apps offer it under *Check for Updates*.

Licensed under the MIT license ([LICENSE](LICENSE)); see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
