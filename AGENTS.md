# AGENTS.md

Notes for working on Waddle's code: how it is put together and how to build, run and change it.
User-facing behaviour is in [docs/guide.md](docs/guide.md), decisions in [docs/adr/](docs/adr/),
headline features and install steps in [README.md](README.md).

## Keeping docs current

Update the docs in the same change as the code they describe:

- this file for code facts: modules, wire and socket protocols, files on disk, build steps;
- [docs/guide.md](docs/guide.md) for user-facing behaviour, CLI flags and settings keys;
- [README.md](README.md) when a headline feature or the install steps change;
- the relevant ADR in `docs/adr/` when a recorded decision changes.

## Workspace layout

Four crates in one Cargo workspace (`edition = "2024"`, `resolver = "3"`, ADR-0004):

- `crates/waddle-protocol`: shared data models, layout tree, JSONL transcript parser, terminal cell
  frames, and WebSocket wire protocol (native and `wasm32`).
- `crates/waddle-ui`: shared GPUI views talking through a WebSocket `Client` and `HostHooks`
  (native and `wasm32`).
- `crates/waddle-web`: `wasm32-unknown-unknown` browser entry point hosting `waddle-ui` on GPUI's
  web canvas, plus static assets in `crates/waddle-web/web/` (`index.html`,
  `manifest.webmanifest`, `sw.js`, icons).
- `crates/waddle`: the native binary only (no `lib` target — target it with
  `-p waddle --bin waddle`).

`default-members` omits `waddle-web` because it only compiles for `wasm32-unknown-unknown`. Run
`cargo test` (uses `default-members`) or `cargo test --workspace --exclude waddle-web`, not bare
`cargo test --workspace`.

`templates/bot/AGENTS.md` and `templates/bot/CLAUDE.md` are templates copied into new bot folders,
not instructions for this repo.

The UI uses [gpui-kit](https://crates.io/crates/gpui-kit) (gpui-component on Zed's official `gpui`
crates) for text input, menus, the message list and markdown. `control.rs` adapts code from
herdr-app (Apache-2.0) and `diff_view.rs` from gpui-component (Apache-2.0); see
`THIRD-PARTY-NOTICES`.

### The binary's roles

- `waddle [--url <url>]` opens the native desktop window, connecting to a running `waddle serve`
  (auto-starting one locally when no URL is given; `WADDLE_URL` also sets the URL).
- `waddle serve [--bind <ip>] [--port <port>] [--web-dir <dir>]` runs the authoritative server on
  top of `hc`, server-side `ghostty-vt`, transcript tailing, `waddle.sock`, and static web UI
  hosting.
- `waddle bridge --session <id> [--agent claude|antigravity|codex] [--task <folder>] [--resume]
  [--bot] [--cli] [--model <m>] [--effort <e>] [--permission-mode <p>]` runs inside each session's
  hc terminal.
- `waddle split …` starts an agent split terminal and relays it to `waddle serve`.
- `waddle panes [--json]` lists the panes beside the calling chat; `waddle split --pane <address>` runs a command in one.
- `waddle ls [--all] [--json]` lists active (or all) tasks and sessions over `waddle.sock`.
- `waddle task new […] --prompt <text>|-` starts a local task with a chat over `waddle.sock`.
- `waddle chat new […]` adds a chat to the caller's task beside the caller's pane over
  `waddle.sock`.
