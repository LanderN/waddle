# ADR-0003: Tasks on other machines

Status: accepted.

## Context

Each machine runs its own `waddle serve` bound on a Tailscale address alongside local `hc`
sessions. A user working across multiple machines wants every machine's tasks, bots, chats,
terminals, diff reviews, markdown images, and remote `sudo` prompts in one Waddle window and web
UI without coupling Waddle's RPCs to `hc machine`.

## Decision

- Each machine runs `waddle serve` over its own local `hc`, disk, git repos, and `waddle.sock`.
  `hc::list` ignores `hc machine` peers so inter-bot `hc send <machine>/bot-<name>` setups do not
  duplicate terminals in Waddle.
- Peers are configured explicitly as `"peers": { "<name>": "http://<host>:<port>" }` in
  `settings.json` (and editable in Settings → Machines), relying on Tailscale for network
  authentication (ADR-0004).
- A server connects to each configured peer over WebSocket at `/ws?peer=1` with automatic
  reconnect. On `/ws?peer=1`, a server exports only its own local state (never re-exporting its
  own peers), so two machines can peer with each other without loops.
- A whole task lives on one machine: its folder `~/.waddle/tasks/<task-slug>/` there, its
  worktrees, chats and terminals. New task picks the machine; the sidebar tags a task with its
  machine.
- A path on another machine is written `<machine>:<path>` wherever Waddle keys by folder
  (sessions, tabs, the sidebar, terminals' working directories, `/api/image` paths), and a terminal
  address on another machine is written `<machine>/<address>`. Local paths are absolute, so the
  two never mix.
- All remote operations route over the peer's `/ws?peer=1` connection:
  - State snapshots and live deltas (`SessionsChanged`, `TerminalsChanged`, `TasksChanged`,
    `BotsChanged`, `AutomationsChanged`, `SudoRequestsChanged`) flow directly over the WebSocket
    with `<peer>:` / `<peer>/` prefixing.
  - Per-client streams (transcript subscriptions, history paging, diff reviews, background command
    output, and `ghostty-vt` terminal attach/frames/images/input) multiplex over the single peer
    link via `PeerWrap` / `PeerReply` keyed by downstream client stream id.
  - Creation and lifecycle operations (shells, chats, tasks, bots, task/bot removal, session edits,
    `sudo` answers, bot schedule edits) forward directly to the owning peer; `waddle split`
    broadcasts `PeerSplit` to connected peers so agent splits place in peer windows too.
  - HTTP endpoints for remote assets (`/api/image?path=<peer>:...`, `/api/bots/<name>/memory`,
    `/api/sessions/<id>/upload`) proxy directly to the owning peer's HTTP server.
- Only the server on a chat's own machine notifies about it, titles it, and runs its scheduled
  prompts.
- Bots live in `~/.config/waddle/bots/<name>/` on whichever machine owns them, with names unique
  across all connected machines.

## Consequences

- Remote machines need a running `waddle serve` reachable over the tailnet; there is no `hc exec`
  fallback.
- Remote chats have the same live transcripts, `ghostty-vt` terminals, background command output,
  markdown images, `waddle panes`, `waddle ls`, `waddle split`, `waddle chat new`, `waddle task`,
  `waddle show`, and `sudo` prompts as local chats.
- Duplicate bot names across machines are rejected on creation and ignored if present on disk.
- A split made while a peer WebSocket is disconnected is not queued for later placement.
