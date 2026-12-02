// djaySync Server admin UI. Plain JS, no dependencies. All text is inserted
// with textContent (never innerHTML) and the page is served with a strict CSP.
"use strict";

const P = { "x-djaysync-protocol": "1" };
const S = sessionStorage;
let session = null;
try { session = JSON.parse(S.getItem("djaysync.admin") || "null"); } catch (_) { session = null; }

// ------------------------------------------------------------------ helpers

function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (k === "value") el.value = v;
    else if (k === "style") el.style.cssText = v; // CSSOM: allowed under style-src 'self'

    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat()) {
    if (k === null || k === undefined || k === false) continue;
    el.append(k instanceof Node ? k : document.createTextNode(String(k)));
  }
  return el;
}

function bytes(n) {
  if (n === null || n === undefined) return "—";
  const u = ["B", "KiB", "MiB", "GiB", "TiB"];
  let i = 0, x = Number(n);
  while (x >= 1024 && i < u.length - 1) { x /= 1024; i++; }
  return (i === 0 ? x.toFixed(0) : x.toFixed(x < 10 ? 1 : 0)) + " " + u[i];
}

function when(s) {
  if (!s) return "—";
  const d = new Date(s);
  return isNaN(d) ? s : d.toLocaleString();
}

function duration(secs) {
  const d = Math.floor(secs / 86400), hh = Math.floor(secs % 86400 / 3600), m = Math.floor(secs % 3600 / 60);
  return d ? `${d}d ${hh}h` : hh ? `${hh}h ${m}m` : `${m}m`;
}

let toastTimer;
function toast(msg) {
  let t = document.querySelector(".toast");
  if (!t) { t = h("div", { class: "toast", role: "status" }); document.body.append(t); }
  t.textContent = msg;
  t.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove("show"), 2600);
}

function meter(used, total) {
  const pct = total ? Math.min(100, Math.round(used / total * 100)) : 0;
  return h("div", { class: "meter" + (pct > 85 ? " high" : ""), role: "meter", "aria-valuenow": pct, "aria-valuemin": 0, "aria-valuemax": 100 },
    h("span", { style: `width:${pct}%` }));
}

// ------------------------------------------------------------------ API

async function raw(method, path, body, auth = true) {
  const headers = { ...P };
  if (body !== undefined) headers["content-type"] = "application/json";
  if (auth && session) headers["authorization"] = "Bearer " + session.access_token;
  return fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body), credentials: "omit", cache: "no-store" });
}

async function refresh() {
  if (!session) return false;
  const r = await raw("POST", "/v1/auth/refresh", { refresh_token: session.refresh_token }, false);
  if (!r.ok) return false;
  setSession(await r.json());
  return true;
}

async function api(method, path, body) {
  let r = await raw(method, path, body);
  if (r.status === 401 && await refresh()) r = await raw(method, path, body);
  if (r.status === 401) { setSession(null); route(); throw new Error("Your session ended. Please sign in again."); }
  if (!r.ok) {
    let msg = `Request failed (${r.status})`;
    try { msg = (await r.json()).message || msg; } catch (_) { /* not JSON */ }
    throw new Error(msg);
  }
  return r.status === 204 || r.status === 201 ? null : r.json();
}

function setSession(s) {
  session = s;
  if (s) S.setItem("djaysync.admin", JSON.stringify(s)); else S.removeItem("djaysync.admin");
}

// ------------------------------------------------------------------ shell

const PAGES = [
  ["overview", "Overview"],
  ["settings", "Settings"],
  ["users", "Users"],
  ["playlists", "Playlists"],
  ["transfers", "Transfers"],
  ["backups", "Backups"],
];

const app = document.getElementById("app");

function shell(active, content) {
  const nav = h("nav", { class: "nav", "aria-label": "Sections" },
    PAGES.map(([id, label]) => h("a", { href: "#" + id, class: id === active ? "active" : null, "aria-current": id === active ? "page" : null }, label)));
  const foot = h("div", { class: "foot" },
    h("div", { class: "hide-sm" }, "Signed in as ", h("strong", {}, session.username)),
    h("button", { onclick: signOut }, "Sign out"));
  app.className = "";
  app.replaceChildren(h("div", { class: "layout" },
    h("aside", { class: "side" }, h("div", { class: "brand" }, h("img", { src: "icon.svg", alt: "" }), "djaySync Server"), nav, foot),
    h("main", { id: "main" }, content)));
}

