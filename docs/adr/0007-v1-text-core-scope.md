# 7. v1 scope: text core; images and snippets in phase 2

## Status

Accepted.

## Context

The original ships text and images, snippet templates with `${date}`,
`${time}` and `${clipboard}`, filter tabs, date grouping, link and code
badges, per-item character counts, six settings panes, three themes, opacity
and font controls, backup/restore, an update checker, and twenty designed edge
states. Porting all of it before proving capture, persistence and paste on
COSMIC would invert the risk order: the ports that depend on system integration
would arrive last.

## Decision

v1 is the text core:

- capture of text clips with SHA-256 deduplication, the 10 MiB payload limit and
  the original's MIME preference order (`text/plain*`, then `UTF8_STRING`,
  `STRING`);
- search over text, pinned-first ordering, pin/unpin, delete one, clear
  unpinned with confirmation, retention at 500;
- incognito mode, sensitive detection with masking and the 30-second purge;
- date grouping in the list and the empty / no-results states;
- paste by `Ctrl+V` (ADR 3) and copy-only.

Phase 2, in this order: images (`image/*` to files `0600`, hash-named), then
snippets with variable expansion.

The image phase reuses the same watcher, store and clipboard writer for PNG,
WebP, JPEG and GIF. One mixed offer produces one item, preferring
PNG > WebP > JPEG > GIF > text, regardless of offered order. Source secret
marking or sensitive supported text rejects the whole offer first, before
receiving the selected image. Preserve original bytes across restarts, expose
format/dimensions and a bounded static thumbnail, and retain the same history
actions, Incognito mode and Self-copy handling. Text remains searchable; image
items are excluded from textual search. Animated GIF/WebP use only a first-frame
static thumbnail; original animation bytes and MIME are restored for the
destination to handle. Validation checks all compressed frames, discards their
buffers, and rejects animation work above 40 million cumulative canvas pixels.
Inspection, validation and thumbnail work are serialized with bounded admission;
the popup does not read, hash or decode thumbnail files. Snippets and other
excluded features are not part of this work.

Deliberately out of scope, and listed with reasons in
`docs/compatibility.md`: backup/restore UI, update checker, appearance and
font and opacity settings, filter tabs and link/code badges and character
counts, terminal-aware paste, i18n beyond the template's English strings.

## Consequences

- Every acceptance criterion in v1 is testable on the development session
  without building UI scaffolding for features not yet wired.
- The store reuses `content_type`; phase 2 adds image metadata through a small
  versioned migration. File paths are derived from content hashes, not a
  persisted external path.
- Nothing is dropped silently: each omission has a row in the compatibility
  document.
