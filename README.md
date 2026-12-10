# Paddock

A native (GPUI) app for running coding agents on herdr-core (`hc`): a terminal multiplexer like
Herdr whose panes are terminals (drawn with libghostty-vt) or claude chats rendered by Paddock,
with an inbox of sessions, pinned bots and a status bar.

## Run

    heavy-build cargo build -j 8
    target/debug/paddock

`hc` and `claude` must be on `PATH`. The first build fetches Ghostty and builds libghostty-vt with
Zig 0.17 (`zig` on `PATH`). Sessions and terminals keep running in hc when Paddock closes; reopen
Paddock to get them back in the same tabs and panes.

## Use

- **Tabs and panes**: Herdr's keys, behind the `ctrl+b` prefix: `c` new tab, `v` / `-` split
  right / down with a new shell, `h/j/k/l` (or arrows) move focus, `x` close the pane, `X` close
  the tab, `n` / `p` / `1`–`9` switch tabs, `r` resize mode (`h/j/k/l` move the pane's borders,
  Esc ends it). Clicking a pane focuses it; Shell splits the focused pane with a shell.
  Opening a chat or terminal from the sidebar focuses the pane that shows it, else puts it in the
  focused pane (beside it when that pane is a terminal).
- **Terminal panes**: any live hc terminal (*Terminals* in the sidebar lists those that are not
  chats), or a shell a pane started, in the folder of the focused chat or terminal. Closing the
  pane ends a shell it started; other terminals keep running. Drag selects and copies;
  ctrl+shift+c copies, ctrl+shift+v pastes, the wheel scrolls back.
- **New chat**: pick a project (a git repo directly under `~/dev`), optionally name a branch to
  work in a new worktree at `~/.worktrees/<repo>/<branch-slug>` (branched off the remote's
  default branch, or `HEAD` without a remote), and write the first message.
- **Inbox**: sessions grouped as *Waiting on me* (a permission request, an open question, or a
  finished turn not yet opened), *Running* and *Done*. Bots are pinned above it.
- **Chat**: Enter sends, Shift+Enter is a new line, Esc or Stop interrupts. Pasting an image
  attaches it. Thinking and tool calls are collapsed; click one to open it (an edit shows as a
  diff). Both stream while claude writes them. A subagent's steps and report sit inside its Agent
  call.
- **Permissions**: the choices and words of Claude Code's own prompt. Yes; "Yes, and don't ask
  again for …" when the request carries permission suggestions, labelled from them and applying
  all of them (the card also says where each is kept: this session or a settings file); No, which
  sends Claude Code's rejection and stops the turn. A request claude withdraws disappears. With a
  message typed in the composer, Yes becomes "Yes, and tell Claude what to do next" and sends the
  message right after the approval; Enter instead denies with the message as what Claude should
  do instead ("No, and tell Claude what to do differently").
- **Questions** (AskUserQuestion): option buttons per question (several for a multi-select one)
  and a free-text answer; Send answers or Skip. A message typed while a question is open is the
  free-text answer to the first unanswered question; the answers go once each question has one.
- **Paseo** (sidebar, temporary while Paddock moves to the Paseo daemon, ADR-0001): the local
  daemon's workspaces with their agents and terminals; click one to show it in a pane, *+ terminal*
  starts a shell in that workspace, *refresh* lists them again. A Paseo chat steers a running turn
  with what you send.
- **Details** (right, while the tab has a chat): the focused chat's session, else the tab's first
  chat's: project, folder, branch, terminal, context use; End (kills the terminal), Resume,
  Archive. A bot also shows its `MEMORY.md`.
- **Status bar**: what needs you, heavy builds (slots, RAM, queued), the MetroGnome timer, Claude
  plan usage (5-hour and weekly, with reset times) and the clock.

Other agents reach a session through hc like any terminal: `hc send pd-<id8> "…"`,
`hc send bot-<name> "…"`, `hc read`, `hc wait`, `hc interrupt`.

## Architecture

One binary, two roles:

- `paddock` opens the window.
- `paddock bridge --session <id> [--resume] [--bot]` runs inside each session's hc terminal.

