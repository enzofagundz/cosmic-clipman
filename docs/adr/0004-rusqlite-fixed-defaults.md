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
