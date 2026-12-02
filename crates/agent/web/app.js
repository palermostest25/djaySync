// djaySync control panel (served by the background app on 127.0.0.1).
// Plain JS, textContent only, strict CSP.
"use strict";

// ---------------------------------------------------------------- token & routing
const S = sessionStorage;
(function readFragment() {
  const f = new URLSearchParams(location.hash.slice(1));
  if (f.get("token")) {
    S.setItem("djaysync.panel", f.get("token"));
    if (f.get("link")) S.setItem("djaysync.link", f.get("link"));
    history.replaceState(null, "", location.pathname + "#" + (f.get("page") || "playlists"));
  }
})();
const TOKEN = S.getItem("djaysync.panel");

// ---------------------------------------------------------------- helpers
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (k === "value") el.value = v;
    else if (k === "checked") el.checked = !!v;
    else if (k === "style") el.style.cssText = v;
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat()) {
    if (k === null || k === undefined || k === false) continue;
    el.append(k instanceof Node ? k : document.createTextNode(String(k)));
  }
  return el;
}
const bytes = (n) => {
  if (n === null || n === undefined) return "—";
  const u = ["B", "KiB", "MiB", "GiB", "TiB"]; let i = 0, x = Number(n);
  while (x >= 1024 && i < u.length - 1) { x /= 1024; i++; }
  return (i ? x.toFixed(x < 10 ? 1 : 0) : x.toFixed(0)) + " " + u[i];
};
const GIB = 1024 ** 3;
const ago = (unix) => {
  if (!unix) return "never";
  const s = Math.max(0, Date.now() / 1000 - unix);
  return s < 60 ? "just now" : s < 3600 ? Math.round(s / 60) + " min ago" : s < 86400 ? Math.round(s / 3600) + " h ago" : Math.round(s / 86400) + " days ago";
};
let toastTimer;
function toast(msg) {
  let t = document.querySelector(".toast");
  if (!t) { t = h("div", { class: "toast", role: "status" }); document.body.append(t); }
  t.textContent = msg; t.classList.add("show");
  clearTimeout(toastTimer); toastTimer = setTimeout(() => t.classList.remove("show"), 2800);
}
const STATUS = {
  up_to_date: ["Up to date", "ok"], missing_files: ["Missing files", "warn"], waiting_for_djay: ["Waiting for djay to close", "warn"],
  metadata_synced: ["Synced (not written to djay)", "warn"], offline: ["Offline — changes saved", "warn"], needs_attention: ["Needs attention", "bad"],
};
const statusLabel = (st) => st.state === "missing_files" ? `${st.count} missing file${st.count === 1 ? "" : "s"}` : (STATUS[st.state] || [st.state])[0];
const statusKind = (st) => (STATUS[st.state] || ["", "bad"])[1];

async function rpc(method, params = {}) {
  const r = await fetch("/rpc", {
    method: "POST", cache: "no-store", credentials: "omit",
    headers: { "content-type": "application/json", authorization: "Bearer " + TOKEN },
    body: JSON.stringify({ method, params }),
  });
  let body = {};
  try { body = await r.json(); } catch (_) { /* restarted */ }
  if (body.error) throw new Error(body.error.message);
  if (!r.ok) throw new Error("djaySync isn't responding. Reopen it from the tray.");
  return body.result;
}

// ---------------------------------------------------------------- shell
const app = document.getElementById("app");
let status = null, platform = { os: "", autostart: false, can_autostart: false };
const PAGES = [["playlists", "Shared playlists"], ["mine", "My djay playlists"], ["transfers", "Transfers"], ["settings", "Settings"]];

function shell(active, content) {
  const st = status || {};
  const conn = !st.server_url ? ["Not set up", "warn"] : !st.signed_in ? ["Signed out", "bad"] : st.paused ? ["Paused", "warn"] : st.online ? ["Connected", "ok"] : ["Offline", "warn"];
  app.className = "";
  app.replaceChildren(h("div", { class: "layout" },
    h("aside", { class: "side" },
      h("div", { class: "brand" }, h("img", { src: "icon.svg", alt: "" }), "djaySync"),
      h("nav", { class: "nav" }, PAGES.map(([id, label]) => h("a", { href: "#" + id, class: id === active ? "active" : null }, label))),
      h("div", { class: "foot" },
        h("div", {}, h("span", { class: "badge " + conn[1] }, conn[0])),
        h("div", { class: "small muted", style: "margin-top:6px" }, "Last sync " + ago(st.last_sync_unix)),
        h("button", { onclick: () => run(() => rpc("sync_now"), "Synced") }, "Sync now"))),
    h("main", { id: "main" },
      st.notice ? h("div", { class: "panel notice" }, st.notice) : null,
      st.update_available ? h("div", { class: "panel row" }, h("span", {}, `djaySync ${st.update_available} is available.`), h("a", { href: "#settings" }, "Update")) : null,
      content)));
}