async function signOut() {
  try { await api("POST", "/v1/auth/logout"); } catch (_) { /* ignore */ }
  setSession(null);
  location.hash = "";
  route();
}

function errorBox(e) {
  return h("div", { class: "panel" }, h("p", { class: "error" }, e.message || String(e)));
}

// ------------------------------------------------------------------ setup / sign in

async function setupPage() {
  const err = h("p", { class: "error", "aria-live": "polite" });
  const form = h("form", { class: "stack", onsubmit: async (ev) => {
    ev.preventDefault();
    const f = new FormData(form);
    if (f.get("password") !== f.get("confirm")) { err.textContent = "The passwords don't match."; return; }
    try {
      const r = await raw("POST", "/v1/auth/bootstrap", { bootstrap_token: f.get("token").trim(), username: f.get("username").trim(), password: f.get("password"), device_name: "Web admin" }, false);
      if (!r.ok) throw new Error((await r.json().catch(() => ({}))).message || "Setup failed.");
      setSession(await r.json());
      location.hash = "#settings";
      route();
    } catch (e) { err.textContent = e.message; }
  } },
    h("label", {}, "Setup code", h("input", { name: "token", required: true, autocomplete: "off", spellcheck: "false" })),
    h("label", {}, "Admin username", h("input", { name: "username", required: true, autocomplete: "username", minlength: 3 })),
    h("label", {}, "Password", h("input", { name: "password", type: "password", required: true, minlength: 10, autocomplete: "new-password" })),
    h("label", {}, "Confirm password", h("input", { name: "confirm", type: "password", required: true, minlength: 10, autocomplete: "new-password" })),
    err,
    h("button", { class: "primary", type: "submit" }, "Create administrator"));
  app.className = "";
  app.replaceChildren(h("div", { class: "center" }, h("div", { class: "panel" },
    h("h1", {}, "Set up djaySync Server"),
    h("p", { class: "sub" }, "Create the first administrator. For safety this needs the one-time setup code the server printed in its log when it started (TrueNAS: Apps → djaysync → Logs). Or create a new code from the NAS shell:"),
    h("pre", { class: "cmd mono" }, "docker exec djaysync djaysync-server admin bootstrap-token"),
    form)));
}

function signInPage(message) {
  const err = h("p", { class: "error", "aria-live": "polite" }, message || "");
  const form = h("form", { class: "stack", onsubmit: async (ev) => {
    ev.preventDefault();
    const f = new FormData(form);
    try {
      const r = await raw("POST", "/v1/auth/login", { username: f.get("username").trim(), password: f.get("password"), device_name: "Web admin" }, false);
      if (!r.ok) throw new Error((await r.json().catch(() => ({}))).message || "Sign in failed.");
      const s = await r.json();
      if (!s.is_admin) {
        setSession(s);
        await signOut();
        signInPage("This account is not an administrator.");
        return;
      }
      setSession(s);
      route();
    } catch (e) { err.textContent = e.message; }
  } },
    h("label", {}, "Username", h("input", { name: "username", required: true, autocomplete: "username" })),
    h("label", {}, "Password", h("input", { name: "password", type: "password", required: true, autocomplete: "current-password" })),
    err,
    h("button", { class: "primary", type: "submit" }, "Sign in"));
  app.className = "";
  app.replaceChildren(h("div", { class: "center" }, h("div", { class: "panel" },
    h("div", { class: "brand" }, h("img", { src: "icon.svg", alt: "" }), "djaySync Server"),
    h("p", { class: "sub" }, "Sign in with an administrator account."), form)));
}

// ------------------------------------------------------------------ overview

