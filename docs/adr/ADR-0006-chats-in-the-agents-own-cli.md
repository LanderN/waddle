# ADR-0006: Chats in the agent's own CLI

Status: accepted.

## Context

Waddle's chat renders what each bridge translates from Claude Code's stream-json, Antigravity's
ACP or Codex's app-server. Each agent's own interactive CLI is more complete. It has every slash
command, its own permission and question prompts, and features that arrive before a bridge learns
them. The owner wants to pick between the two.

## Decision

- One setting, `agent_cli` in `settings.json` (*Run agents in their own CLI* in Settings), covers
  every agent. A session records the choice in `cli` when it is made, so changing the setting
  leaves existing chats as they are. A bot takes the setting each time it starts, and starts with
  a fresh context when that flips how it runs.
- A CLI session stays a Waddle session: the same `sessions.json` entry, terminal name
  (`pd-<id8>`, `bot-<name>`), task, archive and close behaviour. `waddle bridge --cli` builds the
  agent's command and execs it, so the agent owns the terminal. Claude and Codex get the model,
  effort, permission mode, extra directories (Codex's as `sandbox_workspace_write.writable_roots`,
  applied only under workspace-write as the bridge's are) and system note; Antigravity only the
  model and effort, the flags Waddle already uses with it. The first message is the prompt; a chat made with "New chat" starts the CLI right away, without one. hc recognises the agent and reports
  its status, which drives the sidebar dots and notifications as the bridge's own reports do.
- The pane of a CLI session draws its live terminal above the chat's folder footer. Once the CLI
  exits, the terminal gives way to "Session ended" with a Resume button, which starts the CLI
  again; no transcript or composer, since the CLI takes input in its terminal.
- Each start writes a `started` line with `cli: true` to the transcript, with claude's session
  id. A bot that switched starts fresh: Waddle starts it without resuming. Claude starts with
  `--session-id <session>`, or a new id when claude already has a conversation by that one, and
  resumes with `--resume` when claude still has it: the last id the transcript names (a CLI
  start's, or the `init` of a run in Waddle's chat), or the newest conversation a `/clear` moved
  that one to (a later file in its claude project folder whose lines carry the last id as
  `session_id`); Codex resumes with `codex resume --last`, the latest session in the folder, and
  only after a CLI start; Antigravity starts fresh.
- A Claude chat on this machine that is not a bot can move between the two: *Switch to CLI* and
  *Switch to chat view* end it if it runs, flip its `cli` and resume it, in the same conversation
  either way. claude's CLI replays the chat's turns itself. Waddle's chat draws from its own
  transcript, where a CLI writes nothing of its turns, so the bridge, resuming after CLI starts,
  first appends what claude's transcripts of those starts hold since the first of them, as the
  lines claude's stream-json prints: the owner's messages, tool results and replies, a slash
  command as the bridge's `command` line; subagents' lines, `isMeta` notes and command output
  are left out. Remote chats, Codex, Antigravity and bots don't switch: claude's transcripts are
  read on this machine, the other agents have no shared conversation to resume, and a bot follows
  `agent_cli`.
- Images attached to a first message, and a first message over 64 KiB (one argument is limited
  to 128 KiB), are saved under `sessions/<id>.files/`: Codex gets the images as `--image`, the
  others the paths in the prompt (Claude with `--add-dir` on that folder).

## Consequences

- Waddle has no transcript of a CLI session while it runs there: no chat history, subagent panes,
  context ring or suggested next message. Switched to Waddle's chat, it shows the CLI's turns but
  not their subagents' own lines. A Claude CLI chat is titled from claude's own transcript; a Codex or
  Antigravity CLI chat keeps its first message's first line as its title.
- A bot in a CLI has no restart at 70% context; it relies on the agent compacting its context,
  and on keeping `MEMORY.md` current as it works.
- Scheduled prompts and `hc send` reach a CLI as pasted text; the CLI queues one that arrives
  mid-turn itself.
- Codex resumes the latest session in the folder, which can be another chat's or one started by
  hand there.
- A machine running CLI chats needs `waddle` with `--cli`: an older bridge ignores the flag and
  runs its own chat, and an older `waddle remote` drops `cli` from the session.
- The bridge protocol stays out of a CLI: composer changes wait for its next start, and a message
  over 64 KiB is refused rather than spooled.