async function run(fn, done) {
  try { await fn(); if (done) toast(done); } catch (e) { toast(e.message); }
  await refresh(); route();
}

async function refresh() {
  try { status = await rpc("status"); } catch (e) { status = null; }
}

// ---------------------------------------------------------------- pages
function playlistsPage() {
  const lists = status.report.playlists;
  const rows = lists.map(p => h("tr", {},
    h("td", {}, h("a", { href: "#detail/" + p.playlist_id }, p.name || "Untitled")),
    h("td", {}, h("span", { class: "badge " + statusKind(p.status) }, statusLabel(p.status))),
    h("td", { class: "num" }, p.entry_count),
    h("td", { class: "hide-sm muted small" }, p.role)));
  return [
    h("div", { class: "bar" }, h("div", {}, h("h1", {}, "Shared playlists"), h("p", { class: "sub" }, "Edit these in djay as usual — changes sync automatically.")),
      h("div", { class: "actions" }, h("button", { onclick: () => go("share") }, "Share a playlist…"), h("button", { class: "primary", onclick: () => go("join") }, "Join…"))),
    statusLine(),
    h("div", { class: "panel" }, lists.length ? h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "Playlist"), h("th", {}, "Status"), h("th", { class: "num" }, "Tracks"), h("th", { class: "hide-sm" }, "Role"))), h("tbody", {}, rows))
      : h("p", { class: "empty" }, "Nothing shared yet. Share one of your djay playlists, or join a friend's with their invitation link.")),
  ];
}

function statusLine() {
  const st = status;
  const lines = [];
  if (!st.server_url) lines.push(["Connect to your server in Settings to start.", "#settings"]);
  else if (!st.signed_in) lines.push(["You're signed out. Sign in under Settings.", "#settings"]);
  if (st.library_error) lines.push([st.library_error, "#settings"]);
  else if (!st.writes_enabled && st.write_block_reason) lines.push([st.write_block_reason, "#settings"]);
  if (st.djay_running && st.report.playlists.some(p => p.status.state === "waiting_for_djay")) lines.push(["djay is open — changes will be applied as soon as you quit it.", null]);
  return lines.length ? h("div", { class: "panel small" }, lines.map(([t, link]) => h("div", {}, link ? h("a", { href: link }, t) : t))) : null;
}

