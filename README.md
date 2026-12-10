# Paddock

A native (GPUI) client of the [Paseo](https://github.com/getpaseo/paseo) daemon for working with
coding agents: a terminal multiplexer like Herdr whose tabs are tasks and whose panes are
terminals (drawn with libghostty-vt) or agent chats rendered by Paddock, with pinned bots and a
status bar. Why Paddock is built on Paseo: `docs/adr/ADR-0001-paddock-is-a-paseo-daemon-client.md`.

## Run

    heavy-build cargo build -j 8
    target/debug/paddock

`paseo` must be on `PATH`. Paddock connects to the local daemon (`~/.paseo`) and starts it with
`paseo daemon start` when none is running; closing Paddock leaves the daemon and its agents
running. The first build fetches Ghostty and builds libghostty-vt with Zig 0.17 (`zig` on `PATH`).

`PADDOCK_REPOS_DIR` sets the folder whose git repos New task offers (default `~/dev`).

## Use

- **Tasks**: a tab is a Paseo workspace. A workspace made in Paddock is a task: the folder
  `~/.worktrees/<task-slug>/` holding a worktree of each of its repos. Workspaces made elsewhere,
  and the bots', open as tabs too. Click a workspace in the sidebar to show its tab; its agents and
  terminals open in that tab. Beside each workspace, "+ agent" opens a composer for a new agent's
  first message and "+ terminal" a shell in the workspace's folder.
- **New task**: a name, one or more repos (the git repos directly under `PADDOCK_REPOS_DIR`), a
  branch type (`feature`, `fix`, `refactor`, `perf`, `chore`, `tooling`) and an optional first
  message. It adds a worktree of each repo at `~/.worktrees/<task-slug>/<repo>` on the branch
  `<type>/<task-slug>`, branched off the remote's default branch (or `HEAD` without a remote),
  registers the task folder as a workspace and, with a first message, starts a Claude Code agent
  there. If the workspace cannot be made, the worktrees are removed and the form stays filled in; if
  only the agent fails, the task's tab opens an agent composer holding the first message.
- **Tabs and panes**: each workspace has one view, its tab, split into panes as Herdr does; the
  main area shows one tab and the sidebar highlights its workspace. Herdr's keys, behind the
  `ctrl+b` prefix: `v` / `-` split right / down with a new shell, `h/j/k/l` (or arrows) move
  focus, `x` close the pane, `X` close the tab, `n` / `p` / `1`–`9` switch tabs, `r` resize mode
  (`h/j/k/l` move the pane's borders, Esc ends it). Clicking a pane focuses it. Opening a chat or terminal from the sidebar focuses
  the pane that shows it, else puts it in the focused pane of its task's tab (beside it when that
  pane is a terminal).
- **Terminal panes**: a workspace's Paseo terminals, or a shell a pane started (Shell, `ctrl+b v`
  or `-`) in the tab's workspace, in the folder of the focused chat or terminal, else the
  workspace's.
  Closing the pane ends a shell it started; other terminals keep running. Drag selects and copies;
  ctrl+shift+c copies, ctrl+shift+v pastes, the wheel scrolls back.
- **Sidebar**: the Paseo Bots plugin's bots, pinned; then each workspace with its agents and
  terminals. An agent waiting on a permission request or question is marked *waiting on me*.
- **Chat**: Enter sends, Shift+Enter is a new line, Esc or Stop interrupts. A message sent while
  the agent works joins its running turn, as typing into Claude Code does. Pasting an image
  attaches it. Thinking and tool calls are collapsed; click one to open it (an edit shows as a
  diff). A subagent's steps and report sit inside its Agent call. A message the daemon refuses, or
  that is lost with the connection, goes back into the composer.
- **Permissions**: the choices and words of Claude Code's own prompt. Yes; "Yes, and don't ask
  again for …" when the request carries permission suggestions, labelled from them and applying
  all of them (the card also says where each is kept: this session or a settings file); No, which
  sends Claude Code's rejection and stops the turn. A request left open when the turn ends
  or is interrupted disappears. With a message typed in the composer, Yes becomes "Yes, and tell Claude what to do
  next" and sends the message right after the approval; Enter instead denies with the message as
  what Claude should do instead ("No, and tell Claude what to do differently").
- **Questions** (AskUserQuestion): option buttons per question (several for a multi-select one)
  and a free-text answer; Send answers or Skip. A message typed while a question is open is the
  free-text answer to the first unanswered question; the answers go once each question has one.
- **Reconnecting**: when the daemon goes away, the sidebar, chats and terminals reconnect on their
  own once it is back (starting it with `paseo daemon start` if needed); a chat reloads its
  history and a terminal its screen.
- **Pane headers**: a chat's folder and context use; a terminal's title and folder.
- **Status bar**: agents waiting on you and agents working (of those the sidebar lists), the
  `ctrl+b` or resize mode, Paddock's last error (click to dismiss), heavy builds (slots, RAM, queued), the
  MetroGnome timer, Claude plan usage (5-hour and weekly, with reset times) and the clock.

## Architecture

Agents, workspaces, worktrees and terminals live in the Paseo daemon; Paddock speaks its WebSocket
protocol. What each chat item comes from in that protocol, and what it lacks:
`docs/paseo-protocol.md`.

| Module | What it does |
|---|---|
| `paseo.rs` | The daemon's protocol: connecting (address in `~/.paseo/paseo.pid`, credential in `local-credential`, `paseo daemon start` when none answers), the directory of workspaces, agents and terminals kept current by subscriptions, creating workspaces, agents and terminals, one agent's timeline (history, live events, messages, permission answers, interrupt) and terminal streams. Each user (the directory, a chat pane, a terminal pane, a one-off request) has its own connection. |
| `chat.rs` | Reads an agent's timeline into chat items: messages, thinking, tool calls with results, a subagent's messages, permission requests and questions with their answers, notices. |
| `chat_view.rs` | One chat: messages (markdown), thinking, tool calls, diffs, images, permission and question cards, composer. |
| `terminal_view.rs` | A terminal pane: libghostty-vt (the `ghostty-vt` crate) parses the stream and keeps screen and scrollback; the view draws its cells in GPUI and encodes keys with ghostty's key encoder (kitty keyboard protocol included). |
| `layout.rs` | Tabs (one per workspace, by id) of panes split right or down, focus by direction, resize, close; saved as `layout.json`. A pane shows a chat, a terminal, the new-task form or nothing. |
| `app.rs` | The window: Herdr's "pro" layout (sidebar card, panes, status bar), the prefix keys, the sidebar and the new-task form. |
| `projects.rs` | The repos under `PADDOCK_REPOS_DIR` and a task's worktrees. |
| `store.rs` | `$XDG_STATE_HOME/paddock/` (default `~/.local/state/paddock/`), which holds `layout.json`. |
| `status_bar.rs`, `probes.rs` | The status bar and its polls: usage API (token passed to curl on stdin), `tracker.ts status`, heavy-build scopes. |
| `theme.rs` | The dark "pro" colours (catppuccin-mocha) and the gpui-component theme. |

Bots come from the Paseo Bots plugin: it marks each bot's chat agent with the bot id under the
agent metadata key `personal-assistants.bot-id`.

The UI uses [gpui-kit](https://crates.io/crates/gpui-kit) (gpui-component on Zed's GPUI, published
as `gpui-pre`) for text input, the message list and markdown.