async function overviewPage() {
  const o = await api("GET", "/v1/admin/overview");
  const c = o.counts, st = o.storage;
  const stat = (k, v, extra) => h("div", { class: "stat" }, h("div", { class: "k" }, k), h("div", { class: "v" }, v), extra || null);
  const vol = (label, s, quota) => h("div", { class: "stat" },
    h("div", { class: "row" }, h("span", { class: "k" }, label), h("span", { class: "small muted" }, s.free_bytes != null ? bytes(s.free_bytes) + " free" : "")),
    h("div", { class: "v" }, bytes(s.used_bytes)),
    quota ? meter(s.used_bytes, quota) : null,
    quota ? h("div", { class: "small muted" }, "limit " + bytes(quota)) : h("div", { class: "small muted mono" }, s.path));
  return [
    h("h1", {}, "Overview"),
    h("p", { class: "sub" }, o.public_url, " · version ", o.server_version, " · up ", duration(o.uptime_secs)),
    h("div", { class: "grid" },
      stat("Accounts", c.accounts, c.disabled_accounts ? h("div", { class: "small muted" }, c.disabled_accounts + " disabled") : null),
      stat("Signed-in devices", c.devices),
      stat("Shared playlists", c.playlists),
      stat("Audio transfer", o.media_enabled ? "On" : "Off"),
      stat("Uploads in progress", c.open_uploads, h("div", { class: "small muted" }, bytes(c.transit_reserved_bytes) + " reserved")),
      stat("Database", c.integrity === "ok" ? "Healthy" : "Check needed", h("div", { class: "small muted" }, c.events + " changes recorded"))),
    h("h2", {}, "Storage"),
    h("div", { class: "grid" },
      vol("Shared audio", st.media, o.media_quota_bytes),
      vol("Uploads in transit", st.transit, o.transit_quota_bytes),
      vol("Database", st.db),
      vol("Backups", st.backups)),
  ];
}

// ------------------------------------------------------------------ settings

const UNITS = [["MiB", 1024 ** 2], ["GiB", 1024 ** 3], ["TiB", 1024 ** 4]];
const SECTIONS = [
  ["Access", [
    { key: "registration", label: "New accounts", type: "select", options: [["invite-only", "Only with a playlist invitation"], ["disabled", "Only created by an administrator"]],
      help: "Self-service sign-up is never open; invitations are single-use and expire." },
    { key: "invite_default_hours", label: "Invitations expire after", type: "number", unit: "hours", min: 1, max: 720 },
    { key: "access_token_ttl_secs", label: "Session refresh interval", type: "number", unit: "seconds", min: 60, max: 86400, help: "How long a sign-in token is valid before the app silently renews it." },
    { key: "refresh_token_ttl_days", label: "Stay signed in for", type: "number", unit: "days", min: 1, max: 365, help: "Devices that stay offline longer than this must sign in again." },
  ]],
  ["Audio transfer", [
    { key: "media_mode", label: "Audio transfer", type: "select", options: [["disabled", "Off — share playlists only"], ["enabled", "On — members may share their own audio files"]],
      help: "Only share music you own or may distribute. Check your tunnel provider's terms before sending large files through it." },
    { key: "max_asset_bytes", label: "Largest file", type: "bytes" },
    { key: "chunk_bytes", label: "Upload chunk size", type: "bytes", help: "Keep below your proxy's request limit (Cloudflare: 100 MB on Free/Pro)." },
  ]],
  ["Storage limits", [
    { key: "media_quota_bytes", label: "Shared audio storage", type: "bytes" },
    { key: "transit_quota_bytes", label: "Uploads in progress", type: "bytes" },
    { key: "per_user_upload_quota_bytes", label: "Upload allowance per person", type: "bytes" },
    { key: "max_open_uploads_per_user", label: "Parallel uploads per person", type: "number", min: 1, max: 100 },
  ]],
  ["Maintenance", [
    { key: "transit_expiry_hours", label: "Unfinished uploads expire after", type: "number", unit: "hours", min: 1 },
    { key: "gc_grace_hours", label: "Keep unused audio for", type: "number", unit: "hours", min: 0, help: "Audio no longer used by any playlist is deleted after this grace period." },
    { key: "gc_interval_secs", label: "Run maintenance every", type: "number", unit: "seconds", min: 60 },
  ]],
];