async function detailPage(id) {
  const d = await rpc("shared_detail", { playlist_id: id });
  const rep = status.report.playlists.find(p => p.playlist_id === id);
  const rows = d.entries.map(e => h("tr", {},
    h("td", {}, e.title), h("td", {}, e.artist),
    h("td", { class: "small" }, e.available_locally ? h("span", { class: "badge ok" }, "on this PC") : h("span", { class: "badge warn" }, e.audio_shared ? "downloadable" : "missing")),
    h("td", { class: "hide-sm muted small" }, e.added_by || "")));
  const owner = d.role === "owner";
  return [
    h("p", { class: "small" }, h("a", { href: "#playlists" }, "‹ Shared playlists")),
    h("div", { class: "bar" }, h("div", {}, h("h1", {}, d.name), h("p", { class: "sub" }, `${d.entries.length} tracks · ${d.role}` + (d.members ? " · " + d.members.map(m => m.username).join(", ") : ""))),
      h("div", { class: "actions" },
        owner ? h("button", { onclick: () => go("invite/" + id) }, "Invite…") : null,
        rep && rep.missing.some(m => m.asset_available) && rep.can_download ? h("button", { class: "primary", onclick: () => run(() => rpc("download_missing", { playlist_id: id }), "Downloads finished") }, "Download missing") : null)),
    rep ? h("div", { class: "panel small" }, h("span", { class: "badge " + statusKind(rep.status) }, statusLabel(rep.status)), " ", rep.status.reason || "") : null,
    h("div", { class: "panel" }, h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "Title"), h("th", {}, "Artist"), h("th", {}, "Here"), h("th", { class: "hide-sm" }, "Added by"))), h("tbody", {}, rows))),
    d.activity.length ? h("div", { class: "panel" }, h("h2", {}, "Activity"), d.activity.slice(0, 20).map(a => h("div", { class: "small" }, a.summary, a.by ? h("span", { class: "muted" }, " — " + a.by) : null))) : null,
    h("div", { class: "panel" }, h("h2", {}, "Audio files"),
      h("label", { class: "inline small" }, "Missing tracks: ", h("select", { onchange: (e) => run(() => rpc("set_media_policy", { playlist_id: id, policy: e.target.value }), "Saved") },
        [["metadata_only", "Don't download"], ["manual", "Download when I ask"], ["automatic", "Download automatically"]].map(([v, l]) => h("option", { value: v, selected: d.media_policy === v }, l)))),
      h("label", { class: "inline small", style: "margin-top:8px" }, h("input", { type: "checkbox", checked: d.upload_consent, onchange: (e) => run(() => rpc("set_media_policy", { playlist_id: id, upload_consent: e.target.checked }), "Saved") }), "Share my audio files for this playlist (only music you may share)")),
    h("div", { class: "actions" },
      owner ? h("button", { class: "danger", onclick: () => confirm("Delete this shared playlist for everyone? Your djay playlist is kept.") && run(() => rpc("delete_shared", { playlist_id: id, confirm: true }), "Deleted") }, "Delete for everyone")
        : h("button", { onclick: () => run(() => rpc("leave", { playlist_id: id }), "Left playlist") }, "Leave"),
      h("button", { onclick: () => run(() => rpc("detach", { playlist_id: id }), "Stopped syncing here") }, "Stop syncing on this PC")),
  ];
}

async function minePage() {
  let list = [];
  try { list = await rpc("native_playlists"); } catch (e) { return [h("h1", {}, "My djay playlists"), h("div", { class: "panel" }, e.message)]; }
  const rows = list.map(p => h("tr", {},
    h("td", {}, p.name, p.shared_playlist_id ? h("span", { class: "badge ok", style: "margin-left:6px" }, "shared") : null),
    h("td", { class: "num" }, p.count),
    h("td", {}, h("div", { class: "actions" }, !p.shared_playlist_id ? h("button", { disabled: !p.shareable, title: p.reason || "", onclick: () => go("share/" + p.uuid) }, "Share…") : null))));
  return [h("h1", {}, "My djay playlists"), h("p", { class: "sub" }, "Only the playlists you share ever leave this computer."),
    h("div", { class: "panel" }, list.length ? h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "Playlist"), h("th", { class: "num" }, "Tracks"), h("th", {}))), h("tbody", {}, rows)) : h("p", { class: "empty" }, "No playlists found in djay yet."))];
}

async function sharePage(uuid) {
  const list = (await rpc("native_playlists")).filter(p => !p.shared_playlist_id);
  const sel = h("select", {}, list.map(p => h("option", { value: p.uuid, selected: p.uuid === uuid, disabled: !p.shareable }, `${p.name} (${p.count})`)));
  const audio = h("input", { type: "checkbox" });
  const preview = h("div", { class: "small muted" });
  const showPreview = async () => {
    try {
      const p = await rpc("preview_share", { native_uuid: sel.value });
      const local = p.tracks.filter(t => t.local_file).length;
      preview.replaceChildren(h("div", {}, `${p.count} tracks (${local} local files).`), h("div", {}, "Shared: " + p.shared_fields.join(", ") + "."), h("div", {}, "Never shared: " + p.never_shared.join(", ") + "."));
    } catch (e) { preview.textContent = e.message; }
  };
  sel.addEventListener("change", showPreview);
  if (list.length) showPreview();
  return [h("h1", {}, "Share a playlist"),
    h("div", { class: "panel stack" }, h("label", {}, "Playlist", sel), preview,
      h("label", { class: "inline" }, audio, "Also share audio files (only music you own or may share)"),
      h("div", { class: "actions" }, h("button", { class: "primary", disabled: !list.length, onclick: async () => {
        try { const s = await rpc("share", { native_uuid: sel.value, media_sharing: audio.checked }); toast("Shared"); go("invite/" + s.playlist_id); }
        catch (e) { toast(e.message); }
      } }, "Share")))];
}

