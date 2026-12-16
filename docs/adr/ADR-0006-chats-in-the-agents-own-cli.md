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
  id. A start resumes only after such a line, so a session that ran in Waddle's chat (a bot that
  switched) starts fresh. Claude starts with `--session-id <session>`, or a new id when claude
  already has a conversation by that one, and resumes with `--resume` when claude still has it:
  the last id, or the newest conversation a `/clear` moved that one to (a later file in its
  claude project folder whose lines carry the last id as `session_id`); Codex resumes with `codex resume --last`, the latest session in the folder;
  Antigravity starts fresh.
- Images attached to a first message, and a first message over 64 KiB (one argument is limited
  to 128 KiB), are saved under `sessions/<id>.files/`: Codex gets the images as `--image`, the
  others the paths in the prompt (Claude with `--add-dir` on that folder).

## Consequences

- Waddle has no transcript of a CLI session: no chat history, subagent panes, context ring or
  suggested next message. A Claude CLI chat is titled from claude's own transcript; a Codex or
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
