# Glossary

Terms this project uses. One entry per term; the definition says what the
term means here, not what it means in general.

- **Applet** — the panel process. A single `cosmic-clipman` binary that owns
  the clipboard watcher, the SQLite store, the popup and the D-Bus interface.
  See `docs/adr/0001-single-applet-process.md`.

- **Applet button** — the icon the panel draws for the applet (`AppModel::view`).
  Clicking it toggles the popup.

- **Clip item** — one row of the history: text or an image, with its content
  hash, pin flag, timestamps and sensitive flag. Image metadata includes MIME,
  dimensions and byte length; original bytes live in a private hash-named file.
  Supported images are static PNG, JPEG, WebP and GIF; APNG is rejected.
  GIF/WebP animations remain in
  the original bytes; the thumbnail is static and the Paste/Copy-only target
  decides whether to play them. All animation frames must validate within the
  cumulative 40-million-pixel work limit; only the first thumbnail is retained.
  Named `Item` in the code.

- **Content hash** — SHA-256 of the clip payload, stored `UNIQUE`. A second copy
  of the same payload bumps the existing row's `accessed_at` instead of
  inserting a duplicate. Rejected sensitive captures never refresh legacy
  sensitive rows.

- **History** — the ordered set of clip items, pinned first, then by
  `accessed_at` descending.

- **Incognito mode** — the user-visible pause of recording. While on, the
  watcher still receives clipboard events but nothing is written. The popup,
  search and paste keep working.

- **Panel button** — see *Applet button*.

- **Pinned item** — a clip item the user marked to keep. Pinned items are
  exempt from the retention limit and from the timed purge of sensitive clips.
  Pinned images still count toward the image byte budget.

- **Popup** — the window the applet opens under its panel button. Search field,
  grouped history list, actions and the incognito toggle live here.

- **Paste** — putting a clip item back on the clipboard and injecting `Ctrl+V`
  into the previously focused window. The popup closes first; the keystroke
  waits for the clipboard write, the popup close event, and a focus-return
  grace (400 ms) so the compositor can hand keyboard focus back to the target.
  See `docs/adr/0003-paste-by-virtual-keyboard.md`.

- **Copy-only** — putting a clip item back on the clipboard without injecting a
  keystroke. The **Copy** action does this.

- **Paste failure notification** — the desktop notification shown when the
  compositor rejects the paste keystroke. It never contains clip content; the
  clip stays on the clipboard for a manual `Ctrl+V`.

- **Shortcut binding** — the entry in COSMIC's custom shortcut configuration
  that runs `cosmic-clipman --toggle`. `Super+V` is the default; the explicit
  install mode writes it. See `docs/adr/0009-shortcut-installed-by-cli.md`.

- **Retention limit** — the maximum number of unpinned items kept; older
  unpinned items beyond it are pruned on insert. Fixed at 500 shared between
  text and images. See
  `docs/adr/0004-rusqlite-fixed-defaults.md`.

- **Self-copy** — a clipboard change this applet caused by putting an item back
  on the clipboard. It is skipped by the watcher so pasting an item does not
  re-enter the history.

- **Sensitive clip** — clipboard content identified by the existing secret
  heuristic or an explicit secret marker from its source. New sensitive offers
  are not recorded, including mixed text/image offers, and their original
  clipboard is left untouched. Detection scans at most 64 KiB and can miss
  secrets; not every source provides a marker. Legacy sensitive history stays
  masked and retains its existing 30 s purge unless pinned. It cannot be
  newly pinned or searched by content, but Paste, Copy-only, delete and unpin
  remain available. There is no retroactive reclassification or cleanup.
  See `docs/adr/0004-rusqlite-fixed-defaults.md`.

- **Injected keymap** — the US XKB keymap compiled with libxkbcommon at paste
  time and uploaded to the compositor with the virtual keyboard, because
  cosmic-comp 1.10 rejects the protocol's `no_keymap` form. The key requests
  that follow use **evdev** keycodes (V is 47), not XKB keycodes, because the
  compositor forwards them unchanged to the focused client. See
  `docs/adr/0003-paste-by-virtual-keyboard.md`.

- **Toggle** — `cosmic-clipman --toggle`, the CLI mode that asks the running
  applet over D-Bus to open or close the popup. The COSMIC shortcut the user
  binds points at it. See `docs/adr/0006-popup-toggle-over-dbus.md`.

- **Watcher** — the thread inside the applet that subscribes to clipboard and
  primary-selection changes through `wl-clipboard-rs`
  (`watch::Watcher`). See `docs/adr/0002-capture-with-wl-clipboard-rs.md`.
