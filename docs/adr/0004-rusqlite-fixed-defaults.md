# 4. SQLite through rusqlite, fixed defaults, no settings UI

## Status

Accepted.

## Context

The original stores history in one SQLite database (`entries`, `snippets`,
`settings`) with WAL mode, SHA-256 deduplication, a retention limit between 50
and 5000 configurable in a six-pane settings dialog, an auto-clear delay for
sensitive clips (10–300 s, default 30), and a small key/value table holding the
preferences.

The port's v1 is a text-only core. A settings surface, an appearance section, a
theme system and an update checker are all out of scope (ADR 7), and the two
numbers that matter have a defensible default: a history of 500 and a 30-second
sensitive timeout.

## Decision

- Store through `rusqlite` with the bundled SQLite: synchronous API, no async
  runtime, no second connection, WAL mode, and `PRAGMA user_version` for
  migrations.
- Keep the original's schema shape where it costs nothing: `entries` with a
  `content_hash TEXT NOT NULL UNIQUE`, `pinned`, `created_at`, `accessed_at`,
  `sensitive`, plus indexes on `accessed_at DESC` and `content_hash`.
- Fixed constants in one module: retention limit 500, sensitive timeout 30 s,
  scan limit 64 KiB, maximum payload 10 MiB (the original's own limit).
- Data directory `~/.local/share/cosmic-clipman/` created `0700`, database file
  and sidecars `0600`.
- Reject new sensitive captures before persistence, combining the existing
  heuristic with source signaling. Presence of the offered MIME
  `x-kde-passwordManagerHint` rejects the entire offer without reading it.
  Sensitive text in a mixed text/image offer also rejects the entire offer.
  Do not change or clear the original clipboard or persist temporary payloads.
- Enforce the heuristic and caller-provided sensitive flag at the store insert
  boundary for every caller, before deduplication. A duplicate of a legacy
  sensitive row does not refresh timestamps, change its flag or postpone purge.
- Do not migrate, reclassify or additionally delete legacy sensitive rows.
  Preserve masks, existing pins and the current 30-second purge of unpinned
  rows. Block new sensitive pins and content search, including in-memory
  filtering; keep Paste, Copy-only, deletion and unpinning available.
- Extend the existing store with image MIME, dimensions and byte length.
  Original PNG, JPEG, WebP and GIF bytes are stored unchanged in hash-named files,
  private from creation (0600), inside an images directory private from creation (0700).
  Database, lock and SQLite sidecars remain private. No externally supplied
  image paths are used.
- Keep 500 unpinned items shared between text and images. Pinned items remain
  exempt by count. Images have fixed limits of 10 MiB per file, 40 million
  decoded pixels and 250 MiB of retained original bytes including pinned images.
  Validate MIME/content, dimensions and budget before decoding pixels or writing
  files; bound decoder allocations even for compressed or animated inputs.
  Generate static RGBA thumbnails on demand, at most 256 pixels per edge,
  without enlarging small images or persisting thumbnail files. This is a
  processing bound, not a newly defined thumbnail byte budget.
- Use the existing image decoder with only the four supported codecs enabled.
  Match the offered MIME against the encoded format, require a complete JPEG
  end marker and validate GIF/WebP container framing and all animation frame
  bounds before pixel decoding. Reuse the already-transitive GIF parser in
  skip-decoding mode to inspect frames within the canvas and bounded input
  memory. Check WebP RIFF lengths, canvas/frame rectangles and embedded VP8/VP8L
  dimensions, including later frames, before the native decoder can allocate
  their pixel buffers.
- Decode pixels only for the first frame of GIF/WebP, never collect/decode an
  animation for thumbnails. Subsequent frames receive structural/header checks,
  not full compressed-pixel verification. Retain animation bytes verbatim for
  the destination application; do not re-encode, flatten or play them in the
  popup. Existing byte, pixel, quota and privacy limits apply to all formats.
- Evict oldest unpinned images by access time (then ID) when space is needed;
  reject the new image if pins prevent space. Fully validate/decode and stage
  the new private file before committing metadata, quota eviction and retention
  together. Roll back failed database writes and remove their new file; never
  delete old files before a successful metadata commit.
- Queue deleted image hashes durably in the same SQLite transaction. Unlink
  originals after commit, reporting failures and retrying pending cleanup before
  further inserts and on restart. A failed unlink may leave pending disk bytes,
  not a false successful deletion. Staging can transiently require one additional
  input file beyond the retained-byte budget. Take a local single-store file
  lock so restart recovery can safely remove interrupted staging/orphan files.
  No persistent thumbnail files require separate cleanup.
- Restore image bytes and their original MIME only after a bounded read and
  hash verification; missing or changed files fail without writing a clipboard
  replacement or starting Paste.

## Consequences

- Deduplication, pruning and the timed purge are pure store operations and are
  unit-tested against a temporary directory, no compositor involved.
- The 64 KiB heuristic scan remains unchanged and may have false negatives.
  Source markers are not universally supplied; this is neither universal
  secret protection nor forensic erasure. No OCR, image classifier, vault,
  network calls or clipboard-content logging are introduced.
- A future settings surface reads the same constants through one accessor; the
  schema already tolerates a `settings` table if it is needed later.
- Behaviour differences from the original (no configurable limit, no
  configurable auto-clear) belong in `docs/compatibility.md`.
