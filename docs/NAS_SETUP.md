# NAS setup

The server is one small container (`ghcr.io/palermostest25/djaysync-server`, linux/amd64 and linux/arm64, ~46 MB, distroless, non-root, read-only root filesystem). Optionally a second container runs `cloudflared`. No database server, Redis or object store is needed.

## 1. Folders

Use datasets on the NAS's own disks (not a network share) — SQLite needs local storage.

| Folder | Holds | Notes |
|---|---|---|
| `DB_DIR` | `server.sqlite3` | Small, important. Snapshot often. |
| `MEDIA_DIR` | Shared audio, content-addressed | Only used when audio transfer is on. |
| `TRANSIT_DIR` | Unfinished uploads | Disposable; expired uploads are removed. |
| `BACKUP_DIR` | Database backups | Separate dataset or backup target if possible. |

The container runs as UID/GID `65532` unless you set `PUID`/`PGID`. On TrueNAS SCALE the apps user is `568`:

```bash
sudo mkdir -p /mnt/POOL/apps/djaysync/{db,media,transit,backups}
sudo chown -R 568:568 /mnt/POOL/apps/djaysync
```

(Replace `POOL` with your pool name, and set `PUID=568` and `PGID=568` in `.env`.)

## 2. Compose

Download [`deploy/docker-compose.yml`](../deploy/docker-compose.yml) and [`deploy/.env.example`](../deploy/.env.example) (rename to `.env`), fill in `.env`, then:

```bash
docker compose up -d
```

```bash
docker compose ps
```

The container reports `healthy` when the database and storage are usable.

**TrueNAS SCALE (24.10+):** *Apps → Discover Apps → ⋮ → Install via YAML*, paste the compose file with your values filled in (TrueNAS custom apps don't read `.env`), or run the commands above in a shell.

## 3. First administrator and the web page

```bash
docker exec djaysync djaysync-server admin bootstrap-token
```

Open `http://<nas-address>:8080` and paste the token (valid 30 minutes, single use). The page then shows:

- **Overview** — accounts, playlists, storage use and free space, uploads in progress, database health.
- **Settings** — everything that can change at runtime: who can create accounts, invitation expiry, session lifetimes, audio transfer on/off, largest file, chunk size, storage limits, maintenance. Saved settings override `.env` defaults; *Restore defaults* removes them.
- **Users** — add accounts, reset passwords, make admins, sign people out, disable accounts.
- **Playlists**, **Transfers**, **Backups** (*Back up now*).

Deployment settings (public URL, folders, admin page exposure) stay in `.env` and need `docker compose up -d` to apply.

By default (`DJAYSYNC_ADMIN_UI=lan-only`) the admin page answers only on your network: requests that arrive through Cloudflare get `404`. Port 8080 is plain HTTP on your LAN — never forward it on your router. If you want the admin page remotely, set `DJAYSYNC_ADMIN_UI=on` **and** protect `/admin*` and `/v1/admin*` with Cloudflare Access.

## 4. Cloudflare Tunnel

1. Cloudflare dashboard → *Zero Trust → Networks → Tunnels → Create a tunnel* (cloudflared). Copy the token.
2. Save it on the NAS next to the compose file, readable only by you:
   ```bash
   install -m 600 /dev/null tunnel-token.txt && nano tunnel-token.txt
   ```
3. Add a public hostname, e.g. `djaysync.example.com` → service `http://server:8080` (bundled connector) or `http://<nas-address>:8080` (existing connector).
4. Start the bundled connector:
   ```bash
   docker compose --profile tunnel up -d
   ```
5. In Cloudflare: *Caching → Cache Rules* → bypass cache for `djaysync.example.com/*`; *Network* → WebSockets on. The server also sends `Cache-Control: private, no-store` on every response.

Set `DJAYSYNC_PUBLIC_URL=https://djaysync.example.com`. Friends don't install anything Cloudflare-related; the app talks HTTPS to that hostname.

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

Pin a version with `DJAYSYNC_VERSION=0.1.0` (or `sha-<commit>`). Database migrations run at start-up inside a transaction. A server refuses to start on a database written by a newer version — to roll back, restore the backup taken before upgrading, then start the older image.

## 7. Monitoring

```bash
docker exec djaysync djaysync-server admin stats
```

`GET /healthz` (process) and `GET /readyz` (database and storage writable) reveal nothing else. Other admin commands: `admin create-user`, `reset-password`, `disable-user`, `enable-user`, `list-users`, `revoke-sessions`, `gc`.

## Troubleshooting

| Symptom | Fix |
|---|---|
| Container `unhealthy`, log says permission denied | Folders aren't owned by `PUID:PGID`. |
| App: "the server could not be reached" | Check the tunnel hostname and that `DJAYSYNC_PUBLIC_URL` matches it exactly. |
| Uploads fail with 413 | Lower *Upload chunk size* in Settings (keep under your proxy's limit). |
| "transfer space is full" | Raise *Uploads in progress* limit or run *Transfers → Run cleanup now*. |
| `/admin` returns 404 | You're coming through Cloudflare while `DJAYSYNC_ADMIN_UI=lan-only`. Use the LAN address. |