function invitePage(id) {
  const role = h("select", {}, h("option", { value: "editor" }, "Can edit"), h("option", { value: "viewer" }, "Can only view"));
  const dl = h("input", { type: "checkbox", checked: true });
  const out = h("div", {});
  return [h("h1", {}, "Invite someone"),
    h("div", { class: "panel stack" }, h("label", {}, "They", role), h("label", { class: "inline" }, dl, "may download shared audio"),
      h("div", { class: "actions" }, h("button", { class: "primary", onclick: async () => {
        try {
          const inv = await rpc("invite", { playlist_id: id, request: { role: role.value, can_download: dl.checked, can_upload: false, expires_in_hours: 72 } });
          const field = h("input", { value: inv.deep_link, readonly: true, style: "width:100%" });
          out.replaceChildren(h("p", { class: "small" }, "Send this link. It works once and expires in 3 days:"), field,
            h("div", { class: "actions", style: "margin-top:8px" }, h("button", { onclick: async () => { await navigator.clipboard.writeText(inv.deep_link); toast("Copied"); } }, "Copy link")));
        } catch (e) { toast(e.message); }
      } }, "Create invitation")), out)];
}

function joinPage() {
  const text = h("input", { placeholder: "Paste the invitation link or code", style: "width:100%", value: S.getItem("djaysync.link") || "" });
  S.removeItem("djaysync.link");
  const out = h("div", {});
  const check = async () => {
    try {
      const p = await rpc("parse_invite", { text: text.value });
      const server = p.server_url || status.server_url;
      if (!server) throw new Error("Paste the full invitation link, or connect to your server in Settings first.");
      const pv = await rpc("preview_invite", { server_url: server, code: p.code });
      const same = server === status.server_url;
      const user = h("input", { placeholder: "Choose a username", autocomplete: "username" });
      const pass = h("input", { type: "password", placeholder: "Choose a password (10+ characters)", autocomplete: "new-password" });
      out.replaceChildren(h("div", { class: "panel" },
        h("dl", { class: "kv" }, h("dt", {}, "Playlist"), h("dd", {}, pv.playlist_name), h("dt", {}, "From"), h("dd", {}, pv.invited_by), h("dt", {}, "Access"), h("dd", {}, pv.role === "editor" ? "Can edit" : "Can view"), h("dt", {}, "Server"), h("dd", {}, server)),
        !same && status.server_url ? h("p", { class: "small" }, "This invitation is for a different server than the one you use; joining switches servers.") : null,
        same && status.signed_in
          ? h("div", { class: "actions" }, h("button", { class: "primary", onclick: () => run(() => rpc("accept_invite", { code: p.code }), "Joined — it'll appear in djay after the next sync") }, "Join"))
          : h("div", { class: "stack" }, user, pass,
              h("div", { class: "actions" }, h("button", { class: "primary", onclick: () => run(async () => {
                if (!same) await rpc("connect", { server_url: server });
                await rpc("register", { code: p.code, username: user.value.trim(), password: pass.value, device_name: "Windows PC" });
                await rpc("sync_now");
              }, "Account created and joined") }, "Create account & join")),
              h("p", { class: "small muted" }, "Already have an account on this server? Sign in under Settings, then paste the link again."))));
    } catch (e) { out.replaceChildren(h("p", { class: "error" }, e.message)); }
  };
  if (text.value) setTimeout(check, 0);
  return [h("h1", {}, "Join a shared playlist"), h("div", { class: "panel stack" }, text, h("div", { class: "actions" }, h("button", { class: "primary", onclick: check }, "Continue"))), out];
}

function transfersPage() {
  const t = status.transfers;
  return [h("h1", {}, "Transfers"),
    h("div", { class: "panel" }, t.length ? h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "File"), h("th", {}, ""), h("th", {}, "State"))),
      h("tbody", {}, t.map(x => h("tr", {}, h("td", {}, x.title), h("td", { class: "small muted" }, x.direction), h("td", { class: "small" }, x.state === "active" ? `${bytes(x.bytes_done)} of ${bytes(x.bytes_total)}` : x.state, x.error ? h("div", { class: "muted" }, x.error) : null)))))
      : h("p", { class: "empty" }, "No transfers. Audio is only exchanged for playlists where you turned it on."))];
}

