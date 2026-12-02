# NAS setup

The server is one small container (`ghcr.io/palermostest25/djaysync-server`, linux/amd64 and linux/arm64, ~46 MB, distroless, non-root, read-only root filesystem). Optionally a second container runs `cloudflared`. No database server, Redis or object store is needed.

## 1. Install

Everything is in one file, [`deploy/compose.yaml`](../deploy/compose.yaml) — no `.env` file. Change the three lines marked `← CHANGE`:

| Setting | Example |
|---|---|
| `DJAYSYNC_PUBLIC_URL` — the address apps connect to | `http://truenas:8080` (home network only) or `https://djaysync.example.com` (tunnel) |
| Storage folder (left side of the volume) | `/mnt/tank/apps/djaysync` |
| Port (left number) | `8080` |

The storage folder holds `db/` (database), `media/` (shared audio), `transit/` (unfinished uploads) and `backups/`; they're created automatically. Use a dataset on the NAS's own disks, not a network share. To keep shared audio elsewhere (e.g. your music dataset), uncomment the second volume line.

**TrueNAS SCALE:**

1. *Datasets* → create `apps/djaysync` (any pool). Set its permissions so the user **apps (568)** can read and write (*Edit Permissions → User: apps, Group: apps, apply*).
2. *Apps → Discover Apps → ⋮ (top right) → Install via YAML*. Name it `djaysync`, paste the edited compose file, *Save*.
3. *Apps → djaysync → Logs*: find the line `FIRST-TIME SETUP … setup code: dsb_…`.

**Other Docker hosts:** create the folder owned by UID/GID 568 (or change `user:` to the owner you prefer) and run `docker compose up -d` next to the file.

Plain `http://` is accepted only for local-network addresses (private IPs, `.local`, single names like `truenas`). Anything reachable from the internet must be `https://`.

## 2. First administrator and the web page

Open `http://<nas>:8080`, enter the setup code (valid 24 hours; a new one is printed on each restart until an admin exists, or run `djaysync-server admin bootstrap-token` from the app's *Shell*), and choose your admin username and password. The page then shows:

- **Overview** — accounts, playlists, storage use and free space, uploads in progress, database health.
- **Settings** — every runtime setting: who can create accounts, invitation expiry, session lifetimes, audio transfer on/off, largest file, chunk size, storage limits, maintenance. Changes apply immediately and survive restarts; *Restore defaults* returns to the compose values.
- **Users**, **Playlists**, **Transfers**, **Backups** (*Back up now*).

The admin page only answers on your home network (`DJAYSYNC_ADMIN_UI: lan-only`); requests arriving through Cloudflare get `404`. Never forward port 8080 on your router.

## 3. Updating the server

TrueNAS: *Apps → djaysync → Update* when offered, or *Edit → Save* to pull `:latest` again. Docker: `docker compose pull && docker compose up -d`. Database migrations run automatically at start-up.

## 4. Cloudflare Tunnel

1. Cloudflare dashboard → *Zero Trust → Networks → Tunnels → Create a tunnel* (cloudflared). Copy the token.
2. Add a public hostname, e.g. `djaysync.example.com` → service `http://djaysync:8080`.
3. In `compose.yaml`, remove the `#` in front of the `tunnel:` block, paste the token, and set `DJAYSYNC_PUBLIC_URL` to `https://djaysync.example.com`. Save (TrueNAS: *Edit → Save*).
4. In Cloudflare: *Caching → Cache Rules* → bypass cache for `djaysync.example.com/*`; *Network* → WebSockets on. The server also sends `Cache-Control: private, no-store` on every response.

Friends don't install anything Cloudflare-related; the app talks HTTPS to that hostname. Treat the compose file like a password once it contains the tunnel token.

TLS through a tunnel ends at Cloudflare: traffic is encrypted to Cloudflare and from Cloudflare to your NAS, but it is not end-to-end encrypted against Cloudflare or the server operator.

**Large files:** chunking keeps each request under Cloudflare's 100 MB body limit (default chunk 8 MiB), but Cloudflare's terms may restrict serving large amounts of non-HTML content through the tunnel on your plan. Check your plan before turning on audio transfer, or keep audio transfer off (playlists still sync).

## 5. Backups and restore

```bash
docker exec djaysync djaysync-server admin backup
```

writes a consistent, integrity-checked copy (SQLite online backup) to `BACKUP_DIR`. Order: back up the database **first**, then `MEDIA_DIR` (a ZFS snapshot is ideal). A database that references media you no longer have only makes those downloads unavailable; media without a database entry is cleaned up after the grace period.

Restore onto a fresh volume:

```bash
docker compose down
cp BACKUP_DIR/server-<time>.sqlite3 DB_DIR/server.sqlite3
docker compose up -d
```

(Restore `MEDIA_DIR` from the snapshot taken after that database backup.)

## 6. Upgrades and rollback

```bash
docker compose pull && docker compose up -d
```

Pin a version by changing `:latest` in the image line to `:0.2.0` (or `:sha-<commit>`). Database migrations run at start-up inside a transaction. A server refuses to start on a database written by a newer version — to roll back, restore the backup taken before upgrading, then start the older image.

## 7. Monitoring

```bash
docker exec djaysync djaysync-server admin stats
```

`GET /healthz` (process) and `GET /readyz` (database and storage writable) reveal nothing else. Other admin commands: `admin create-user`, `reset-password`, `disable-user`, `enable-user`, `list-users`, `revoke-sessions`, `gc`.

## Troubleshooting

| Symptom | Fix |
|---|---|
| Log says `cannot create /data/...` or permission denied | The storage folder isn't writable by the `user:` in compose (TrueNAS: give the apps user access). |
| App: "the server could not be reached" | Check the address/port, and for tunnels that `DJAYSYNC_PUBLIC_URL` matches the hostname exactly. |
| Uploads fail with 413 | Lower *Upload chunk size* in Settings (keep under your proxy's limit). |
| "transfer space is full" | Raise *Uploads in progress* limit or run *Transfers → Run cleanup now*. |
| `/admin` returns 404 | You're coming through Cloudflare while `DJAYSYNC_ADMIN_UI=lan-only`. Use the LAN address. |