function bytesInput(name, value) {
  let unit = UNITS[0];
  // Largest unit that still shows the value with at most two decimals.
  for (const u of UNITS) if (value >= u[1] && Math.abs(Math.round(value / u[1] * 100) * u[1] / 100 - value) < 1) unit = u;
  const num = h("input", { type: "number", name, min: 0, step: "any", value: +(value / unit[1]).toFixed(2), required: true });
  const sel = h("select", { name: name + "__unit", "aria-label": "Unit" }, UNITS.map(([l, f]) => h("option", { value: f, selected: f === unit[1] }, l)));
  return h("div", { class: "inline" }, num, sel);
}

async function settingsPage() {
  const data = await api("GET", "/v1/admin/settings");
  const cur = data.settings, def = data.defaults;
  const form = h("form", { onsubmit: save });
  const describe = (f, v) => f.type === "bytes" ? bytes(v) : f.type === "select" ? (f.options.find(o => o[0] === v) || [v, v])[1] : v + (f.unit ? " " + f.unit : "");
  for (const [title, fields] of SECTIONS) {
    const panel = h("div", { class: "panel" }, h("h2", {}, title));
    for (const f of fields) {
      let input;
      if (f.type === "select") input = h("select", { name: f.key }, f.options.map(([v, l]) => h("option", { value: v, selected: v === cur[f.key] }, l)));
      else if (f.type === "bytes") input = bytesInput(f.key, cur[f.key]);
      else input = h("div", { class: "inline" }, h("input", { type: "number", name: f.key, value: cur[f.key], min: f.min, max: f.max, required: true }), f.unit ? h("span", { class: "muted" }, f.unit) : null);
      panel.append(h("div", { class: "field" },
        h("div", {}, h("label", {}, f.label), f.help ? h("div", { class: "help" }, f.help) : null),
        h("div", {}, input, cur[f.key] !== def[f.key] ? h("div", { class: "changed" }, "Default: " + describe(f, def[f.key])) : null)));
    }
    form.append(panel);
  }
  const err = h("span", { class: "error", "aria-live": "polite" });
  form.append(h("div", { class: "bar" }, err, h("div", { class: "actions" },
    h("button", { type: "button", disabled: !data.overridden, onclick: async () => {
      if (!confirm("Discard all changes made here and use the defaults from the container's configuration?")) return;
      await api("DELETE", "/v1/admin/settings"); toast("Defaults restored"); route();
    } }, "Restore defaults"),
    h("button", { class: "primary", type: "submit" }, "Save changes"))));

  async function save(ev) {
    ev.preventDefault();
    const fd = new FormData(form), out = {};
    for (const [, fields] of SECTIONS) for (const f of fields) {
      const v = fd.get(f.key);
      out[f.key] = f.type === "select" ? v : f.type === "bytes" ? Math.round(Number(v) * Number(fd.get(f.key + "__unit"))) : Math.round(Number(v));
    }
    try { await api("PUT", "/v1/admin/settings", out); err.textContent = ""; toast("Settings saved"); route(); }
    catch (e) { err.textContent = e.message; }
  }

  const d = data.deployment;
  const kv = (k, v) => [h("dt", {}, k), h("dd", { class: "mono" }, String(v))];
  return [
    h("h1", {}, "Settings"),
    h("p", { class: "sub" }, "Changes apply immediately and are stored on the server. Values set in the container's environment are the defaults."),
    form,
    h("div", { class: "panel" }, h("h2", {}, "Deployment"),
      h("p", { class: "small muted" }, "Set in the container environment (.env); changing these requires a restart."),
      h("dl", { class: "kv" }, kv("Public URL", d.public_url), kv("Listen address", d.listen), kv("Database", d.db_path), kv("Shared audio", d.media_dir),
        kv("Uploads in transit", d.transit_dir), kv("Backups", d.backup_dir), kv("Admin page", d.admin_ui), kv("Log level", d.log_level))),
  ];
}