async function settingsPage() {
  const s = await rpc("settings_get");
  let storage = null; try { storage = await rpc("storage"); } catch (_) { /* optional */ }
  const save = (patch, msg = "Saved") => run(() => rpc("settings_set", { settings: Object.assign({}, s, patch) }), msg);
  const field = (label, input, help) => h("div", { class: "field" }, h("div", {}, h("label", {}, label), help ? h("div", { class: "help" }, help) : null), h("div", {}, input));
  const textSave = (key, value, placeholder) => {
    const i = h("input", { value: value || "", placeholder, style: "width:100%" });
    return h("div", { class: "inline" }, i, h("button", { onclick: () => save({ [key]: i.value.trim() || null }) }, "Save"));
  };
  const gib = (key, min, max) => {
    const i = h("input", { type: "number", min, max, value: Math.round(s[key] / GIB) });
    return h("div", { class: "inline" }, i, h("span", { class: "muted" }, "GB"), h("button", { onclick: () => save({ [key]: Math.max(min, Number(i.value)) * GIB }) }, "Save"));
  };

  // account
  const url = h("input", { value: status.server_url || "", placeholder: "http://truenas:8080 or https://djaysync.example.com", style: "width:100%" });
  const user = h("input", { placeholder: "Username", autocomplete: "username" });
  const pass = h("input", { type: "password", placeholder: "Password", autocomplete: "current-password" });
  const tok = h("input", { placeholder: "Setup code (first admin only)" });
  const account = status.signed_in
    ? h("div", { class: "inline" }, h("span", {}, "Signed in as ", h("strong", {}, status.username || "")), h("button", { onclick: () => run(() => rpc("logout"), "Signed out") }, "Sign out"))
    : h("div", { class: "stack" }, user, pass,
        h("div", { class: "actions" }, h("button", { class: "primary", onclick: () => run(() => rpc("login", { username: user.value.trim(), password: pass.value, device_name: "Windows PC" }), "Signed in") }, "Sign in")),
        h("details", {}, h("summary", { class: "small" }, "Set up a brand-new server"),
          h("div", { class: "stack", style: "margin-top:8px" }, h("p", { class: "small muted" }, "Enter the setup code from the server's log to create its first administrator with the username and password above."), tok,
            h("button", { onclick: () => run(() => rpc("bootstrap", { token: tok.value.trim(), username: user.value.trim(), password: pass.value, device_name: "Windows PC" }), "Administrator created") }, "Create administrator"))));

  const upd = h("div", { class: "small" });
  return [h("h1", {}, "Settings"),
    h("div", { class: "panel" }, h("h2", {}, "Server & account"),
      field("Server address", h("div", { class: "inline" }, url, h("button", { onclick: () => run(() => rpc("connect", { server_url: url.value.trim() }), "Connected") }, "Connect"))),
      status.server_url ? field("Account", account) : null),
    h("div", { class: "panel" }, h("h2", {}, "djay library"),
      field("Library", textSave("library_db", s.library_db, status.library_path || "Found automatically"), status.library_error || (status.library_path ? "Using " + status.library_path : "")),
      field("Update shared playlists in djay", h("input", { type: "checkbox", checked: s.write_consent, onchange: (e) => save({ write_consent: e.target.checked }) }),
        "Applied only while djay is closed, after a backup of your library. If you open djay during an update, djaySync asks it to wait and reopens it."),
      field("Also on untested djay versions", h("input", { type: "checkbox", checked: s.experimental_writes, onchange: (e) => save({ experimental_writes: e.target.checked }) }), "Experimental. Mode now: " + (status.write_mode || "?") + (status.write_block_reason ? " — " + status.write_block_reason : ""))),
    h("div", { class: "panel" }, h("h2", {}, "Storage"),
      field("Shared tracks folder", textSave("music_dest", s.music_dest, "e.g. C:\\Users\\you\\Music\\djaySync"), "Where audio shared by friends is saved. Your own music is never moved."),
      storage && storage.music_dest_state === "disconnected" ? h("p", { class: "error" }, "That folder's drive is disconnected — downloads are paused.") : null,
      field("Downloaded music limit", gib("music_quota_bytes", 1, 4000), storage ? "Used " + bytes(storage.managed_music_bytes) : null),
      field("Keep free on disk", gib("min_free_reserve_bytes", 0, 500)),
      field("Library backups to keep", h("div", { class: "inline" }, (() => { const i = h("input", { type: "number", min: 1, max: 100, value: s.backup_retention }); return [i, h("button", { onclick: () => save({ backup_retention: Number(i.value) }) }, "Save")]; })()))),
    h("div", { class: "panel" }, h("h2", {}, "General"),
      platform.can_autostart ? field("Start djaySync when I sign in", h("input", { type: "checkbox", checked: platform.autostart, onchange: (e) => run(() => rpc("set_autostart", { on: e.target.checked }), "Saved") })) : null,
      field("Pause syncing", h("input", { type: "checkbox", checked: s.paused, onchange: (e) => run(() => rpc("set_paused", { paused: e.target.checked }), "Saved") })),
      field("Performance lock", h("input", { type: "checkbox", checked: s.performance_lock, onchange: (e) => run(() => rpc("set_performance_lock", { on: e.target.checked }), "Saved") }), "No downloads, cleanups or changes to djay during a set.")),
    h("div", { class: "panel", id: "updates" }, h("h2", {}, "Updates"),
      h("p", { class: "small" }, "Version " + (status.version || "?")),
      h("div", { class: "actions", style: "justify-content:flex-start" },
        h("button", { onclick: async () => {
          upd.textContent = "Checking…";
          try {
            const u = await rpc("check_update");
            if (!u.available) { upd.textContent = "djaySync is up to date."; return; }
            upd.replaceChildren(h("p", {}, `Version ${u.latest} is available.`), u.notes ? h("p", { class: "muted" }, u.notes) : null,
              u.unsupported ? h("p", { class: "error" }, u.unsupported) : h("button", { class: "primary", onclick: async () => {
                upd.textContent = "Downloading and installing… djaySync will restart. Reopen this page from the tray in a moment.";
                try { await rpc("install_update"); } catch (e) { upd.textContent = e.message; }
              } }, "Install and restart"));
          } catch (e) { upd.textContent = e.message; }
        } }, "Check for updates")), upd),
    h("div", { class: "panel" }, h("h2", {}, "Backups of your djay library"), await backupsList()),
  ];
}