- `waddle task remove [--trash-leftovers] [<folder>]` removes a task (default: the caller's) and
  ends its sessions over `waddle.sock`.
- `waddle task issue <key>|clear` and `waddle task title <text>|clear` set or clear the timer target
  or title of the caller's task over `waddle.sock`.
- `waddle show <file>…` opens images in the windows' image viewer over `waddle.sock`.
- `waddle todo list|add|update|close` reads and changes the owner's todo list.
- `waddle sudo token <host> | list | revoke <host>` manages per-host bearer tokens for remote `sudo` approval (`POST /api/sudo/request`).
- `waddle remote tasks | new-task <slug> [project...] | remove-task <folder> | reviews <folder> |
  new-bot <name> [agent] | remove-bot <name> | session <json> | sudo-answer <id> allow|deny |
  transcript <json> | diff <json> | review-lines <json>` reads and mutates another machine's tasks,
  bots, sessions, remote `sudo` prompts, transcript pages, and git review diffs through `hc exec`.

Bare `waddle` (or `waddle --url <url>`) launches the desktop GUI. In headless/agent shells, always
pass an explicit subcommand (`waddle --help`, `waddle ls`, `waddle split`, `waddle show`,
`waddle serve`, `waddle bridge`, `waddle remote`).

### How a chat runs

Messages go in through hc (`hc send`), so Waddle and other agents use the same path; output comes
back through the transcript file, which also keeps a chat's history across bridge restarts. A
session resumes with `claude --resume`, ACP `session/resume`, or Codex `thread/resume` using the
last agent session id in its transcript.

## Modules

| Module | What it does |
|---|---|
| `agent.rs` | Supported agent backends (`Claude`, `Antigravity`, `Codex`), CLI version and `<binary> update` runners, default composer option lists, and the remembered default agent in `settings.json`. |
| `bridge.rs` | Runs claude in stream-json mode on pipes (and dispatches Antigravity sessions to `bridge_agy.rs`, Codex sessions to `bridge_codex.rs`, and `--cli` sessions to `bridge_cli.rs`). Text hc pastes into the terminal becomes a user message; a pasted stream-json object (permission or question answer, message with images) goes to claude as is; a `waddle_queue` object holds its message until the running turn's `result` (any user message while a `!` command runs is held the same way), then sends the held ones joined (images first, texts separated by blank lines); a `waddle_queue_drop` lets go of a held one and logs it `dropped`, held or not, which also removes a message an earlier claude left unsent; Esc/ctrl+c interrupts. A `waddle_bash` object (the composer's `!` message; text from elsewhere never runs) runs its command as Claude Code's bash mode does: the bridge sends claude its `<bash-input>`, runs it with `bash -c` in claude's folder and sends its `<bash-stdout>`/`<bash-stderr>` (with `<bash-exit-code>` when not 0), both as user messages with `shouldQuery: false`, which claude stores without a turn; one sent while a turn or another `!` command runs waits until that ends (claude would take it into the running turn), and Esc sends SIGTERM to a running one's process group. Gives each user message a uuid, which claude replays it with, and logs it as a `sent` line (a held one as `queued`; a `sent` that joins held ones names them in `queued`). Appends every line claude prints to the session transcript (its `get_settings` answers only as a `defaults` line with the effort, default permission mode and `spinnerVerbs`, a permission-mode switch Waddle sends as a `mode` line; partial messages only as small `delta` lines: text, the start of a thinking block, the tool being called and, once claude has written it, what it works on: its file, command or pattern), each slash command it sends and where claude starts (with `queue: true`, which tells the window it holds `waddle_queue` messages) and exits, prints a readable summary for `hc read`, and reports status to hc with OSC 7501 (`working`, `blocked:kind=permission`, `blocked:kind=question`, `done`, `idle`; a turn reports `working` from claude's `init`, also one claude starts itself for a subagent's report, a task notification or another session's message; a finished turn reports `working` while subagents still run, and `done` when the last one ends; background commands don't keep it `working`). Runs claude with `showThinkingSummaries` (otherwise thinking arrives empty), `--allow-dangerously-skip-permissions` (outside root, or when `bypassPermissions` is selected), `--forward-subagent-text`, `--prompt-suggestions true`, a note on `waddle split`, `waddle ls`, `waddle chat new`, `waddle task new`, `waddle show` and `waddle todo` in its system prompt (for a chat in a task folder, also one telling it to link each repo it works on there before changing it, to the worktree it made in `~/.worktrees/<task-slug>/` or to the main checkout, and not to switch the branch of a main checkout another task links or that is not on its default branch) and, after those, one on the markdown the chat view renders (the Antigravity and Codex bridges add it too), `WADDLE_SESSION` set, the environment `claude_env.rs` gives it, and this binary's folder at the end of `PATH`. For a bot, restarts claude when the context passes 70%. Sends "continue" once the usage limit a turn ended on resets (see Auto-resume). Resuming a chat that last ran in claude's CLI, first appends the turns claude's transcripts hold since that CLI start, as the lines its stream-json prints for them (skipping subagents' lines, `isMeta` notes and command output, but not a `!` command's; a slash command as a `command` line; a scheduled task firing as its `scheduled_task_fire` line), and resumes claude's newest conversation after a `/clear`. |
| `bridge_agy.rs` | Runs `agy acp` over stdio JSON-RPC and translates ACP updates (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`/`tool_call_update` with unified diff hunks, `session/request_permission`, `ask_question`, `available_commands_update`, `config_option_update`, `session_info_update`, `usage_update`) into the same JSONL transcript format `chat.rs` reads. Detects backgrounded `run_command` calls when a step finishes (`usage_update`) while the command is still open, emits synthetic `task_started`/`task_notification` events, marks the session `done` once only background commands remain, and sends follow-up messages (and `waddle_queue_now`) as concurrent `session/prompt` calls without `session/cancel`. Supports image prompts, runtime model/effort/mode switching (`session/set_config_option`, plus bridge auto-approval in `bypass-permissions` mode), `session/cancel`, `/clear`, `session/resume`, `systemPrompt.append`, and bot context restarts at 70%. |
| `bridge_cli.rs` | `waddle bridge --cli`: builds the agent's interactive command (model, effort, permission mode, extra directories, system note, the first message as its prompt with its images saved as files, `--session-id`/`--resume` for Claude, `resume --last` for Codex) and execs it in the session's terminal; Claude resumes the last conversation the transcript names (a CLI start records claude's session id; a chat's run, claude's `init`), its newest after a `/clear`, when claude keeps it here; Codex resumes only after an earlier CLI start. |
| `bridge_codex.rs` | Runs `codex app-server --stdio` over JSON-RPC and translates thread/turn/item notifications (`item/agentMessage/delta`, `reasoning`, `commandExecution`, `fileChange` unified diff hunks, `mcpToolCall`, `webSearch`, `collabAgentToolCall`, `turn/plan/updated`, `thread/tokenUsage/updated`, `thread/name/updated`, `thread/compacted`) and approval/input requests (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `item/tool/requestUserInput`) into the same JSONL transcript format `chat.rs` reads. Supports image prompts, live `model/list` and `skills/list`, `turn/steer` mid-turn sends, `turn/interrupt`, `/clear`, `/compact`, `thread/resume`, `developerInstructions`, and bot context restarts at 70%. |
| `hc.rs` | hc through its CLI: `hc send`, `hc interrupt`, `hc kill`, `hc get`, `hc rm`, `hc ls`, `hc exec`, `hc file read`, `hc file write`, and `hc events` to know when to refresh; `hc connect` for `doc.get` and `doc.set`, which the CLI lacks, and for `terminal.run`, since only the API takes `env`: it starts a bridge (labels `app=waddle`, `session=<id>`, name `pd-<id8>` or `bot-<name>`, `WADDLE_TASK` set), a pane's shell (`app=waddle`, removed when it exits) or a split's command, on the folder's machine (on this machine, passing on this process's `KDE_*` and `QT_*` variables, which hc drops). Sessions are matched to terminals by name and machine. |
| `machine.rs` | Tasks, bots, and sessions on other machines: the `<machine>:<path>` form of their folders, and `waddle remote …`, run there through `hc exec` to list tasks, links, bots, local sessions and installed agents, make and remove tasks and bots, route session metadata patches, and look up merge requests. |
| `control.rs` | `waddle split`, `waddle panes`, `waddle ls`, `waddle task new`, `waddle task remove`, `waddle task issue`, `waddle task title`, `waddle chat new`, `waddle show`, and `waddle.sock` (see [Control socket](#runtime-sockets-and-sandboxes)): bridges here send splits over it (a `waddle split --name` that ends an earlier split first has the server keep that split's pane for the new one), `waddle ls` queries active/all sessions over it, `waddle task new` asks the server to start a task and waits for its folder and session id, `waddle chat new` asks it to add a chat beside the caller's pane and waits for its session id and hc address, `waddle task remove` asks it to remove one and gets the answer before the task's sessions end, `waddle show` has the server read the images and send them to the windows, and `waddle remote session` sends session patches over it so a running server updates in memory and saves `sessions.json`, and `waddle todo` tells the server to reload the todo list. A bridge on another machine gets `WADDLE_RELAY`, and its splits go through the hc document `waddle-splits` on that machine instead. |
| `attach.rs` | A terminal pane's stream: `hc connect` in framed mode, `terminal.attach` with 10 000 lines of history; output, size changes from hc, keys, replies and resizes. A window attaches with 0 × 0 until it has drawn the pane, which leaves the terminal's size alone. |
| `server/` | Authoritative HTTP/WebSocket daemon (`waddle serve`): owns `sessions.json`, `layout.json`, `waddle.sock`, `hc` polling, server-side `ghostty-vt` terminal actors (`terminals.rs`), JSONL transcript tailing from the last 2 MiB, with older pages on request (`transcripts.rs`), led by stand-ins for the lines before the cut that set state the tail needs: the bridge's latest `started` line and its `defaults` since, the latest `models` line, messages pending or not sent, running tasks, and the Agent calls the tail refers to (`carry.rs`, kept in `sessions/<id>.carry.json` and read on from the offset it covers), host font/icon serving, image files for markdown (`/api/image`), and desktop discovery/auto-start. |
| `http.rs` | The desktop window's HTTP client (hyper) for GPUI: markdown images from URLs and from a server on another machine. |
| `terminal_view.rs` | A terminal pane in `waddle-ui`: draws server-streamed `TermFrame` cell rows in GPUI and sends key, paste, scroll, resize, and selection requests over WebSocket. |
| `layout.rs` | Tabs (one per task, by folder) of panes split right or down, focus by direction, resize, close, move (swap, or beside another pane), and which are folded by hand or kept open; saved as `layout.json`. A pane shows a chat, a subagent's conversation (session and Agent call id), a session's diff review pane (session and optional turn filter), an hc terminal (by address, and whether it is an agent's split), the todo list or nothing; a terminal shows in one pane, and its pane closes when the program ends. |
| `fold.rs` | Accordion panes (`waddle-protocol`, no GPUI): from the pane tree, the area and which panes are folded, used last and kept open, every pane's place, which more fold for lack of room, which open again, and the ratio a dragged border gives. Splits in one direction count as one row or column; the tree stays as it is. |
| `store.rs` | `$XDG_STATE_HOME/waddle/` (default `~/.local/state/waddle/`): `sessions.json` (every session, with its agent, title and whether titled, its task folder, the turn last read and its composer choices), `layout.json` (tabs and panes with their hand folds and pins, the turn last read of each terminal that is not a chat, and the task of each terminal a task's chat split open), `sessions/<id>.jsonl` (transcripts), `sessions/<id>.carry.json` (what a transcript's tail needs from before its cut, see `server/`), `sessions/<id>.first` (a first message the bridge reads once), `sessions/<id>.snapshots/` (git objects of its turn snapshots, see `snapshot.rs`), `uploads/<id>/` (files dropped on a chat's composer in the browser), `claude_models.json` (the models claude last offered, written by the bridges). |
| `projects.rs` | The task folders under `~/.waddle/tasks` and the checkouts they link to, making a task's empty folder and removing a task. |
| `planner.rs` | Names a new task from its description with a one-shot `claude -p`, `agy -p`, or `codex exec` (falling back to the other CLIs), the call `titles.rs` makes too. |
| `claude_env.rs` | The environment of every `claude` Waddle runs without a terminal (the stream-json bridge and the planner's `claude -p`): `CLAUDE_CODE_ENTRYPOINT=waddle`, or the value `env.CLAUDE_CODE_ENTRYPOINT` has in Claude's managed settings or user `settings.json` (in `$CLAUDE_CONFIG_DIR`, a relative one taken from claude's folder, else `~/.claude`), since Claude Code ignores that setting; without the variables a launching Claude Code session exports (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, its messaging socket and token, …). A chat in claude's own CLI keeps its terminal's environment. |
| `titles.rs` | Titles a chat from an agent-reported title (`session_info_update`, `thread/name/updated`) or from its first exchange once the first turn ends; reads and writes the title claude keeps for a conversation (`custom-title`). |
| `forge.rs` | A task's repos' merge requests and pipelines, from `glab` or `gh`. |
| `timer.rs` | The client of the MetroGnome desktop app's local HTTP API (`127.0.0.1:19783`, or `WADDLE_METROGNOME_URL` for a test rig): pairs for its token, reads its timer, starts and stops it (see ADR-0007). |
| `todos.rs`, `links.rs` | `waddle todo` and `todos.json`: every change is a read-modify-write under a `flock` on `todos.json.lock`, written through a temp file and a rename, so the CLI and the server don't drop each other's change. `links.rs` fetches the state of the todos' GitLab merge requests (`glab api graphql`) and Linear issues (the key goes to `curl` on stdin). |
| `schedules.rs` | Bots' `schedule.toml`: cron lines, the matching of a local minute, the next matching minute, the line in plain words for the Automations modal, and the rewrite of one run that its editor saves or the run it adds. |
| `snapshot.rs` | Captures per-turn before/after git tree OIDs across linked task repos and `cwd`, staged in a disposable copy of each repo's index and written to the session's own object store (`sessions/<id>.snapshots/`, with the repo's objects as alternates), so nothing in the repo's `.git` changes. A capture that takes over `CAPTURE_LIMIT` is given up, and the turn logged as `unrecorded`; the bridge's later ones get `LATE_LIMIT`. A repo linked during the turn is compared with the commit the reflog says it was at when the turn began. When `HEAD` moved, `before` is the turn's first tree replayed (`git merge-tree`) onto the branch it switched to and onto the newer base from the remotes' default branches, minus the turn's own commits there (`without_incoming`); `moved` in the snapshot keeps both trees, so that a full-session diff can replay its first `before` through every turn's. A turn that only brought commits in is logged without files, and gets no card. The bridge logs them as `turn_snapshot` lines in the transcript, with the changed files, how many the limits left `omitted`, and the task's symlinks (`links`) that tool calls' paths go through; a claude turn's snapshot waits for its background subagents. Serves unified diffs (`LoadReviewDiff`, read by a `waddle remote diff` process here too, which is killed with its git after 30 s) and snapshot/disk context lines (`ReadReviewLines`), from the repo's shared git folder (`git_dir` in the snapshot) once its worktree is gone. Every starting bridge deletes the stores of the archived sessions in `sessions.json`. |
| `review.rs` | Turn and full-session change aggregation (git's `turn_snapshot`s, plus the tool edits of files git doesn't list), a turn's id (its first message's uuid, else a tool call's id), an edit call's hunks, unified git diff parser, token-aligned inline word-diff spans, and review comment formatting (`waddle-protocol`). |
| `automations.rs` | Task automations' files (`automations/<name>.toml`): reading and rewriting them, their run logs, the minute a run is due, the skip and cleanup decisions, a run's names, first message and task with its worktree. `server/state/auto_runs.rs` runs them in the server. |
| `chat.rs` | Reads a transcript into chat items: messages, thinking, tool calls with results, images and a subagent's prompt and messages (by `parent_tool_use_id`, under its Agent call; `view` gives a subagent's view its items), permission requests and questions with their answers or withdrawal, messages sent or queued and not yet taken in (until claude replays them) and those claude never took in before it exited or restarted (until a `dropped` line), slash commands as typed, `!` commands as Bash rows, the running subagents and background shell commands (from `task_*` events; a command's output file from its Bash call's `backgroundOutputPath`), `/clear`, restarts, errors, compaction, system events, and anything else as a collapsed item; keeps claude's latest prompt suggestion until the next turn starts or claude starts, exits or restarts. |
| `timeline.rs` | Which items sit on the chat's activity rail, which consecutive calls fold into one row, and a command's short result (test count, commit hash, failing line). |
| `actions.rs` | Every action with its label and key: the keymap, menus, palette and hints read it. |
| `app.rs`, `app/` | The GPUI view root in `waddle-ui`: renders tasks, sessions, and terminals from server snapshots and streams, forwarding user actions over WebSocket. `sidebar.rs`, `panes.rs` (panes, headers, border drags), `frame.rs` (the window's frame drawn by Waddle where the compositor leaves it to the client: strip, window buttons, rounded corners; on macOS the strip beside the system's traffic lights), `folds.rs` (which panes this window folded for lack of room, the order they were used in, and panes moving to a new place: content is laid out at its final size, so a move resizes a terminal once), `commands.rs` (running actions, menus, the palette), `new_task.rs` (the New task modal and pending rows), `todos.rs` (the Todos pane), `automations.rs` and `settings.rs` (the Automations and Settings modals). |
| `markdown.rs` | The chat view's markdown look over gpui-kit's `TextView` (cards, code block bar) and the block plugin that draws image-only paragraphs with the chat's image element, loading their files and URLs, and the same loading for images inside text. |
| `composer.rs` | Shared composer card for `chat_view.rs` and `new_task.rs`: image thumbnails, paste, file drop and `+` attach menu, model/effort/permission-mode dropdowns, and send/stop button. |
| `chat_menu.rs` | The chat transcript's right-click menu: what each item copies, and the link or code block under the pointer, found from the markdown source offset `TextViewState` hit-tests. |
| `chat_view.rs` | One chat, or read-only a subagent's: messages (markdown, see `markdown.rs`) with Copy and Edit, the activity rail with thinking and tool calls (runs folded by `timeline.rs`; one opens and closes with a `motion::fold`, and the list, which lays out the rows in view every frame, follows its height), diffs, images (they shrink with the pane; a click opens one large, closed by Esc, a click outside or the close button), permission and question cards, the running subagents and the background commands' pill and panel above the composer, composer with a menu of claude's slash commands and claude's suggested next message as its placeholder. Loads older history a page at a time when its top row comes into view. What comes in, changes or goes while the chat is open opens and closes (`arrive` for rows, `motion::each` and `maybe` for the parts of a row and what stands by the composer); what the chat opens with, pages in or catches up with is just there (`key`). |
| `tool_view.rs` | How tool calls read in the chat, after tcode's: a verb and argument per call, and each edit's hunks (from `review.rs`: claude's `structuredPatch`, else the call's input). |
| `motion.rs` | Every animation's duration and the one easing, and the pieces that move: things shown and hidden, the thumb of a segmented choice gliding between its options, a list's items changing order, rows and cards lighting up (`light`), dots fading, chevrons turning, content opening below its row or in its line (`fold`), things that come and go by key (`each`, `maybe`: one that is gone stays as it was last until it has closed), a row arriving (`Arrival`), streamed text fading in (`streamed`), one control turning into another (`swap`), an image growing from its place in the chat (`between`, `grown`; see `image_viewer.rs`). At rest it asks for no frames; with reduced motion everything is in place at once. |
| `ui.rs` | The controls every view builds from, in the one look: rimmed glass and card surfaces, floating panels, glass, ghost and text buttons, pills, fields, segmented choices, steppers and menu rows, text on its side (an SVG, as GPUI can't turn text), and how a changed file reads: its label and line counts. |
| `diff_view.rs` | An edit's hunks as a diff: line-number gutter, removed and added lines tinted with the words that differ marked, text highlighted with gpui-component's highlighter by the file's extension (`tree-sitter` on native, `syntect` on `wasm32`); `review_view.rs` builds its lines from the same `hunk_lines`. |
| `review_view.rs` | A session's Review pane: per-turn (`For Turn` filter chip) or full-session unified diff with syntax and inline word-diff highlights, expandable unchanged context (`+N more lines`, `+10`), file filter, and draft inline line comments sent together to the chat; one whose line left the diff it was written on (`lost_rows`) stays above its file. Reads the transcript through a subscription of its own and pages in all of its history. |
| `sidebar_footer.rs`, `status_line.rs`, `probes.rs` | The sidebar footer, the composer context ring + git status footer popovers, and server polls: Claude OAuth usage API (token passed to curl on stdin), `agy usage --json`, `codex app-server` `account/rateLimits/read`, heavy-build scopes, and resources (Linux: `/proc/stat`, `/proc/meminfo`, coretemp, `/run/power-status/status.json`, `nvidia-smi` while the dGPU is awake, `df`; macOS: `iostat`, `vm_stat`, `sysctl hw.memsize vm.swapusage`, `df` of `/System/Volumes/Data`). |
| `bots.rs` | Bot folders, their avatars (sent in `BotInfo` as base64), and the template in `templates/bot/`. |
| `notify.rs` | Desktop notifications on a session's status changes, through `notify-send`. |
| `push.rs` | Web Push (VAPID + `aes128gcm` + Declarative Web Push payloads) persisted in `web-push.json`, pruning expired `404`/`410` endpoints. |
| `sudo.rs` | Per-host bearer tokens (`sudo-tokens.json`, mode `0600`) for `POST /api/sudo/request` and the `waddle sudo token\|list\|revoke` CLI. Pending prompts mirror across connected `hc` machines via the `waddle-sudo` hc document, with answers routed back via `waddle remote sudo-answer`. |
| `theme.rs` | Waddle's look: its colour roles, terminal colours, radii, highlight and shadow, and the gpui-component theme made from them; the UI scale and every size, in rems of the scaled base: one spacing scale (2–24 px) and the roles every view uses (row padding, gaps, panel and card padding). |
| `blur.rs` | Whether the system blurs what is behind the window. Only then the desktop shows through the window and its panes (`theme::blurred`, as far as the Opacity setting says); fills it shows through go through `theme::clear`, those in a pane through `theme::in_pane`. |
| `placement.rs` | Where the window opens, and saving where it is. |

## Feature internals

What the user-facing features in [docs/guide.md](docs/guide.md) rest on, where the module table
doesn't say it.

- **Task naming**: `planner.rs` calls `claude -p` with `claude-sonnet-5-5`, `agy -p` with
  `gemini-4-hydrogen`, or `codex exec`.
- **Chat titles**: Antigravity chats take their ACP `session_info_update` title and Codex chats
  `thread/name/updated`; the fallback is `claude -p` (`claude-haiku-5-5`), `agy -p` or
  `codex exec`. A chat in claude's own CLI reads its first exchange from claude's transcript
  (`~/.claude/projects/<cwd>/<claude session id>.jsonl`, followed by the files a `/clear` moved it
  to). *Rename…* reaches a running claude in Waddle's chat through its `rename_session` request,
  else on this machine as a `custom-title` entry at the end of claude's transcript, as the Agent
  SDK's `renameSession` writes; a Codex or Antigravity chat in Waddle's chat gets a `title` line in
  Waddle's transcript of it, in place of the one its agent reported. A `/rename` in claude is
  picked up from the last `custom-title` entry in the last 64 KiB of claude's newest transcript of
  the conversation.
- **Composer choices**: the model lists are claude's `models` from its `initialize` answer
  (without the older versions, marked `overflow`), Antigravity's live ACP `configOptions` and
  Codex's live `model/list`. The bridge logs claude's as a `models` line and saves them as
  `claude_models.json`, which the server reads every 10 s for pickers without a running chat;
  other machines send theirs in `waddle remote tasks`. A change reaches a running Claude through
  `set_model`, `apply_flag_settings` with `effortLevel` and `set_permission_mode`; Antigravity
  through `session/set_config_option` plus the bridge's auto-approval in bypass mode; Codex
  through `turn/start` overrides. The chips' defaults come from claude's `get_settings` answer
  (effort and `permissions.defaultMode`) and the mode in claude's latest `init`.
- **Queueing and backgrounding**: a bridge whose `started` line has no `queue` predates queueing,
  and the window sends its messages at once. Ctrl+Enter, "Send now" and `ctrl+b` `ctrl+b` send claude
  `background_tasks` (per Bash call id, or without an id, moving everything, while a subagent
  runs); the background panel's Stop sends `stop_task`. A command's output file is its Bash call's
  `backgroundOutputPath`.
- **`!` commands**: shown from claude's bash-mode messages (`<bash-input>`,
  `<bash-stdout>`/`<bash-stderr>`), which the bridge writes as described under `bridge.rs`.
- **Usage limits**: the limit row takes its reset time from claude's `<synthetic>` limit message.
  Auto-resume's Cancel sends the bridge a `waddle_resume_cancel` line; the bridge logs
  `auto_resume` lines with the resume time, or `null` once sent or dropped.
- **Prompt cache countdown**: the cache lives from the main chat's last API request (claude's
  `requesting` status or its turn's result), for the lifetime the last cache write names
  (`ephemeral_5m_input_tokens` or `ephemeral_1h_input_tokens` in its usage).
- **Peer messages**: hc wraps an `hc send` run from inside an hc terminal as
  `<hc from="<terminal id> <terminal name>">…</hc>`; the chat view reads the sender from it.
- **Uploads**: the browser composer uploads a dropped file with
  `POST /api/sessions/<id>/upload?name=<name>` (up to 64 MiB); the server saves it as
  `uploads/<id>/<random>/<name>` in the state folder of the chat's machine.
- **Markdown images and fonts**: images by path load from `/api/image?path=<absolute path>` when
  the window can't read the file itself; the browser fetches font files from `/api/fonts`. The Run
  button on a code block types into its terminal with `hc send`.
- **Terminal splits from a Claude chat** start in the `cwd` on the last line of Claude Code's own
  transcript of the conversation that has one.
- **Tab view**: layout ops from a window in tab view carry no size, so the server places new panes
  by the last size a window showing the splits reported.
- **Named splits**: the server matches the hex suffix of a terminal's hc name against the codes of
  the sessions' folders and sends the name without it as `TerminalInfo::split_name`.
- **Agent splits**: `layout.json` marks the panes `waddle split` opened, so an exited one whose
  screen is gone closes after a restart.
- **Agent CLI chats**: images, and a first message over 64 KiB, are saved under
  `sessions/<id>.files/` and passed as files.
- **Other machines**: metadata edits to a remote session are routed back to that machine's
  `sessions.json`, or its live `waddle serve`.

## Runtime, sockets, and sandboxes

- **Control socket:** `waddle serve` listens on `$XDG_RUNTIME_DIR/waddle/waddle.sock` (fallback
  `$XDG_STATE_HOME/waddle/run/waddle.sock`, both directories mode `0700`; `WADDLE_SOCKET`
  overrides).
  - Speaks one JSON line per connection: `Split` (no reply), `{"op":"replacing","address":...}` (`waddle split --name` or `--pane` before it ends the split its `Split` replaces, replies `ok`), `{"op":"list","all":bool}` (`waddle ls`, replies with `Vec<ListedSession>`), `{"op":"panes","session":<id>}` (`waddle panes`, `waddle split --pane`; replies with `Vec<ListedPane>` or `{"error"}`), `{"session_patch":...}` (`waddle remote session`, replies `ok`), `{"op":"todos"}` (`waddle todo`, no reply: reload `todos.json`), `{"op":"new_task","task":...}` (`waddle task new`, replies `{"task","session"}` or `{"error"}` once the chat is made), `{"op":"new_chat","session":<id>,"chat":...}` (`waddle chat new`, replies `{"session","address"}` or `{"error"}`), `{"op":"remove_task","task":<path>|null,"session":<id>|null,"trash_leftovers":bool}` (`waddle task remove`, replies `{"task"}` or `{"error"}`; the task's sessions end after the client hangs up), and `{"op":"show","paths":[...],"session":...}` (`waddle show`, replies `{"shown":N}` or `{"error"}`).
  - Keep new request/response fields backward-compatible (`#[serde(default)]`) so rolling restarts and remote machines running slightly older builds do not break.
- **Sandbox socket exposure:** `bridge.rs` adds dedicated parent directories of `WADDLE_SOCKET` and `HC_TERMINAL_SOCKET` to `extra_dirs` (Antigravity `--add-dir`, Codex `writableRoots`) so sandboxed agents can run `waddle split`, `waddle ls`, and `hc`. It skips shared roots (`/`, `/tmp`, `/run`, `/var/run`, `/run/user/<uid>`, `$XDG_RUNTIME_DIR`). Never expose `$XDG_RUNTIME_DIR` directly. `add_dirs` from `settings.json` goes to the same flags; a task's context projects also reach Claude as `--add-dir`.
- **`HC_TERMINAL_ID`:** `hc::command()` strips `HC_TERMINAL_ID` because running `hc send` from inside an hc terminal wraps payloads in `<hc from="...">...</hc>`, which breaks Waddle's JSON control/queue messages. Keep `UnsetEnvironment=HC_TERMINAL_ID` in systemd units running `waddle serve`.
- **Remote machines:** `waddle remote …` runs on connected machines via `hc exec` using the `waddle` binary on that machine's `PATH`. Remote machines must be updated when `Listing` or `waddle remote` subcommands gain required capabilities; keep new `Listing` fields `#[serde(default)]`.

## State on disk and task cleanup

- `store.rs` lists the files under `$XDG_STATE_HOME/waddle/`. Beside them: `todos.json` (see
  `todos.rs`), `web-push.json` (VAPID keys and push subscriptions), `sudo-tokens.json` (per-host
  bearer tokens for remote `sudo` approval, mode `0600`), `metrognome-token` (see `timer.rs`), and
  `automations/<name>/runs.jsonl` (task automation runs).
- `waddle serve` keeps authoritative state in memory and writes `$XDG_STATE_HOME/waddle/sessions.json` and `layout.json` on updates. Do not edit those files on disk while `waddle serve` is running — it will overwrite your changes.
- To archive/remove a task against a running server, run `waddle task remove [--trash-leftovers] <folder>` or send `ClientMsg::RemoveTask` (`{"type":"remove_task","task":"<path>"}`; add `"trash_leftovers":true` to move other files in the task folder to the trash, else a folder holding any gets `ServerMsg::TaskLeftovers` back and nothing is removed) over `/ws` (or stop the service before editing state files).
- `projects::remove_task` only runs `git worktree remove --force` for linked worktrees under `~/.worktrees/<task-slug>/`, after checking that none has changes (`git status --porcelain --ignore-submodules=none`; one with changes stops it before anything is removed) and removes the task folder with `remove_dir`, after moving other files and subdirectories in `~/.waddle/tasks/<task-slug>/` to the trash when `trash_leftovers` is set (else `remove_dir` fails on them). Non-standard worktree paths must be cleaned up separately.

## UI

- Waddle has one look (`crates/waddle-ui/src/theme.rs`); there are no themes.
- Build views from the shared controls in `crates/waddle-ui/src/ui.rs` (glass and card surfaces, panels, buttons, pills, fields, segmented choices, steppers, menu rows). When one doesn't fit, extend it rather than adding a near-duplicate in the view.
- Animate through `crates/waddle-ui/src/motion.rs`, with its durations; no timing in a view. An animation starts from where things are drawn, never holds back input (a closing dialog is drawn by `Leaving`, which takes none), and never resizes a terminal per frame: content is laid out at its final size. Typing, scrolling and switching what a pane shows are not animated.

## Building and testing

- **Native tests:** `cargo test`
- **Native lint:** `cargo clippy --all-targets -- -D warnings`
- **Web / WASM check & lint:**
  ```bash
  cargo check -p waddle-web --target wasm32-unknown-unknown
  cargo clippy -p waddle-web --target wasm32-unknown-unknown -- -D warnings
  ```
- **Web bundle:** `scripts/build-web.sh` (debug) or `scripts/build-web.sh --release` (runs `wasm-bindgen`, optional `wasm-opt -O3`, copies `crates/waddle-web/web/*` into `web-dist/`).
- **`ghostty-vt-sys` build dependency:** compiling `crates/waddle` into a cold `target/` directory or after `Cargo.lock` changes invokes `ghostty-vt-sys`'s build script, which downloads the `libghostty-vt` release tarball or builds with Zig. In a network-less or PATH-restricted sandbox, that fails with DNS errors or missing `zig`; run the `cargo` step outside the sandbox, or supply `GHOSTTY_RELEASE_DIR` / `ZIG`.
- **Worktrees build in their own `target/`:** the workspace's own crates get the same artifact paths in every checkout (`target/debug/build/waddle/<hash>/…`), so a worktree passing `--target-dir <main-checkout>/target` overwrites the main checkout's binaries, and `cargo test` can run the other checkout's test binary as fresh. A first build takes several minutes and gigabytes of disk.
- **Temp dirs in unit tests:** tests in `control.rs`, `bridge.rs`, and `projects.rs` create directories in `std::env::temp_dir()`. Give every test a distinct prefix plus `std::process::id()` so parallel `cargo test` runs do not collide.

## Local dev and redeploying a server host

- **Desktop live-reload:** `scripts/dev.sh` rebuilds (through `heavy-build`) on every change to the
  source or templates and, when the build succeeds, replaces the window of this checkout's build
  with the new one (started when none runs), leaving running `waddle bridge` sessions alive. A
  failed build leaves the old window running. A chat's bridge keeps its old code until the chat is
  ended and resumed. It uses `watchexec`, through `nix run` when it is not installed.
- **Redeploying `waddle serve` (release):**
  1. `cargo build --release -p waddle --bin waddle`
  2. `scripts/build-web.sh --release`
  3. Install the binary atomically to avoid `ETXTBSY` on the running executable:
     ```bash
     install -m 755 target/release/waddle ~/.local/bin/waddle.new
     mv ~/.local/bin/waddle.new ~/.local/bin/waddle
     ```
  4. Sync `web-dist/` to the server's `--web-dir` (default `~/.local/share/waddle/web/`):
     ```bash
     rsync -a --delete web-dist/ ~/.local/share/waddle/web/
     ```
  5. Restart the user service (`systemctl --user restart waddle.service`; set `XDG_RUNTIME_DIR=/run/user/$(id -u)` in SSH or non-graphical sessions).
  6. Verify service health (`systemctl --user status waddle.service`, `GET /health`, `GET /sw.js`, and `waddle ls`).

## Extending

Mods are not built yet. They would sit beside `app.rs` and use the same pieces: `hc.rs` to start
and message sessions, `store.rs` for sessions, and the probe/render split of `sidebar_footer.rs`
for panels. gpui-kit's `gpui-shell` is a candidate JS runtime for mods.
