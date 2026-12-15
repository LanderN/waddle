# ADR-0004: Client-server split and web UI

Status: accepted.

## Context

ADR-0002 anticipated web and iOS clients talking to a server on top of herdr-core (`hc`). Paddock's GPUI UI (`gpui-kit`) can compile to `wasm32-unknown-unknown` via `gpui-pre-web`, while its host integrations (`hc`, `paddock.sock`, filesystem state, `forge`, `probes`, and `ghostty-vt`) are native-only.

## Decision

- Paddock is a Cargo workspace of four crates:
  - `paddock-protocol`: pure Rust data models, layout tree, JSONL transcript parser, terminal frame types, and WebSocket wire protocol (native and `wasm32`).
  - `paddock-ui`: shared GPUI views (`Paddock`, `ChatView`, `TerminalView`, sidebar and its footer) talking solely through a `Client` WebSocket transport and `HostHooks` (native and `wasm32`).
  - `paddock-web`: `cdylib` (`wasm32-unknown-unknown`) booting `paddock-ui` on GPUI's single-threaded web canvas, fetching host fonts and static assets from `paddock serve`.
  - `paddock`: native binary housing `paddock serve`, the desktop GUI client, `paddock bridge`, `paddock split`, and `paddock remote`.
- Desktop and web clients both connect to `paddock serve` over `/ws`. Starting `paddock` without `--url` discovers or auto-starts a local `paddock serve` daemon.
- `paddock serve` is the single authority for `sessions.json`, `layout.json`, `paddock.sock`, `hc` polling, merge-request lookups, status probes, and transcript tailing. Pane layout syncs live across connected clients; window bounds, `ui_scale`, and sidebar toggle remain per-client.
- A client subscribing to a local transcript from the start gets only its last 2 MiB, in whole lines; it asks for the page before that (`LoadTranscriptHistory`) when its chat shows its top row, and parses each page in front of what it holds. Remote transcripts (line offsets through `hc`) still replay in full.
- `ghostty-vt` runs on `paddock serve`. Each attached terminal runs a server-side `ghostty-vt` actor that parses `hc` streams, handles PTY replies directly, encodes client key and mouse events, and streams dirty-row `TermFrame` updates to subscribed clients. The selection lives in that terminal, so all its clients share it: clients send pointer steps (`TermSelect`) that Ghostty's selection gestures turn into cell, word or line selections, and each frame carries the selected cells, the wrapped rows, OSC 8 link targets and whether the program tracks the mouse. Kitty graphics images are stored by that terminal too: a frame lists the image placements in its viewport (only when they changed), and each client gets an image's pixels once, as PNG in a `TermImage` message before the first frame placing it, with the ids it can drop once the terminal deletes them. Clients find URLs in those rows and open links themselves. The most recently active client leads a terminal's `cols × rows`.
- `paddock serve` hosts the static `paddock-web` bundle, `/api/fonts`, and `/assets/icons/*.svg` alongside `/ws`, relying on localhost or Tailscale (`tailscale serve`) for TLS and authentication.

## Consequences

- `paddock-ui` has no `ghostty-vt`, `libc`, `std::fs`, or `std::process` dependencies on `wasm32` and uses `gpui-kit`'s pure-Rust `syntect` feature in place of C `tree-sitter` grammars on web.
- Desktop and browser views stay in sync on tasks, sessions, transcripts, agent splits, and pane layouts with no dual writers to `sessions.json`, `layout.json`, or `paddock.sock`.
