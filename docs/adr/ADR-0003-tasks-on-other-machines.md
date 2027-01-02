# ADR-0003: Tasks on other machines

Status: accepted.

## Context

hc reaches other machines (`hc machine add`): `hc ls` and `hc events` include their terminals as
`<machine>/t7`, and `hc run`, `hc exec`, `file.read`, `file.write` and `doc.*` take the machine to
act on. Waddle read its tasks, transcripts and first messages from this machine's disk, and
`waddle split` reached the window over a local socket.

## Decision

- A whole task lives on one machine: its folder `~/.waddle/tasks/<task-slug>/` there, its
  worktrees, chats and terminals. New task picks the machine; the sidebar tags a task with its
  machine.
- A path on another machine is written `<machine>:<path>` wherever Waddle keys by folder
  (sessions, tabs, the sidebar, terminals' working directories), and taken apart where Waddle calls
  hc. Local paths are absolute, so the two never mix.
- Each machine runs `waddle` from hc's `PATH` there, built by the owner for that machine. Its
  bridge runs chats as here, and `waddle remote …` (through `hc exec`) does what Waddle does on
  disk here: list the task folders, links, scanned projects, bots, local sessions and installed
  agents, make and remove tasks and bots, apply session metadata patches, and look up merge
  requests with that machine's `git`, `glab` and `gh`.
- Each machine's `sessions.json` is the source of truth for its own started and bot sessions.
  `waddle remote tasks` reports them so another server binds their `pd-*` and `bot-*` bridges to
  chats and bots instead of raw terminals; metadata edits (create, title, archive, options, seen)
  route back via `waddle remote session`, which updates a live `waddle serve` over `waddle.sock`
  or edits `sessions.json` on disk when no server is running there.
- When two machines' servers link to each other, each lists the other's sessions too. Only the
  server on a chat's own machine notifies about it and titles it.
- Remote terminals outside tasks are listed under Terminals with their machine tag, and standalone
  shell tabs can target any connected machine via `hc run --on <machine>`.
- Bots live in `~/.config/waddle/bots/<name>/` on whichever machine owns them, with names unique
  across all connected machines. `MEMORY.md` for a remote bot is served through `waddle serve` via
  `hc file read`.
- Waddle reads a remote transcript via `waddle remote transcript` (tailing the last 2 MiB with
  carried pre-cut state and paging older history on request, falling back to `hc file read` line
  offsets against older remote binaries), and writes first messages and large messages there with
  `hc file write`.
- `waddle split` on another machine adds the split to the hc document `waddle-splits` there.
  Waddle hears the document change as an hc event, places the splits and clears the document.
- Pending remote `sudo` approval prompts mirror to the hc document `waddle-sudo` on the server that
  received them; peer `waddle serve` instances hear the `doc` event via `hc events`, show the
  Allow/Deny prompt locally, and route answers back via `waddle remote sudo-answer` over `hc exec`.

## Consequences

- Every machine needs a `waddle` as new as the window's for remote tasks and bots; a missing or
  failing one shows as an error and that machine's tasks and bots are not listed (standalone shells
  still work through `hc`).
- Duplicate bot names across machines are rejected on creation and ignored if present on disk.
- A split made while Waddle could not hear the machine is dropped when the machine is next listed,
  as one made while Waddle is closed here.