| Module | What it does |
|---|---|
| `bridge.rs` | Runs claude in stream-json mode on pipes. Text hc pastes into the terminal becomes a user message; a pasted stream-json object (permission or question answer, message with images) goes to claude as is; Esc/ctrl+c interrupts. Appends claude's output to the session transcript (partial messages as small `delta` lines: text, thinking, tool input), prints a readable summary for `hc read`, and reports status to hc with OSC 7501 (`working`, `blocked:kind=permission`, `blocked:kind=question`, `done`, `idle`). Runs claude with `showThinkingSummaries` (otherwise thinking arrives empty) and `--forward-subagent-text`. For a bot, restarts claude when the context passes 70%. |
| `hc.rs` | hc through its CLI: `hc run` starts a bridge (labels `app=paddock`, `session=<id>`, name `pd-<id8>` or `bot-<name>`) or a pane's shell (`app=paddock`, removed when it exits), `hc send`, `hc interrupt`, `hc kill`, `hc ls`, and `hc events` to know when to refresh. Sessions are matched to terminals by name. |
| `attach.rs` | A terminal pane's stream: `hc connect` in framed mode, `terminal.attach` with 10 000 lines of history; output, size changes from hc, keys, replies and resizes. A `paseo:<id>` terminal goes through `paseo.rs` instead. |
| `paseo.rs` | A client of the local Paseo daemon's WebSocket protocol (`docs/paseo-protocol.md`): hello with the credential in `~/.paseo`, the workspace and agent directory, one agent's timeline (history, live events, messages, permission answers, interrupt) and terminal streams. `chat.rs` reads its timeline into chat items. |
| `terminal_view.rs` | A terminal pane: libghostty-vt (the `ghostty-vt` crate) parses the stream and keeps screen and scrollback; the view draws its cells in GPUI and encodes keys with ghostty's key encoder (kitty keyboard protocol included). |
| `layout.rs` | Tabs of panes split right or down, focus by direction, resize, close; saved as `layout.json`. A pane shows a chat, an hc terminal (by address), the new-chat form or nothing. |
| `store.rs` | `$XDG_STATE_HOME/paddock/` (default `~/.local/state/paddock/`): `sessions.json` (every session), `layout.json` (tabs and panes), `sessions/<id>.jsonl` (transcripts), `sessions/<id>.first` (a first message the bridge reads once). |
| `chat.rs` | Reads a transcript into chat items: messages, thinking, tool calls with results, images and a subagent's messages (by `parent_tool_use_id`), permission requests and questions with their answers or withdrawal, restarts, errors. |
| `app.rs` | The window: Herdr's "pro" layout (sidebar card, tabs, panes, details column, status bar), the prefix keys, the inbox and new-chat form, and sending (through hc when the terminal is live, else by resuming the session with the message). |
| `chat_view.rs` | One chat: messages (markdown), thinking, tool calls, diffs, images, permission and question cards, composer. |
| `status_bar.rs`, `probes.rs` | The status bar and its polls: usage API (token passed to curl on stdin), `tracker.ts status`, heavy-build scopes. |
| `projects.rs` | Repos under `~/dev` and worktree creation. |
| `bots.rs` | Bot folders and the template in `templates/bot/`. |
| `theme.rs` | The dark "pro" colours (catppuccin-mocha) and the gpui-component theme. |

Messages go in through hc (`hc send`), so Paddock and other agents use the same path; output
comes back through the transcript file, which also keeps a chat's history across bridge restarts.
A session resumes with `claude --resume` using the last claude session id in its transcript.

### Bots

A bot is a folder `~/.config/paddock/bots/<name>/` with `SOUL.md` (its job, written by the owner),
`MEMORY.md` (kept by the bot) and `CLAUDE.md` (imports both, so every new context starts with
them). Its claude runs in that folder. When a turn ends with the context above 70% of the window,
the bridge asks the bot to update `MEMORY.md`, then starts a fresh claude in the same terminal.
Type a name under *Bots* to create one from the template.

### Extending

Mods and automations are not built yet. Both would sit beside `app.rs` and use the same pieces:
`hc.rs` to start and message sessions, `store.rs` for sessions, and the probe/render split of
`status_bar.rs` for panels. gpui-kit's `gpui-shell` is a candidate JS runtime for mods.

The UI uses [gpui-kit](https://crates.io/crates/gpui-kit) (gpui-component on Zed's GPUI, published
as `gpui-pre`) for text input, the message list and markdown.
