# djay compatibility

## Current status (2026-12-02)

| Capability | Status |
|---|---|
| Read playlists and entries (static playlists) | **Implemented, unverified on djay 6.** Strict decoder validated byte-for-byte on djay Pro **5** records published by upstream projects; reads are allowed for any build whose records decode strictly ("read-only, not yet tested"). |
| Create playlist in djay | Implemented behind gates, tested on **synthetic** libraries only. **Disabled for every djay build.** |
| Write membership / order of existing tracks | Same as above. **Disabled.** |
| Rename playlist | Same as above. **Disabled.** |
| Register a newly downloaded local file in djay | **Not implemented** (no verified, app-supported registration path). Downloaded files are matched automatically once the user adds them to djay. |
| Register streaming references | **Not implemented.** |
| Cues / grids / loops / ratings | **Not implemented** and never touched. |

The compatibility registry (`crates/djay-adapter/compat/registry.json`) is **empty**. Writing is enabled only for an *exact* match of djay version + build + OS + schema fingerprint listed there; there are no wildcards. Unknown builds are read-only, and the app says so plainly.

Supported platforms: macOS 14+ (Apple silicon and Intel builds are produced; neither has been run against djay yet). Windows: core crates build and test on Windows in CI; there is no Windows app.

## Why writes are off

The format and auxiliary tables djay 6 uses for playlists have not been observed directly. The adapter's layout model comes from djay Pro 5 observations made by other projects (see [DB_ADAPTER.md](DB_ADAPTER.md)). Algoriddim does not support third-party writes to its database, and iCloud sync interaction is unknown. Fixture tests passing is explicitly **not** a reason to enable writes.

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