// ------------------------------------------------------------------ users

async function usersPage() {
  const users = await api("GET", "/v1/admin/users");
  const act = async (fn, msg) => { try { await fn(); toast(msg); route(); } catch (e) { toast(e.message); } };
  const rows = users.map(u => h("tr", {},
    h("td", {}, h("strong", {}, u.username), " ", u.is_admin ? h("span", { class: "badge ok" }, "admin") : null, " ", u.disabled ? h("span", { class: "badge warn" }, "disabled") : null),
    h("td", { class: "num hide-sm" }, u.playlists),
    h("td", { class: "num hide-sm" }, u.devices),
    h("td", { class: "num hide-sm" }, bytes(u.upload_bytes)),
    h("td", { class: "small muted hide-sm" }, when(u.last_seen_at)),
    h("td", {}, h("div", { class: "actions" },
      h("button", { class: "link", onclick: () => {
        const pw = prompt(`New password for ${u.username} (at least 10 characters). They will be signed out everywhere.`);
        if (pw) act(() => api("PATCH", `/v1/admin/users/${u.id}`, { password: pw }), "Password changed");
      } }, "Reset password"),
      u.id === session.account_id ? null : h("button", { class: "link", onclick: () => act(() => api("PATCH", `/v1/admin/users/${u.id}`, { is_admin: !u.is_admin }), "Updated") }, u.is_admin ? "Remove admin" : "Make admin"),
      u.id === session.account_id ? null : h("button", { class: "link", onclick: () => act(() => api("POST", `/v1/admin/users/${u.id}/revoke-sessions`), "Signed out everywhere") }, "Sign out"),
      u.id === session.account_id ? null : h("button", { class: "link danger", onclick: () => act(() => api("PATCH", `/v1/admin/users/${u.id}`, { disabled: !u.disabled }), u.disabled ? "Enabled" : "Disabled") }, u.disabled ? "Enable" : "Disable")))));
  const err = h("p", { class: "error" });
  const form = h("form", { class: "inline wrap", onsubmit: async (ev) => {
    ev.preventDefault();
    const f = new FormData(form);
    try { await api("POST", "/v1/admin/users", { username: f.get("username").trim(), password: f.get("password"), is_admin: f.get("admin") === "on" }); toast("Account created"); route(); }
    catch (e) { err.textContent = e.message; }
  } },
    h("input", { name: "username", placeholder: "Username", required: true, minlength: 3, autocomplete: "off" }),
    h("input", { name: "password", type: "password", placeholder: "Temporary password", required: true, minlength: 10, autocomplete: "new-password" }),
    h("label", { class: "inline small" }, h("input", { type: "checkbox", name: "admin" }), "Administrator"),
    h("button", { class: "primary", type: "submit" }, "Add account"));
  return [
    h("h1", {}, "Users"),
    h("p", { class: "sub" }, "People usually join with a playlist invitation from the djaySync app. You can also add accounts here."),
    h("div", { class: "panel" }, h("table", {}, h("thead", {}, h("tr", {}, h("th", {}, "Account"), h("th", { class: "num hide-sm" }, "Playlists"), h("th", { class: "num hide-sm" }, "Devices"), h("th", { class: "num hide-sm" }, "Uploaded"), h("th", { class: "hide-sm" }, "Last seen"), h("th", {}))), h("tbody", {}, rows))),
    h("div", { class: "panel" }, h("h2", {}, "Add an account"), form, err),
  ];
}

// ------------------------------------------------------------------ playlists / transfers / backups

