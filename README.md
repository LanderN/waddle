# Waddle

A native (GPUI) app for running coding agents on herdr-core (`hc`): a terminal multiplexer like
Herdr whose panes are terminals (drawn with libghostty-vt) or Claude Code / Antigravity / Codex chats rendered by Waddle.
Work is organised in tasks; bots are pinned in the sidebar, with plan usage, agent counts and machine load at its foot.

## Run

    cargo build -j 8
    target/debug/waddle

`waddle` connects to a running `waddle serve` daemon (starting one locally if needed, or connecting to `--url <http://host:port>` / `WADDLE_URL`).

To build and serve the browser UI (`wasm32-unknown-unknown`):

    scripts/build-web.sh
    target/debug/waddle serve --bind 127.0.0.1 --port 7420

Open `http://127.0.0.1:7420` (or expose it on your tailnet with `tailscale serve --bg http://127.0.0.1:7420`).

`hc`, and `claude`, `agy`, and/or `codex` must be on `PATH`; `glab` and `gh` for merge request status. The first build
fetches Ghostty and builds libghostty-vt with Zig 0.17 (`zig` on `PATH`). Sessions and terminals
keep running in hc when Waddle closes; reopen Waddle to get them back in the same panes.

`scripts/install-desktop.sh [binary]` installs the icon and a launcher entry for the current user, pointing at
`target/debug/waddle` unless given another binary. The entry starts Waddle with the `PATH` of the shell that ran
the script, so rerun it after changing `PATH`.

On macOS, `scripts/install-macos.sh [binary]` builds `~/Applications/Waddle.app` around a copy of the binary
(`target/debug/waddle` unless given another), started with the `PATH` of the shell that ran the script. Rerun it after
rebuilding or changing `PATH`. It needs `rsvg-convert` (`brew install librsvg`) for the icon.

While developing, `scripts/dev.sh` rebuilds (through `heavy-build`) on every change to the source
or templates and, when the build succeeds, replaces the window of this checkout's build with
the new one (started when none runs). A failed build leaves the old window running. Chats survive
the reload, but a chat's bridge keeps its old code until the chat is ended and resumed. It uses
`watchexec`, through `nix run` when it is not installed.

## Use

Every action is reachable with the mouse: the "⋯" menu of each pane header (or a right-click on
it), the right-click menu of each terminal pane, the right-click menu of the chat transcript, the right-click menu of each sidebar row (a long press on touch), the buttons at the top of
the sidebar, and the command palette (Search, or `ctrl+shift+p` from anywhere, a text field or
terminal included). Menus and the palette show each action's key on the right. Typing in the
palette also finds every task (by name, repo, branch or issue key), which it opens, and every pane
on any tab (by its title), which it shows.

- **Tasks**: a task is one piece of work, often across several repos: the folder
  `~/.waddle/tasks/<task-slug>/` holding one link per repo it works on, named after the repo, to
  the worktree made for it (`~/.worktrees/<task-slug>/<repo>`) or to the repo's main checkout
  (`~/dev/<repo>`) (ADR-0002). A second branch of a repo gets its own worktree and link,
  `<repo>-<short-branch>`; each link shows as its own row with its branch and MR. Every folder directly under `~/.waddle/tasks` is a task for as
  long as it exists. Each task has one view, a tab, split into
  panes. Clicking a task in the sidebar (or *Open* in its menu) brings up its tab as it was; a task
  without one gets a tab showing its most recently active chat, or a new chat when it has none.
  `ctrl+b` `n` / `p` step through the tasks in the sidebar's order and `1`–`9` pick one by its
  place there. *New pane* in a task's menu (`ctrl+b` `a` in the task's tab) opens an empty pane
  there, whose choice opens in the task folder, or in one of its repos when the focused pane is
  there; *New chat* and *New terminal* in the command palette open a chat or a shell directly.
  The sidebar's *Shell* button opens a tab of its own, with no task, holding a shell in `~` (when
  other machines are connected, it lets you pick this machine or any connected machine, and the
  command palette lists each machine too); it is listed under Terminals, and closing the tab ends
  the shell. `ctrl+b` `n` / `p` and `1`–`9` skip
  such tabs. A tab with nothing in it closes once another opens. Chats started before tasks existed are
  listed under their own folder. *Remove task…* in a task's menu asks first, then removes the
  worktrees its links point to under `~/.worktrees/<task-slug>/` (`git worktree remove --force`,
  submodules included) and that folder once empty, then its links and its folder, and then
  archives its chats and closes its tab. When any of those worktrees has uncommitted changes, in
  a submodule too, nothing is removed; when removal stops, the chats and tab stay. Branches
  and main checkouts stay as they are. When the folder holds anything besides its links (a `scratchpad/`, say), it asks
  before anything is removed: *Move to trash* moves those to the freedesktop trash and removes the
  task, *Keep* leaves the task as it is. A task on another machine is not checked first; its
  removal stops with what its folder still holds.
- **Back and forward**: the mouse's back and forward buttons (or *Back* / *Forward* in the
  palette) step through the panes the window showed, as in a browser. Opening a chat, task, bot,
  terminal or Todos from the sidebar, the palette, a notification or a todo, a new chat,
  pane, shell or tab, a new task or bot, and `ctrl+b` `n` / `p` / `1`–`9` add a step; clicking
  between panes of a tab, and what agents open, do not. Going somewhere new after going back drops
  the steps ahead, and closed panes are skipped. Each window keeps its own history (the last 50
  steps), in memory.
- **New task**: describe the task in the composer (Enter makes a new line; `Ctrl+Enter` or the send
  button creates it; `+`, `Ctrl+V` or a drop attaches images, sent with the text, as in a chat; a
  dropped file that is not an image types its path, and in the browser is refused), pick
  Claude, Antigravity, or Codex (remembered as the default for *New chat* and new tasks in `settings.json`),
  and pick the model, effort and permission mode (or `Shift+Tab` to step through modes), plus any
  context projects (multi-select from the folders `"project_roots"` in `settings.json` lists, set
  under Project folders in Settings,
  or typed `~/…`/`/…` paths; the last picked set is remembered per machine in `last_projects`).
  The picker lists the last 10 projects picked in the dialog under Recently used, newest first
  (`recent_projects` per machine), then every other project under All projects; the filter
  applies to both.
  The modal closes at once and a row in the sidebar shows the progress while
  `claude -p` (`claude-sonnet-5-5`), `agy -p` (`gemini-4-hydrogen`), or `codex exec` (falling back to the other CLIs)
  names it (using the selected project names as context): a kebab-case
  slug, starting with the ticket key when the text names one; a slug whose folder exists gets
  `-2`, `-3`, …. Waddle then makes `~/.waddle/tasks/<task-slug>/` (saving any selected projects in
  `.projects` without pre-linking repos) and opens the
  task's tab with a chat there whose first message is the text and images, so the agent starts at once. The agent
  decides per repo whether to make a worktree or work in the main checkout, and links the repo
  into the task folder either way (see the bridge's note below); the sidebar picks it up within
  seconds. If naming fails, the row shows why; clicking it reopens the modal with the text.
- **Tasks from agents**: `waddle task new [--project <dir>]… [--agent claude|antigravity|codex]
  [--model <m>] [--effort <e>] [--mode <mode>] --prompt <text>|-` asks the running `waddle serve`
  to start a task on this machine as New task does: the same pending row, naming, task folder,
  `.projects`, tab and first message. `--prompt -` reads the prompt from stdin; a relative
  `--project` is taken from the current folder. The agent and mode default to New task's
  defaults, the model and effort to the agent's; the dialog's remembered choices stay as they are.
  It waits until the chat is made and prints `{"task":"<folder>","session":"<id>"}`, or the
  error and exit code 1.
  `waddle task remove [--trash-leftovers] [<folder>]` removes a task as Remove task does,
  by default the caller's (the task of `WADDLE_SESSION`): it removes the folder and its
  worktrees (other files in the folder block it unless `--trash-leftovers`; a folder that is
  already gone counts as removed), then ends the task's chats and closes its tab. It prints
  `{"task":"<folder>"}`, or the error and exit code 1, before the sessions end, so an agent can
  remove its own task.
  `waddle task issue <key>|clear` sets or clears the timer target of the caller's task (the task
  of `WADDLE_SESSION`, else the task holding the current folder), kept as `.issue` in the task
  folder; it prints `{"task":"<folder>"}`, or the error and exit code 1.
  `waddle task title <text>|clear` sets or clears the caller's task's title the same way, kept as
  `.title` in the task folder (see the sidebar's names).
- **Chats from agents**: `waddle chat new [--place right|down] [--agent claude|antigravity|codex]
  [--model <m>] [--effort <e>] [--mode <mode>] [--prompt <text>|-]` adds a chat to the caller's
  task (the task of `WADDLE_SESSION`) as *New chat* in the palette does, in the task folder, and
  shows it right of (default) or under the calling chat's pane, placed as `waddle split` places
  its terminal. The agent and mode default to *New chat*'s, the model and effort to the agent's;
  with `agent_cli` the agent's CLI starts at once. `--prompt` sends its first message (`-` reads
  it from stdin). It prints `{"session":"<id>","address":"<hc address>"}`, or the error and exit
  code 1; outside a Waddle chat, or in a chat that is not in a task, it fails.
