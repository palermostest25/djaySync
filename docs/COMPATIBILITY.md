# djay compatibility

## Current status

| Capability | Status |
|---|---|
| Read playlists and entries (static playlists) | Implemented. Strict decoder validated byte-for-byte on published djay Pro 5 records; djay 6 not yet confirmed. |
| Create playlist in djay | **On (experimental)** for untested builds when every existing playlist has the shape djaySync writes (or there are none yet). |
| Write membership / order of existing tracks | **On (experimental).** |
| Rename playlist | **On (experimental).** |
| Register a newly downloaded local file in djay | Not implemented. Add the downloaded file to djay once; djaySync then matches it by its fingerprint and adds it to the playlist. |
| Streaming references, cues / grids / loops / ratings | Not implemented; never touched. |

**Experimental mode** (Settings › djay Library, on by default in test builds) lets djaySync write into djay builds that aren't in the compatibility registry. Every write still requires: djay closed (probe failures count as running), a verified backup of the library, a durable journal, re-checked preconditions inside the transaction, read-back verification and an integrity check, and a digest proving nothing unrelated changed — otherwise it rolls back. If djay is opened during a write, djaySync asks it to quit (forces it after 8 s if it doesn't respond), shows *"Syncing your playlists — djay will open in a moment"*, finishes, and reopens djay. Changes waiting for djay are applied a few seconds after you quit it.

If something looks wrong in djay: quit djay, then *Settings › Backups › Restore* the backup taken just before (one is made before every write), and send the redacted report from *Settings › Diagnostics*.

Platforms: macOS 14+ (menu bar app) and Windows 10/11 x64 (tray app). Library locations are found automatically; choose another in Settings if you use more than one library.

## Validating a djay build (needs a Mac with djay Pro 6)

Use a **disposable** macOS user account or a copy of a library you can lose. Never use your real library for this.

1. Install djaySync from the CI DMG and djay Pro 6 in the disposable account. Create a library with a few tracks (synthetic tones are fine) and a few playlists, including one with a repeated track, a non-ASCII name and a 200-character name.
2. Produce the redacted report and confirm all playlists decode (`decode_failures` empty, `non_canonical` empty):
   ```bash
   /Applications/djaySync.app/Contents/Resources/djaysync-agent --once
   ```
   Or *Settings › Diagnostics › Copy Compatibility Report*.
3. Record before/after snapshots for each manual change made **in djay** (add a known track, add a never-seen file, remove, reorder, rename, duplicate names, delete and recreate, folder, streaming track): quit djay, copy `MediaLibrary.db` with `sqlite3 MediaLibrary.db ".backup snap-N.db"`, compare with `cargo run --release -p djaysync-cli -- playlists --library snap-N.db` and `… decode --library snap-N.db --collection … --key …` (the `djaysync` diagnostics CLI, built from this repository). Check that djay's own changes touch only the tables/collections the adapter models (`database2` playlist and item rows, `relationship_relationship`, `secondaryIndex_mediaItemPlaylistIndex`, the two playlist view tables, `yap2` snapshot) — and note anything else (e.g. CloudKit queue tables, FTS rows).
4. Only if step 3 matches the model: in a build with a temporary registry entry for that exact version/build/fingerprint, let djaySync apply a create, add, remove, reorder and rename. After each: open djay, confirm the playlist displays correctly, edit it in djay, quit, and confirm the diagnostics CLI reads djay's edit back; run `sqlite3 MediaLibrary.db "PRAGMA integrity_check"`.
5. Repeat with iCloud sync on and off, and on a second Mac with a different path layout (two-device test).
6. If everything passes, add the registry entry with the evidence (link to a new section in [TEST_REPORT.md](TEST_REPORT.md)) in a pull request. Capabilities not exercised stay `false`.

## What happens on djay updates

After an update the version/build/fingerprint changes, the registry no longer matches, and djaySync falls back to read-only with the message "djay X (Y) has not been validated…". Nothing is written until a new entry is added.
