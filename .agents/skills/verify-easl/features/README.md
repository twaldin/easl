# Easl verification map

Read [verify-easl](../SKILL.md) for guest claims, launch, Doctor, capture, export, and cleanup. Every journey starts in an isolated guest home at the recorded head, with Doctor passing. Native actions go through `scripts/dev.sh input`; CLI actions go through `scripts/dev.sh cli`. Set the correct `EASL_DEV_HOME` on every command. Never use a production board.

## Features

- [Local board basics](local-board.md) covers creation, selection, title-bar movement, undo, and drawing.
- [Easl Desktop notice](desktop-notice.md) covers its download, closing, installed app, and menu item.
- [Move tool](move-tool.md) covers body drags, groups, cancellation, and input isolation.
- [Unreadable boards](unreadable-boards.md) covers refusal, recovery copies, restore, and migration.
- [Board saves](board-saves.md) covers main-thread save attribution, delayed worker writes, default and modal completion, and idle-cost comparisons.
- [Terminals](terminals.md) covers native creation, typing, persistent sessions, and remote ownership.
- [Composer](composer.md) covers focus, targets, sending, mentions, text editing, history, and delivery receipts.
- [Prompt delivery](prompt-delivery.md) covers lost replies, non-delivery, reconciliation, and unsupported hosts.
- [Browser tiles](browser-tiles.md) covers native navigation, browser automation, and a relay between two instances.
- [Tile scrolling and board panning](browser-scroll.md) covers content-first directional ownership, all tile kinds, Space-drag, phased gestures, remote relay, and unchanged tile/viewport geometry.
- [Remote boards](remote-boards.md) covers scratch easld over guest-loopback SSH, synchronization, and closure.
- [Remote image previews](image-previews.md) covers display-sized reads, zoom detail, original selection, and old hosts.
- [Keyboard shortcuts](keyboard-shortcuts.md) covers native key routing and editable bindings.
- [Desktop walkthrough steps](walkthrough.md) covers all four Step shortcuts and View items, typing handoff, and framing above the Prompt dock.
- [HTML and video tiles](html-video.md) covers live HTML, native playback, seeking, and remote controls.
- [Questions and expiry](questions-expiry.md) covers CLI creation, native answers, cancellation, expiry, and archive retention.
- [Note math](note-math.md) covers native inline and display formulas, source fallback, and literal code.
- [Delegated text measurement](text-measurement.md) covers exact size parity, off-main layout, and remote layout checks during native terminal input.
- [Note Mermaid](note-mermaid.md) covers isolated rendering, preparation and render deadlines, centred image layers, cold launch, hostile inputs, and process cleanup.
- [Graph diagrams](graph-diagrams.md) covers authored knowledge, statuses, source badges, and expanded detail.
- [Graded questions](graded-questions.md) covers correct and wrong answers with optional confidence.
- [HTML keyboard ownership](html-keyboard.md) covers Return, editable clicks, Escape, autofocus, and document grants.
- [HTML page messages](html-send.md) covers native Submit notices, explicit labelled inbox reads and answers, inert load/timer sends, consumed gestures, and flood refusals.
- [HTML and note object links](html-go-to.md) covers strict same-board targets, native click and Enter permission, question-context framing, Navigate Back, remote viewer-local navigation, and performance comparison.

## Proof and failure reporting

Each feature file lists entry points and sub-feature IDs. Cover every listed entry point before claiming the whole feature works. One acceptance smoke journey does not qualify the rest of the map.

Capture before, action or intermediate, and after states through exact-PID/window CuaDriver requests. Save unique PNGs and receipts, inspect the exported images, and pair them with CLI or filesystem readback. Record the feature ID, entry point, actual head, guest, native identity, and result with each claim. Keep failures and unmet preconditions. Never replace a failed native path with an API mutation and call it a pass.

The map contains recipes, not recorded passing results. The acceptance smoke exercises one journey. Performance claims also require [the performance procedure](../performance.md). After cleanup, confirm that evidence still exists outside scratch.