- **Time tracking**: with `timer_command` in `settings.json` (Timer command in Settings; an argv prefix, e.g.
  `["~/bin/tracker"]`; see ADR-0007 for the `start <target>`, `stop` and `current` contract), a
  strip on top of the sidebar shows the running timer's target and title, its elapsed time and a
  stop button, or "Not tracking". A click on the target opens a popover with the title, project,
  coloured labels, elapsed time, start time and the tracker's links, as far as `current` prints
  them. The server asks `current` every 60 s and after each start or stop.
  A task's target is its hand-set issue, else the key its name starts with, else the issue key one
  of its branches starts with after the type prefix (`feature/cor-1616-…` → `COR-1616`). Such a
  key counts only when its team is one of Linear's team keys, which the server fetches at start
  and hourly with the API key in `~/.config/waddle/linear-api-key` (so `mr-3434-…` gives none);
  without that list any `<letters>-<digits>` counts. The same rule takes the key out of the task's
  name, where a click on it opens the issue in Linear once the same query has given the
  workspace's URL key. A hand-set issue is kept whatever its team. A bot's
  is the first line of a `timer` file in its folder. A task with a target shows a faint outlined
  pill with the target under its heading; a click (or tap) starts the timer on it. While it runs,
  the pill turns green and adds the elapsed time, and a running bot shows a green pill with the
  elapsed time under its subtitle; a click on a green pill stops the timer. Hovering a bot with a
  target shows ⏱ on its tile. The task and bot menus also start and stop the timer, and the task
  menu opens the issue popup ("Set issue…"), which sets the issue (Enter; an empty field or Clear
  removes it).
  Without `timer_command` none of this shows.
- **Images from agents**: `waddle show <file>…` opens PNG, JPEG, GIF or WebP files (up to 20 MB
  each) in the image viewer of the windows looking at the calling chat (`WADDLE_SESSION`), or of
  every window when none is; closing one shows the next. It exits 1 with the reason when there is
  no server or window, or a file is missing or not such an image.
- **Chat right-click menu**: a right-click on the transcript (a long press off text on touch) offers
  Copy (the selection), Copy link or Copy code when the pointer is on a link or a code block, Copy
  message (a tool call's row: Copy call and output) and, on markdown, Select message.
- **Markdown in chats**: code blocks, tables and quotes sit in cards; each code block has its
  language and a Copy button, scrolls sideways instead of wrapping, and scrolls inside itself past a
  fixed height. A block in `sh`, `bash`, `shell`, `zsh`, `fish` or `console`, or with no language,
  also has a Run button: it splits a terminal beside the chat, in the chat's task and folder (on
  the chat's machine), running an interactive fish (the login shell where fish is missing), focuses
  it and types the block into it with `hc send`; a `console` block types only its lines after a `$ ` prompt, without it. A paragraph of only images (`![alt](src)`) shows each image in a card with its
  alt text, scaled to the pane, and a click opens it in the image viewer; an image inside text shows
  in the line at its own size, up to the text's width, and a click opens it there too. `src` is an http(s), `data:` (base64) or
  `file://` URL, an absolute path or a path relative to the chat's folder. The desktop window reads
  paths itself when the server runs on its machine; otherwise, and in the browser, paths load
  from the server's `/api/image?path=<absolute path>`, which serves any PNG, JPEG, GIF or WebP file
  (up to 20 MB) its user can read, decided by the file's content, and nothing else. In the browser
  an http(s) image loads only when its server allows cross-origin requests (CORS).
  In the desktop window, for a chat on the server's machine (as the git popover's Open buttons),
  a file reference in text or inline code (`src/a.rs`, `src/a.rs:42`, `src/a.rs:42:5`,
  `src/a.rs:42-50`, an absolute or `~/` path) that names an existing file, looked up in the chat's
  folder and then its task's repos, becomes a link, and a link to a path (a relative one against
  the chat's folder) opens the file in the program `open_folder_target` names: VS Code
  (`code -g <file>:<line>[:<col>]`) or Zed (`<file>:<line>[:<col>]`) at its line, the file
  browser's system opener without one. Elsewhere links to paths show as text, except links to an image
  the chat shows, which open it in the image viewer.
- **Image viewer**: an image opens at 100% (one image pixel per logical pixel), or scaled down to
  fit the window when larger, never above 100%. The mouse wheel (also with Ctrl), a trackpad
  pinch, a two-finger pinch on a touchscreen in the web client, and `+`/`=` and `-` zoom, around
  the pointer or the pinch centre, from 10% (or the fit, when smaller) up to 800%. Dragging (one
  finger on a touchscreen) pans an image larger than the view, up to its edges. Double-click or
  `0` goes back to the opening size, `1` shows 100%. The zoom shows faintly in the bottom left
  corner.
