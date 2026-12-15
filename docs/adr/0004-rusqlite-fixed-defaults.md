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
  A mixed offer whose offered text representation is missing, unreadable,
  fails mid-read or exceeds the 10 MiB bound rejects the whole offer before the
  image is read (fail-closed). Do not change or clear the original clipboard or
  persist temporary payloads.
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
  cumulative decoded pixels and 250 MiB of retained original bytes including
  pinned images. Animation work counts the logical canvas for every frame,
  not just the first frame or the compressed frame rectangle.
  Validate MIME/content, dimensions and budget before decoding pixels or writing
  files; bound decoder allocations even for compressed or animated inputs.
  Generate static RGBA thumbnails on demand, at most 256 pixels per edge,
  without enlarging small images or persisting thumbnail files. This is a
  processing bound, not a newly defined thumbnail byte budget.
- Use the existing image decoder with only the four supported codecs enabled.
  PNG is static; APNG is rejected instead of accepting an unchecked animation.
  Match the offered MIME against the encoded format. JPEG must end with its EOI
  marker (`FF D9`) and GIF with its trailer byte (`3B`) at the final byte;
  truncated data or trailing bytes after the terminator are rejected. Validate
  GIF/WebP container framing and all animation frame bounds before pixel
  decoding. Reuse the already-transitive GIF parser in skip-decoding mode to
  inspect frames within the canvas and bounded input memory. Check WebP RIFF
  lengths, canvas/frame rectangles and embedded VP8/VP8L dimensions, including
  later frames, before the native decoder can allocate their pixel buffers.
  The WebP container animation flag and preflighted frame count must agree with
  the decoder.
- Decode and validate every compressed GIF/WebP frame after bounded metadata
  preflight. Check cumulative canvas pixels before requesting each decoded
  frame, decode exactly the preflighted frame count so no frame beyond the
  limit is requested, discard each frame buffer, and retain only the first
  static thumbnail. GIF validation also requires a valid LZW end code, no
  excess pixel data and valid palette indexes. Retain animation bytes verbatim
  for the destination; do not re-encode, flatten or play them in the popup.
- Image inspection checks bounded MIME/bytes and computes the content hash;
  the store preflights current byte availability before expensive validation.
  Only successful full validation constructs an immutable `ValidatedImage`
  proof with private fields. The synchronous insert wrapper uses that same
  validator and rejects sensitive captures first. Prepared insertion borrows
  that proof as a reusable proof without decoding or hashing again, but
  rechecks current dedup, pins, quota and retention before the transaction.
  Existing image duplicates are atomically rewritten from the validated
  original instead of reading and hashing a possibly missing/changed file on
  the UI thread.
- Application image work uses one shared executor: one active job, a queue of
  two jobs, and one admitted capture across inspection, validation and commit.
  The watcher uses a bounded channel and backpressures its producer, including
  image repeat hashing through that executor. It does not drop offers on queue
  saturation. IPC remains serviced while capture admission waits.
- Thumbnail jobs receive owned metadata descriptors with store-derived private
  paths. Reading regular files, bounded hashing, decoding and image restoration
  run on the image executor, without sharing SQLite with worker threads.
  Thumbnail capture and admission decisions live in a pure tracker outside
  iced. It requests only current image rows and retains cached and failed
  entries only while they match the current item ID and content hash;
  superseded or deleted rows cannot repopulate the cache. At most queue
  capacity plus one (three) thumbnail descriptors stay pending in the UI,
  including results awaiting delivery; this limit is derived from the
  executor's one active job plus two queued slots, not an independent numeric
  quota. Pending descriptors for deleted or replaced items remain counted
  until their result is delivered, then are released and discarded as stale.
  Thumbnails may use queue slots but leave one queue slot reserved for image
  restoration/copy, so thumbnails cannot make a restoration fail as busy.
  Restoration admission is immediate, never an unbounded wait; if non-thumbnail
  work occupies both slots it still reports a busy error rather than
  accumulating futures or encoded buffers.
- Keep SQLite updates, file staging, fsync and cleanup synchronous on the store
  owner as an explicit tradeoff; this is not a promise of zero UI-thread I/O.
  No layout, spacing, affordances, focus grace or key injection changes are
  part of this scheduling correction.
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
