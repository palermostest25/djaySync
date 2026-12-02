# Recovery and troubleshooting

## The golden rules

- djaySync never changes djay's library while djay is open, and never without a verified backup made just before.
- It never restores a backup on its own, never replays a write it isn't sure about, and never deletes your music.

## djay library backups

Location: *Settings › Storage › Library backups* (default `~/Library/Application Support/djaySync/Backups`). Each backup has a manifest (time, size, SHA-256, integrity check, djay version, reason). Retention is configurable; the newest backup is never pruned.

**Restore:** *Settings › Backups › Restore…* (djay must be closed). A safety backup of the current library is taken first. Restoring replaces the whole library, including changes made since that backup.

Manual restore without the app: quit djay, then copy the backup over `MediaLibrary.db` and delete `MediaLibrary.db-wal` and `MediaLibrary.db-shm` next to it.

## "An earlier write could not be confirmed"

djaySync keeps a journal for every write. If the Mac crashed or lost power during one, on the next start it compares the library with the journal:

- library equals the intended result → finished;
- library equals the state before → nothing happened;
- anything else → **writes stay disabled** and the playlist shows *Needs attention*.

In that case open djay and check the playlist. If it looks right, or you'd rather restore the backup listed in the journal, do so, then move the file `~/Library/Application Support/djaySync/journal/write-<id>.json` out of that folder to re-enable writes. Your outbox of shared changes is kept either way.

## Shared playlist problems

| Shows | What to do |
|---|---|
| Waiting for djay to close | Quit djay (or *Sync & Relaunch djay…*). |
| Metadata synced | This djay version is read-only in djaySync; see COMPATIBILITY.md. |
| N missing files | Turn on downloads (*Settings › Audio Transfers*) if the owner shared audio, or add the track to djay — it's matched by its exact file fingerprint. |
| Offline — local changes saved | Nothing to do; changes go out when the server is reachable. |
| No longer in djay | Choose *Stop Syncing on This Mac* (keeps the server copy) or ask the owner. |
| You no longer have access | Your djay copy is kept; detach it. |
| Destination disconnected | Reconnect the drive; downloads resume. To move, choose a new folder in Settings › Storage. |

## Library not found / several libraries

*Settings › djay Library › Choose Library…* and pick `MediaLibrary.db` inside the `djay Media Library` bundle in `~/Music/djay`. If macOS asked for Music folder access and you declined, allow it in System Settings › Privacy & Security › Files and Folders.

## Server

See [NAS_SETUP.md](NAS_SETUP.md) (backups, restore order, rollback, troubleshooting). If the server is down, everything already in djay keeps working; djaySync queues edits.

## Diagnostics

*Settings › Diagnostics* copies a redacted compatibility report (versions, fingerprints and counts only). Agent logs: `~/Library/Logs/djaySync` (set `DJAYSYNC_LOG=debug` for more detail; logs never contain tokens or passwords).