- **Other machines**: while hc is connected to another machine (`hc machine add`), New task and New
  bot also offer it (with the agents installed on that machine's `PATH`), and the task's or bot's
  folder, worktrees, chats and terminals are all on that machine; its sidebar heading or bot tile
  carries a server icon with the machine's name as its tooltip (ADR-0003). Its terminals outside its
  tasks are listed under Terminals with that icon, and *Shell* can open a shell in its home directory. The machine needs
  `waddle` built for it on hc's `PATH` there, as new as this one; Waddle lists its tasks, bots,
  sessions and installed agents every 10 seconds through it (routing metadata edits back to that
  machine's `sessions.json` or live `waddle serve`), and shows the error when that fails. Empty panes
  and the command palette offer only the agents available on that task's machine. Bot
  names are unique across all connected machines. A `waddle split` there is placed
  when a chat runs it, not from a plain shell.
- **Panes**: Herdr's keys, behind the `ctrl+b` prefix: `v` / `-` split right / down, `h/j/k/l` (or arrows) move focus, `x` close the pane, `X` close the task's tab, `a` a new
  empty pane in the task, `z` zoom (the focused pane fills the task's view until
  `z` again or focus moves; the others keep running; not kept across restarts), `r` resize mode
  (`h/j/k/l` move the pane's borders, any other key ends it), `1`–`9` the task at that place.
  While the prefix waits for its key, a sheet in the window's centre lists every key behind it;
  the key runs its action and Esc closes the sheet. In a terminal pane, or a chat
  showing its CLI, `ctrl+b` `ctrl+b` sends one `ctrl+b` to the terminal, as in tmux. A pane's header has buttons for
  split right, split down, zoom and close beside its "⋯" menu; in a narrow pane the header's
  text truncates first, and below a minimum width the buttons fold into the menu. A split opens an
  empty pane, which takes the focus. Every new pane (a split, a chat, subagent or agent's split opened
  beside another pane) goes under the pane instead of right of it when the two would be narrower
  than a minimum and stacked they would not; likewise right instead of under for a minimum
  height. When neither way fits, it goes the way asked. An empty pane offers Terminal, then Claude,
  Antigravity and Codex, numbered in that order; the digit picks one. It opens in that pane: in the folder of the pane it was split from,
  else the tab's task folder, else `~`. A Terminal split from a Claude chat on this machine (in
  Waddle's chat or its CLI) starts where that chat's Bash commands run now, after any `cd`: the
  `cwd` on the last line of Claude Code's own transcript of the conversation that has one, if that
  folder still exists. A tab with no task offers only Terminal. A new chat belongs to the tab's task and remembers its agent
  as the default for *New chat* (the command palette also offers the other agents). Esc closes it. Dragging the
  border between two panes resizes them. To move a pane, drag the grip that shows at the top
  centre of its header on hover: dropped on the centre of another pane the two swap, on an edge it
  goes beside that pane on that side, and a preview shows where it lands. Escape, or dropping
  outside another pane, cancels; a tab with one pane, or zoomed, has no grip. Clicking a pane
  focuses it. Opening a chat or terminal from the sidebar focuses the pane that shows it, else
  puts it in the focused pane of its task's tab (beside it when that pane is a terminal). Shell
  outside any task opens in `~`.
- **Tab view**: on a touch device or in a window too narrow for two panes side by side, when a
  split in the task's tab would leave either half below that minimum width or
  height in the window (each split counted as halving its space, whatever its border's position;
  height measured without the on-screen keyboard), the window shows the tab's panes one at a time.
  The shown pane's header title becomes a selector: its title, a chevron, its place among the panes
  (`2/4`) and, when another pane needs you or is done, a badge in that status colour. The selector
  opens a list of the tab's panes in reading order (icon, title, status), the shown one marked, and
  New pane, which splits the shown pane. Tapping a pane shows it full size, a long press or
  right-click opens its pane menu, and `ctrl+b` `h/j/k/l` step through the panes. Which pane shows is
  the window's own, like zoom: other windows keep their focus. A split, a new pane or a chat opened
  from that window shows the new pane; closing the shown pane shows the next one (the one before
  when it was the last). Ops from a window in tab view carry no size, so a new pane goes where the
  last window showing the splits would put it. When the window grows so every split fits, the panes
  show as splits again.
- **Terminal panes**: any live hc terminal, or a shell a pane started. Closing the pane ends a
  shell it started; other terminals keep running. When a terminal's program exits, its pane
  closes, and so does a pane whose terminal has already finished when Waddle starts. Drag selects
  and copies, also into the scrollback when dragged past the top or bottom; a double click selects
  a word, a triple click a line, and shift+click moves the selection's end. The selection stays on
  its text while output scrolls, and typing clears it. ctrl+shift+c or ctrl+insert copies,
  ctrl+shift+v or shift+insert pastes, cmd+c, cmd+v and cmd+a copy, paste and select all; a middle
  click pastes the primary selection (Linux). Files dropped on the pane from the file manager
  are pasted as their paths, shell-quoted, separated and followed by a space (desktop only; the
  browser does not expose file paths). Ctrl+click (cmd+click on macOS) opens a URL or an
  OSC 8 link; holding ctrl underlines the one under the pointer. A right-click (a long press on
  touch) opens the pane's menu: Split right, Split down, Zoom pane, Send right-clicks to pane, and
  Close pane, each with its key. Send right-clicks to pane (`terminal_right_click_to_pane` in
  `settings.json`, off by default) gives right-clicks to the program instead, and shift+right-click
  opens the menu. A program that asks for the mouse gets
  its other clicks, drags and wheel (shift keeps them for selecting); on the alternate screen the wheel
  sends arrow keys, elsewhere it scrolls back. Kitty graphics images show, placed directly or
  through Unicode placeholders (as Claude Code draws them), from inline RGB, RGBA or PNG data.
  On touch devices, while a terminal (or a chat showing its CLI) has focus, one key bar spans the
  bottom of the window above the on-screen keyboard: Esc, Tab, Ctrl and Alt (each held for the
  next key), arrows, `|` `/` `-` `~`, Home, End, PgUp and PgDn, scrolling sideways, and a button
  that opens or closes the keyboard.
- **Sidebar**: `ctrl+b` `b` or the button at the start of the top left pane's header shows or
  hides it. In a window too narrow for it beside a readable chat it is hidden, and opening it
  shows it over the panes until a click outside, Esc, or opening something from it; in a wider
  window, whether it shows is kept as `sidebar` in `settings.json`, and dragging its right border
  resizes it (double-clicking resets to default), kept as `sidebar_width`. It lists bots pinned at the top as cards, two per row (an avatar on the left: `avatar.png` or `avatar.jpg` from the bot's folder, PNG or JPEG up to 1 MB, picked up on the next bot refresh, else its first letter in a colour from the name; its status dot
  on it unless idle or ended; beside it its name, and under that the first line of a `subtitle` file in the bot's folder when it has one, faint and cut short with an ellipsis, followed by the machine's name for a bot on another machine (see Time tracking for its `timer` file); all dimmed while the bot's claude isn't running; a count of the other
  terminals in the bot's folder on its bottom corner, which opens the only one or lists them; its menu opens each too), then each task as a card: a heading with a letter badge,
  the task's name and its state dot, under it one line per repo: the repo's name, its merge request
  as an outlined pill in the state's colour (icon and number, the state as its tooltip), the pipeline
  as a coloured icon and the branch ("no MR" without one, "no remote" without a forge, "?"
  when `glab` or `gh` failed; a "main" tag on a link to a main checkout; a sidebar narrower than
  250 px leaves out the branch and the tag; a click opens the merge request in the browser), then below a divider its chats, latest activity first, and its terminals (an hc terminal belongs to the
  task of the chat whose `waddle split` opened it, else the task whose folder holds its working
  directory, or that links the worktree or main checkout it is in), then terminals outside any task and any bot's folder. A terminal row, like its pane header, shows the title its
  program last set (fish sets the running command, e.g. `htop`), known while a pane shows the
  terminal, else its hc name or command. Names leave out what the task already says: a task's
  name is its slug without a leading `<repo>-` of a repo it links and with its ticket key
  (`cor-623-` shows as COR-623) apart, dashes as spaces and the first letter up, unless the task
  has a title (`.title` in the task folder, set with `waddle task title` or *Rename…* in the task
  menu, whose dialog clears it when left empty), which shows in its place after the key, or alone
  when it starts with the key; the folder and branches keep the slug; a chat title's
  leading `<repo>: ` drops in a task with that one repo and shows faint in a task with several;
  a repo line names its repo only in a task with several, and shows the branch only when its
  last segment is not the task's slug (with or without key and repo) and it is not a main
  checkout's default branch; a row's folder line drops when it is the task's only repo. Each chat, bot and terminal has a status dot, after
  Herdr's: filled in the warning colour while it works, in the error colour while it needs the
  owner (a permission request or question, or an error), in the info colour once a turn has
  finished that the owner has not opened since, a ring in the success colour when idle, and a ring
  in the faint colour while its claude isn't running (ended, or new and not started). A task's heading has, on its right, the dot of its most urgent chat or terminal, as Herdr's workspaces
  do: needs the owner, then done, then working, else the idle ring. A chat that needs the owner or is done has its title in bold; opening it makes it idle, but only while the Waddle window is active, and the open chat turns idle when the window becomes active again.
  A done terminal turns idle the same way when its pane is focused; Waddle remembers that
  across restarts until its next turn. Merge requests are looked up at
  start, when a task's folder gains or loses a repo, and every 2 minutes, through `glab` for GitLab remotes and `gh` for
  GitHub ones (picked by the remote's host); a detached HEAD has none.
- **Agent CLI**: *Run agents in their own CLI* in Settings, or *Agent CLI instead of chat* in the palette (`"agent_cli": true` in
  `settings.json`) runs each new chat in the agent's own interactive CLI (`claude`, `codex`,
  `agy`) in place of Waddle's chat, and so do this machine's bots from their next start (with a
  fresh context when that changes how they run); a bot on another machine follows the setting
  there. Existing chats keep the way they started in, unless moved: a
  Claude chat on this machine that is not a bot has *Switch to CLI* or *Switch to chat view* in its
  menus, which ends it if it runs and resumes the same conversation (the newest after a `/clear`)
  the other way. Waddle's chat then shows the turns that ran in the CLI, copied from claude's
  transcripts into the chat's own when it starts; the CLI replays the chat's turns itself. The chat's pane
  shows the CLI's terminal above the chat's folder footer; it is listed, named, closed and
  archived like any chat, with the status hc reads from the agent. Claude and Codex start with the chat's model, effort,
  permission mode, extra directories and Waddle's system note, without its markdown part; Antigravity with its model and
  effort only. New task's text is the first prompt; a chat added to a task starts without one; its images, and a text over 64 KiB, are saved
  under `sessions/<id>.files/` and passed as files. Once the CLI exits, the pane shows "Session ended"
  and a Resume button, which starts it again: Claude resumes its conversation by id, Codex
  the latest in the folder, and Antigravity starts afresh. Waddle keeps no transcript of a CLI
  chat while it runs there, so it has no history view or subagent panes, and a bot in a CLI is not
  restarted at 70% context: the agent compacts it. A machine running CLI chats needs this
  version of `waddle` (ADR-0006).
- **Auto-resume**: *Resume after usage limits* in Settings, or *Auto-resume after usage limit* in the palette (on unless
  `"auto_resume": false` in `settings.json`, read by the bridge on the machine the chat runs on).
  When a Claude chat's turn ends on the plan's usage limit, its bridge sends "continue" the way a
  queued message goes, 30 s after the reset time on claude's limit message, once. The limit row
  says "Usage limit · resumes at 13:40" with a Cancel button (a `waddle_resume_cancel` line to
  the bridge). A message from the owner or a real reply from claude drops it, and it ends with the
  bridge. The bridge logs `auto_resume` lines with the time, or `null` once sent or dropped, for
  the chat.
- **Chat**: Enter or the send button sends, Shift+Enter is a new line, Esc or the stop button
  interrupts. While claude works, Enter queues the message: it waits at the bottom of the chat as
  "Queued" and goes when the turn ends (an interrupted one too), all queued messages joined into
  one as Claude Code does; Ctrl+Enter (Cmd+Enter on macOS) sends it now, and claude takes it in
  at its next tool call; in a Claude chat it also moves the Bash calls the turn waits on to the
  background first (`background_tasks`), and everything when a subagent runs, as Claude Code's
  ctrl+b does. With the composer empty, Ctrl+Enter
  sends the queued messages now instead, each as its "Send now" does and in their order, after
  moving them to the background the same way; queued `!` commands stay queued.
  A slash command always goes at once, and so does a message to a bridge that predates queueing
  (its `started` line has no `queue`). In a Claude chat a message starting with `!` runs as a
  shell command, as in Claude Code's bash mode: it shows as a Bash row with its output, and claude
  gets the command and its output without starting a turn, to read with the next message. One
  sent while a turn or another `!` command runs waits until that ends, and so does any message
  sent while a `!` command runs; Esc stops a running one.
  A sent message shows at once as "Pending" at the bottom
  and moves into the chat where claude takes it in. A message that cannot be sent stays in the
  composer and Waddle's error says why. A message claude never took in when it exited or was
  ended (one the bridge held, a `!` command that never ran, or one claude had not taken in yet)
  stays at the bottom as "Not sent", also after a reload; so does one claude had not taken in when
  a bot restarts with a fresh context, while queued ones stay queued. Edit puts its text and
  images back in the composer and Drop removes it; nothing sends it again by itself.
  After a turn the empty composer shows claude's suggested next message as its placeholder; Tab
  or the right arrow puts it in the composer, and it goes when the next turn starts. While a chat's
  claude isn't running, the chat ends in a faint "Session ended" line with a Resume button and
  the composer's placeholder is "Send to resume" (a subagent's view shows neither). Pasting an
  image, picking one with "+", or dropping one on the composer attaches it. Another file dropped
  on the composer types its path at the cursor, quoted as in a terminal pane; the browser has no
  paths, so it uploads the file (`POST /api/sessions/<id>/upload?name=<name>`, up to 64 MiB) and
  the server saves it as `uploads/<id>/<random>/<name>` in the state folder of the chat's machine
  and types that path. The composer is outlined while files are dragged over it. The composer's dropdowns pick the model
  (Claude Code's aliases, Antigravity's live ACP `configOptions`, or Codex's live `model/list`), effort and permission mode (including bypass permissions / full access, highlighted in the warning colour), and Shift+Tab steps through the active agent's modes; a change reaches the running agent at once (`set_model`,
  `apply_flag_settings` with `effortLevel`, `set_permission_mode` for Claude; `session/set_config_option` and bridge auto-approval for Antigravity; `turn/start` overrides for Codex) and is kept for its next start. While a Claude chat has no effort or mode picked, its chips show what claude runs at, as `Medium · default`: the effort and the settings' `permissions.defaultMode` from claude's `get_settings` answer (asked at start, after each turn and after a model or effort change), and the mode from claude's latest `init` before the settings'; the dropdown's unset effort entry reads `Default (Medium)`. In a narrow pane they show only their icons,
  with the label in a tooltip, then Effort, Mode, the context ring and Model drop in that order, so the send button keeps its room. In a narrow pane a subagent's
  description wraps onto two lines above its time, and its type, latest call and tokens drop. The owner's
  messages and claude's text run the chat's full width; everything else claude does sits on a thin
  rail to their left, a row per step with a dot for its state: a check for a command that
  succeeded, a cross for one that failed, a shield for a permission request, a dot circling a faint
  track for a running subagent or the call claude's turn waits on, else the tool's icon. Consecutive reads, searches and globs fold into one row ("Explored 3
  files, 1 search, 1 glob"), consecutive edits into another ("Edited 4 files +121 −9"); a click
  opens it to a row per call, with the first lines of each edit's diff, and a click on a call opens
  it whole. Anything else between two calls ends the run. A command's row shows its test count
  ("7 passed", "1 failed", from cargo, pytest or jest) or the hash `git commit` made, and a
  failed command the line of its output that says what went wrong. A command the owner ran with
  `!` (claude's bash mode: its `<bash-input>` and `<bash-stdout>`/`<bash-stderr>` messages) shows
  as a Bash row too, its stderr after its output in the error colour. Thinking shows as a faint
  line; a thinking block the server tagged as narration (its summary of the prose between tool
  calls) shows as claude's prose instead, with a faint "summary" under it. A todo list update shows
  as its progress, current item and count, and a subagent's call as its
  description, type, steps and time with its report below; a click opens its steps, with Open for
  its own pane. Thinking and tool calls are collapsed;
  click one to open it (an edit shows as a diff, highlighted by the file's language, with line numbers and context when claude reports them). Both stream while claude writes them. While claude's turn runs, the chat ends in a
  row with that circling dot and a silver label with a soft highlight sweeping across it, then the turn's time:
  "Thinking" while claude starts a thinking block, "Compacting" while it compacts the context (a `/compact` between turns counts as a turn), "Writing" under the text it streams, the call it
  is still writing ("Running cargo test", "Reading main.rs"), else one of Waddle's penguin verbs
  ("Waddling"), one per turn, with claude's `spinnerVerbs` setting applied. Once a call runs, its
  own row carries the shimmer instead: its verb shimmers and the call's own time (since claude made
  it) sits at the row's right end, before its Background button. Subagents left running after the turn don't show it. While a
  subagent runs, its Agent call shows its latest call in a faint line ("Edit chat.rs",
  "Bash: cargo test"), and a panel above the composer lists each running subagent on two lines: its description in a shimmering label, its type unless
  general-purpose, and its time; then, faint, its latest call and its tokens (a subagent counts as ended when
  claude restarts or exits). A Bash call claude waits on has a Background button, and `ctrl+b`
  `ctrl+b` in the chat moves every command and subagent the turn waits on, as Claude Code's
  ctrl+b does (`background_tasks`). While shell commands run in the background (started so, or moved
  there), a pill above the composer counts them ("1 background task"); its tooltip lists what
  each does. Clicking the pill opens a panel under it with each command: what it does, how long
  it has run, its command (whole in a tooltip), the last 10 lines of its output file (reread
  each second while open; "Output unavailable" for a chat on another machine) and a Stop button,
  which asks claude to stop it (`stop_task`). Clicking the pill again closes it. A subagent call's Open, or its subagent's row in the panel,
  opens the subagent's conversation in a pane right of the chat (or focuses the pane already
  showing it): its prompt, messages, tool calls and results and its report (or why it failed),
  as the chat shows them and updating while it runs, under a header with its description. It
  has no composer; close it like any pane. A task's notification shows as a faint line,
  `↻` and its summary, so a turn it starts has a visible cause; so does a scheduled task firing,
  as one line ("Running scheduled task · Dec 17 9:13am", the time as claude wrote it) that opens
  to its prompt, and claude's copy of the prompt is left out. A message from another session
  (one `hc send` wrapped as `<hc from="<terminal id> <terminal name>">` because it ran in an hc
  terminal, or one of Claude Code's messages between sessions), or a background subagent's
  report as it hands it back, shows on the left as a neutral bubble with the sender's avatar beside
  it and its name, kind and time above it: a bot (hc's `bot-<name>`) by name with its avatar, a
  chat (`pd-<session id prefix>`) by its title, a subagent by its Agent call's description (its
  Agent row keeps the report too; one whose call isn't in the chat by its Claude name), anything
  else by its terminal or Claude name. In a pane under 32rem wide a long one folds to its first
  lines until "Show all"; a subagent's report over 12 lines folds at any width. One still on its way
  to claude shows the same, faded. claude still gets an hc message as it came. A call the permission check refused
  says why on its card ("Denied: …"). The chat leaves out the bookkeeping Claude Code's TUI doesn't
  show (background task lists, permission check progress, hooks that ran fine, heartbeats, each
  command's queued/started/completed states) and shows
  the rest of what claude prints in faint text: a divider where the context was compacted (trigger,
  tokens before), each API message's tokens under it, one line for a
  run of API retries ("Retrying API call (attempt 2/10)…"), one warning-coloured row per hit
  of the plan's usage limit ("Usage limit · resets 13:40", from the reset time on claude's
  `<synthetic>` limit message; the limit messages and error results that follow fold into it until
  the next reply or user message), a subagent's notification when the limit stopped it
  ("↻ <description> stopped: usage limit"), a hook that failed, a line for any other
  system event, and collapsed items, opening to their content, for hidden (meta or synthetic)
  messages, content blocks and line types Waddle doesn't render, and system lines too long for one. A faint row under
  the composer, after the owner's Claude Code status line, shows the folder claude runs in, the
  context used (a bar and percentage, warning-coloured from 50 %, error from 80 %), the prompt
  cache's time left ("cache 4:12", warning-coloured under a minute, "cache cold" once expired)
  and how long claude has run ("up 0:02", hours and minutes). The cache lives from the main
  chat's last API request (claude's `requesting` status or its turn's result) for 5 minutes or
  an hour, as the cache claude last wrote says (`ephemeral_5m_input_tokens` or
  `ephemeral_1h_input_tokens` in its usage); 5 minutes until it writes one. In a narrow pane the
  row drops how long claude has run, then the cache, then the context bar (the percentage stays),
  before the folder truncates. A chat's title is its first message's first line until its first
  turn ends; then Antigravity chats use their ACP `session_info_update` title and Codex chats use `thread/name/updated`, falling back to `claude -p` (`claude-haiku-5-5`), `agy -p`, or `codex exec` once from the first exchange, in a few words, leaving out the task's name. A chat in claude's own CLI takes its first exchange (its first message claude answered with text) from claude's transcript (`~/.claude/projects/<cwd>/<claude session id>.jsonl`, followed by the files a `/clear` moved it to) once a turn ends with one; a chat in Codex's or Antigravity's CLI keeps its first message's first line. Only the server on the chat's machine titles it. A bot
  keeps its name. *Rename…* in a chat's menus (a bot's too) sets its title in a dialog, and Waddle
  stops titling it; it tells the agent too: a running claude in Waddle's chat through its
  `rename_session` request, else on this machine a `custom-title` entry at the end of claude's
  transcript, as the Agent SDK's `renameSession` writes, and a Codex or Antigravity chat in Waddle's
  chat a `title` line in Waddle's transcript of it, in place of the one its agent reported. A claude chat on this machine follows a title given in claude (`/rename`)
  the same way: when a turn ends, the last `custom-title` entry in the last 64 KiB of claude's
  newest transcript of it (see above) becomes its title. The pane header shows
  the chat's title as the sidebar does (a bot's name, then its title once renamed); its menu holds End (kills the terminal), Resume, and Open
  MEMORY.md for a bot. Closing a chat's pane (its × button, `ctrl+b x`, Close pane, or closing the
  task's view) ends its claude and archives the chat; while claude is mid-turn it asks first, once
  for all the chats being closed. A bot's chat is only ended, so opening the bot resumes it. A
  task with archived chats ends in a collapsed "Archived (n)" row in the sidebar; opened, it lists
  them, latest first, and clicking one unarchives it, resumes its claude and shows it.
- **Permissions**: the choices and words of Claude Code's own prompt. Yes; "Yes, and don't ask
  again for …" when the request carries permission suggestions, labelled from them and applying
  all of them (the card also says where each is kept: this session or a settings file); No, which
  sends Claude Code's rejection and stops the turn. A request claude withdraws disappears. With a
  message typed in the composer, Yes becomes "Yes, and tell Claude what to do next" and sends the
  message right after the approval; Enter instead denies with the message as what Claude should
  do instead ("No, and tell Claude what to do differently"). `"add_dirs"` in
  `~/.config/waddle/settings.json` (a list of absolute or `~/` directory paths) adds extra
  workspace directories to Antigravity (`--add-dir`) and Codex (`writableRoots`) sessions, alongside
  each task's worktree root, linked repos, selected context projects (which are also listed in
  the system prompt and passed to Claude via `--add-dir`), and the dedicated socket directories of
  `WADDLE_SOCKET` and `HC_TERMINAL_SOCKET`. `"project_roots"` in `settings.json` lists parent
  directories whose depth-1 subfolders populate the Create task project picker (none when unset),
  along with the git repos directly inside a subfolder that is not a repo itself
  (`~/dev/group/repo`); the scan never looks inside a repo.
- **Questions** (AskUserQuestion): one question at a time, with a tab per question that shows a
  tick and the answer once it has one. Options are a numbered list (several picks for a
  multi-select question), the recommended one marked, with a free-text answer last; picking an
  option of a single-choice question moves to the next. Send answers needs an answer to every
  question; Skip declines them all. A message typed while a question is open is the free-text
  answer to the first unanswered question; the answers go once each question has one.
- **Agent splits**: an agent runs something the person should see (a dev server, a watcher, a test
  run, logs) with `waddle split [--place right|down] [--folder <dir>] [--name <name>] -- <command>
  [args…]`. It starts the command in an hc terminal (in `--folder`, relative to the current
  folder, which is also the default), shows it right of (default) or under the calling chat's
  pane (the other way when only that fits; see Panes), and prints the terminal's address for `hc read`, `hc wait`, `hc send` and `hc kill`.
  With `--name` (a-z, 0-9, `-` and `_`, at most 25), a second split of that name in the same task
  (`WADDLE_TASK`, which the bridge gives its agent: the session's task folder, else its own; else
  `WADDLE_SESSION`, else the current folder) ends the first one's program if it still runs,
  removes it and shows the new one in its pane, in the same place; with no such pane it opens as
  usual. The hc name is `<name>-<6 hex digits from the task>`, as hc names are unique on a machine. The
  focused pane keeps the focus; when no pane shows the calling chat, its task's tab comes up and
  the split goes beside that tab's focused pane. hc keeps no screen once a program exits, so
  `hc read` it while it runs. When the command exits, its pane stays with the screen it drew and
  `exited <code>` in its header, until the person closes it; `hc kill` while it runs, or `hc rm`
  after, closes it too. `layout.json` marks these panes, and after a restart, when the screen is
  gone, an exited one closes. From a shell that is not a chat's, the split goes beside the focused
  pane. Without a running Waddle the terminal still starts, and the sidebar lists it under its
  task once Waddle opens.
- **Notifications**: as Herdr's, a desktop notification (`notify-send`, app "Waddle") when a
  chat or bot starts needing the owner ("needs attention") or finishes a turn from working or
  needing the owner ("finished"), unless its pane is the focused one in the active Waddle
  window. Its title is the chat's title or the bot's name. One per change; none at start. Only
  the server on the chat's machine notifies (desktop and push), so a chat on a machine whose
  server is not running notifies nowhere.
  Clicking it shows the chat and asks for the window (on Wayland KDE marks the window as
  wanting attention rather than raising it). In the browser/PWA (over HTTPS, e.g.
  `tailscale serve`; added to the Home Screen on iOS), *Push notifications* in Settings or the palette
  subscribes to Web Push (Declarative Web Push on Safari/iOS 18.4+, Service Worker fallback
  elsewhere) with app badge updates and tap-to-open chat deep links, suppressed when any
  connected client is actively viewing that chat; VAPID keys and subscriptions live in
  `~/.local/state/waddle/web-push.json`. `"notifications": false` in
  `~/.config/waddle/settings.json` turns them off.
- **Todos**: the owner's todo list, kept by agents with `waddle todo list|add|update|close`
  (`waddle todo --help`) in `~/.local/state/waddle/todos.json`. A todo has a title, a status
  (`needs_you`, `waiting` with what it waits on, `planned`, `parked`: set aside on purpose, open
  but nobody working on it and not blocked; `done`, `canceled`), an optional markdown description
  and links. *Todos* in the palette, or the list button on a bot chat's
  header, opens the Todos pane beside the focused pane: a tab per open status with its count, over
  the list of the selected status (title, a line of its notes or what it waits on, links, age). From
  760 px wide the selected todo's details show beside the list: its status (a menu to move or
  close it), times and id, title, links with their state, notes as markdown, and *Chat*, *Done* and
  *Cancel*; a narrower pane shows them in place of the list, with a link back. *Closed · N* in the
  header shows the last week's closed todos below the list. Dropping a dragged todo on a tab moves
  it there. *Chat* puts `About todo <id> (<title>): ` in the composer of a chat in the tab, a bot's
  first; a CLI chat gets it pasted into its terminal without Enter, and one whose terminal ended is
  skipped. Links show as
  their reference (`clogics!3447`, `COR-1191`) with the merge request's state from `glab` or the
  Linear issue's state, using the API key in `~/.config/waddle/linear-api-key` (without it,
  Linear links show no state), refreshed every 2 minutes.
- **Settings**: the gear button at the bottom of the sidebar, or *Settings* in the palette, opens
  Settings as a modal over the window (filling the screen on touch; Esc, the close button or a
  click outside closes it): zoom, chat width (see Chat width), fonts (see Fonts), default agent and permission mode,
  agent CLI, auto-resume, project folders (`project_roots`; *+ Add folder* opens the system's folder
  picker when the server runs on the same machine, else a field), the timer command
  (`timer_command`, split on spaces; empty turns time tracking off) and, in the browser, push
  notifications. In a narrow column each control sits under its label. A change applies at once
  and is kept in `settings.json` (zoom per window, see Size).
- **Look**: Waddle has one look, built in (`theme.rs`): grey glass panels on a darker window, a
  floating sidebar, capsule controls and a glass chat view.
- **Size**: Zoom in (`ctrl+=`), Zoom out (`ctrl+-`) and Reset zoom (`ctrl+0`), in Settings and
  the palette, scale the whole window, terminals included, in steps of 0.1. The scale is kept as
  `ui_scale` in `settings.json` (1.0 by default).
- **Fonts**: the terminal font and size, the code font and size (code in chats and diffs, and the
  other monospaced labels) and the interface font, set in Settings with a preview below them, are
  kept as `terminal_font`, `terminal_font_size`, `code_font`, `code_font_size` and `ui_font` in
  `settings.json` (defaults MonaspiceNe Nerd Font Mono at 14 and 13 px, and Inter; sizes are whole
  px at 100% zoom, 8–32 px). A font field lists the families the window's system has and also takes a
  typed name. Every window draws with the families by name and falls back to its default font for
  one it lacks; the browser fetches the server's files for them from `/api/fonts` (falling back to
  sans-serif, monospace, and the code font for the terminal) and fetches again when they change.
- **Chat width**: *Chat width* in Settings (Full, 960, 800 or 720 px at 100% zoom; 960 by default,
  kept as `chat_width` in `settings.json`, `"full"` for Full) caps the chat view's content: in a
  wider pane the transcript, the subagent list, the todos and background-task pills and panels, the
  composer and the footer under it share one centred column of that width, which images and the
  composer's chips are laid out for. The pane header and the scrollbar stay at the pane's edges.
  Subagent views and bot chats follow it; a CLI chat's terminal does not.
- **Window**: it first opens at 80% of the display, centred, then where you left it (`window` in
  `settings.json`), moved back onto the display if that changed. Wayland does not let a program
  place its window, so there only the size comes back.
- **Chat composer & git footer**: a circular context ring beside the send button opens a popover
  with context tokens/% (updated on every reply once the model's context window is known, from a
  finished turn in this or any other session on that model), session uptime, Claude prompt cache countdown, working directory, and the
  session's agent quota (Claude OAuth usage, `agy usage --json`, or Codex `account/rateLimits/read`).
  Below the composer, a single-line git status bar shows the active repo's branch, staged/modified/untracked/conflict
  counts, diff stats, and upstream ahead/behind (with a `+N` switcher on narrow/multi-repo tasks,
  falling back to the working directory when a task has no linked repos); clicking opens a popover
  with repo switcher tabs, the repo's branch, MR link and own folder (its worktree or main checkout,
  not the task's link to it), the changed files, and, below a divider, the task folder. A long folder
  is cut in the middle, keeping its last component.
  In the desktop window, each folder has an outlined `[icon] Open | ⌄` split button: *Open* opens it
  with the program last used (the system file browser until a pick, VS Code, Zed; its monochrome icon
  shows which), and `⌄` lists the programs under *Open with* (the file browser is named after the
  default handler's `.desktop` entry, `Finder` on macOS); picking one opens the folder with it.
  A pick is remembered as `open_folder_target` in `settings.json`. An editor is listed only when
  its command (`code`; `zed`, then `zeditor` on Linux) is on `PATH`. The buttons and the sidebar task
  menu's *Open folder* are hidden in the browser, for a window connected to a server on another machine
  (`--url`), and for folders on another hc machine.
- **Sidebar footer**, top to bottom, every row at a fixed height: a status strip with how many
  chats need you, are done and are working (as their sidebar dots, zero counts left out; "No
  agents" when none), heavy builds (running of their slots, `+N` queued); a meter grid of Claude plan usage of the 5-hour window and
  the week (no reading after 15 minutes without a successful usage API reading), the server
  machine's CPU and power, and its RAM and fullest disk, sampled every 3 s; then the automations
  button, the clock and the settings button, which opens Settings. A reading the machine lacks shows `—`. Each part opens
  a popover on click (click again, click outside or Esc closes it): the counts list their chats
  to open one; builds list each build with its RAM; usage shows each limit's percent and
  local reset time; the resource meters show CPU with its temperature, power with the limit capping
  it, the dGPU's draw while it is awake, RAM, swap and every local disk. Meters stay grey; amber
  marks usage or RAM at 90% or more, red a CPU at 90 °C or more, power held at its PL1/PL2 or power
  cap, or a disk under 10% free. Resources come from `/proc`, coretemp, power-status.service and
  `nvidia-smi` on Linux, and from `iostat`, `vm_stat`, `sysctl` and `df` on macOS (no temperature,
  power or GPU there).
  The `ctrl+b` or resize mode and Waddle's last error (click to dismiss) float over the bottom
  right of the panes on desktop. On touch/mobile devices the top-left sidebar toggle button carries
  an urgent-status dot, and a dismissible bottom strip shows only while there is an error.

Other agents reach a session through hc like any terminal: `hc send pd-<id8> "…"` (`<machine>/pd-<id8>`
on another machine),
`hc send bot-<name> "…"`, `hc read`, `hc wait`, `hc interrupt`.

## Architecture

Four crates in one Cargo workspace (ADR-0004):

- `crates/waddle-protocol`: shared data models, layout tree, JSONL transcript parser, terminal cell frames, and WebSocket wire protocol (native and `wasm32`).
- `crates/waddle-ui`: shared GPUI views talking through a WebSocket `Client` and `HostHooks` (native and `wasm32`).
- `crates/waddle-web`: `wasm32-unknown-unknown` browser entry point hosting `waddle-ui` on GPUI's web canvas.
- `crates/waddle`: native binary with eight roles:
  - `waddle [--url <url>]` opens the native desktop window (auto-starting `waddle serve` locally when no URL is given).
  - `waddle serve [--bind <ip>] [--port <port>] [--web-dir <dir>]` runs the authoritative server on top of `hc`, server-side `ghostty-vt`, transcript tailing, `waddle.sock`, and static web UI hosting.
  - `waddle bridge --session <id> [--agent claude|antigravity|codex] [--task <folder>] [--resume] [--bot] [--cli] [--model <m>] [--effort <e>] [--permission-mode <p>]` runs inside each session's hc terminal.
  - `waddle split …` starts an agent split terminal and relays it to `waddle serve`.
  - `waddle ls [--all] [--json]` lists active (or all) tasks and sessions over `waddle.sock`.
  - `waddle task new […] --prompt <text>|-` starts a local task with a chat over `waddle.sock`.
  - `waddle chat new […]` adds a chat to the caller's task beside the caller's pane over `waddle.sock`.
  - `waddle task remove [--trash-leftovers] [<folder>]` removes a task (default: the caller's) and ends its sessions over `waddle.sock`.
  - `waddle task issue <key>|clear` sets or clears the timer target of the caller's task over `waddle.sock`.
  - `waddle task title <text>|clear` sets or clears the title of the caller's task over `waddle.sock`.
  - `waddle show <file>…` opens images in the windows' image viewer over `waddle.sock`.
  - `waddle todo list|add|update|close` reads and changes the owner's todo list.
  - `waddle remote tasks | new-task <slug> [project...] | remove-task <folder> | reviews <folder> | new-bot <name> [agent] | remove-bot <name> | session <json> | transcript <json>` reads and mutates another machine's tasks, bots, sessions, and transcript pages through `hc exec`.

| Module | What it does |
|---|---|
| `agent.rs` | Supported agent backends (`Claude`, `Antigravity`, `Codex`), default composer option lists, and the remembered default agent in `settings.json`. |
| `bridge.rs` | Runs claude in stream-json mode on pipes (and dispatches Antigravity sessions to `bridge_agy.rs`, Codex sessions to `bridge_codex.rs`, and `--cli` sessions to `bridge_cli.rs`). Text hc pastes into the terminal becomes a user message; a pasted stream-json object (permission or question answer, message with images) goes to claude as is; a `waddle_queue` object holds its message until the running turn's `result` (any user message while a `!` command runs is held the same way), then sends the held ones joined (images first, texts separated by blank lines); a `waddle_queue_drop` lets go of a held one and logs it `dropped`, held or not, which also removes a message an earlier claude left unsent; Esc/ctrl+c interrupts. A `waddle_bash` object (the composer's `!` message; text from elsewhere never runs) runs its command as Claude Code's bash mode does: the bridge sends claude its `<bash-input>`, runs it with `bash -c` in claude's folder and sends its `<bash-stdout>`/`<bash-stderr>` (with `<bash-exit-code>` when not 0), both as user messages with `shouldQuery: false`, which claude stores without a turn; one sent while a turn or another `!` command runs waits until that ends (claude would take it into the running turn), and Esc sends SIGTERM to a running one's process group. Gives each user message a uuid, which claude replays it with, and logs it as a `sent` line (a held one as `queued`; a `sent` that joins held ones names them in `queued`). Appends every line claude prints to the session transcript (its `get_settings` answers only as a `defaults` line with the effort, default permission mode and `spinnerVerbs`, a permission-mode switch Waddle sends as a `mode` line; partial messages only as small `delta` lines: text, the start of a thinking block, the tool being called and, once claude has written it, what it works on: its file, command or pattern), each slash command it sends and where claude starts (with `queue: true`, which tells the window it holds `waddle_queue` messages) and exits, prints a readable summary for `hc read`, and reports status to hc with OSC 7501 (`working`, `blocked:kind=permission`, `blocked:kind=question`, `done`, `idle`; a turn reports `working` from claude's `init`, also one claude starts itself for a subagent's report, a task notification or another session's message; a finished turn reports `working` while subagents still run, and `done` when the last one ends; background commands don't keep it `working`). Runs claude with `showThinkingSummaries` (otherwise thinking arrives empty), `--allow-dangerously-skip-permissions` (outside root, or when `bypassPermissions` is selected), `--forward-subagent-text`, `--prompt-suggestions true`, a note on `waddle split`, `waddle ls`, `waddle chat new`, `waddle task new`, `waddle show` and `waddle todo` in its system prompt (for a chat in a task folder, also one telling it to link each repo it works on there before changing it, to the worktree it made in `~/.worktrees/<task-slug>/` or to the main checkout, and not to switch the branch of a main checkout another task links or that is not on its default branch) and, after those, one on the markdown the chat view renders (the Antigravity and Codex bridges add it too), `WADDLE_SESSION` set, the environment `claude_env.rs` gives it, and this binary's folder at the end of `PATH`. For a bot, restarts claude when the context passes 70%. Sends "continue" once the usage limit a turn ended on resets (see Auto-resume). Resuming a chat that last ran in claude's CLI, first appends the turns claude's transcripts hold since that CLI start, as the lines its stream-json prints for them (skipping subagents' lines, `isMeta` notes and command output, but not a `!` command's; a slash command as a `command` line; a scheduled task firing as its `scheduled_task_fire` line), and resumes claude's newest conversation after a `/clear`. || `bridge_agy.rs` | Runs `agy acp` over stdio JSON-RPC and translates ACP updates (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`/`tool_call_update` with unified diff hunks, `session/request_permission`, `ask_question`, `available_commands_update`, `config_option_update`, `session_info_update`, `usage_update`) into the same JSONL transcript format `chat.rs` reads. Supports image prompts, runtime model/effort/mode switching (`session/set_config_option`, plus bridge auto-approval in `bypass-permissions` mode), `session/cancel`, `/clear`, `session/resume`, `systemPrompt.append`, and bot context restarts at 70%. |
| `bridge_cli.rs` | `waddle bridge --cli`: builds the agent's interactive command (model, effort, permission mode, extra directories, system note, the first message as its prompt with its images saved as files, `--session-id`/`--resume` for Claude, `resume --last` for Codex) and execs it in the session's terminal; Claude resumes the last conversation the transcript names (a CLI start records claude's session id; a chat's run, claude's `init`), its newest after a `/clear`, when claude keeps it here; Codex resumes only after an earlier CLI start. |
| `bridge_codex.rs` | Runs `codex app-server --stdio` over JSON-RPC and translates thread/turn/item notifications (`item/agentMessage/delta`, `reasoning`, `commandExecution`, `fileChange` unified diff hunks, `mcpToolCall`, `webSearch`, `collabAgentToolCall`, `turn/plan/updated`, `thread/tokenUsage/updated`, `thread/name/updated`, `thread/compacted`) and approval/input requests (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `item/tool/requestUserInput`) into the same JSONL transcript format `chat.rs` reads. Supports image prompts, live `model/list` and `skills/list`, `turn/steer` mid-turn sends, `turn/interrupt`, `/clear`, `/compact`, `thread/resume`, `developerInstructions`, and bot context restarts at 70%. |
| `hc.rs` | hc through its CLI: `hc send`, `hc interrupt`, `hc kill`, `hc get`, `hc rm`, `hc ls`, `hc exec`, `hc file read`, `hc file write`, and `hc events` to know when to refresh; `hc connect` for `doc.get` and `doc.set`, which the CLI lacks, and for `terminal.run`, since only the API takes `env`: it starts a bridge (labels `app=waddle`, `session=<id>`, name `pd-<id8>` or `bot-<name>`, `WADDLE_TASK` set), a pane's shell (`app=waddle`, removed when it exits) or a split's command, on the folder's machine (on this machine, passing on this process's `KDE_*` and `QT_*` variables, which hc drops). Sessions are matched to terminals by name and machine. |
| `machine.rs` | Tasks, bots, and sessions on other machines: the `<machine>:<path>` form of their folders, and `waddle remote …`, run there through `hc exec` to list tasks, links, bots, local sessions and installed agents, make and remove tasks and bots, route session metadata patches, and look up merge requests. |
| `control.rs` | `waddle split`, `waddle ls`, `waddle task new`, `waddle task remove`, `waddle task issue`, `waddle task title`, `waddle chat new`, `waddle show`, and `waddle.sock` (`$XDG_RUNTIME_DIR/waddle/waddle.sock`, else `run/waddle.sock`, both directories mode 0700; `WADDLE_SOCKET` overrides both): bridges here send splits over it (a `waddle split --name` that ends an earlier split first has the server keep that split's pane for the new one), `waddle ls` queries active/all sessions over it, `waddle task new` asks the server to start a task and waits for its folder and session id, `waddle chat new` asks it to add a chat beside the caller's pane and waits for its session id and hc address, `waddle task remove` asks it to remove one and gets the answer before the task's sessions end, `waddle show` has the server read the images and send them to the windows, and `waddle remote session` sends session patches over it so a running server updates in memory and saves `sessions.json`, and `waddle todo` tells the server to reload the todo list. A bridge on another machine gets `WADDLE_RELAY`, and its splits go through the hc document `waddle-splits` on that machine instead. |
| `attach.rs` | A terminal pane's stream: `hc connect` in framed mode, `terminal.attach` with 10 000 lines of history; output, size changes from hc, keys, replies and resizes. |
| `server/` | Authoritative HTTP/WebSocket daemon (`waddle serve`): owns `sessions.json`, `layout.json`, `waddle.sock`, `hc` polling, server-side `ghostty-vt` terminal actors (`terminals.rs`), JSONL transcript tailing from the last 2 MiB, with older pages on request (`transcripts.rs`), led by stand-ins for the lines before the cut that set state the tail needs: the bridge's latest `started` line and its `defaults` since, messages pending or not sent, running tasks, and the Agent calls the tail refers to (`carry.rs`, kept in `sessions/<id>.carry.json` and read on from the offset it covers), host font/icon serving, image files for markdown (`/api/image`), and desktop discovery/auto-start. |
| `http.rs` | The desktop window's HTTP client (hyper) for GPUI: markdown images from URLs and from a server on another machine. |
| `terminal_view.rs` | A terminal pane in `waddle-ui`: draws server-streamed `TermFrame` cell rows in GPUI and sends key, paste, scroll, resize, and selection requests over WebSocket. |
| `layout.rs` | Tabs (one per task, by folder) of panes split right or down, focus by direction, resize, close, move (swap, or beside another pane); saved as `layout.json`. A pane shows a chat, a subagent's conversation (session and Agent call id), an hc terminal (by address, and whether it is an agent's split), the todo list or nothing; a terminal shows in one pane, and its pane closes when the program ends. |
| `store.rs` | `$XDG_STATE_HOME/waddle/` (default `~/.local/state/waddle/`): `sessions.json` (every session, with its agent, title and whether titled, its task folder, the turn last read and its composer choices), `layout.json` (tabs and panes, the turn last read of each terminal that is not a chat, and the task of each terminal a task's chat split open), `sessions/<id>.jsonl` (transcripts), `sessions/<id>.carry.json` (what a transcript's tail needs from before its cut, see `server/`), `sessions/<id>.first` (a first message the bridge reads once), `uploads/<id>/` (files dropped on a chat's composer in the browser). |
| `projects.rs` | The task folders under `~/.waddle/tasks` and the checkouts they link to, making a task's empty folder and removing a task. |
| `planner.rs` | Names a new task from its description with a one-shot `claude -p`, `agy -p`, or `codex exec` (falling back to the other CLIs), the call `titles.rs` makes too. |
| `claude_env.rs` | The environment of every `claude` Waddle runs without a terminal (the stream-json bridge and the planner's `claude -p`): `CLAUDE_CODE_ENTRYPOINT=waddle`, or the value `env.CLAUDE_CODE_ENTRYPOINT` has in Claude's managed settings or user `settings.json` (in `$CLAUDE_CONFIG_DIR`, a relative one taken from claude's folder, else `~/.claude`), since Claude Code ignores that setting; without the variables a launching Claude Code session exports (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, its messaging socket and token, …). A chat in claude's own CLI keeps its terminal's environment. |
| `titles.rs` | Titles a chat from an agent-reported title (`session_info_update`, `thread/name/updated`) or from its first exchange once the first turn ends; reads and writes the title claude keeps for a conversation (`custom-title`). |
| `forge.rs` | A task's repos' merge requests and pipelines, from `glab` or `gh`. |
| `timer.rs` | `timer_command` from `settings.json`: runs it with `start <target>`, `stop` or `current` and parses `current`'s JSON line (see ADR-0007). |
| `todos.rs`, `links.rs` | `waddle todo` and `todos.json`: every change is a read-modify-write under a `flock` on `todos.json.lock`, written through a temp file and a rename, so the CLI and the server don't drop each other's change. `links.rs` fetches the state of the todos' GitLab merge requests (`glab api graphql`) and Linear issues (the key goes to `curl` on stdin). |
| `schedules.rs` | Bots' `schedule.toml`: cron lines, the matching of a local minute, the next matching minute, the line in plain words for the Automations modal, and the rewrite of one run that its editor saves or the run it adds. |
| `automations.rs` | Task automations' files (`automations/<name>.toml`): reading and rewriting them, their run logs, the minute a run is due, the skip and cleanup decisions, a run's names, first message and task with its worktree. `server/state/auto_runs.rs` runs them in the server. |
| `chat.rs` | Reads a transcript into chat items: messages, thinking, tool calls with results, images and a subagent's prompt and messages (by `parent_tool_use_id`, under its Agent call; `view` gives a subagent's view its items), permission requests and questions with their answers or withdrawal, messages sent or queued and not yet taken in (until claude replays them) and those claude never took in before it exited or restarted (until a `dropped` line), slash commands as typed, `!` commands as Bash rows, the running subagents and background shell commands (from `task_*` events; a command's output file from its Bash call's `backgroundOutputPath`), `/clear`, restarts, errors, compaction, system events, and anything else as a collapsed item; keeps claude's latest prompt suggestion until the next turn starts or claude starts, exits or restarts. |
| `timeline.rs` | Which items sit on the chat's activity rail, which consecutive calls fold into one row, and a command's short result (test count, commit hash, failing line). |
| `actions.rs` | Every action with its label and key: the keymap, menus, palette and hints read it. |
| `app.rs`, `app/` | The GPUI view root in `waddle-ui`: renders tasks, sessions, and terminals from server snapshots and streams, forwarding user actions over WebSocket. `sidebar.rs`, `panes.rs` (panes, headers, border drags), `commands.rs` (running actions, menus, the palette), `new_task.rs` (the New task modal and pending rows), `todos.rs` (the Todos pane), `automations.rs` and `settings.rs` (the Automations and Settings modals). |
| `markdown.rs` | The chat view's markdown look over gpui-kit's `TextView` (cards, code block bar) and the block plugin that draws image-only paragraphs with the chat's image element, loading their files and URLs, and the same loading for images inside text. |
| `composer.rs` | Shared composer card for `chat_view.rs` and `new_task.rs`: image thumbnails, paste, file drop and `+` attach menu, model/effort/permission-mode dropdowns, and send/stop button. |
| `chat_menu.rs` | The chat transcript's right-click menu: what each item copies, and the link or code block under the pointer, found from the markdown source offset `TextViewState` hit-tests. |
| `chat_view.rs` | One chat, or read-only a subagent's: messages (markdown, see `markdown.rs`) with Copy and Edit, the activity rail with thinking and tool calls (runs folded by `timeline.rs`), diffs, images (they shrink with the pane; a click opens one large, closed by Esc, a click outside or the close button), permission and question cards, the running subagents and the background commands' pill and panel above the composer, composer with a menu of claude's slash commands and claude's suggested next message as its placeholder. Loads older history a page at a time when its top row comes into view. |
| `tool_view.rs` | How tool calls read in the chat, after tcode's: a verb and argument per call, and each edit's hunks (claude's `structuredPatch`, else the call's input). |
| `ui.rs` | The controls every view builds from, in the one look: rimmed glass and card surfaces, floating panels, glass, ghost and text buttons, pills, fields, segmented choices, steppers and menu rows. |
| `diff_view.rs` | An edit's hunks as a diff: line-number gutter, removed and added lines tinted, text highlighted with gpui-component's highlighter by the file's extension (`tree-sitter` on native, `syntect` on `wasm32`). |
| `sidebar_footer.rs`, `status_line.rs`, `probes.rs` | The sidebar footer, the composer context ring + git status footer popovers, and server polls: Claude OAuth usage API (token passed to curl on stdin), `agy usage --json`, `codex app-server` `account/rateLimits/read`, heavy-build scopes, and resources (Linux: `/proc/stat`, `/proc/meminfo`, coretemp, `/run/power-status/status.json`, `nvidia-smi` while the dGPU is awake, `df`; macOS: `iostat`, `vm_stat`, `sysctl hw.memsize vm.swapusage`, `df` of `/System/Volumes/Data`). |
| `bots.rs` | Bot folders, their avatars (sent in `BotInfo` as base64), and the template in `templates/bot/`. |
| `notify.rs` | Desktop notifications on a session's status changes, through `notify-send`. |
| `push.rs` | Web Push (VAPID + `aes128gcm` + Declarative Web Push payloads) persisted in `web-push.json`, pruning expired `404`/`410` endpoints. |
| `theme.rs` | Waddle's look: its colour roles, terminal colours, radii, highlight and shadow, and the gpui-component theme made from them; the UI scale and every size, in rems of the scaled base: one spacing scale (2–24 px) and the roles every view uses (row padding, gaps, panel and card padding). |
| `placement.rs` | Where the window opens, and saving where it is. |

Messages go in through hc (`hc send`), so Waddle and other agents use the same path; output
comes back through the transcript file, which also keeps a chat's history across bridge restarts.
A session resumes with `claude --resume`, ACP `session/resume`, or Codex `thread/resume` using the last agent session id in its transcript.

### Bots

A bot is a folder `~/.config/waddle/bots/<name>/` (on this machine or a connected machine, with
unique names across machines) with `SOUL.md` (its job, written by the owner),
`MEMORY.md` (kept by the bot), `CLAUDE.md` (imports both for Claude), `AGENTS.md` (for Antigravity and Codex),
and an optional `agent` file (`antigravity` or `codex`, defaulting to Claude). Its agent runs in that folder
(for Antigravity and Codex, the bridge appends `SOUL.md` and `MEMORY.md` to the system prompt / developer instructions on each
context start). When a turn ends with the context above 70% of the window,
the bridge asks the bot to update `MEMORY.md`, then starts a fresh context in the same terminal; a
bot in its agent's CLI (see *Agent CLI*) relies on the agent's compaction instead.
The "+" beside *Bots* (or *New bot…* in the palette) picks the machine (when remote machines support bots)
and agent, asks for a name and creates one from the template.
*Remove bot…* in a bot's menu asks first, then ends its agent, moves the folder on its machine to the trash
(`gio trash`, else `trash`) and archives its chats. If the trash fails the folder stays.

A bot's folder can hold `schedule.toml`, prompts `waddle serve` sends it on a schedule:

```toml
[[run]]
cron = "30 8 * * 1-5"   # minute hour day-of-month month day-of-week, in the server's local time
prompt = "Morning review"
```

The server reads every bot's file at the start of each minute and sends its own bots the prompts
due then, joined into one message (a bot on another machine gets them from that machine's server): after the running turn, or as the first message when the bot isn't running. A
bot waiting on a permission or question refuses it, and the window shows hc's error. Minutes a slow
read held up are checked late; a run that falls while the server is down, or more than five minutes
back, is skipped. Times are wall-clock minutes, so a run in the hour daylight saving skips doesn't
happen, and one in the hour it repeats happens twice. A file that doesn't parse, or has a field
other than `run`, `cron` and `prompt`, shows as an error in the connected windows, again only when
the error changes.

A task automation makes a new task each run instead (ADR-0008). Each is a file
`automations/<name>.toml` in Waddle's config folder (`~/.config/waddle/`):

```toml
cron = "0 7 * * 1-5"    # as in schedule.toml
prompt = "Run cargo update, build and test; summarise what moved."
project = "~/dev/waddle" # a repo's main checkout on the server's machine
agent = "claude"         # optional: claude, antigravity or codex; else the default agent
model = "opus"           # optional, as is effort; else the agent's
cleanup_days = 7         # optional, 7 when left out
notes = true             # optional: runs read automations/<name>/notes.md first
```

A run makes the task folder `auto-<name>-<yyyymmdd-hhmm>` (the name slugged, the run's local
minute) titled `<name> · 18 Dec`, with the project in its `.projects` and a worktree of it in
`~/.worktrees/<task-slug>/<repo>` on the new branch `auto/<name>-<yyyymmdd-hhmm>`, from the
remote's default branch (`origin/HEAD`) when there is one, else the project's `HEAD`, linked in the
folder under the repo's name. Its one chat, with the automation's agent, model and effort and the
default permission mode, starts with a note that this is an automated run of the automation, that
it doesn't push or open merge requests unless the prompt says so, and, with `notes`, that it reads
`notes.md` first and appends to it only when the prompt asks; then the prompt. The task stays in
the background in the sidebar like any other, with a line under its title naming the automation
and the run's time.

The server reads the files at start, at the start of each minute and right after a save or a
run, and runs each automation once for the latest minute its cron line matched since its last run
or since the file was written, whichever is later: a server that was down or asleep across one or
more runs makes one, for the latest, once hc has listed its terminals. A run whose previous run's
chat still works or waits on the owner is skipped. Each run is a line in
`automations/<name>/runs.jsonl` in the state folder: its time, task folder and outcome (`started`,
`skipped`, `done`, `failed`, `needs-you`), which follows its chat's status: working is started,
waiting on a permission or question needs-you, done or idle done, and a chat that ends while
started failed. A run that fails (its task can't be made, its chat can't start or ends mid-turn)
notifies as a chat that needs the owner does; one waiting on the owner notifies as any chat does;
one that finishes cleanly gets only its unread dot. A done run older than `cleanup_days` has its
task removed as *Remove task* does, once: one that refuses (uncommitted changes, other files in
the folder) stays, and its line in the log says why. Its branch stays. Only this machine's
projects; remote machines don't run task automations.

The calendar button at the bottom left of the sidebar (or *Automations* in the palette) opens
Automations as a modal over the window, like Settings: every bot's scheduled
prompts, on this machine and on remote machines, and this machine's task automations, soonest
first. Each shows the bot or automation's name, the cron line in plain words where it is simple
(`Weekdays 08:30`, `Every 15 minutes`) or as written, the next run in the client's local time
(`Wed 08:30`, `in 12d` beyond the coming week), the prompt's first line, and a chip saying what a
run does (`New task · <project>` or `<bot>'s chat`); a task automation also shows its last five
runs as dots and the last one's outcome. A bot's chat button opens its chat, a task automation's
*Runs* button its editor's Runs tab. Clicking one opens its editor: the cron line, read back live
by the server in plain words with its next run (or why it doesn't parse), *Each run* (continue a
bot's chat or make a new task, fixed once made), and the prompt; for a bot the bot, for a task
automation its name (fixed once made), project (this machine's repos, recently used first), agent,
model and effort, the notes switch and the days after which finished runs are removed, with a Runs
tab listing its runs (outcome, time, why it failed or stayed; a click opens the run's task) and
*Run now*, which starts a run at once. *New* opens a blank editor: a bot's run is added at the end
of its `schedule.toml`, a task automation writes a new file. Save rewrites only what changed,
keeping the file's other runs or fields, comments and formatting; the server refuses a line that
doesn't parse, an empty prompt, a project that isn't a git repo, a taken name, or a run or file
that changed since the list was read, and writes nothing. The list follows the files at the start
of each minute, and right after a save.

### Extending

Mods are not built yet. They would sit beside `app.rs` and use the same pieces:
`hc.rs` to start and message sessions, `store.rs` for sessions, and the probe/render split of
`sidebar_footer.rs` for panels. gpui-kit's `gpui-shell` is a candidate JS runtime for mods.

The UI uses [gpui-kit](https://crates.io/crates/gpui-kit) (gpui-component on Zed's official `gpui`
crates) for text input, menus, the message list and markdown. `control.rs` adapts code from
herdr-app (Apache-2.0); see `THIRD-PARTY-NOTICES`.
