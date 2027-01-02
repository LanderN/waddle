# Waddle

Waddle runs your coding agents side by side. Claude Code, Antigravity and Codex chats sit next to
your terminals in one native window, grouped by the task they work on, and keep running when you
close it. Open the same tasks from a browser or your phone, hand work to long-lived bots, and let
automations start the routine jobs for you.

![A task in Waddle: a Claude chat that just finished a change, with its test run in a split on the right](docs/images/hero.png)

## What it does

### Tasks, not tabs

A task is one piece of work across one or more repos: a folder with a link per repo, pointing at
the worktree made for it or the main checkout. Describe the work and Waddle names the task, makes
its folder and starts an agent on it. The sidebar shows every task with its repos, branches, pull
or merge requests and pipeline status, and a status dot that tells you which chat needs you.

### A chat view built for agents

Waddle draws its own chat view for Claude Code, Antigravity and Codex. Tool calls sit on a compact
activity rail: reads and searches fold into "Explored 3 files", edits into "Edited 4 files +121 −9",
test runs show "7 passed", commits their hash. Running subagents and background commands get a
live panel, permission prompts and questions get cards, and you can queue messages while the agent
works. Prefer the agent's own TUI? Switch any chat to its CLI and back.

![A chat mid-turn: a running subagent, a benchmark the turn waits on, a queued message and the subagent panel above the composer](docs/images/chat-working.png)

### Panes and terminals

Split a task's view into panes with tmux-style `ctrl+b` keys or the mouse: chats, subagent
conversations, diff review panes (per-turn or full-session, with inline line comments), terminals
and the todo list. Terminals are real (libghostty-vt), with mouse
support, Kitty graphics and OSC 8 links. Agents open their own splits with `waddle split` for dev
servers, watchers and test runs you should see.

### Sessions that outlive the window

Every chat and terminal runs in herdr-core (`hc`), not in
the window. Close Waddle, reopen it, and everything is back in the same panes. Other agents reach
any chat with `hc send`.

### Browser and phone

`waddle serve` also hosts the same UI as a web app (GPUI compiled to WebAssembly). Add it to your
phone's Home Screen for push notifications when a chat needs you, a tab view sized for one pane
at a time, and a key bar for terminals.

<img src="docs/images/phone.png" alt="Waddle's web UI on a phone: the sidebar over the panes, and a chat shown one pane at a time" width="520">

### Bots, automations and todos

Bots are agents with a folder, a job (`SOUL.md`) and a memory they keep themselves, pinned at the
top of the sidebar and restarted with a fresh context before theirs runs out. Give a bot prompts
on a cron schedule, or let a task automation start a new task in a fresh worktree every morning.
Agents keep your todo list with `waddle todo`, and the Todos pane shows it next to your work.

### Other machines

Add another machine's `waddle serve` URL under *Machines* in Settings (over Tailscale), and its
tasks, bots, chats, terminals, and remote `sudo` prompts show in the same sidebar, marked with the
machine's name.

### The details

Plan usage and machine load in the sidebar footer; a prompt-cache countdown and context meter per
chat; a git popover with changed files and an Open button for your editor; time tracking through
the MetroGnome desktop app; a command palette for every action.

## Install

Waddle runs on Linux and macOS. It needs:

- herdr-core (`hc`) on `PATH`;
- at least one agent CLI: `claude`, `agy` or `codex`;
- `glab` and `gh` for merge request and pull request status (optional);
- Rust, and [Zig](https://ziglang.org) 0.17 (`zig` on `PATH`) for the first build, which fetches
  Ghostty and builds libghostty-vt.

Build and start it:

```bash
cargo build -j 8
target/debug/waddle
```

`waddle` connects to a running `waddle serve` daemon, starting one locally if needed, or
connecting to `--url <http://host:port>` (or `WADDLE_URL`).

### Web UI

```bash
scripts/build-web.sh
target/debug/waddle serve --bind 127.0.0.1 --port 7420
```

Open `http://127.0.0.1:7420`, or expose it on your tailnet with
`tailscale serve --bg http://127.0.0.1:7420` (HTTPS, which push notifications need).

### Launcher

- **Linux**: `scripts/install-desktop.sh [binary]` installs the icon and a launcher entry for the
  current user, pointing at `target/debug/waddle` unless given another binary. The entry starts
  Waddle with the `PATH` of the shell that ran the script, so the launcher finds `hc`, the agent
  CLIs, `glab` and `gh`; rerun it after changing `PATH`.
- **macOS**: `scripts/install-macos.sh [binary]` builds `~/Applications/Waddle.app` around a copy
  of the binary (`target/debug/waddle` unless given another), started with the `PATH` of the shell
  that ran the script. Rerun it after rebuilding or changing `PATH`. It needs `rsvg-convert`
  (`brew install librsvg`) for the icon.

## Learn more

- [User guide](docs/guide.md): every feature, key and setting.
- [AGENTS.md](AGENTS.md): how the code is put together, for contributors and their agents.
- [Architecture decision records](docs/adr/).
