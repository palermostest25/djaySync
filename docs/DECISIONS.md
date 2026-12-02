# Engineering decisions

1. **Rust core, SwiftUI shell.** Domain logic, adapter, sync engine, server and agent are Rust (one workspace, shared types). Swift is a thin UI talking to the agent over JSON-lines on a Unix socket instead of FFI/UniFFI: simpler to build, the agent must run without the UI anyway, and the protocol is testable from any language.
2. **Menu bar first** (user request): `LSUIElement` app; the menu bar panel is the main UI, with Settings and an optional library window. Visual structure inspired by Vorssaint (icon tab strip, grouped cards, Settings/Quit footer, sidebar-grouped Settings). Vorssaint is GPL-3.0; no code was used.
3. **Swift Package instead of an Xcode project**, assembled into an `.app` by `scripts/build-macos.sh`. Reviewable text files, buildable in CI with `swift build`.
4. **Operation log with a per-playlist sequencer, not a CRDT.** The server is authoritative; ops carry neighbour anchors; one deterministic `apply` function on server and clients. Simple, testable, no clocks.
5. **Shadow-based native diffing.** The device keeps the last native state it observed or wrote; differences are user edits. Prevents echo and never overwrites unsent native edits (write preconditions on the exact native hash).
6. **Anchor fallback**: after → before → head intent → end. Added after a two-device test showed a "move to top" falling to the end when its anchor was concurrently removed.
7. **Strict TSAF codec with canonical round-trip** rather than marker scanning or blob cloning. Edits are in place; unknown data survives; non-canonical records are never rewritten.
8. **Writes disabled for all builds** until real djay 6 evidence exists; exact-match registry, no wildcards. Read-only is a first-class mode.
9. **No automatic registration of new local files.** Device-specific bookmarks can't be fabricated safely; downloaded files are matched by SHA-256 once the user adds them to djay.
10. **Matching = exact bytes or exact provider ID only.** Title/artist matches are suggestions. Remixes/edits are never auto-matched.
11. **SQLite everywhere** (server, client state, hash cache), separate from djay's DB. One mutex-guarded connection on the server is plenty for a home NAS and keeps transactions obvious.
12. **Server config: env/file defaults + runtime overrides from the web UI** stored in the DB (user request). Deployment settings (paths, URL, admin exposure) stay env-only.
13. **Embedded web UI** (plain HTML/CSS/JS in the binary, strict CSP), no frontend build, no framework. `lan-only` by default.
14. **Distribution via GHCR** (user request): multi-arch image built by cross-compiling (no QEMU), distroless non-root, compose pulls `ghcr.io/palermostest25/djaysync-server`.
15. **Downloads go straight to a destination-side partial file** and are renamed in place on the same volume; the cache directory holds only disposable data. Avoids double space use and never exposes partial files.
16. **Volume identity** = mount point + device; a missing or remounted-elsewhere destination pauses transfers.
17. **Bounded web of limits**: ops/batch 500, entries 20 000, names 255 chars (never truncated), JSON 1 MiB, chunks ≤ 64 MiB.
18. **Admin UI uses bearer tokens in sessionStorage, no cookies**: no CSRF surface; XSS mitigated by CSP and `textContent`-only rendering.
19. **Rust toolchain pinned in the Dockerfile** (`rust:1.99.1-bookworm`), runtime and cloudflared pinned by digest.
20. **MIT license** for this project; third-party code is not vendored (fixtures only, attributed).
