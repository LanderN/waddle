# ADR-0001: Waddle is a client of the Paseo daemon

Status: superseded by [ADR-0002](ADR-0002-waddle-runs-on-herdr-core.md)

## Context

Waddle is the one window for working with coding agents on a Linux desktop: a Herdr-style
multiplexer whose panes are terminals (drawn with libghostty-vt) or agent chats. It ran its own
backend: every session was a `waddle bridge` process in an hc terminal, speaking Claude Code's
stream-json.

Waddle has to support agents other than Claude Code and, later, web and iOS clients. The Paseo
daemon already does both: it runs Claude Code, Codex and other agents, owns workspaces, worktrees
and terminals, streams them over a WebSocket protocol that is kept compatible across separately
released clients (Paseo's `docs/protocol-compatibility.md`), and its mobile and web apps reach it
remotely through a relay. Building the same on hc would duplicate it.

## Decision

Waddle is a native GPUI client of the local Paseo daemon (`~/.paseo`).

- Agents, workspaces, worktrees and terminals come from the daemon. hc and the bridge are dropped.
  Sessions started under hc are not migrated; `paseo import` brings one back by hand.
- Waddle starts the daemon through the `paseo` CLI when none is running. Closing Waddle leaves
  the daemon and its agents running.
- A tab is a Paseo workspace. Any workspace opens as a tab, including ones made by Paseo's other
  clients and the bots' workspaces. The tab's panes hold the workspace's chats and terminals, split
  with Herdr's `ctrl+b` keys. Pane layout is Waddle's own; the daemon does not store it.
- Waddle creates every new workspace as a task: one piece of work, often across several repos. A
  task is a folder `~/.worktrees/<task-slug>/` holding a worktree of each repo it touches
  (`~/.worktrees/<task-slug>/<repo>`), all on the task's branch, even when there is only one repo.
  The workspace's `cwd` is that folder, so an agent runs across all its repos and Paseo's other
  clients show the task as one workspace.
- Bots are the Paseo Bots plugin's bots, shown in Waddle's sidebar. What it lacks becomes a
  daemon-side plugin, so bots work with Waddle closed.
- Where Paseo and Claude Code's TUI behave differently, Waddle follows Claude Code's behaviour and
  Paseo's looks. Behaviour that lives in the daemon is changed upstream or accepted.
- Paseo is AGPL-3.0. Waddle speaks its protocol and copies none of its code or assets.

## Consequences

- Multi-agent support, remote access and agent-to-agent tools come from Paseo, not Waddle.
- Waddle depends on a running Node daemon and on Paseo's protocol. It reads that protocol
  tolerantly (unknown fields and variants are ignored), as Paseo's own clients do.
- What the chat can show is limited to what the daemon forwards from each agent.
