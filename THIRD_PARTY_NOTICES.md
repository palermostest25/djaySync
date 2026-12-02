# Third-party notices

## Code

djaySync does not include source code copied from other projects. Rust and Swift dependencies are fetched by their package managers under their own licenses (`Cargo.lock` pins exact versions; the GHCR image carries an SBOM). Dependency licences are predominantly MIT/Apache-2.0; `cargo audit` runs in CI.

## Test fixtures

`fixtures/upstream-djay5/tsaf_blobs.json` contains 14 djay Pro 5 database records (hex), used only as decoder test vectors:

- **djay-connect** — https://github.com/chrisle/djay-connect, commit `56fe8c66b827dedaa723a550344458b4d3df14b7` (via https://github.com/chrisle/djay-connect-rs, commit `dca477e63106f8d3a0f3fd0cd761cbc62969b7ba`, which carries unmodified copies). MIT License, Copyright (c) 2025 Chris Le. Captured by upstream from djay Pro for Windows 5.6.4 and macOS; contains track metadata and test file paths already published upstream.
- **setlist-sync** — https://github.com/mathiassp/setlist-sync, commit `7fa53459af175426df4604e64970c48c6b8e9b85`, file `src/setlist_sync/djay/playlist.py`. MIT License, Copyright (c) 2026 Mathias Spiessens.

MIT License text (applies to the fixtures above):

> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions: The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND.

## Research references (consulted, not copied)

| Project | Commit | License | Use |
|---|---|---|---|
| alex-foster-personal/opendj | `0cc6da16de8a5bbd2a48c2e924f76091c702d6ab` | Apache-2.0 | Notes on TSAF tokens, YapDatabase tables and writer safety rails |
| openwave-studio/opendj | `f837bb3d93e0387f61ff303df0dc655241e99c88` | GPL-2.0 | Not consulted for code (license incompatible) |
| AndrewBarba/setlist | `22c441cd80cd8208546608d12badf35297a701e2` | MIT | Reviewed, not used |
| ofstudio/djay-tools | `35e7513d9969e4bfc591c449043573bf4fe362b9` | Apache-2.0 | Reviewed, not used |
| vorssaint/vorssaint-utils | (main, 2026-12) | GPL-3.0 | UI layout inspiration only (screenshots); no code |

## Container images

- `gcr.io/distroless/cc-debian12:nonroot` (Debian packages; see the image's own notices).
- `cloudflare/cloudflared` (optional; Apache-2.0).

djay and djay Pro are trademarks of Algoriddim GmbH. djaySync is not affiliated with Algoriddim.
