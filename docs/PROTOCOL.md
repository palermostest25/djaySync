# Sync model and protocol

Machine-readable contract: [openapi.yaml](openapi.yaml) (checked against the server's route table in CI).

## Identity

- `playlist_id` (UUID) identifies a shared playlist — never its name. Each device maps it to its own native playlist.
- `entry_id` (UUID) identifies one occurrence; repeated tracks are distinct entries. A deliberate re-add gets a new `entry_id`.
- `track_id` (UUID) is the logical track inside a playlist, separate from entries, native records and uploaded files.
- `op_id` (UUID, client-generated) makes retries idempotent. `revision` is a per-playlist server counter.

## Operations

`playlist_rename`, `entry_add {entry_id, track, position}`, `entry_remove {entry_id}`, `entry_move {entry_id, position}`; the server itself emits `track_asset_published` after a verified upload. A `position` is `{after?, before?}` — neighbours, not indices.

The server applies operations **one at a time per playlist, in a transaction**, assigning consecutive revisions. Clients use the same deterministic function (`djaysync_core::PlaylistState::apply`) to project their unsent operations on top of the last snapshot.

### Conflict rules

| Situation | Result |
|---|---|
| Concurrent adds | Both survive. Placed after `after` if it still exists, else before `before`, else at the start if it had no predecessor, else at the end. Two adds after the same entry end up in reverse server order (the later one closest to the anchor). |
| Remove vs. move / stale edit | Remove wins; the entry never comes back. |
| Move vs. move | Applied in server order; the last one wins, with the same anchor fallback. |
| Rename vs. rename | Last accepted wins; both appear in the activity log. No wall-clock ordering anywhere. |
| Retry of the same `op_id` | `duplicate`, original revision returned. |
| Re-add of a removed `entry_id` | No-op (a new entry needs a new ID). |
| Viewer submits ops | Rejected. Local edits in djay to a view-only playlist are kept locally and flagged, never pushed or silently reverted. |

These rules are property-tested with random concurrent edits from two clients under random interleavings (convergence, no lost adds, no resurrection, deterministic replay).

### Devices

Per linked playlist each device keeps: the last canonical snapshot and cursor, a **shadow** of the native playlist as last observed or written, entry/track mappings, and a durable outbox. A cycle:

1. **Observe**: diff djay's playlist against the shadow → minimal operations (LCS-based moves) into the outbox; advance the shadow. Self-written changes never echo because the shadow is set to exactly what was written.
2. **Push** the outbox (batches ≤ 500, idempotent), **pull** events from the cursor (or a snapshot if the cursor predates compaction or a gap appears).
3. **Project** canonical + unsent ops.
4. **Materialise** into djay through the gated adapter, only when djay is closed, with a precondition on the observed native state. Entries whose audio isn't available locally are left out and reported as missing rather than written as broken references.

Deleting a shared playlist in djay never deletes it on the server: the app asks the user. Removing a member or deleting a shared playlist is an explicit owner action; local copies are kept.

## HTTP

- Header `x-djaysync-protocol: 1` (other majors → `400 unsupported_protocol`).
- Bearer access tokens (15 min default) and rotating refresh tokens; reuse of a rotated refresh token revokes the device.
- Errors: `{code, message, retry_after_secs?}`; 429/503 carry `Retry-After`. Clients back off exponentially with full jitter.
- Every playlist-scoped request checks membership for the exact IDs; non-members get `404` (no existence oracle). All responses: `Cache-Control: private, no-store`.
- Bodies: JSON ≤ 1 MiB; chunks ≤ 64 MiB (configured size enforced exactly).

## Invitations

Owner creates a single-use, expiring code (`dsi_…`, 256-bit). The link is `djaysync://join#server=…&code=…` — the secret is in the fragment, never in a query string. `POST /v1/invites/preview` is unauthenticated and returns only playlist name, inviter, role and server; the app shows the server and asks before connecting to it or sending any credentials. `POST /v1/auth/register` creates an account by redeeming an invitation (registration is never open). Invitations can be bound to a username.

## Media

1. `POST …/assets/uploads {track_id, sha256, size}` — the track must be in the playlist with exactly that identity; quotas reserved (transit, media, per user, open uploads); resumes an open upload by the same person.
2. `PUT …/chunks/{i}` with `x-chunk-sha256`; exact size enforced; idempotent; written via temp file + rename.
3. `POST …/complete` — stream-concatenates, verifies full SHA-256 and size, publishes `media/<aa>/<sha256>`, records an asset for that playlist only, and emits `track_asset_published`. On mismatch the upload is reset.
4. `GET …/assets/{asset_id}` — membership and download permission checked on every request; single `Range` supported.

Dedup by hash happens only after every byte has been received, so it never reveals whether someone else has a file. Unreferenced blobs are deleted after a grace period; unfinished uploads expire (7 days default).

Clients download into `<destination>/.djaysync-partial/<sha>.part` on the destination volume, resume with `Range`, verify SHA-256 and size, then rename into place. Space is reserved per volume before writing, counting other jobs and the free-space reserve. A destination on a disconnected volume pauses downloads; nothing falls back to the internal disk.

## WebSocket

`GET /v1/events/ws` (bearer auth) sends `hello`, `revision {playlist_id, revision}`, `membership_changed`, and `ping` every 25 s (client answers `pong`; the server closes after 75 s of silence and re-validates the session on every heartbeat). Notifications are hints: clients always fetch events over HTTPS.

## Status shown to users

| Status | Meaning |
|---|---|
| Up to date | No unsent ops, server revision materialised in djay and verified. |
| N missing files | Synced, but some tracks aren't in this djay library yet. |
| Waiting for djay to close | Changes ready; djay is running. |
| Metadata synced | Synced, but this djay build is read-only in djaySync. |
| Offline — local changes saved | Server unreachable; ops queued. |
| Needs attention | Access removed, playlist deleted in djay, unreadable structure, or an unconfirmed earlier write. |
