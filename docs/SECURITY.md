# Security

Report vulnerabilities privately through GitHub's *Security → Report a vulnerability* on this repository.

## Assets and trust boundaries

| Asset | Where | Protection |
|---|---|---|
| djay library | User's Mac | Read only through private snapshots; writes gated, backed up, journaled, verified; never while djay runs. |
| Unshared playlists, history, paths | User's Mac | Never sent. Only shared playlists' minimal descriptors leave the Mac. |
| Account password | Server | Argon2id (19 MiB, t=2, p=1); never stored by clients. |
| Session tokens | Mac Keychain; server stores SHA-256 hashes | 256-bit random; access 15 min; refresh rotates, reuse revokes the device. |
| Shared audio | NAS `media/` | Served only to current members with download permission, checked per request. |
| Server database | NAS `db/` | Local dataset; online backups. |

The **server operator** can read everything on the server (shared playlists, track descriptors, shared audio). Tunnel TLS terminates at Cloudflare; there is **no end-to-end encryption**.

## Threats and mitigations

| Threat | Mitigation |
|---|---|
| Anonymous takeover of a fresh server | No open first-admin creation: a 30-min single-use token is issued only via `docker exec` on the NAS. Registration is invite-only or off. |
| Password guessing / user enumeration | Per-username and per-IP rate limits; unknown users verify against a dummy hash; identical error for both cases. |
| Token theft | Hashed at rest, short-lived access, rotating refresh with reuse detection, per-device revocation, logout. No tokens in logs or URLs. |
| IDOR (other playlists, assets, uploads, invites) | Every handler checks membership for the exact playlist; assets are looked up by `(asset_id, playlist_id)`; upload IDs are bound to uploader and playlist; non-members get 404. Tested. |
| Cross-tenant hash oracle | Dedup only after the uploader sends every byte; quotas count every upload as new; no endpoint fetches by hash. |
| Revoked member keeps access | Membership checked per request/chunk; WebSocket re-validates every heartbeat. Already-downloaded files can't be retracted (stated in the UI). |
| Invite link leakage | Secret in the URL fragment; single use; expiry; optional username binding; owner can revoke. App never sends credentials to a server named in a link without the user confirming it. |
| Malformed TSAF / hostile DB | Bounded strict decoder (size, depth, counts, UTF-8), fuzzed; unknown structures → read-only. |
| SQL injection | Prepared statements throughout; table names are constants. |
| Path traversal / unsafe filenames | Server stores blobs by validated hex hash; client generates sanitised names, refuses components other than plain names, never uses server-supplied paths, never overwrites a different existing file. |
| Disk exhaustion | Server quotas (media, transit, per user, open uploads, max size), chunk size enforced; client per-volume reservations and free-space reserve; backups refuse when space is short. |
| Oversized requests | 1 MiB JSON limit, 64 MiB chunk ceiling, 64 KiB admin bodies, 64 KiB WebSocket messages. |
| Admin UI exposure | `lan-only` by default (Cloudflare-routed requests get 404); admin-only API; strict CSP (no inline script/style), `frame-ancestors 'none'`, no cookies (no CSRF surface); cannot change deployment settings. |
| Container escape / privilege | Distroless, non-root (65532), read-only root FS, all capabilities dropped, `no-new-privileges`, no Docker socket, no host network, only four data mounts. |
| Local IPC abuse | Unix socket `0600` in a `0700` directory, peer UID must match. |
| Supply chain | Locked dependencies, `cargo audit` in CI, image SBOM and signed build provenance on GHCR, images pinned by digest in compose. No auto-update. |
| Caching of private data | `Cache-Control: private, no-store` on every response; docs require a Cloudflare cache-bypass rule. |

## Not provided

End-to-end encryption; protection against a malicious server operator; retraction of downloaded files; Windows credential storage (no Windows app yet).
