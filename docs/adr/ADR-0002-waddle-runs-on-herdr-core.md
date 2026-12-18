# ADR-0002: Waddle runs on herdr-core

Status: accepted. Supersedes [ADR-0001](ADR-0001-waddle-is-a-paseo-daemon-client.md).

## Context

ADR-0001 made Waddle a client of the Paseo daemon. A working version of it was built, and it is
kept under the tag `archive/paseo-client`. The owner decided that Waddle should own its backend
and run on herdr-core (`hc`) instead.

## Decision

- Every session and terminal is an hc terminal. A chat is a `waddle bridge` process in an hc
  terminal, running Claude Code with stream-json, so other agents reach it with `hc send`. Sessions
  survive Waddle closing.
- Claude Code is the only agent for now. Others are added later as further bridges, and the chat
  model in `chat.rs` stays free of Claude-only types where that costs nothing. No abstraction is
  added before a second agent exists.
- Web and iOS clients come later. When they do, they need a server of Waddle's own on top of hc,
  so session state and the chat model must not live in GPUI views.
- A tab is a task: one piece of work, often across several repos. A task is a folder
  `~/.waddle/tasks/<task-slug>/` holding one link per repo it works on, named after the repo. The
  link points at a worktree `~/.worktrees/<task-slug>/<repo>`, which the chat agent makes by the
  owner's rules, or at the repo's main checkout. A second branch of a repo gets its own worktree
  and link, `<repo>-<short-branch>`. Its chats and terminals run in that folder or in
  one of its repos. The tab is the task's one view, split into panes with Herdr's `ctrl+b` keys.
- Bots are Waddle's own: `~/.config/waddle/bots/<name>/` with `SOUL.md` and `MEMORY.md`, run in
  hc like any session, with a fresh context when the window passes 70%.
- Where the behaviour of the chat could follow Claude Code's TUI or Paseo's app, it follows Claude
  Code; looks follow the UI references the owner picks.

## Consequences

- Waddle builds and maintains what Paseo would have provided: other agents' bridges and, later, a
  server for remote clients.
- Waddle does not depend on a Node daemon, and its chat shows everything Claude Code's
  stream-json carries.
