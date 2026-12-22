# ADR-0004: Client-server split and web UI

Status: accepted.

## Context

ADR-0002 anticipated web and iOS clients talking to a server on top of herdr-core (`hc`). Waddle's GPUI UI (`gpui-kit`) can compile to `wasm32-unknown-unknown` via `gpui_platform_web`, while its host integrations (`hc`, `waddle.sock`, filesystem state, `forge`, `probes`, and `ghostty-vt`) are native-only.

## Decision

- Waddle is a Cargo workspace of four crates:
  - `waddle-protocol`: pure Rust data models, layout tree, JSONL transcript parser, terminal frame types, and WebSocket wire protocol (native and `wasm32`).
  - `waddle-ui`: shared GPUI views (`Waddle`, `ChatView`, `TerminalView`, sidebar and its footer) talking solely through a `Client` WebSocket transport and `HostHooks` (native and `wasm32`).
  - `waddle-web`: `cdylib` (`wasm32-unknown-unknown`) booting `waddle-ui` on GPUI's single-threaded web canvas, fetching host fonts and static assets from `waddle serve`.
  - `waddle`: native binary housing `waddle serve`, the desktop GUI client, `waddle bridge`, `waddle split`, and `waddle remote`.
- Desktop and web clients both connect to `waddle serve` over `/ws`. Starting `waddle` without `--url` discovers or auto-starts a local `waddle serve` daemon.
- `waddle serve` is the single authority for `sessions.json`, `layout.json`, `waddle.sock`, `hc` polling, merge-request lookups, status probes, and transcript tailing. Pane layout syncs live across connected clients; window bounds, `ui_scale`, sidebar toggle, zoom and the pane a client shows in tab view (when its window is too small for the tab's splits) remain per-client. Layout ops that may add a pane carry the client's main area, which new splits fit in; a client in tab view sends none, and the server keeps the last area it got.
- A client subscribing to a transcript from the start gets only its last 2 MiB, in whole lines; it asks for the page before that (`LoadTranscriptHistory`) when its chat shows its top row, and parses each page in front of what it holds. The server sends the tail led by stand-ins for the lines before it that set state the tail still needs (the bridge's latest `started` line and its `defaults` since, messages on their way to claude or left unsent, tasks still running, and the Agent calls the tail's lines refer to by tool id or subagent task id, also those a later chunk or an older page refers to); it reads each transcript once for them and keeps what it found next to it (`<id>.carry.json`, with the byte offset it covers). The client ignores a carried Agent call or task start it already holds, so a page holding the original reads as the whole file does. Each chat view (a session's main chat, or one subagent's view of it) subscribes and pages on its own, keyed by the subagent's tool id, and gets only the chunks and pages for its own offsets. Remote transcripts use the same tail, carry, and history paging via `waddle remote transcript` (falling back to line-offset `hc file read` against older remote binaries).
- `ghostty-vt` runs on `waddle serve`. Each attached terminal runs a server-side `ghostty-vt` actor that parses `hc` streams, handles PTY replies directly, encodes client key and mouse events, and streams dirty-row `TermFrame` updates to subscribed clients. The selection lives in that terminal, so all its clients share it: clients send pointer steps (`TermSelect`) that Ghostty's selection gestures turn into cell, word or line selections, and each frame carries the selected cells, the wrapped rows, OSC 8 link targets and whether the program tracks the mouse. Kitty graphics images are stored by that terminal too: a frame lists the image placements in its viewport (only when they changed), and each client gets an image's pixels once, as PNG in a `TermImage` message before the first frame placing it, with the ids it can drop once the terminal deletes them. Clients find URLs in those rows and open links themselves. The most recently active client leads a terminal's `cols × rows`.
- `waddle serve` hosts the static `waddle-web` bundle, `/api/fonts`, and `/assets/icons/*.svg` alongside `/ws`, relying on localhost or Tailscale (`tailscale serve`) for TLS and authentication.

## Consequences

- `waddle-ui` has no `ghostty-vt`, `libc`, `std::fs`, or `std::process` dependencies on `wasm32` and uses `gpui-kit`'s pure-Rust `syntect` feature in place of C `tree-sitter` grammars on web.
- Desktop and browser views stay in sync on tasks, sessions, transcripts, agent splits, and pane layouts with no dual writers to `sessions.json`, `layout.json`, or `waddle.sock`.
