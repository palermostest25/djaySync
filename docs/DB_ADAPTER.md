# djay library adapter

Code: `crates/djay-adapter`. Diagnostics: the `djaysync` CLI (`crates/cli`).

## Locating the library

Defaults (hints only): `~/Music/djay/djay Media Library.djayMediaLibrary/MediaLibrary.db` (macOS), `%USERPROFILE%\Music\djay\djay Media Library\MediaLibrary.db` (Windows), plus any `*.djayMediaLibrary` bundle in `~/Music/djay`. If more than one exists the user must choose; nothing is guessed. Discovery never creates or migrates files. Paths must be regular files (symlinks refused) with a SQLite header. App version/build come from the bundle's `Info.plist` via `plutil`.

## Reading safely

- The live database is opened `SQLITE_OPEN_READ_ONLY` with `query_only` (never `immutable=1`, never a checkpoint).
- Every read goes through a **snapshot**: the SQLite online-backup API copies one consistent committed state (including WAL frames) into a private `0700` directory, `quick_check` runs on the copy, and the copy is deleted afterwards. Tested with an uncheckpointed WAL: the snapshot sees the committed data and the WAL is not truncated.
- The library is a YapDatabase store: `database2(rowid, collection, key, data, metadata)` plus extension tables. Values are TSAF-encoded.

## TSAF

`src/tsaf.rs` implements a strict, bounded decoder/encoder. The grammar was derived for this project from published djay Pro 5 records (MIT-licensed fixtures of chrisle/djay-connect and mathiassp/setlist-sync) and notes in alex-foster-personal/opendj (Apache-2.0); no code was copied.

```
header  "TSAF" u16(3) u16(3) u32 object_count u32 0 u32 string_count
0x00 null · 0x08 inline string · 0x05 u8 string back-reference
0x0f u8 · 0x13 f32 (4-aligned) · 0x14 f64 (8-aligned) · 0x30 date f64 (8-aligned)
0x2b object: class, then (value key)* , 0x00
0x0b / 0x0c array: u32 count (4-aligned), values
0x21 URL: value, value · 0x2d enum u8 · 0x2e nullary marker
```

Strings are interned: the first occurrence is inline, repeats are back-references. Self-checks: object and string counts must equal the header, padding must be zero, the root must consume the BLOB, depth ≤ 32, size ≤ 16 MiB, strings ≤ 64 KiB, valid UTF-8. Unknown tags are errors. All 14 published records decode and **re-encode byte-identically**. Property tests feed random and mutated bytes (never panics) and random trees (round-trip).

A record is only rewritten if it is **canonical** (its re-encoding equals the original), and edits change values in place, so unknown fields and field order survive. Records are never cloned from templates.

## Model (djay 5 observations — hypotheses for djay 6)

| Collection | Class | Used fields |
|---|---|---|
| `mediaItemPlaylists` | `ADCMediaItemPlaylist` | `uuid`, `name`, `parentUUID`, `type` (0x2e for user playlists), `itemUUIDs` (0x0c array) |
| `mediaItemPlaylistItems` | `ADCMediaItemPlaylistItem` | `uuid`, `playlistUUID`, `mediaItemUUID` |
| `mediaItems` | — | `title`, `artist`, `album`, `duration` (display) |
| `localMediaItemLocations` / `globalMediaItemLocations` | `ADCMediaItemLocation` | `titleIDs`, `sourceURIs` (file URLs / provider URIs) |

A playlist is shareable only if it is static, has only the known fields, and its `itemUUIDs` agree exactly with its item rows. Folders, the root and anything else are listed read-only with a reason.

## Write safety pipeline (`src/writer.rs`)

Writes are attempted only when the compatibility registry enables the specific capability for the exact build, the user has given consent, and no performance lock is on. Then:

1. **Gates** — capability, validated creation shape, valid identifiers/names, every touched playlist has a precondition.
2. **djay closed** — process probe; probe failure counts as "running".
3. **Exclusive lock** (`flock`) and **crash recovery** of earlier journals.
4. **Preconditions** on a fresh snapshot: the exact native content hash the plan was made from (so unsent edits in djay are never overwritten); targets must be canonical, shareable, and reference tracks that exist.
5. **Backup** with the online-backup API, `quick_check`, SHA-256, manifest; refused if space is short (needs DB+WAL+20 % plus the free-space reserve).
6. **Journal** `intent` (fsynced) with pre- and post-state hashes.
7. `BEGIN IMMEDIATE` with a 2 s busy timeout; probe again; re-check preconditions inside the lock.
8. **Digest** of every table except the rows the plan may touch.
9. **Apply** the minimal row-level change: playlist/item rows, relationship edges, playlist index, the two YapDatabase view tables (only if a playlist spans at most one page), `yap2` snapshot counter (only if it is an integer).
10. **Verify** in the transaction: read back exact order/name, canonical records, `quick_check`, unrelated-data digest unchanged, probe again. Any mismatch → rollback.
11. `COMMIT`, journal `committed`, re-read from a new snapshot, journal `verified`.

**Recovery** classifies unfinished journals by the *actual* state: equals post-state → verified; equals pre-state → aborted; anything else → *uncertain*, which blocks all further writes until a person resolves it. Nothing is replayed and no backup is restored automatically. A full restore (`backup::restore`) requires djay closed and explicit confirmation, and makes a safety backup first.

Tested on synthetic libraries: blocked by default, reorder/add/remove with unrelated data untouched (rollback and WAL modes), create and rename, djay running, probe failure, djay launched at each probe point (rolls back), native edit after planning, insufficient backup space, unknown track, crash recovery in all three outcomes, corrupt/foreign/symlinked files, restore.

## Known unknowns (must be answered on real djay 6)

- Whether djay 6 uses the same collections/classes/fields, `0x2e` semantics, wider string references (>255) and the same view/relationship tables.
- Whether djay rebuilds YapDatabase views itself (then they should not be written) and what `metadata` holds.
- CloudKit tables (`cloudKit_*`): whether new rows must be queued for iCloud, or iCloud overwrites local changes.
- Full-text search rows for playlists.
- An app-supported way to register a new local file (bookmark data is device-specific and is never copied).
