# Mac app

djaySync is a menu bar app (no Dock icon) for macOS 14 Sonoma or later. It bundles `djaysync-agent`, a small background helper that reads djay's library and talks to your server.

## Build

Requirements: Xcode 15+ (or the Command Line Tools with Swift 5.9+) and Rust (`rustup`).

```bash
scripts/build-macos.sh
```

Produces `dist/djaySync.app` and `dist/djaySync-<version>-universal-unsigned.dmg` (+ `.sha256`). `ARCHS=arm64 scripts/build-macos.sh` builds Apple silicon only. CI builds the same DMG on every push (artifact `djaySync-macos`).

### Signing and notarisation

Without credentials the app is **ad-hoc signed** — fine for your own Mac; Gatekeeper will warn on other Macs (right-click → Open once). Do not disable Gatekeeper globally.

With a Developer ID:

```bash
xcrun notarytool store-credentials djaysync --apple-id you@example.com --team-id TEAMID
```

```bash
DEVELOPER_ID="Developer ID Application: Your Name (TEAMID)" NOTARY_PROFILE=djaysync scripts/build-macos.sh
```

This signs the helper and app with the hardened runtime, notarises and staples the DMG.

## Install and first run

Drag `djaySync.app` to Applications and open it. The welcome window asks for:

1. **Server** — the HTTPS address, then sign in (or open an invitation link to create an account).
2. **djay library** — found automatically; if you have several, choose one in Settings › djay Library. macOS may ask to allow access to your Music folder.
3. **Shared tracks folder** — optional; only needed if friends share audio files.
4. **Background sync at login** — registers the helper as a login item (System Settings › General › Login Items).

## Everyday use

Click the menu bar icon:

- **Playlists** tab: shared playlists and their status, *+* to share or join, *Pause syncing*, *Performance lock* (no downloads, cleanup or changes during a set).
- **Transfers** tab: uploads/downloads.
- **djay** tab: whether djay is open, whether writing into djay is available, and *Sync & Relaunch djay…* (asks djay to quit normally, applies changes, reopens it — only offered when writing is enabled).
- Footer: *Sync Now* (⌘R), *Settings* (⌘,), and the power menu (*Quit djaySync* keeps background sync running; *Stop Background Sync and Quit* stops it).

Status meanings: **Up to date**, **Waiting for djay to close**, **N missing files**, **Metadata synced** (shared state is current but this djay version is read-only), **Offline — local changes saved**, **Needs attention**.

## Uninstall

1. Settings › General: turn off *Keep syncing in the background after login*.
2. Menu bar → power → *Stop Background Sync and Quit*.
3. Delete `djaySync.app` (if you skipped step 1, also remove it in System Settings › General › Login Items).
4. Optionally delete `~/Library/Application Support/djaySync`, `~/Library/Caches/djaySync`, `~/Library/Logs/djaySync`, and the `com.djaysync.agent` items in Keychain Access.

Your music, your djay library and its playlists are never deleted by uninstalling. Downloaded shared tracks stay in the folder you chose.