async function playlistsPage() {
  const list = await api("GET", "/v1/admin/playlists");
  const body = list.length ? h("table", {},
    h("thead", {}, h("tr", {}, h("th", {}, "Playlist"), h("th", {}, "Owner"), h("th", { class: "num" }, "Tracks"), h("th", { class: "num hide-sm" }, "Members"), h("th", { class: "hide-sm" }, "Audio"), h("th", { class: "hide-sm" }, "Shared"))),
    h("tbody", {}, list.map(p => h("tr", {},
      h("td", {}, p.name || "—"), h("td", {}, p.owner), h("td", { class: "num" }, p.entries ?? "—"), h("td", { class: "num hide-sm" }, p.members),
      h("td", { class: "hide-sm" }, p.media_sharing ? (p.audio_bytes ? bytes(p.audio_bytes) : "On") : h("span", { class: "muted" }, "Off")),
      h("td", { class: "small muted hide-sm" }, when(p.created_at))))))
    : h("p", { class: "empty" }, "No playlists have been shared yet.");
  return [h("h1", {}, "Playlists"), h("p", { class: "sub" }, "Shared playlists on this server. Members manage them from the djaySync app."), h("div", { class: "panel" }, body)];
}

async function transfersPage() {
  const list = await api("GET", "/v1/admin/uploads");
  const body = list.length ? h("table", {},
    h("thead", {}, h("tr", {}, h("th", {}, "From"), h("th", { class: "num" }, "Size"), h("th", {}, "Progress"), h("th", { class: "hide-sm" }, "Expires"))),
    h("tbody", {}, list.map(u => h("tr", {},
      h("td", {}, u.user), h("td", { class: "num" }, bytes(u.size)),
      h("td", {}, meter(u.received_chunks, u.chunks), h("span", { class: "small muted" }, `${u.received_chunks} of ${u.chunks} parts`)),
      h("td", { class: "small muted hide-sm" }, when(u.expires_at))))))
    : h("p", { class: "empty" }, "No uploads in progress.");
  return [
    h("div", { class: "bar" }, h("div", {}, h("h1", {}, "Transfers"), h("p", { class: "sub" }, "Unfinished uploads resume automatically; expired ones are cleaned up.")),
      h("button", { onclick: async () => { const r = await api("POST", "/v1/admin/maintenance/gc"); toast(`Cleaned up ${r.expired_uploads} uploads, ${r.deleted_blobs} files`); route(); } }, "Run cleanup now")),
    h("div", { class: "panel" }, body),
  ];
}

async function backupsPage() {
  const list = await api("GET", "/v1/admin/backups");
  const body = list.length ? h("table", {},
    h("thead", {}, h("tr", {}, h("th", {}, "File"), h("th", { class: "num" }, "Size"), h("th", {}, "Created"))),
    h("tbody", {}, list.map(b => h("tr", {}, h("td", { class: "mono" }, b.file), h("td", { class: "num" }, bytes(b.size)), h("td", { class: "small muted" }, when(b.created_at))))))
    : h("p", { class: "empty" }, "No database backups yet.");
  return [
    h("div", { class: "bar" }, h("div", {}, h("h1", {}, "Backups"), h("p", { class: "sub" }, "Consistent database snapshots, written to the backup folder.")),
      h("button", { class: "primary", onclick: async (ev) => { ev.target.disabled = true; try { await api("POST", "/v1/admin/backups"); toast("Backup written"); } catch (e) { toast(e.message); } route(); } }, "Back up now")),
    h("div", { class: "panel" }, body),
    h("div", { class: "panel small muted" }, "Shared audio lives in the media folder. Back up the database first, then the media folder (for example with a NAS snapshot). See NAS_SETUP.md for the restore order."),
  ];
}

// ------------------------------------------------------------------ router

const RENDER = { overview: overviewPage, settings: settingsPage, users: usersPage, playlists: playlistsPage, transfers: transfersPage, backups: backupsPage };

async function route() {
  if (!session) {
    try {
      const r = await raw("GET", "/v1/admin/setup-state", undefined, false);
      if (r.ok && (await r.json()).needs_setup) return setupPage();
    } catch (_) { /* fall through */ }
    return signInPage();
  }
  const page = (location.hash || "#overview").slice(1);
  const render = RENDER[page] || overviewPage;
  shell(RENDER[page] ? page : "overview", h("p", { class: "muted" }, "Loading…"));
  try {
    const content = await render();
    if (session) document.getElementById("main").replaceChildren(...content);
  } catch (e) {
    if (session) document.getElementById("main").replaceChildren(errorBox(e));
  }
}

window.addEventListener("hashchange", route);
route();