async function backupsList() {
  let list = [];
  try { list = await rpc("backups"); } catch (_) { /* none */ }
  if (!list.length) return h("p", { class: "small muted" }, "None yet — one is made before every change to djay's library.");
  return h("table", {}, h("tbody", {}, list.slice(0, 15).map(b => h("tr", {},
    h("td", { class: "small" }, new Date(b.created_at_unix * 1000).toLocaleString()), h("td", { class: "small muted" }, bytes(b.size_bytes) + " · " + b.reason),
    h("td", {}, h("button", { onclick: () => confirm("Restore this backup? djay must be closed. Everything in djay's library returns to that moment (a safety backup is made first).") && run(() => rpc("restore_backup", { id: b.id, confirm: true }), "Restored") }, "Restore"))))));
}

// ---------------------------------------------------------------- router
function go(page) { location.hash = page; }

async function route() {
  if (!TOKEN) {
    app.className = "boot";
    app.textContent = "Open djaySync from its icon in the notification area (system tray).";
    return;
  }
  if (!status) await refresh();
  if (!status) { app.className = "boot"; app.textContent = "djaySync isn't responding. Reopen it from the tray."; return; }
  const [page, arg] = (location.hash.slice(1) || "playlists").split("/");
  const active = PAGES.some(p => p[0] === page) ? page : (page === "detail" ? "playlists" : page === "share" || page === "invite" ? "mine" : "playlists");
  try {
    let content;
    switch (page) {
      case "detail": content = await detailPage(arg); break;
      case "mine": content = await minePage(); break;
      case "share": content = await sharePage(arg); break;
      case "invite": content = invitePage(arg); break;
      case "join": content = joinPage(); break;
      case "transfers": content = transfersPage(); break;
      case "settings": content = await settingsPage(); break;
      default: content = playlistsPage();
    }
    shell(active, content);
  } catch (e) {
    shell(active, [h("div", { class: "panel" }, h("p", { class: "error" }, e.message))]);
  }
}

window.addEventListener("hashchange", route);
(async () => {
  try { platform = await rpc("platform"); } catch (_) { /* older agent */ }
  await refresh();
  if (S.getItem("djaysync.link")) location.hash = "join";
  route();
  // Keep the status strip fresh without re-rendering forms.
  setInterval(async () => {
    const before = JSON.stringify(status && [status.notice, status.online, status.syncing, status.report && status.report.playlists.map(p => p.status.state)]);
    await refresh();
    const after = JSON.stringify(status && [status.notice, status.online, status.syncing, status.report && status.report.playlists.map(p => p.status.state)]);
    const page = (location.hash.slice(1) || "playlists").split("/")[0];
    if (before !== after && (page === "playlists" || page === "transfers")) route();
  }, 3000);
})();
